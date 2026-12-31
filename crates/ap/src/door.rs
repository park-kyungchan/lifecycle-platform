//! The door of a stage with `limits` (`specs/ap/door.md`): one Unix socket that `ap run` binds
//! beside the stage's scratch directory, at a path the stage's view holds and cannot write, and
//! serves outside the stage, in its own process, until the stage has ended. It answers three
//! requests and nothing else: `check`, the call of `ap check` for the stage's own worktree on the
//! local PC (it never runs a command of a worktree here), `fn`, a function of the store on its
//! list, asked as the stage, and `hook`, the host's Git hook `pre-commit` run for the stage's own
//! worktree; besides `checked`, the stage's report of a call it ran here after the door's answer
//! to `check`, from which the door appends the call's row. Every request leaves one line of the
//! door's record. `ap fn <name>` is the client of `fn`, `ap hook pre-commit` of `hook`, `ap check`
//! under `AP_DOOR` the client of `check`. The bytes between the two ends are this crate's own: the request is one line of JSON; the answer is frames of one tag byte and a
//! four-byte big-endian length, the two output streams as they are produced, then one closing
//! message, a JSON object.
use crate::check::{self, Call, Ctx, Ended, Io};
use crate::host::System;
use crate::run::stamp;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    net::Shutdown,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime},
};

mod service;
pub use service::{DEFAULT_SERVICE_SOCKET, DOOR_HELP, SERVICE_SOCKET_ENV, call_service, door_cli};

/// The roles whose `check` (R3) and `hook` (R9) the door serves.
const AUTHORS: [&str; 2] = ["implementer", "fixer"];
/// The host's hook of R9, in the hooks directory the port names.
const HOOK: &str = "pre-commit";
/// The bounds of a `hook` request: its `git rev-parse`, the whole request from its arrival, and
/// the bytes of the hook's first line of errors that reach the client (R9).
const HOOK_PROBE: Duration = Duration::from_secs(10);
const HOOK_BOUND: Duration = Duration::from_secs(300);
const HOOK_LINE: usize = 1_024;
/// The longest request line, and the time a connection has to send it (R2).
const REQUEST_MAX: usize = 65_536;
const READ_WITHIN: Duration = Duration::from_secs(10);
/// The requests served at once (R2).
const AT_ONCE: usize = 4;
/// The door's own bounds of a function's call: its time and each of its two streams (R5).
const FN_BOUND: Duration = Duration::from_secs(630);
const FN_BYTES: usize = 2 * 1024 * 1024;
const MAX_TIMEOUT: u64 = 14_400;
const DEFAULT_LOG: &str = "/var/lib/agent-platform/door.jsonl";
/// The longest `name` of a record line, in bytes (R6).
const NAME_MAX: usize = 200;
/// The longest input of `ap fn` (R8).
const INPUT_MAX: usize = 60_000;
/// The longest path a socket address holds, without its NUL.
const ADDRESS_MAX: usize = 107;
/// The tags of the answer's frames.
const TAG_OUT: u8 = 1;
const TAG_ERR: u8 = 2;
const TAG_END: u8 = 3;
/// The longest frame a client takes.
const FRAME_MAX: usize = 1 << 24;
/// How long the closing waits for the requests it ended to answer on their own, and in all (R7).
const CLOSE_GRACE: Duration = Duration::from_secs(3);
const CLOSE_WITHIN: Duration = Duration::from_secs(11);

/// The path of the door of a scratch directory (R1): in its parent, its last component and `.door`.
pub(crate) fn path_of(scratch: &str) -> String {
    let p = Path::new(scratch);
    let name = p.file_name().unwrap_or_default().to_string_lossy();
    let parent = p.parent().unwrap_or(Path::new("/"));
    parent
        .join(format!("{name}.door"))
        .to_string_lossy()
        .into_owned()
}

/// What the door knows of its stage: its role and agent as the engine gets them (`ONT_ROLE`,
/// `ONT_AGENT`), its record, its `cwd` and the `store` its request names.
pub(crate) struct Stage {
    pub role: String,
    pub agent: String,
    pub run: String,
    pub cwd: String,
    pub store: Option<String>,
    /// An author's own objects directory, from the request's `limits` (R4, R9): the hook and the
    /// door's `check` read the objects the stage wrote there.
    pub objects: Option<Objects>,
}
/// What the door knows of an author stage (R4, R9), from its request's `limits`.
pub(crate) struct Objects {
    /// `<U>`: the source of the `over` pair whose target is the source of a `read_only` pair.
    pub dir: String,
    /// `<V>`: that `read_only` pair's target, the path `<U>/info/alternates` names.
    pub alternate: String,
    /// `<G>`: the parent directory of that `over` pair's target `<G>/objects`.
    pub common: String,
    /// The request's `over` pairs as given, (source, target).
    pub over: Vec<(String, String)>,
}

/// One of the two output streams of an answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Stream {
    Out,
    Err,
}
/// The closing message of an answer (R2): the exit status of what ran, the exit status 0 with owed
/// rows (`check`, R4), `here` with a reason (`check`, R4), `ended` with a reason (`bound`, `closed`),
/// or a refusal's code and field. The closing of a `check` that the stage is to run here carries
/// besides the member `call` (R4); each owed row carries its own.
#[derive(Debug, PartialEq)]
pub(crate) enum Closing {
    Exit(i32),
    Owed(Vec<OwedCall>),
    Here(String),
    Ended(String),
    Refused(String, String),
}
/// One entry of `owed` (R2, R4): the ids of the met `vps` rows of `specs/ap/check.md` R27 whose
/// `how` is this line, and the call the stage reports its run of that line with.
#[derive(Debug, PartialEq)]
pub(crate) struct OwedCall {
    pub ids: Vec<String>,
    pub how: String,
    pub call: String,
}
impl Closing {
    fn to_json(&self) -> Value {
        match self {
            Closing::Exit(n) => json!({ "exit": n }),
            Closing::Owed(rows) => {
                let owed: Vec<Value> = (rows.iter())
                    .map(|r| json!({"ids": r.ids, "how": r.how, "call": r.call}))
                    .collect();
                json!({"exit": 0, "owed": owed})
            }
            Closing::Here(r) => json!({ "here": r }),
            Closing::Ended(r) => json!({ "ended": r }),
            Closing::Refused(code, field) => json!({"refused": {"code": code, "field": field}}),
        }
    }
    fn of(v: &Value) -> Option<Self> {
        let o = v.as_object()?;
        if o.contains_key("owed") {
            return Self::owed_of(o);
        }
        let o = Some(o).filter(|o| o.len() == 1)?;
        if o.contains_key("call") {
            return None;
        }
        let text = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
        if let Some(n) = o.get("exit") {
            return n
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .map(Closing::Exit);
        }
        if let Some(r) = text("here") {
            return Some(Closing::Here(r));
        }
        if let Some(r) = text("ended") {
            return Some(Closing::Ended(r));
        }
        let r = o.get("refused")?;
        let (code, field) = (r["code"].as_str()?, r["field"].as_str()?);
        Some(Closing::Refused(code.to_owned(), field.to_owned()))
    }
    /// The exit status 0 with owed rows (R2): exactly `exit` 0 and `owed`, a non-empty array of
    /// entries of exactly `ids` (a non-empty array of strings), `how` (not blank, no control
    /// character) and `call` (a call's id), the calls distinct; else none.
    fn owed_of(o: &serde_json::Map<String, Value>) -> Option<Self> {
        if o.len() != 2 || o.get("exit")?.as_i64()? != 0 {
            return None;
        }
        let entries = o.get("owed")?.as_array().filter(|a| !a.is_empty())?;
        let mut calls = std::collections::HashSet::new();
        let mut rows = vec![];
        for e in entries {
            let e = e.as_object().filter(|e| e.len() == 3)?;
            let ids = (e.get("ids")?.as_array().filter(|a| !a.is_empty())?.iter())
                .map(|id| id.as_str().map(str::to_owned))
                .collect::<Option<Vec<String>>>()?;
            let how = e.get("how")?.as_str()?;
            if how.trim().is_empty() || how.chars().any(char::is_control) {
                return None;
            }
            let call = e.get("call")?.as_str().filter(|c| call_ok(c))?;
            if !calls.insert(call) {
                return None;
            }
            rows.push(OwedCall {
                ids,
                how: how.to_owned(),
                call: call.to_owned(),
            });
        }
        Some(Closing::Owed(rows))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
/// Kills a process group the door started (R7), by the system's own program and no variable.
fn kill_group(pid: u32) {
    let _ = Command::new("/bin/kill")
        .env_clear()
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// What the record line of a request holds before its end (R6).
struct Line {
    at: SystemTime,
    arrival: Instant,
    verb: Option<&'static str>,
    name: Option<String>,
    /// The reason of a `check` request, or of the call a `checked` request reports (R6).
    why: Option<String>,
    /// The remote host (`pc` or `cloud`) that ran a `check` request (R6).
    host: Option<&'static str>,
}
/// A call the door closed here or refused, which the stage may then run here (R4): what the door
/// read of its `check` request, kept until one `checked` request reports it (R3).
#[derive(Clone)]
struct Given {
    /// The door's own resolved `cwd` when the request named it, else the request's `dir` as text,
    /// never opened (R3).
    dir: String,
    own: bool,
    command: Vec<String>,
    /// The reason of `here`, or `door_refused` for a refusal.
    reason: String,
    /// The cloud host's own reason when the PC was asked first and neither host took the call
    /// (`specs/ap/check.md` R52).
    cloud_reason: Option<&'static str>,
    why: Option<String>,
    used: bool,
    /// What the door's probe read for the `check` request that gave the call, for its row (R3,
    /// R4): None where the request was not probed or the probe did not answer.
    probe: Option<check::Probe>,
}
/// The form of a `check` request, once read: what a call given for it keeps.
struct Form {
    dir: String,
    command: Vec<String>,
    why: Option<String>,
}
/// A `checked` request admitted (R3): the call's id and what the door gave it, and the report.
struct Report {
    given: Given,
    exit: Option<u8>,
    seconds: f64,
    lock_wait: Option<f64>,
    /// The head the stage sent in its report: the row's `head_reported` (R3).
    head: Option<String>,
}
/// One request in service: how it was ended, if it was, the process groups of the programs
/// started for it, its connection and its record line.
struct Req {
    state: Mutex<(Option<&'static str>, Vec<u32>)>,
    stream: Option<UnixStream>,
    line: Mutex<Line>,
    logged: AtomicBool,
    /// Set once its closing message was sent: the close (R7) waits for this, not for its line.
    answered: AtomicBool,
}
impl Req {
    /// Ends the request for `reason` (the first reason stands) and kills every program of it.
    fn end(&self, reason: &'static str) {
        let mut st = lock(&self.state);
        st.0.get_or_insert(reason);
        for pid in &st.1 {
            kill_group(*pid);
        }
    }
    fn ended(&self) -> Option<&'static str> {
        lock(&self.state).0
    }
    fn started(&self, pid: u32) {
        let mut st = lock(&self.state);
        st.1.push(pid);
        // A program started after the end is killed at once.
        if st.0.is_some() {
            kill_group(pid);
        }
    }
    fn finished(&self, pid: u32) {
        lock(&self.state).1.retain(|p| *p != pid);
    }
}
/// The client of one request: the frames of its answer, and the programs started for it.
struct Client {
    stream: Mutex<Option<UnixStream>>,
    req: Arc<Req>,
}
impl Client {
    fn frame(&self, tag: u8, bytes: &[u8]) {
        let mut stream = lock(&self.stream);
        let Some(s) = stream.as_mut() else {
            return;
        };
        let mut head = [tag, 0, 0, 0, 0];
        head[1..].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
        if s.write_all(&head)
            .and_then(|()| s.write_all(bytes))
            .is_err()
        {
            *stream = None;
            drop(stream);
            self.req.end("client_gone");
        }
    }
    fn send(&self, tag: u8, bytes: &[u8]) {
        for chunk in bytes.chunks(1 << 20) {
            self.frame(tag, chunk);
        }
    }
}
impl Io for Client {
    fn out(&self, bytes: &[u8]) {
        self.send(TAG_OUT, bytes);
    }
    fn err(&self, bytes: &[u8]) {
        self.send(TAG_ERR, bytes);
    }
    fn started(&self, pid: u32) {
        self.req.started(pid);
    }
    fn finished(&self, pid: u32) {
        self.req.finished(pid);
    }
}

/// What every request of the door shares.
struct Shared {
    stage: Stage,
    /// The stage's `cwd` resolved through every link, outside the stage (R3).
    cwd: Option<String>,
    /// The port's environment and policy file, read once at the opening (R1).
    vars: Arc<Vec<(String, String)>>,
    /// Whether `AP_CHECK_CLOUD_ONLY=1` stood in `vars` when the door opened (`specs/ap/check.md` R52).
    cloud_only: bool,
    policy: Option<PathBuf>,
    hooks: Option<PathBuf>,
    stop: AtomicBool,
    /// The calls given to this stage, by id (R3, R4).
    calls: Mutex<HashMap<String, Given>>,
    served: Mutex<Vec<Arc<Req>>>,
    busy: Mutex<usize>,
    freed: Condvar,
    handlers: Mutex<Vec<JoinHandle<()>>>,
}
impl Shared {
    fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// An open door; `close` ends it (R7), as its drop does.
pub(crate) struct Door {
    path: PathBuf,
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
}

static TEMPORARY: AtomicU32 = AtomicU32::new(0);
const STALE_TMP_PREFIX: &str = ".ap-door-tmp-";
const STALE_TMP_AGE_SECS: u64 = 60;

struct StageGuard {
    parent: File,
    stage_name: OsString,
    stage_dir: Option<File>,
    sock_name: &'static str,
}
impl Drop for StageGuard {
    fn drop(&mut self) {
        if let Some(sd) = self.stage_dir.take() {
            let _ = rustix::fs::unlinkat(&sd, self.sock_name, rustix::fs::AtFlags::empty());
        }
        let _ = rustix::fs::unlinkat(
            &self.parent,
            &self.stage_name,
            rustix::fs::AtFlags::REMOVEDIR,
        );
    }
}

fn random_hex8() -> std::io::Result<String> {
    let mut buf = [0u8; 8];
    File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Nonblocking, length-aware stale-socket probe anchored to `dir` fd: opens `name` with
/// `O_PATH | O_NOFOLLOW` (so even basenames > 108 B work via `/proc/self/fd/<fd>`) and connects on
/// a `SOCK_NONBLOCK` stream socket. Returns `Ok(true)` ONLY on `ECONNREFUSED`.
fn is_stale_socket_at(dir: &File, name: &OsStr) -> bool {
    let Ok(fd) = rustix::fs::openat(
        dir,
        name,
        rustix::fs::OFlags::PATH | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    ) else {
        return false;
    };
    let Ok(sock) = rustix::net::socket_with(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::STREAM,
        rustix::net::SocketFlags::NONBLOCK | rustix::net::SocketFlags::CLOEXEC,
        None,
    ) else {
        return false;
    };
    let addr_path = format!("/proc/self/fd/{}", fd.as_raw_fd());
    let Ok(addr) = rustix::net::SocketAddrUnix::new(addr_path.as_bytes()) else {
        return false;
    };
    matches!(
        rustix::net::connect(&sock, &addr),
        Err(rustix::io::Errno::CONNREFUSED)
    )
}

fn clean_stale_tmps(dir: &File, parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with(STALE_TMP_PREFIX) {
            continue;
        }
        let anchored = through(dir, &name);
        let Ok(meta) = fs::symlink_metadata(&anchored) else {
            continue;
        };
        if !meta.file_type().is_socket() {
            continue;
        }
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age.as_secs() > STALE_TMP_AGE_SECS);
        if old && is_stale_socket_at(dir, &name) {
            let _ = rustix::fs::unlinkat(dir, &name, rustix::fs::AtFlags::empty());
        }
    }
}

/// The address of `name` in the directory `dir` holds: `/proc/self/fd/<n>/<name>`.
fn through(dir: &File, name: &OsStr) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name)
}

/// Binds a Unix socket atomically across all path lengths (R1, `UNIX_PATH_MAX = 108`):
/// opens and locks the parent directory fd (`O_DIRECTORY | O_NOFOLLOW` + exclusive `flock`),
/// validates parent permissions on that fd when `mode` is set, checks live/stale anchored to the
/// fd, binds a random temp socket via `/proc/self/fd/<dir>/<temp>` (same FS, `< 108 B` even when
/// `path > 108 B`), applies `mode` before publishing, then `linkat`s atomically (never `rename`).
pub(crate) fn bind_with_mode(
    path: &Path,
    mode: Option<u32>,
    unlink_stale: bool,
) -> std::io::Result<UnixListener> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(ErrorKind::InvalidInput.into());
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::NOFOLLOW).bits() as i32)
        .open(parent)?;
    // Serialize stale detection, unlink, temp bind, chmod, and linkat across concurrent binders.
    rustix::fs::flock(&dir, rustix::fs::FlockOperation::LockExclusive)
        .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))?;
    if mode.is_some() {
        let dir_mode = dir.metadata()?.permissions().mode();
        if (dir_mode & 0o022) != 0 && (dir_mode & 0o1000) == 0 {
            return Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "socket parent directory is group/world-writable without sticky bit",
            ));
        }
    }
    let target_via_fd = through(&dir, name);
    if let Ok(meta) = fs::symlink_metadata(&target_via_fd) {
        if !meta.file_type().is_socket() {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                "socket path occupied by non-socket",
            ));
        }
        if !unlink_stale {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                "socket path already exists",
            ));
        }
        if is_stale_socket_at(&dir, name) {
            let _ = rustix::fs::unlinkat(&dir, name, rustix::fs::AtFlags::empty());
        } else {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                "socket already listening",
            ));
        }
    }
    clean_stale_tmps(&dir, parent);
    let n = TEMPORARY.fetch_add(1, Ordering::SeqCst);
    let stage_name = format!("{STALE_TMP_PREFIX}dir-{}-{n}", random_hex8()?);
    let stage_os = OsStr::new(&stage_name);
    let parent_clone = dir.try_clone()?;
    // Bind inside a private 0o700 staging directory so no other user can connect before chmod.
    rustix::fs::mkdirat(&dir, stage_os, rustix::fs::Mode::from_raw_mode(0o700))
        .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))?;
    let mut guard = StageGuard {
        parent: parent_clone,
        stage_name: stage_os.to_os_string(),
        stage_dir: None,
        sock_name: "s",
    };
    let stage_fd = rustix::fs::openat(
        &dir,
        stage_os,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::NOFOLLOW
            | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))?;
    let stage_file = File::from(stage_fd);
    let stage_clone = stage_file.try_clone()?;
    guard.stage_dir = Some(stage_clone);
    let temp_via_fd = through(&stage_file, OsStr::new("s"));
    let listener = UnixListener::bind(&temp_via_fd)?;
    if let Some(m) = mode {
        fs::set_permissions(&temp_via_fd, fs::Permissions::from_mode(m))?;
    }
    rustix::fs::linkat(&stage_file, "s", &dir, name, rustix::fs::AtFlags::empty())
        .map_err(|e| std::io::Error::from_raw_os_error(e.raw_os_error()))?;
    Ok(listener)
}
/// Connects to the socket at `path`, whatever its length (R8).
fn connect(path: &Path) -> std::io::Result<UnixStream> {
    if path.as_os_str().len() <= ADDRESS_MAX {
        return UnixStream::connect(path);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let dir = File::open(parent)?;
    let short = through(&dir, name);
    if short.as_os_str().len() <= ADDRESS_MAX {
        return UnixStream::connect(short);
    }
    let socket = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::PATH.bits() as i32)
        .open(path)?;
    UnixStream::connect(format!("/proc/self/fd/{}", socket.as_raw_fd()))
}
fn remove_socket(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        let _ = fs::remove_file(path);
    }
}

/// Opens the door of a stage at `path` (R1): binds the socket with mode 0600 and serves it on a
/// thread of this process. The port is read here once: its environment, its policy file and its
/// hooks directory.
pub(crate) fn open(s: &impl System, stage: Stage, path: &str) -> std::io::Result<Door> {
    let vars = Arc::new(s.environment());
    let cloud_only = check::cloud_only_env(
        vars.iter()
            .find(|(k, _)| k == "AP_CHECK_CLOUD_ONLY")
            .map(|(_, v)| OsStr::new(v.as_str())),
    )
    .map_err(|f| {
        std::io::Error::new(
            ErrorKind::InvalidInput,
            json!({"error": {"code": f.code, "field": f.field, "detail": f.detail}}).to_string(),
        )
    })?;
    let policy = s.policy_file();
    if cloud_only {
        check::require_cloud_host(policy.clone()).map_err(|f| {
            std::io::Error::new(
                ErrorKind::InvalidInput,
                json!({"error": {"code": f.code, "field": f.field, "detail": f.detail}})
                    .to_string(),
            )
        })?;
    }
    let hooks = s.git_hooks();
    let listener = bind_with_mode(Path::new(path), Some(0o600), false)?;
    if let Err(e) = listener.set_nonblocking(true) {
        drop(listener);
        remove_socket(Path::new(path));
        return Err(e);
    }
    let cwd = fs::canonicalize(&stage.cwd)
        .ok()
        .and_then(|p| p.to_str().map(str::to_owned));
    let shared = Arc::new(Shared {
        stage,
        cwd,
        vars,
        cloud_only,
        policy,
        hooks,
        stop: AtomicBool::new(false),
        calls: Mutex::new(HashMap::new()),
        served: Mutex::new(vec![]),
        busy: Mutex::new(0),
        freed: Condvar::new(),
        handlers: Mutex::new(vec![]),
    });
    let accept = {
        let shared = shared.clone();
        std::thread::spawn(move || accept(&listener, &shared))
    };
    Ok(Door {
        path: PathBuf::from(path),
        shared,
        accept: Some(accept),
    })
}
fn accept(listener: &UnixListener, shared: &Arc<Shared>) {
    while !shared.stop.load(Ordering::SeqCst) {
        let Ok((stream, _)) = listener.accept() else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        // Its turn: at most four requests are served at once (R2).
        {
            let mut busy = lock(&shared.busy);
            while *busy >= AT_ONCE && !shared.stop.load(Ordering::SeqCst) {
                busy = match shared.freed.wait_timeout(busy, Duration::from_millis(50)) {
                    Ok((b, _)) => b,
                    Err(e) => e.into_inner().0,
                };
            }
            if shared.stop.load(Ordering::SeqCst) {
                return;
            }
            *busy += 1;
        }
        let req = Arc::new(Req {
            state: Mutex::new((None, vec![])),
            stream: stream.try_clone().ok(),
            line: Mutex::new(Line {
                at: SystemTime::now(),
                arrival: Instant::now(),
                verb: None,
                name: None,
                why: None,
                host: None,
            }),
            logged: AtomicBool::new(false),
            answered: AtomicBool::new(false),
        });
        lock(&shared.served).push(req.clone());
        let handler = {
            let shared = shared.clone();
            std::thread::spawn(move || {
                serve(&shared, stream, &req);
                *lock(&shared.busy) -= 1;
                shared.freed.notify_all();
            })
        };
        lock(&shared.handlers).push(handler);
    }
}

/// The request line: one line of at most 65,536 bytes, read within 10 seconds (R2).
fn read_line(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let deadline = Instant::now() + READ_WITHIN;
    let mut line = vec![];
    let mut buf = [0u8; 8192];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut buf) {
            Ok(0) => return None,
            Ok(n) => {
                line.extend_from_slice(&buf[..n]);
                if let Some(i) = line.iter().position(|b| *b == b'\n') {
                    line.truncate(i);
                    return (i <= REQUEST_MAX).then_some(line);
                }
                if line.len() > REQUEST_MAX {
                    return None;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
}

/// What a request asks, once read (R2, R3, R5).
enum What {
    /// The call, and the head the stage sent: the row's `head_reported` (R4).
    Check(Call, Option<String>),
    Checked(Report),
    Fn(String, Value),
    /// The stage's resolved `cwd`, the hook's file and the name of the index (R9).
    Hook(String, PathBuf, String),
}
type Refusal = (&'static str, &'static str);
fn invalid<T>(field: &'static str) -> Result<T, Refusal> {
    Err(("invalid_request", field))
}
fn not_admitted<T>(field: &'static str) -> Result<T, Refusal> {
    Err(("not_admitted", field))
}
/// At most 200 bytes of a name, cut at a character (R6).
fn cut(name: &str) -> String {
    let mut end = name.len().min(NAME_MAX);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].to_owned()
}
/// What a request asks, once read: its verb and the name of its record line, the form of a
/// `check` request whose members were read, and what is asked, or the refusal.
struct Asked {
    verb: Option<&'static str>,
    name: Option<String>,
    form: Option<Form>,
    what: Result<What, Refusal>,
}
/// The verb, the name of the record line and what is asked, or the refusal.
fn asked(shared: &Shared, line: Option<&[u8]>) -> Asked {
    let v: Option<Value> = line.and_then(|l| serde_json::from_slice(l).ok());
    let Some(o) = v.as_ref().and_then(Value::as_object) else {
        return Asked {
            verb: None,
            name: None,
            form: None,
            what: invalid("request"),
        };
    };
    let verb = match o.get("verb").and_then(Value::as_str) {
        Some("check") => Some("check"),
        Some("checked") => Some("checked"),
        Some("fn") => Some("fn"),
        Some("hook") => Some("hook"),
        _ => None,
    };
    let name = match verb {
        Some("check") => o.get("command").and_then(|c| c.get(0)),
        Some("fn") => o.get("name"),
        _ => None,
    };
    let name = name.and_then(Value::as_str).map(cut);
    let name = if verb == Some("hook") {
        Some(HOOK.to_owned())
    } else {
        name
    };
    let mut form = None;
    let what = (|| {
        if o.get("door").and_then(Value::as_u64) != Some(1) {
            return invalid("door");
        }
        let (members, optional): (&[&'static str], &[&'static str]) = match verb {
            Some("check") => (
                &[
                    "door", "verb", "dir", "timeout", "command", "reason", "head",
                ],
                &["reason", "head"],
            ),
            Some("checked") => (
                &[
                    "door",
                    "verb",
                    "call",
                    "exit",
                    "seconds",
                    "lock_wait_seconds",
                    "head",
                ],
                &["head"],
            ),
            Some("fn") => (&["door", "verb", "name", "input"], &[]),
            Some("hook") => (&["door", "verb", "dir", "index"], &[]),
            _ => return invalid("verb"),
        };
        if o.keys().any(|k| !members.contains(&k.as_str())) {
            return invalid("request");
        }
        let required = members.iter().filter(|k| !optional.contains(k));
        if let Some(missing) = required.clone().find(|k| !o.contains_key(**k)) {
            return invalid(missing);
        }
        match verb {
            Some("check") => check_of(shared, o, &mut form),
            Some("checked") => checked_of(shared, o),
            Some("hook") => hook_of(shared, o),
            _ => fn_of(o),
        }
    })();
    Asked {
        verb,
        name,
        form,
        what,
    }
}
/// The optional `head` of a `check` or `checked` request (R2): absent, or 40 or 64 lower-case
/// hexadecimal digits. It is text the door copies into a row, never passed to Git.
fn head_of(o: &serde_json::Map<String, Value>) -> Result<Option<String>, Refusal> {
    let ok = |h: &&str| {
        matches!(h.len(), 40 | 64) && h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    };
    match o.get("head") {
        None => Ok(None),
        Some(h) => match h.as_str().filter(ok) {
            Some(h) => Ok(Some(h.to_owned())),
            None => invalid("head"),
        },
    }
}
/// The words of a shell script, split at blanks outside quotes, with `&&`, `||`, `;`, `|`, `&` and
/// line feeds as the ends of a command: one list of words per simple command (R15). A redirection
/// (`>f`, `>>f`, `<f`, `2>f`, `2>&1`, `>&2`, `&>f`) is no word of the command: its operator, its
/// fd number and its target are dropped, and the `&` of it ends nothing. An unquoted `#` that
/// starts a word is a comment to the end of the line.
fn script_commands(script: &str) -> Vec<Vec<String>> {
    let (mut all, mut words, mut word) = (Vec::new(), Vec::<String>::new(), String::new());
    let (mut quote, mut open) = (None::<char>, false);
    // The next word is the target of a redirection: it is dropped.
    let mut target = false;
    let mut chars = script.chars().peekable();
    fn end_word(words: &mut Vec<String>, word: &mut String, open: &mut bool, target: &mut bool) {
        if *open || !word.is_empty() {
            let w = std::mem::take(word);
            if *target {
                *target = false;
            } else {
                words.push(w);
            }
        }
        *open = false;
    }
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                open = true;
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            }
            (None, '#') if word.is_empty() && !open => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
                end_word(&mut words, &mut word, &mut open, &mut target);
                target = false;
                if !words.is_empty() {
                    all.push(std::mem::take(&mut words));
                }
            }
            (None, ' ' | '\t') => end_word(&mut words, &mut word, &mut open, &mut target),
            (None, '>' | '<') | (None, '&') if c != '&' || chars.peek() == Some(&'>') => {
                // A redirection: a bare fd number before it belongs to it, not to the command.
                if !open && !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) {
                    word.clear();
                } else {
                    end_word(&mut words, &mut word, &mut open, &mut target);
                }
                // `&>`, `>>`, `<<`, `>&`, `<&`, `>|`: the rest of the operator.
                while let Some(n) = chars.peek() {
                    if matches!(n, '>' | '<' | '&' | '|') {
                        chars.next();
                    } else {
                        break;
                    }
                }
                target = true;
            }
            (None, '\n' | ';' | '&' | '|' | '(' | ')') => {
                end_word(&mut words, &mut word, &mut open, &mut target);
                target = false;
                if !words.is_empty() {
                    all.push(std::mem::take(&mut words));
                }
            }
            (None, c) => word.push(c),
        }
    }
    end_word(&mut words, &mut word, &mut open, &mut target);
    if !words.is_empty() {
        all.push(words);
    }
    all
}
/// Whether `command` is a whole-suite command (`specs/ap/door.md` R15): `./check` with no second
/// word, with `all`, or with `test` and no `--shard`; `cargo test` of the workspace or of a crate
/// with no target and no test name; `ap check <dir>` with no command; or any of these as the
/// script of `bash -c` or `sh -c`. The partial suites (`./check content`, `python`, `lint`,
/// `engine`, `test --shard <name>`) are none. The one predicate of the door's `check` admission and
/// of every other place that refuses a whole suite of a stage.
pub(crate) fn whole_suite(command: &[String]) -> bool {
    whole_suite_in(command, 0)
}
fn whole_suite_in(command: &[String], depth: u8) -> bool {
    let mut words = command;
    // `VAR=value` words before the program, as a shell script may have them.
    while words
        .first()
        .is_some_and(|w| w.split_once('=').is_some_and(|(k, _)| env_name(k)))
    {
        words = &words[1..];
    }
    let Some(first) = words.first() else {
        return false;
    };
    let program = first.rsplit('/').next().unwrap_or(first);
    match program {
        _ if first == "./check" => match words.get(1) {
            None => true,
            Some(w) if w == "all" => true,
            Some(w) if w == "test" => !words[2..]
                .iter()
                .any(|a| a == "--shard" || a.starts_with("--shard=")),
            _ => false,
        },
        "cargo" => cargo_test_whole(&words[1..]),
        "ap" => ap_check_whole(&words[1..]),
        "bash" | "sh" if depth < 4 => {
            // `-c` alone or among the short flags (`-ec`, `-lc`), then the script.
            let mut rest = &words[1..];
            while let Some(f) = rest.first() {
                let short = f.starts_with('-') && !f.starts_with("--") && f.len() > 1;
                if !short && f != "-o" && f != "+o" {
                    break;
                }
                let takes_name = f == "-o" || f == "+o";
                let has_c = short && f[1..].contains('c');
                rest = &rest[1..];
                if takes_name {
                    rest = rest.get(1..).unwrap_or(&[]);
                }
                if has_c {
                    return rest.first().is_some_and(|script| {
                        script_commands(script)
                            .iter()
                            .any(|c| whole_suite_in(c, depth + 1))
                    });
                }
            }
            false
        }
        _ => false,
    }
}
fn env_name(k: &str) -> bool {
    !k.is_empty()
        && !k.starts_with(|c: char| c.is_ascii_digit())
        && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}
/// `ap check [--cloud-only] <dir>` with any of its options and no `--` command.
fn ap_check_whole(args: &[String]) -> bool {
    let [verb, rest @ ..] = args else {
        return false;
    };
    if verb != "check" {
        return false;
    }
    let rest = if rest.first().is_some_and(|w| w == "--cloud-only") {
        &rest[1..]
    } else {
        rest
    };
    let [dir, rest @ ..] = rest else {
        return false;
    };
    if dir.starts_with('-') {
        return false;
    }
    let mut rest = rest;
    loop {
        rest = match rest {
            [flag, more @ ..]
                if flag == "--here" || flag == "--no-wait" || flag == "--cloud-only" =>
            {
                more
            }
            [flag, _, more @ ..] if flag == "--timeout" || flag == "--reason" => more,
            _ => return rest.is_empty(),
        };
    }
}
/// `cargo [+toolchain] [global flags] test ...` that runs a whole workspace or crate (R15).
fn cargo_test_whole(args: &[String]) -> bool {
    let mut i = 0;
    while let Some(w) = args.get(i) {
        if w.starts_with('+')
            || matches!(
                w.as_str(),
                "--locked" | "--offline" | "--frozen" | "-q" | "--quiet" | "-v" | "--verbose"
            )
        {
            i += 1;
        } else {
            break;
        }
    }
    if !args.get(i).is_some_and(|w| w == "test" || w == "t") {
        return false;
    }
    // Options of cargo that take a value as the next word.
    const VALUE: &[&str] = &[
        "--features",
        "-F",
        "--jobs",
        "-j",
        "--profile",
        "--target",
        "--manifest-path",
        "--target-dir",
        "--exclude",
        "--color",
        "--message-format",
        "--config",
        "-Z",
        "--lockfile-path",
        "--artifact-dir",
        "--build-dir",
    ];
    // Options of the test harness, after `--`, that take a value.
    const HARNESS: &[&str] = &[
        "--test-threads",
        "--skip",
        "--format",
        "--color",
        "--logfile",
        "--report-time",
        "--shuffle-seed",
    ];
    let (mut workspace, mut target, mut name) = (false, false, false);
    // With `-p`/`--package`, only `--test`, `--lib`, `--bin` or a test name scope the command (R15):
    // `--tests`, `--doc`, `--bins`, `--example` and `--bench` still run the crate's whole suite.
    let (mut package, mut scoped_pkg) = (false, false);
    let mut harness = false;
    let mut it = args[i + 1..].iter();
    while let Some(w) = it.next() {
        if harness {
            if HARNESS.contains(&w.as_str()) {
                it.next();
            } else if !w.starts_with('-') {
                name = true;
                scoped_pkg = true;
            }
            continue;
        }
        let bare = w.split_once('=').map_or(w.as_str(), |(k, _)| k);
        match bare {
            "--" => harness = true,
            "--workspace" | "--all" => workspace = true,
            "-p" | "--package" => {
                package = true;
                if !w.contains('=') {
                    it.next();
                }
            }
            "--test" | "--bin" | "--example" | "--bench" => {
                target = true;
                scoped_pkg |= bare == "--test" || bare == "--bin";
                if !w.contains('=') {
                    it.next();
                }
            }
            "--lib" | "--bins" | "--doc" | "--tests" => {
                target = true;
                scoped_pkg |= bare == "--lib";
            }
            b if VALUE.contains(&b) => {
                if !w.contains('=') {
                    it.next();
                }
            }
            b if b.starts_with('-') => {}
            _ => {
                name = true;
                scoped_pkg = true;
            }
        }
    }
    if package {
        return workspace || !scoped_pkg;
    }
    workspace || !(target || name)
}
/// A `check` request (R3): its form, then the stage's role, then a whole-suite command (R17), then
/// its `dir`. Once the form is read it is kept in `form`.
fn check_of(
    shared: &Shared,
    o: &serde_json::Map<String, Value>,
    form: &mut Option<Form>,
) -> Result<What, Refusal> {
    let Some(dir) = o["dir"].as_str() else {
        return invalid("dir");
    };
    let Some(timeout) = o["timeout"]
        .as_u64()
        .filter(|t| (1..=MAX_TIMEOUT).contains(t))
    else {
        return invalid("timeout");
    };
    let words = o["command"].as_array().filter(|a| !a.is_empty());
    let command: Option<Vec<String>> = words.and_then(|a| {
        a.iter()
            .map(|w| w.as_str().filter(|w| !w.contains('\0')).map(str::to_owned))
            .collect()
    });
    let Some(command) = command.filter(|c| !c[0].is_empty()) else {
        return invalid("command");
    };
    let reason = match o.get("reason") {
        None => None,
        Some(r) => match r.as_str().filter(|r| check::reason_ok(r)) {
            Some(r) => Some(r.to_owned()),
            None => return invalid("reason"),
        },
    };
    let head = head_of(o)?;
    *form = Some(Form {
        dir: dir.to_owned(),
        command: command.clone(),
        why: reason.clone(),
    });
    if !AUTHORS.contains(&shared.stage.role.as_str()) {
        return not_admitted("role");
    }
    // A whole-suite command of a stage is refused, with or without a reason (R17), whatever its
    // `dir`: no call, nothing runs and no row is written.
    if whole_suite(&command) {
        return Err(("whole_suite_refused", "command"));
    }
    // The worktree is the door's own resolved `cwd`: no path of a request is opened.
    let Some(cwd) = shared.cwd.as_ref().filter(|c| c.as_str() == dir) else {
        return not_admitted("dir");
    };
    // An author's objects directory is as the run left it (R3, R9): the door reads it below (R4).
    if shared
        .stage
        .objects
        .as_ref()
        .is_some_and(|u| !objects_clear(u))
    {
        return not_admitted("objects");
    }
    let call = Call {
        dir: cwd.clone(),
        timeout,
        command,
        reason,
        no_wait: false,
        here: false,
        cloud_only: shared.cloud_only,
    };
    Ok(What::Check(call, head))
}
/// Whether `id` has the form of a call's id: 32 lower-case hexadecimal digits (R4).
fn call_ok(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}
/// A new id of a call: 32 lower-case hexadecimal digits from the system's random source, else the
/// digest of what makes this one unique.
fn new_call() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let mut bytes = [0u8; 16];
    let random = File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    match random {
        Ok(()) => bytes.iter().map(|b| format!("{b:02x}")).collect(),
        Err(_) => {
            let n = N.fetch_add(1, Ordering::SeqCst);
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let seed = format!("{}.{n}.{now}", std::process::id());
            crate::host::digest(seed.as_bytes())[..32].to_owned()
        }
    }
}
/// A `checked` request (R3): its form, then its call, one the door gave its own stage that no
/// `checked` has reported; the call is then used. The role and the `dir` are not judged again.
fn checked_of(shared: &Shared, o: &serde_json::Map<String, Value>) -> Result<What, Refusal> {
    let Some(id) = o["call"].as_str().filter(|c| call_ok(c)) else {
        return invalid("call");
    };
    let exit = match &o["exit"] {
        Value::Null => None,
        v => match v.as_u64().and_then(|n| u8::try_from(n).ok()) {
            Some(n) => Some(n),
            None => return invalid("exit"),
        },
    };
    let number = |v: &Value| v.as_f64().filter(|n| n.is_finite() && *n >= 0.0);
    let Some(seconds) = number(&o["seconds"]) else {
        return invalid("seconds");
    };
    let lock_wait = match &o["lock_wait_seconds"] {
        Value::Null => None,
        v => match number(v) {
            Some(n) => Some(n),
            None => return invalid("lock_wait_seconds"),
        },
    };
    let head = head_of(o)?;
    let mut calls = lock(&shared.calls);
    let Some(given) = calls.get_mut(id).filter(|g| !g.used) else {
        return not_admitted("call");
    };
    given.used = true;
    Ok(What::Checked(Report {
        given: given.clone(),
        exit,
        seconds,
        lock_wait,
        head,
    }))
}
/// Whether `index` is a name R9 takes: `index`, `index.lock` or `next-index-<1 to 20 digits>.lock`.
fn index_ok(index: &str) -> bool {
    let digits = index
        .strip_prefix("next-index-")
        .and_then(|rest| rest.strip_suffix(".lock"));
    matches!(index, "index" | "index.lock")
        || digits
            .is_some_and(|d| (1..=20).contains(&d.len()) && d.bytes().all(|c| c.is_ascii_digit()))
}
/// A `hook` request (R9), up to the stage's own worktree: its form, the stage's role, the host's
/// hook and its `dir`. That the worktree is a Git worktree is read where the hook is run.
fn hook_of(shared: &Shared, o: &serde_json::Map<String, Value>) -> Result<What, Refusal> {
    if !o["dir"].as_str().is_some_and(|d| !d.contains('\0')) {
        return invalid("dir");
    }
    let Some(index) = o["index"].as_str().filter(|i| index_ok(i)) else {
        return invalid("index");
    };
    if !AUTHORS.contains(&shared.stage.role.as_str()) {
        return not_admitted("role");
    }
    let file = shared.hooks.as_ref().map(|h| h.join(HOOK));
    let Some(file) = file.filter(|f| fs::metadata(f).is_ok_and(|m| m.is_file())) else {
        return not_admitted("hook");
    };
    let Some(cwd) = shared
        .cwd
        .as_ref()
        .filter(|c| Some(c.as_str()) == o["dir"].as_str())
    else {
        return not_admitted("dir");
    };
    // The unit's objects directory holds what the run wrote in `info` and no link (R9).
    if shared
        .stage
        .objects
        .as_ref()
        .is_some_and(|u| !objects_clear(u))
    {
        return not_admitted("objects");
    }
    Ok(What::Hook(cwd.clone(), file, index.to_owned()))
}
/// A `fn` request (R5).
fn fn_of(o: &serde_json::Map<String, Value>) -> Result<What, Refusal> {
    let Some(name) = o["name"].as_str() else {
        return invalid("name");
    };
    if !o["input"].is_object() {
        return invalid("input");
    }
    if !name_ok(name) {
        return invalid("name");
    }
    Ok(What::Fn(name.to_owned(), o["input"].clone()))
}

/// One connection: its request read, refused or served, its closing message and its line.
fn serve(shared: &Arc<Shared>, mut stream: UnixStream, req: &Arc<Req>) {
    let _ = stream.set_nonblocking(false);
    let line = read_line(&mut stream);
    let _ = stream.set_read_timeout(None);
    let Asked {
        verb,
        name,
        form,
        what,
    } = asked(shared, line.as_deref());
    {
        let mut l = lock(&req.line);
        l.verb = verb;
        l.name = name;
        l.why = form.as_ref().and_then(|f| f.why.clone());
        // A `checked` line names the call it reports: its command's first word and its reason.
        if let Ok(What::Checked(r)) = &what {
            l.name = r.given.command.first().map(|w| cut(w));
            l.why = r.given.why.clone();
        }
    }
    let client = Arc::new(Client {
        stream: Mutex::new(stream.try_clone().ok()),
        req: req.clone(),
    });
    let done = Arc::new(AtomicBool::new(false));
    let mut probe: Option<check::Probe> = None;
    let mut cloud_reason: Option<&'static str> = None;
    let closing = match what {
        Err((code, field)) => Closing::Refused(code.into(), field.into()),
        Ok(_) if req.ended().is_some() => Closing::Ended(String::new()),
        Ok(what) => {
            watch(&stream, req, &done);
            match what {
                What::Check(call, head) => {
                    let (closing, read, cr) =
                        call_check(shared, &client, req, &call, head.as_deref());
                    probe = read;
                    cloud_reason = cr;
                    closing
                }
                What::Checked(report) => checked(shared, &client, req, &report),
                What::Fn(name, input) => call_fn(shared, &client, &name, &input),
                What::Hook(cwd, file, index) => call_hook(shared, &client, &cwd, &file, &index),
            }
        }
    };
    let mut closing = match req.ended() {
        Some(reason) => Closing::Ended(reason.into()),
        None => closing,
    };
    // Each owed row gets a call of its own, kept before the closing is sent: the stage runs its
    // `how` here and reports it (R3, R4; `specs/ap/check.md` R27).
    if let (Closing::Owed(rows), Some(form)) = (&mut closing, &form) {
        for row in rows.iter_mut() {
            row.call = new_call();
            let given = Given {
                dir: form.dir.clone(),
                own: true,
                command: vec!["bash".into(), "-c".into(), row.how.clone()],
                reason: "skip_rows_owed".to_owned(),
                cloud_reason: None,
                why: form.why.clone(),
                used: false,
                probe: probe.clone(),
            };
            lock(&shared.calls).insert(row.call.clone(), given);
        }
    }
    let mut body = closing.to_json();
    // A call the stage is to run here gets an id, kept before the closing is sent (R4).
    let reason = match &closing {
        Closing::Here(reason) => Some(reason.clone()),
        Closing::Refused(code, _) if code == "not_admitted" => Some("door_refused".to_owned()),
        _ => None,
    };
    if let (Some(reason), Some(form), Some("check")) = (reason, form, verb) {
        let id = new_call();
        let own = shared.cwd.as_deref() == Some(form.dir.as_str());
        let given = Given {
            dir: form.dir,
            own,
            command: form.command,
            reason,
            cloud_reason,
            why: form.why,
            used: false,
            probe: probe.clone(),
        };
        lock(&shared.calls).insert(id.clone(), given);
        body["call"] = json!(id);
    }
    // The line goes before the closing, so a client that read the closing finds the line (R6).
    log(shared, req, &closing);
    client.frame(TAG_END, body.to_string().as_bytes());
    req.answered.store(true, Ordering::SeqCst);
    done.store(true, Ordering::SeqCst);
    let _ = stream.shutdown(Shutdown::Both);
}
/// A `check` request admitted (R4): for an author stage, `<A>` and `<H>` read and the door's own
/// Git directory made first (`not_a_worktree` where it cannot), then the call of `check::for_door`
/// with that directory's variables; the directory is removed when the call ends, on every path.
fn call_check(
    shared: &Shared,
    client: &Arc<Client>,
    req: &Arc<Req>,
    call: &Call,
    head: Option<&str>,
) -> (Closing, Option<check::Probe>, Option<&'static str>) {
    let (arrival, at) = {
        let l = lock(&req.line);
        (l.arrival, l.at)
    };
    let io: Arc<dyn Io> = client.clone();
    let ctx = Ctx::of(shared.vars.clone(), io);
    let (_own, ctx) = match &shared.stage.objects {
        None => (None, ctx),
        Some(u) => match own_git(shared, req, u, &ctx.temp_dir(), &call.dir) {
            Some((own, vars)) => (Some(own), ctx.with_git(vars)),
            None => return (Closing::Here("not_a_worktree".into()), None, None),
        },
    };
    let r = req.clone();
    let served = move || r.ended().is_none();
    let (ended, read, cloud_reason) = check::for_door(
        &ctx,
        call,
        shared.policy.clone(),
        (arrival, at),
        (&shared.stage.run, head),
        &served,
        shared.stage.store.as_deref(),
    );
    let closing = match ended {
        Ended::Exit(host, n) => {
            lock(&req.line).host = Some(host);
            Closing::Exit(n)
        }
        Ended::Owed(host, rows) => {
            lock(&req.line).host = Some(host);
            Closing::Owed(
                (rows.into_iter())
                    .map(|r| OwedCall {
                        ids: r.ids,
                        how: r.how,
                        call: String::new(),
                    })
                    .collect(),
            )
        }
        Ended::Here(reason) => Closing::Here(reason.into()),
    };
    (closing, read, cloud_reason)
}
/// The row of a call the stage ran here, from its report (R3): the door's own record of the call,
/// the head and repository the door reads of its own worktree, the arrival of `checked` as its end.
fn checked(shared: &Shared, client: &Arc<Client>, req: &Req, r: &Report) -> Closing {
    let io: Arc<dyn Io> = client.clone();
    let ctx = Ctx::of(shared.vars.clone(), io);
    // For an author stage, the head is `<H>`, read as R4 reads it, at the arrival of `checked`.
    let (head, repository) = match (r.given.own, &shared.stage.objects) {
        (false, _) => (None, None),
        (true, None) => check::head_and_repository(&ctx, &r.given.dir),
        (true, Some(u)) => match objects_clear(u) {
            false => (None, None),
            true => match own_git(shared, req, u, &ctx.temp_dir(), &r.given.dir) {
                Some((_own, vars)) => {
                    check::head_and_repository(&ctx.clone().with_git(vars), &r.given.dir)
                }
                None => (None, None),
            },
        },
    };
    let end = lock(&req.line).at;
    check::record_reported(
        &ctx,
        &check::Reported {
            end,
            seconds: r.seconds,
            reason: &r.given.reason,
            cloud_reason: r.given.cloud_reason,
            dir: &r.given.dir,
            head,
            repository,
            command: &r.given.command,
            exit: r.exit,
            lock_wait: r.lock_wait,
            run: &shared.stage.run,
            head_reported: r.head.clone(),
            probe: r.given.probe.as_ref(),
            policy_file: shared.policy.as_deref(),
        },
    );
    Closing::Exit(0)
}
/// A client that closes its connection ends its request (R4): the connection is read to its end.
fn watch(stream: &UnixStream, req: &Arc<Req>, done: &Arc<AtomicBool>) {
    let Ok(mut stream) = stream.try_clone() else {
        return;
    };
    let (req, done) = (req.clone(), done.clone());
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if !done.load(Ordering::SeqCst) {
            req.end("client_gone");
        }
    });
}

/// `ont fn <name>` once, as the stage (R5).
fn call_fn(shared: &Shared, client: &Arc<Client>, name: &str, input: &Value) -> Closing {
    let mut c = Command::new("ont");
    c.args(["fn", name]);
    if let Some(store) = &shared.stage.store {
        c.args(["--store", store]);
    }
    c.env_clear();
    for k in ["PATH", "HOME", "LANG"] {
        if let Some(v) = shared.var(k) {
            c.env(k, v);
        }
    }
    c.env("ONT_ROLE", &shared.stage.role)
        .env("ONT_AGENT", &shared.stage.agent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let Ok(mut child) = c.spawn() else {
        return Closing::Exit(127);
    };
    let pid = child.id();
    let req = &client.req;
    req.started(pid);
    let mut body = input.to_string().into_bytes();
    body.push(b'\n');
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&body);
        });
    }
    let (tx, rx) = mpsc::channel();
    let pipes: [(Option<Box<dyn Read + Send>>, u8); 2] = [
        (child.stdout.take().map(|p| Box::new(p) as _), TAG_OUT),
        (child.stderr.take().map(|p| Box::new(p) as _), TAG_ERR),
    ];
    let mut relays = 0;
    for (pipe, tag) in pipes {
        let Some(mut pipe) = pipe else {
            continue;
        };
        relays += 1;
        let (client, tx) = (client.clone(), tx.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut total = 0;
            loop {
                let n = match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let keep = n.min(FN_BYTES - total);
                client.send(tag, &buf[..keep]);
                total += keep;
                if keep < n {
                    client.req.end("bound");
                    break;
                }
            }
            let _ = tx.send(());
        });
    }
    let deadline = Instant::now() + FN_BOUND;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                req.end("bound");
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    for _ in 0..relays {
        let _ = rx.recv_timeout(Duration::from_secs(5));
    }
    req.finished(pid);
    Closing::Exit(status.map_or(1, check::code))
}

/// The environment of the programs of a `hook` request: the port's, without every `GIT_` variable
/// and `AP_DOOR` (R9).
fn hook_environment(shared: &Shared) -> Vec<(&str, &str)> {
    let plain = |k: &str| !k.starts_with("GIT_") && k != "AP_DOOR";
    shared
        .vars
        .iter()
        .filter(|(k, _)| plain(k))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}
/// Starts `cmd` in a process group of its own, registered with the request, and waits for it until
/// `deadline`, with what `reader` keeps of its standard error (piped). Past the deadline the
/// request ends `bound`. None when the program cannot be started.
fn run_group(
    req: &Req,
    mut cmd: Command,
    deadline: Instant,
    reader: impl FnOnce(std::process::ChildStderr) -> Vec<u8> + Send + 'static,
) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    let mut child = cmd.process_group(0).spawn().ok()?;
    let pid = child.id();
    req.started(pid);
    let (tx, rx) = mpsc::channel();
    let piped = child.stderr.take();
    if let Some(pipe) = piped {
        std::thread::spawn(move || {
            let _ = tx.send(reader(pipe));
        });
    } else {
        let _ = tx.send(vec![]);
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                req.end("bound");
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    // The error stream is read to its end: it ends when the group's last holder of the pipe does,
    // or at the bound, which kills the group.
    let bytes = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.max(Duration::from_millis(100))) {
            Ok(bytes) => break bytes,
            Err(mpsc::RecvTimeoutError::Timeout) => req.end("bound"),
            Err(mpsc::RecvTimeoutError::Disconnected) => break vec![],
        }
    };
    req.finished(pid);
    status.map(|s| (s, bytes))
}
/// What of a pipe is kept: the bytes before the first newline, at most `HOOK_LINE`; the rest is
/// read and dropped.
fn first_line(mut pipe: impl Read) -> Vec<u8> {
    let (mut line, mut full) = (vec![], false);
    let mut buf = [0u8; 8192];
    loop {
        let n = match pipe.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => return line,
            Ok(n) => n,
        };
        if full {
            continue;
        }
        let chunk = &buf[..n];
        let end = chunk.iter().position(|b| *b == b'\n').unwrap_or(n);
        let take = end.min(HOOK_LINE - line.len());
        line.extend_from_slice(&chunk[..take]);
        full = end < n || line.len() >= HOOK_LINE;
    }
}
/// The host's `pre-commit` for the stage's worktree, outside the stage (R9): `git rev-parse
/// --absolute-git-dir` there, then the hook once, on the index Git is committing.
fn call_hook(
    shared: &Shared,
    client: &Arc<Client>,
    cwd: &str,
    file: &Path,
    index: &str,
) -> Closing {
    let req = &client.req;
    let arrival = lock(&req.line).arrival;
    let Some(a) = git_dir(shared, req, cwd) else {
        return Closing::Refused("not_admitted".into(), "dir".into());
    };
    let mut hook = Command::new(file);
    hook.current_dir(cwd)
        .env_clear()
        .envs(hook_environment(shared))
        .env("GIT_INDEX_FILE", format!("{a}/{index}"))
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "core.hooksPath")
        .env("GIT_CONFIG_VALUE_0", "/dev/null")
        .env("GIT_CONFIG_KEY_1", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_1", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(u) = &shared.stage.objects {
        hook.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &u.dir);
    }
    let Some((status, line)) = run_group(req, hook, arrival + HOOK_BOUND, first_line) else {
        return Closing::Exit(127);
    };
    if !line.is_empty() {
        let mut bytes = line;
        bytes.push(b'\n');
        client.send(TAG_ERR, &bytes);
    }
    Closing::Exit(check::code(status))
}
/// `<A>` of R9: `git rev-parse --absolute-git-dir` in the resolved `cwd`, with R4's words and the
/// environment of the hook, bound to 10 seconds, exit 0 and one line.
fn git_dir(shared: &Shared, req: &Req, cwd: &str) -> Option<String> {
    let mut probe = Command::new("git");
    probe
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(cwd)
        .env_clear()
        .envs(hook_environment(shared))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (status, out) = probe_git(req, probe)?;
    String::from_utf8(out).ok().and_then(|s| {
        let line = s.strip_suffix('\n')?.to_owned();
        (status.success() && !line.is_empty() && !line.contains('\n')).then_some(line)
    })
}
/// The most entries below an objects directory that `walk_objects` reads.
const ENTRIES: usize = 10_000;
/// Whether `e` says the entry is not there.
fn absent(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}
/// What the walk of a unit's objects directory found (`specs/ap/door.md` R9).
#[derive(Debug, PartialEq)]
#[allow(dead_code, reason = "walk_objects keeps its typed outcome variants")]
enum Walked {
    /// No link and nothing that is neither a regular file nor a directory, `info/alternates` the
    /// run's bytes and no `info/http-alternates`: the regular files, each with its path below the
    /// directory.
    Clear(Vec<(PathBuf, PathBuf)>),
    /// The links, the entries of another kind, `info/http-alternates` and an `info/alternates` of
    /// other bytes, in the order of their raw bytes.
    Found(Vec<PathBuf>),
    /// The first entry the walk could not read, or the directory for the bound.
    Unreadable(PathBuf),
}
/// The walk of a unit's objects directory `dir`: each entry by `lstat`, no link followed or
/// entered, no recursion, at most 10,000 entries; then `info/alternates` must hold exactly
/// `alternates` and `info/http-alternates` must not exist (`specs/ap/door.md` R9).
fn walk_objects(dir: &Path, alternates: &[u8]) -> Walked {
    match dir.symlink_metadata() {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Walked::Found(vec![dir.to_path_buf()]),
        Err(_) => return Walked::Unreadable(dir.to_path_buf()),
    }
    let (mut found, mut files) = (vec![], vec![]);
    let mut todo = vec![dir.to_path_buf()];
    let mut seen = 0;
    while let Some(at) = todo.pop() {
        let Ok(listing) = std::fs::read_dir(&at) else {
            return Walked::Unreadable(at);
        };
        for entry in listing {
            let Ok(entry) = entry else {
                return Walked::Unreadable(at);
            };
            seen += 1;
            if seen > ENTRIES {
                return Walked::Unreadable(dir.to_path_buf());
            }
            let path = entry.path();
            match path.symlink_metadata() {
                Ok(m) if m.is_dir() => todo.push(path),
                Ok(m) if m.is_file() => {
                    let below = path.strip_prefix(dir).map(Path::to_path_buf);
                    files.push((path.clone(), below.unwrap_or_default()));
                }
                Ok(_) => found.push(path),
                Err(e) if absent(&e) => {}
                Err(_) => return Walked::Unreadable(path),
            }
        }
    }
    let info = dir.join("info");
    if info.join("http-alternates").symlink_metadata().is_ok() {
        found.push(info.join("http-alternates"));
    }
    let named = info.join("alternates");
    let ours = files.iter().any(|(p, _)| *p == named)
        && std::fs::read(&named).is_ok_and(|b| b == alternates);
    if !ours && !found.contains(&named) {
        found.push(named);
    }
    found.sort_by(|a, b| a.as_os_str().as_bytes().cmp(b.as_os_str().as_bytes()));
    match found.is_empty() {
        true => Walked::Clear(files),
        false => Walked::Found(found),
    }
}
/// R9's check of an author's objects directory `<U>`: as the run left it, its `info/alternates`
/// exactly `<V>` and a line feed, no `info/http-alternates`, no link, no entry of another kind,
/// no entry it cannot read, at most 10,000 entries.
fn objects_clear(u: &Objects) -> bool {
    let bytes = format!("{}\n", u.alternate);
    let walked = walk_objects(Path::new(&u.dir), bytes.as_bytes());
    matches!(walked, Walked::Clear(_))
}
/// At most 4,096 bytes of the file at `path`, opened without following a link (and without
/// waiting on a FIFO): a regular file, else None.
fn small_file(path: &Path) -> Option<Vec<u8>> {
    use rustix::fs::OFlags;
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(flags.bits() as i32);
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = vec![];
    file.take(4096).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}
/// Exactly 40 lower-case hexadecimal digits and a line feed: the digits.
fn id_line(bytes: &[u8]) -> Option<String> {
    let id = bytes.strip_suffix(b"\n")?;
    let hex = id.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    (id.len() == 40 && hex).then(|| String::from_utf8_lossy(id).into_owned())
}
/// `<H>` of R4, read by the door itself, never by Git and never from a request: the id in
/// `<A>/HEAD`, or, when that file is `ref: refs/heads/<B>`, the id in the file of the `over` pair
/// laid over that ref's directory (the pair's source and the last component of `<B>`). Anything
/// else (another ref, no such pair, a link, another form) reads none.
fn stage_head(u: &Objects, a: &str) -> Option<String> {
    let bytes = small_file(&Path::new(a).join("HEAD"))?;
    if let Some(h) = id_line(&bytes) {
        return Some(h);
    }
    let branch = bytes
        .strip_prefix(b"ref: refs/heads/")?
        .strip_suffix(b"\n")?;
    let branch = std::str::from_utf8(branch).ok()?;
    let plain = |c: &str| !c.is_empty() && c != "." && c != ".." && !c.contains(['\n', '\0']);
    if u.common.is_empty() || !branch.split('/').all(plain) {
        return None;
    }
    let full = format!("{}/refs/heads/{branch}", u.common);
    let (parent, last) = full.rsplit_once('/')?;
    let (source, _) = u.over.iter().find(|(_, target)| target == parent)?;
    id_line(&small_file(&Path::new(source).join(last))?)
}
/// The door's own Git directory of one request (R4), removed with its content when it is dropped:
/// when the request's call ends, on every path.
struct OwnGit(PathBuf);
impl Drop for OwnGit {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
/// The reading of an author stage's worktree `cwd` (R4), after R9's check of `<U>`: `<A>`, `<H>`,
/// then a Git directory `D` of the door's own in `temp`, made fresh (mode 0700) and named
/// `ap-door-git.` and 32 new hexadecimal digits, which holds only `HEAD` (`<H>`) and `commondir`
/// (`<G>`); with the variables every `git` of the call gets (`GIT_DIR`, `GIT_WORK_TREE`,
/// `GIT_INDEX_FILE` `<A>/index`, `GIT_ALTERNATE_OBJECT_DIRECTORIES` `<U>`). None where a step fails.
fn own_git(
    shared: &Shared,
    req: &Req,
    u: &Objects,
    temp: &Path,
    cwd: &str,
) -> Option<(OwnGit, Vec<(String, String)>)> {
    use std::os::unix::fs::DirBuilderExt;
    let a = git_dir(shared, req, cwd)?;
    let head = stage_head(u, &a)?;
    let dir = temp.join(format!("ap-door-git.{}", new_call()));
    fs::DirBuilder::new().mode(0o700).create(&dir).ok()?;
    let own = OwnGit(dir);
    fs::write(own.0.join("HEAD"), format!("{head}\n")).ok()?;
    fs::write(own.0.join("commondir"), format!("{}\n", u.common)).ok()?;
    let vars = vec![
        ("GIT_DIR".to_owned(), own.0.to_str()?.to_owned()),
        ("GIT_WORK_TREE".to_owned(), cwd.to_owned()),
        ("GIT_INDEX_FILE".to_owned(), format!("{a}/index")),
        ("GIT_ALTERNATE_OBJECT_DIRECTORIES".to_owned(), u.dir.clone()),
    ];
    Some((own, vars))
}
/// `git rev-parse` of R9, bound to 10 seconds, in a process group of the request: its status and
/// its standard output.
fn probe_git(req: &Req, mut cmd: Command) -> Option<(std::process::ExitStatus, Vec<u8>)> {
    let mut child = cmd.process_group(0).spawn().ok()?;
    let pid = child.id();
    req.started(pid);
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut bytes = vec![];
        let _ = (&mut pipe).take(4096).read_to_end(&mut bytes);
        bytes
    });
    let deadline = Instant::now() + HOOK_PROBE;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                kill_group(pid);
                let _ = child.kill();
                break None;
            }
        }
    };
    let _ = child.wait();
    let bytes = reader.join().unwrap_or_default();
    req.finished(pid);
    status.map(|s| (s, bytes))
}

/// The request's line of the record (R6), once.
fn log(shared: &Shared, req: &Req, closing: &Closing) {
    if req.logged.swap(true, Ordering::SeqCst) {
        return;
    }
    let l = lock(&req.line);
    let (exit, reason) = match closing {
        Closing::Exit(n) => (json!(n), Value::Null),
        Closing::Owed(_) => (json!(0), Value::Null),
        Closing::Here(r) | Closing::Ended(r) => (Value::Null, json!(r)),
        Closing::Refused(code, _) => (Value::Null, json!(code)),
    };
    let ms = u64::try_from(l.arrival.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut line = json!({"at": stamp(l.at), "run": shared.stage.run, "role": shared.stage.role,
        "verb": l.verb, "name": l.name, "ms": ms, "exit": exit, "reason": reason});
    // A line of `check` or `checked` holds the request's reason, under its own name (R6).
    if matches!(l.verb, Some("check" | "checked")) {
        line["why"] = json!(l.why);
    }
    // A line of `check` records which remote host (`pc` or `cloud`) ran the call, else null (R6).
    if matches!(l.verb, Some("check")) {
        line["host"] = json!(l.host);
    }
    let path = shared
        .var("AP_DOOR_LOG")
        .filter(|p| !p.is_empty())
        .unwrap_or(DEFAULT_LOG);
    // A file made here is the caller's alone; one that exists keeps its mode and owner.
    let _ = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
}

impl Door {
    /// The closing (R7): no further connection, every request still served ended (its programs'
    /// groups killed, its line `closed`), the socket removed.
    pub(crate) fn close(mut self) {
        self.shut();
    }
    fn shut(&mut self) {
        let Some(accept) = self.accept.take() else {
            return;
        };
        let shared = &self.shared;
        shared.stop.store(true, Ordering::SeqCst);
        shared.freed.notify_all();
        let _ = accept.join();
        let begun = Instant::now();
        let served: Vec<Arc<Req>> = lock(&shared.served).clone();
        for r in &served {
            if !r.answered.load(Ordering::SeqCst) {
                r.end("closed");
            }
        }
        let open = || served.iter().any(|r| !r.answered.load(Ordering::SeqCst));
        let mut cut = false;
        while open() && begun.elapsed() < CLOSE_WITHIN {
            // A request that does not end on its own loses its connection.
            if !cut && begun.elapsed() >= CLOSE_GRACE {
                cut = true;
                for r in &served {
                    if let Some(s) = &r.stream {
                        let _ = s.shutdown(Shutdown::Both);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        for r in &served {
            r.end("closed");
            log(shared, r, &Closing::Ended("closed".into()));
        }
        let handlers = std::mem::take(&mut *lock(&shared.handlers));
        for h in handlers {
            if h.is_finished() {
                let _ = h.join();
            }
        }
        remove_socket(&self.path);
    }
}
impl Drop for Door {
    fn drop(&mut self) {
        self.shut();
    }
}

/// Asks the door at `path` once: sends `request`, passes each frame of the two streams to `each`
/// and returns the closing message, or None when the door cannot be reached or the answer ends
/// without one.
pub(crate) fn ask(
    path: &Path,
    request: &Value,
    each: impl FnMut(Stream, &[u8]),
) -> Option<Closing> {
    ask_call(path, request, each).map(|(closing, _)| closing)
}
/// As `ask`, with the id of the call the closing carries, if any (R4).
pub(crate) fn ask_call(
    path: &Path,
    request: &Value,
    mut each: impl FnMut(Stream, &[u8]),
) -> Option<(Closing, Option<String>)> {
    let mut stream = connect(path).ok()?;
    let mut line = request.to_string().into_bytes();
    line.push(b'\n');
    stream.write_all(&line).ok()?;
    loop {
        let mut head = [0u8; 5];
        stream.read_exact(&mut head).ok()?;
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if len > FRAME_MAX {
            return None;
        }
        let mut bytes = vec![0u8; len];
        stream.read_exact(&mut bytes).ok()?;
        match head[0] {
            TAG_OUT => each(Stream::Out, &bytes),
            TAG_ERR => each(Stream::Err, &bytes),
            TAG_END => {
                let mut v: Value = serde_json::from_slice(&bytes).ok()?;
                let call = match v.as_object_mut()?.remove("call") {
                    None => None,
                    Some(c) => Some(c.as_str().filter(|c| call_ok(c))?.to_owned()),
                };
                return Closing::of(&v).map(|closing| (closing, call));
            }
            _ => return None,
        }
    }
}

/// `ap fn --help`.
pub const FN_HELP: &str = "Usage: ap fn <name> < request.json\nInside a stage with limits: asks the stage's door (AP_DOOR) for the function <name> of the store, as the stage's role, whose grant decides. The standard input is the function's input, one JSON object (empty: {}); the engine's standard output, standard error and exit status are ap fn's. A refusal exits 2, a door that cannot be reached 3 (no_door).\n";

/// `ap hook --help`.
pub const HOOK_HELP: &str = "Usage: ap hook pre-commit\nInside a stage with limits: the program of the script that stands for the host's Git hook in the stage's view. It asks the stage's door (AP_DOOR) to run the host's pre-commit hook for the worktree it runs in, outside the stage, on the index Git is committing; the hook's first line of errors and its exit status are ap hook's, and any exit but 0 refuses the commit. A refusal exits 2, a door that cannot be reached 3 (no_door).\n";

fn refuse(code: &str, field: &str, status: u8) -> ExitCode {
    let v = json!({"error": {"code": code, "field": field, "detail": null}});
    match writeln!(std::io::stderr(), "{v}") {
        Ok(()) => ExitCode::from(status),
        Err(_) => ExitCode::from(4),
    }
}
fn name_ok(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}
/// `ap fn <name> < request.json` (R8).
pub fn cli(argv: &[OsString]) -> ExitCode {
    let name = match argv {
        [name] => name.to_str().filter(|n| name_ok(n)),
        _ => None,
    };
    let Some(name) = name else {
        return refuse("usage", "args", 2);
    };
    let mut bytes = vec![];
    let read = std::io::stdin()
        .take(INPUT_MAX as u64 + 1)
        .read_to_end(&mut bytes);
    let input = match read {
        Ok(_) if bytes.len() > INPUT_MAX => None,
        Ok(_) if bytes.iter().all(u8::is_ascii_whitespace) => Some(json!({})),
        Ok(_) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .filter(Value::is_object),
        Err(_) => None,
    };
    let Some(input) = input else {
        return refuse("invalid_input", "stdin", 2);
    };
    let Some(at) = std::env::var_os("AP_DOOR").filter(|v| !v.is_empty()) else {
        return refuse("no_door", "AP_DOOR", 2);
    };
    let request = json!({"door": 1, "verb": "fn", "name": name, "input": input});
    let ended = ask(Path::new(&at), &request, |stream, bytes| {
        let _ = match stream {
            Stream::Out => std::io::stdout().write_all(bytes),
            Stream::Err => std::io::stderr().write_all(bytes),
        };
    });
    match ended {
        Some(Closing::Exit(n)) => ExitCode::from(u8::try_from(n).unwrap_or(1)),
        Some(Closing::Refused(code, field)) => refuse(&code, &field, 2),
        _ => refuse("no_door", "AP_DOOR", 3),
    }
}

pub fn hook_cli(argv: &[OsString]) -> ExitCode {
    if !matches!(argv, [word] if word == HOOK) {
        return refuse("usage", "args", 2);
    }
    let Some(at) = std::env::var_os("AP_DOOR").filter(|v| !v.is_empty()) else {
        return refuse("no_door", "AP_DOOR", 2);
    };
    // Git runs the hook at the top of the worktree it commits in.
    let dir = std::env::current_dir()
        .and_then(fs::canonicalize)
        .ok()
        .and_then(|d| d.to_str().map(str::to_owned));
    let Some(dir) = dir else {
        return refuse("not_admitted", "dir", 2);
    };
    let index = match std::env::var_os("GIT_INDEX_FILE").filter(|v| !v.is_empty()) {
        Some(file) => Path::new(&file)
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_owned(),
        None => "index".to_owned(),
    };
    let request = json!({"door": 1, "verb": "hook", "dir": dir, "index": index});
    let ended = ask(Path::new(&at), &request, |stream, bytes| {
        if stream == Stream::Err {
            let _ = std::io::stderr().write_all(bytes);
        }
    });
    match ended {
        Some(Closing::Exit(n)) => ExitCode::from(u8::try_from(n).unwrap_or(1)),
        Some(Closing::Refused(code, field)) => refuse(&code, &field, 2),
        _ => refuse("no_door", "AP_DOOR", 3),
    }
}

#[cfg(test)]
mod bind_tests {
    use super::*;

    fn wait_until_refused(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match connect(path) {
                Err(e) if e.kind() == ErrorKind::ConnectionRefused => return,
                Ok(_) => {}
                Err(e) => panic!("unexpected error connecting to {}: {e}", path.display()),
            }
            if Instant::now() >= deadline {
                panic!("the dropped socket still answers");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn bind_with_mode_handles_long_socket_path_over_108_bytes() {
        let base = std::env::temp_dir().join(format!(
            "ap-door-long-{}-{}",
            std::process::id(),
            "x".repeat(95)
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o700)).unwrap();
        let sock = base.join("door-service.sock");
        assert!(
            sock.as_os_str().len() > 108,
            "expected >108B path, got {}",
            sock.as_os_str().len()
        );
        let listener = bind_with_mode(&sock, Some(0o600), true).unwrap();
        let meta = fs::symlink_metadata(&sock).unwrap();
        assert!(meta.file_type().is_socket());
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        // Live socket at long path must be refused without overwriting.
        let err = bind_with_mode(&sock, Some(0o600), true).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        drop(listener);
        // Stale socket at long path must be cleaned when unlink_stale is true.
        wait_until_refused(&sock);
        let listener2 = bind_with_mode(&sock, Some(0o600), true).unwrap();
        drop(listener2);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn bind_with_mode_reclaims_stale_oversized_basename() {
        let dir = std::env::temp_dir().join(format!("ap-door-bigbase-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let big_name = format!("{}.sock", "b".repeat(120));
        let sock = dir.join(&big_name);
        let l1 = bind_with_mode(&sock, Some(0o600), true).unwrap();
        let err = bind_with_mode(&sock, Some(0o600), true).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::AlreadyExists);
        drop(l1);
        wait_until_refused(&sock);
        let l2 = bind_with_mode(&sock, Some(0o600), true).unwrap();
        drop(l2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn bind_with_mode_refuses_world_writable_non_sticky_parent() {
        let dir = std::env::temp_dir().join(format!("ap-door-ww-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        let sock = dir.join("s.sock");
        let err = bind_with_mode(&sock, Some(0o666), true).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();
        let err_g = bind_with_mode(&sock, Some(0o666), true).unwrap_err();
        assert_eq!(err_g.kind(), ErrorKind::PermissionDenied);
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R52
    // spec: specs/ap/door.md#R1
    #[test]
    fn r52_door_open_refuses_bad_cloud_only_env() {
        struct EnvSys(Vec<(String, String)>);
        impl System for EnvSys {
            fn call(
                &mut self,
                program: &str,
                _: &[String],
                _: &Value,
                _: u64,
            ) -> crate::host::Answer {
                Err(crate::host::fail("process_failed", program, Value::Null))
            }
            fn environment(&self) -> Vec<(String, String)> {
                self.0.clone()
            }
        }
        let dir = std::env::temp_dir().join(format!("ap-door-co-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let sock = dir.join("stage.door");
        for bad in ["0", "yes"] {
            let sys = EnvSys(vec![("AP_CHECK_CLOUD_ONLY".into(), bad.into())]);
            let stage = Stage {
                role: "implementer".into(),
                agent: "test".into(),
                run: dir.join("x.run.json").to_string_lossy().into_owned(),
                cwd: dir.to_string_lossy().into_owned(),
                store: None,
                objects: None,
            };
            let err = match open(&sys, stage, sock.to_str().unwrap()) {
                Ok(door) => {
                    door.close();
                    panic!("value={bad} must be refused");
                }
                Err(e) => e,
            };
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "value={bad}: {err}");
            assert_eq!(
                err.to_string(),
                r#"{"error":{"code":"invalid_input","detail":null,"field":"cloud_only"}}"#,
                "value={bad}"
            );
            assert!(
                fs::symlink_metadata(&sock).is_err(),
                "no socket must be created for value={bad}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R52
    // spec: specs/ap/door.md#R1
    #[test]
    fn r52_door_open_cloud_only_requires_cloud_host() {
        struct PolicyEnvSys {
            vars: Vec<(String, String)>,
            policy: Option<PathBuf>,
        }
        impl System for PolicyEnvSys {
            fn call(
                &mut self,
                program: &str,
                _: &[String],
                _: &Value,
                _: u64,
            ) -> crate::host::Answer {
                Err(crate::host::fail("process_failed", program, Value::Null))
            }
            fn environment(&self) -> Vec<(String, String)> {
                self.vars.clone()
            }
            fn policy_file(&self) -> Option<PathBuf> {
                self.policy.clone()
            }
        }
        let dir = std::env::temp_dir().join(format!("ap-door-co-pol-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let sock = dir.join("stage.door");
        let no_hosts = dir.join("no-hosts.json");
        fs::write(&no_hosts, r#"{"models":{"allowed":["sonnet"],"never":[]}}"#).unwrap();
        let pc_only = dir.join("pc-only.json");
        fs::write(
            &pc_only,
            format!(
                r#"{{"hosts":{{"pc":{{"ssh":"tester@fake-pc","work":"{}/work","busy_load":1.0}}}}}}"#,
                dir.display()
            ),
        )
        .unwrap();
        for (label, policy) in [
            ("no_policy_file", None),
            ("policy_without_hosts", Some(no_hosts)),
            ("policy_pc_without_cloud", Some(pc_only)),
        ] {
            let sys = PolicyEnvSys {
                vars: vec![("AP_CHECK_CLOUD_ONLY".into(), "1".into())],
                policy,
            };
            let stage = Stage {
                role: "implementer".into(),
                agent: "test".into(),
                run: dir.join("x.run.json").to_string_lossy().into_owned(),
                cwd: dir.to_string_lossy().into_owned(),
                store: None,
                objects: None,
            };
            let err = match open(&sys, stage, sock.to_str().unwrap()) {
                Ok(door) => {
                    door.close();
                    panic!("{label} must be refused");
                }
                Err(e) => e,
            };
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{label}: {err}");
            assert_eq!(
                err.to_string(),
                r#"{"error":{"code":"invalid_input","detail":"no cloud host configured","field":"cloud_only"}}"#,
                "{label}"
            );
            assert!(
                fs::symlink_metadata(&sock).is_err(),
                "no socket must be created for {label}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
