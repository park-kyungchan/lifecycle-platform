//! The host the verbs run on: the port every subprocess and clock crosses (`System`), its real form (`Host`),
//! the failure and answer types, the argument, digest, id and store-engine helpers, and the JSON command line.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

/// The lock of a process's spawns that must not overlap `ap deliver`'s launch of an installer, during which the
/// deliver lock's descriptor is inheritable (`specs/ap/deliver.md` R16): every `System::launch` call of `deliver`
/// runs under it, as does the taking of the deliver lock itself, and a thread that starts a child of its own in the
/// same process takes it across `spawn()`.
pub static LAUNCH: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub(crate) const LIMIT: u64 = 1_048_576;
/// The bound of the standard output of a call of the store engine `ont` (8 MiB): an `ont get` answer holds up to 100
/// observations of an object, each at most 65,536 canonical bytes plus about 1.1 KB of wrappers, so about 6.7 MB
/// with the envelope. Every other program's standard output, every standard error and every input keep `LIMIT`.
pub const ANSWER_LIMIT: u64 = 8_388_608;
/// The directory of the host's Git hooks, which the host's Git configuration names.
const GIT_HOOKS: &str = "/usr/local/lib/agents-git/hooks";
/// The environment variable that overrides the host workspace root (default `/root/workspace`).
pub const WORKSPACE_ROOT_ENV: &str = "AP_WORKSPACE_ROOT";
pub(crate) const DEFAULT_WORKSPACE_ROOT: &str = "/root/workspace";
#[derive(Debug)]
pub struct Failure {
    pub code: &'static str,
    pub field: String,
    pub detail: Value,
}
pub(crate) fn fail(code: &'static str, field: &str, detail: Value) -> Failure {
    Failure {
        code,
        field: field.into(),
        detail,
    }
}
pub(crate) fn error(code: &'static str, field: &str) -> Failure {
    fail(code, field, Value::Null)
}
pub struct Reply {
    pub success: bool,
    pub exit: Option<i32>,
    pub bytes: Vec<u8>,
    pub stdout: Vec<u8>,
}
pub type Answer = Result<Reply, Failure>;
/// The network of a stage with `limits` (`specs/ap/run-limits.md` R17): the proxy's listener and,
/// when the port made one, a handle of the network namespace the listener lies in, which every
/// launch of the call enters.
pub struct Network {
    pub listener: TcpListener,
    pub namespace: Option<OwnedFd>,
}
/// The proxy's way out (`specs/ap/run-limits.md` R18), shared by its threads: a name resolved to
/// its addresses, and a TCP connection to one address within a bound, both from the host's
/// namespace.
pub trait WayOut: Send + Sync {
    fn resolve(&self, name: &str) -> std::io::Result<Vec<IpAddr>>;
    fn connect(&self, address: SocketAddr, within: Duration) -> std::io::Result<TcpStream>;
}
/// The host's way out: the system resolver and a connection with a timeout.
pub struct HostWay;
impl WayOut for HostWay {
    fn resolve(&self, name: &str) -> std::io::Result<Vec<IpAddr>> {
        use std::net::ToSocketAddrs;
        let mut found: Vec<IpAddr> = vec![];
        for a in (name, 443).to_socket_addrs()? {
            if !found.contains(&a.ip()) {
                found.push(a.ip());
            }
        }
        Ok(found)
    }
    fn connect(&self, address: SocketAddr, within: Duration) -> std::io::Result<TcpStream> {
        TcpStream::connect_timeout(&address, within)
    }
}
/// A listener on 127.0.0.1, on a port the kernel chooses, of the caller's own namespace, and no
/// handle: what `System::network` answers unless the port makes a namespace.
pub fn loopback() -> std::io::Result<Network> {
    Ok(Network {
        listener: TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?,
        namespace: None,
    })
}
/// The program that makes the stage's namespace: util-linux `unshare --net` runs a shell there
/// that brings `lo` up, says so, and waits on its input while the handle is opened.
const UNSHARE: [&str; 6] = [
    "/usr/bin/unshare",
    "--net",
    "--",
    "/bin/sh",
    "-c",
    "ip link set lo up || exit 1; echo up; exec cat",
];
/// The stage's own network (`specs/ap/run-limits.md` R17): a new network namespace with `lo` up,
/// held by a handle opened from the helper that made it, and the proxy's listener bound in it by
/// a short thread that enters it and ends; the calling thread never enters it.
fn stage_network() -> std::io::Result<Network> {
    let mut helper = Command::new(UNSHARE[0])
        .args(&UNSHARE[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let made = (|| {
        let mut said = [0u8; 3];
        let out = helper
            .stdout
            .as_mut()
            .ok_or(std::io::ErrorKind::BrokenPipe)?;
        out.read_exact(&mut said)?;
        if &said != b"up\n" {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let handle = std::fs::File::open(format!("/proc/{}/ns/net", helper.id()))?;
        let own = std::fs::metadata("/proc/thread-self/ns/net")?;
        use std::os::unix::fs::MetadataExt;
        if handle.metadata()?.ino() == own.ino() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let namespace = OwnedFd::from(handle);
        let listener = std::thread::scope(|scope| {
            let bind = scope.spawn(|| -> std::io::Result<TcpListener> {
                use std::os::fd::AsFd;
                let network = rustix::thread::LinkNameSpaceType::Network;
                rustix::thread::move_into_link_name_space(namespace.as_fd(), Some(network))?;
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            });
            bind.join()
        })
        .map_err(|_| std::io::Error::other("bind"))??;
        Ok(Network {
            listener,
            namespace: Some(namespace),
        })
    })();
    drop(helper.stdin.take());
    let _ = helper.kill();
    let _ = helper.wait();
    made
}
/// All subprocesses cross this boundary; tests supply literal replies and record calls.
pub trait System {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer;
    /// Like `call`, with an explicit stdout byte bound (stderr stays capped at `LIMIT`).
    fn call_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        _limit: u64,
    ) -> Answer {
        self.call(program, args, input, ms)
    }
    /// Like `call`, adding extra `(key, value)` environment pairs to the inherited environment.
    /// Implementations and test fakes must never log or persist environment values (keys only).
    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        _env: &[(&str, &str)],
    ) -> Answer {
        self.call(program, args, input, ms)
    }
    /// Like `call`, with both an explicit stdout byte bound and extra environment pairs.
    fn call_env_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        limit: u64,
        _env: &[(&str, &str)],
    ) -> Answer {
        self.call_limit(program, args, input, ms, limit)
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if !std::fs::metadata(path)?.is_file() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        std::fs::read(path)
    }
    /// Reads at most the last `max_bytes` bytes of a regular file, returning `(bytes, is_full)`
    /// where `is_full` is `true` when the whole file fit within `max_bytes`.
    fn read_tail(&self, path: &str, _max_bytes: u64) -> std::io::Result<(Vec<u8>, bool)> {
        self.read(path).map(|b| (b, true))
    }
    /// Keeps an immutable content-addressed copy of a closed review report and returns its
    /// absolute path (`specs/ap/review.md` R11).
    fn keep_report(&mut self, sha: &str, bytes: &[u8]) -> std::io::Result<String> {
        crate::review::keep_report_in(Path::new(crate::review::KEPT_REPORTS), sha, bytes)
    }
    /// Whether `path` exists on disk (used by `deliver::detect_store_backend` to distinguish a
    /// missing `backend.json` in a real SQLite store directory from an invalid store path).
    fn path_exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
    /// The workspace root (`AP_WORKSPACE_ROOT` when set, non-empty and absolute, else `/root/workspace`).
    fn workspace_root(&self) -> PathBuf {
        self.environment()
            .into_iter()
            .rev()
            .find(|(k, v)| k == WORKSPACE_ROOT_ENV && !v.is_empty() && v.starts_with('/'))
            .map(|(_, v)| {
                let trimmed = v.trim_end_matches('/');
                PathBuf::from(if trimmed.is_empty() { "/" } else { trimmed })
            })
            .unwrap_or_else(|| PathBuf::from(DEFAULT_WORKSPACE_ROOT))
    }
    /// The work root (`<workspace_root>/work`); a test replaces it by a temporary directory.
    fn work_root(&self) -> PathBuf {
        self.workspace_root().join("work")
    }
    /// The platforms root (`<workspace_root>/platforms`).
    fn platforms_root(&self) -> PathBuf {
        self.workspace_root().join("platforms")
    }
    /// The external root (`<workspace_root>/external`).
    fn external_root(&self) -> PathBuf {
        self.workspace_root().join("external")
    }
    /// The home directory of the passwd entry of the user this process runs as (its effective
    /// user id), not `HOME`; None when no entry of `/etc/passwd` names that id. A test replaces it.
    fn home(&self) -> Option<PathBuf> {
        passwd_home(
            &std::fs::read_to_string("/proc/self/status").ok()?,
            &std::fs::read_to_string("/etc/passwd").ok()?,
        )
    }
    fn cwd(&self) -> std::io::Result<PathBuf> {
        std::env::current_dir()
    }
    /// The resolved path of an existing directory.
    fn directory(&self, path: &str) -> std::io::Result<PathBuf> {
        let resolved = std::fs::canonicalize(path)?;
        if !resolved.is_dir() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        Ok(resolved)
    }
    fn now(&self) -> Instant {
        Instant::now()
    }
    /// The wall-clock time, for a stamp (`now` is monotonic and has no date).
    fn wall(&self) -> std::time::SystemTime {
        std::time::SystemTime::now()
    }
    /// This host's boot id (`/proc/sys/kernel/random/boot_id`), trimmed. A test replaces it.
    fn boot_id(&self) -> Option<String> {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_owned())
    }
    /// This host's machine id (`/etc/machine-id`), trimmed. A test replaces it.
    fn machine_id(&self) -> Option<String> {
        let id = std::fs::read_to_string("/etc/machine-id").ok()?;
        let id = id.trim();
        (!id.is_empty()).then(|| id.to_owned())
    }
    /// This process's PID namespace link target (`/proc/self/ns/pid`). A test replaces it.
    fn pid_ns(&self) -> Option<String> {
        let target = std::fs::read_link("/proc/self/ns/pid").ok()?;
        let target = target.to_string_lossy();
        (!target.is_empty()).then(|| target.into_owned())
    }
    /// `(state, start_ticks)` from `/proc/<pid>/stat` (fields 3 and 22), or `Err(NotFound)` when
    /// no such pid exists. A test replaces it.
    fn proc_stat(&self, pid: u64) -> std::io::Result<Option<(char, u64)>> {
        let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
        Ok(crate::run::parse_proc_stat(&text))
    }
    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }
    /// Starts one long program without a pipe: `argv[0]` with the rest of `argv`, exactly the
    /// environment `env`, in `cwd`, with `files` as stdin, stdout and stderr (files the caller
    /// opened). `ap run` passes the whole `systemd-run` command line here; a test replaces the
    /// unit launcher by overriding this method.
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<std::process::Child> {
        let (program, rest) = argv.split_first().ok_or(std::io::ErrorKind::InvalidInput)?;
        let [stdin, stdout, stderr] = files;
        Command::new(program)
            .args(rest)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
    }
    /// Notification that a child process returned by `launch` has been waited for.
    fn launched_finished(&self, _pid: u32) {}
    /// Whether systemd is this host's init (sd_booted: `/run/systemd/system` is a directory).
    fn units(&self) -> bool {
        Path::new("/run/systemd/system").is_dir()
    }
    /// Whether the named systemd unit file is installed on this host. Defaults to `true` on test
    /// fakes that do not model unit files so existing store-only tests are unaffected.
    fn unit_installed(&self, _name: &str) -> bool {
        true
    }
    /// The host's policy file (`specs/ap/policy.md`): none unless the real host names one, so a
    /// test fake that reads the real file system is never subject to the host's file.
    fn policy_file(&self) -> Option<PathBuf> {
        None
    }
    /// The directory of the host's Git hooks (`specs/ap/run-limits.md` R4, R16 (k)): none unless
    /// the real host names one, so a test fake is never subject to the host's hooks.
    fn git_hooks(&self) -> Option<PathBuf> {
        None
    }
    /// The examination of a key file or of an account's sign-in without following a link
    /// (`specs/ap/run.md` R54): the one `ap run` makes before a key launch.
    fn examine_key(&self, path: &str) -> std::io::Result<Examined> {
        examine_path(path)
    }
    /// This process's environment; `ap run` keeps only a fixed short list of it.
    fn environment(&self) -> Vec<(String, String)> {
        std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect()
    }
    /// The network of a call with `limits` (`specs/ap/run-limits.md` R17): the proxy's listener
    /// and, when a namespace was made, its handle. By default a listener on 127.0.0.1 of the
    /// caller's own namespace and no handle; the host makes the stage's namespace.
    fn network(&mut self) -> std::io::Result<Network> {
        loopback()
    }
    /// The proxy's way out (`specs/ap/run-limits.md` R18), asked once when the proxy opens: no
    /// thread of the proxy calls the port itself.
    fn way_out(&self) -> Arc<dyn WayOut> {
        Arc::new(HostWay)
    }
    /// Whether stateless live CLI quota probes may run concurrently with `std::thread::scope`.
    /// Returning `true` asserts that probing on a fresh `Host` is behaviorally equivalent to
    /// calling `self`; defaults to `false` so `&mut` test fakes and wrappers stay serial.
    fn parallel_quota_probes(&self) -> bool {
        false
    }
    /// The file that keeps the last usage reading of each account (`specs/ap/status.md` R60): none on test fakes,
    /// so that a fake neither reads nor changes the host's file.
    fn usage_file(&self) -> Option<PathBuf> {
        None
    }
}
/// The home of the passwd entry whose user id is the effective one of a `/proc/<pid>/status` text
/// (its line `Uid:`, the second number): the sixth field of the first such line of the passwd text.
pub fn passwd_home(status: &str, passwd: &str) -> Option<PathBuf> {
    let uid = status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .nth(1)?;
    passwd.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() == 7 && f[2] == uid && f[5].starts_with('/')).then(|| PathBuf::from(f[5]))
    })
}
pub(crate) fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| (*s).into()).collect()
}
pub(crate) fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, Failure> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error("invalid_input", key))
}
pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub(crate) fn id(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
pub(crate) fn parse(reply: Reply, code: &'static str) -> Result<Value, Failure> {
    serde_json::from_slice(&reply.bytes).map_err(|_| unread(code, "answer", &reply.bytes))
}
/// What may still be done while the store does not answer (`specs/ap/status.md` R66).
pub const STORE_DOWN: &str = "The store does not answer, so holds are unknown. Do reversible work in Git only, keep the owner's words in the task directory, and do not merge, deliver or delete.";
/// The failure of a call of `ont` whose answer is no JSON. An engine that cannot read its store prints
/// `store_failure@<place>` in place of an answer: the `detail` then says what may still be done.
pub(crate) fn unread(code: &'static str, field: &str, bytes: &[u8]) -> Failure {
    match bytes.starts_with(b"store_failure@") {
        true => fail(code, field, json!(STORE_DOWN)),
        false => error(code, field),
    }
}
pub(crate) fn codes(v: &Value) -> Value {
    let mut found: Vec<String> = v["result"]["criteria"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["passed"] == false)
        .filter_map(|c| c["code"].as_str().map(str::to_owned))
        .collect();
    found.extend(
        v["failed"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    if let Some(code) = v["code"].as_str() {
        found.push(code.to_owned());
    }
    json!({"codes":found})
}
pub(crate) fn ont(
    s: &mut impl System,
    r: &Value,
    command: &[&str],
    body: &Value,
) -> Result<Reply, Failure> {
    ont_within(s, r, command, body, 30_000)
}
/// One call of `ont` bound to `ms` milliseconds.
pub(crate) fn ont_within(
    s: &mut impl System,
    r: &Value,
    command: &[&str],
    body: &Value,
    ms: u64,
) -> Result<Reply, Failure> {
    let mut a = args(command);
    if let Some(store) = r["store"].as_str() {
        a.extend(args(&["--store", store]));
    }
    s.call("ont", &a, body, ms)
}
macro_rules! require {
    ($condition:expr => $code:expr, $field:expr) => {
        if !$condition {
            return Err(fail($code, $field, Value::Null));
        }
    };
}
pub(crate) use require;
pub(crate) fn apply_answer(reply: Reply, code: &'static str) -> Result<Value, Failure> {
    let success = reply.success;
    let v = parse(reply, code)?;
    require!(success || refused(&v) => code, "apply");
    Ok(v)
}
/// A fresh UUID from the kernel; Claude Code takes it as `--session-id` and Herdr reports it back.
pub(crate) fn new_session_id(s: &impl System) -> Result<String, Failure> {
    let bytes = s
        .read("/proc/sys/kernel/random/uuid")
        .map_err(|_| error("io_error", "session_id"))?;
    let id = String::from_utf8_lossy(&bytes).trim().to_owned();
    let shape = id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
            }
        });
    require!(shape => "io_error", "session_id");
    Ok(id)
}
pub(crate) fn complete_id(v: &Value) -> bool {
    [
        "/object_type",
        "/native_key",
        "/namespace/instance",
        "/namespace/account",
    ]
    .iter()
    .all(|p| {
        v.pointer(p)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    })
}
pub(crate) fn refused(v: &Value) -> bool {
    v.is_object() && (v["status"].as_str().is_some_and(|s| s != "ok") || v["code"].is_string())
}
pub struct Host;
/// Reads at most the last `max_bytes` bytes of a regular file, returning `(bytes, is_full)` where
/// `is_full` is `true` when byte 0 was included (`specs/ap/request.md` R38).
fn read_tail_file(path: &str, max_bytes: u64) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::Seek;
    use std::os::unix::fs::OpenOptionsExt;
    let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let len = file.seek(std::io::SeekFrom::End(0))?;
    let take = max_bytes.min(len);
    let start = len - take;
    file.seek(std::io::SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(usize::try_from(take).unwrap_or(0));
    file.take(take).read_to_end(&mut buf)?;
    Ok((buf, start == 0))
}
/// The policy file's path: the value of `AP_POLICY_FILE` when set and not empty, else the default.
fn policy_path(value: Option<OsString>) -> PathBuf {
    value.filter(|v| !v.is_empty()).map_or_else(
        || PathBuf::from("/etc/agent-platform/policy.json"),
        PathBuf::from,
    )
}
impl System for Host {
    fn read_tail(&self, path: &str, max_bytes: u64) -> std::io::Result<(Vec<u8>, bool)> {
        read_tail_file(path, max_bytes)
    }
    fn network(&mut self) -> std::io::Result<Network> {
        stage_network()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        Some(policy_path(std::env::var_os("AP_POLICY_FILE")))
    }
    fn parallel_quota_probes(&self) -> bool {
        true
    }
    /// `AP_USAGE_FILE` when set. Without it a call that names a policy of its own keeps no reading: the host's
    /// file holds the accounts of the host's policy only.
    fn usage_file(&self) -> Option<PathBuf> {
        let named = |key| std::env::var_os(key).filter(|v: &OsString| !v.is_empty());
        match (named("AP_USAGE_FILE"), named("AP_POLICY_FILE")) {
            (Some(file), _) => Some(PathBuf::from(file)),
            (None, Some(_)) => None,
            (None, None) => Some(PathBuf::from("/var/lib/agent-platform/usage.json")),
        }
    }
    fn git_hooks(&self) -> Option<PathBuf> {
        Some(PathBuf::from(GIT_HOOKS))
    }
    fn unit_installed(&self, name: &str) -> bool {
        if !self.units() {
            return true;
        }
        unit_installed_in(
            &[
                Path::new("/etc/systemd/system"),
                Path::new("/run/systemd/system"),
                Path::new("/usr/lib/systemd/system"),
                Path::new("/lib/systemd/system"),
            ],
            name,
        )
    }
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        let out_limit =
            if std::path::Path::new(program).file_name() == Some(std::ffi::OsStr::new("ont")) {
                ANSWER_LIMIT
            } else {
                LIMIT
            };
        self.call_limit(program, args, input, ms, out_limit)
    }
    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        let out_limit =
            if std::path::Path::new(program).file_name() == Some(std::ffi::OsStr::new("ont")) {
                ANSWER_LIMIT
            } else {
                LIMIT
            };
        run_command(program, args, input, ms, out_limit, env)
    }
    fn call_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        out_limit: u64,
    ) -> Answer {
        run_command(program, args, input, ms, out_limit, &[])
    }
    fn call_env_limit(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        out_limit: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        run_command(program, args, input, ms, out_limit, env)
    }
}

fn run_command(
    program: &str,
    args: &[String],
    input: &Value,
    ms: u64,
    out_limit: u64,
    extra_env: &[(&str, &str)],
) -> Answer {
    let start = Instant::now();
    // `process_failed` names its cause and the time of the call; never a word of the arguments,
    // the input, the output or the environment.
    let failed = |cause: &str, stream: Option<&str>| {
        let mut detail = json!({
            "cause": cause,
            "ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            "bound_ms": ms,
        });
        if let Some(stream) = stream {
            detail["stream"] = json!(stream);
        }
        if program == "ont" && cause == "timeout" {
            detail["store"] = json!(STORE_DOWN);
        }
        fail("process_failed", program, detail)
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .envs(extra_env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|_| failed("spawn", None))?;
    let mut stdin = child.stdin.take().ok_or_else(|| failed("spawn", None))?;
    let body = if input.is_null() {
        vec![]
    } else {
        serde_json::to_vec(input).map_err(|_| failed("stdin", None))?
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(stdin.write_all(&body));
    });
    let (out_tx, out_rx) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().ok_or_else(|| failed("spawn", None))?;
    let stderr = child.stderr.take().ok_or_else(|| failed("spawn", None))?;
    for (which, pipe, limit) in [
        (true, Box::new(stdout) as Box<dyn Read + Send>, out_limit),
        (false, Box::new(stderr) as Box<dyn Read + Send>, LIMIT),
    ] {
        let tx = out_tx.clone();
        std::thread::spawn(move || {
            let mut bytes = vec![];
            let result = pipe
                .take(limit + 1)
                .read_to_end(&mut bytes)
                .map(|_| (which, bytes, limit));
            let _ = tx.send(result);
        });
    }
    let deadline = start + Duration::from_millis(ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            // The bound passed, or the state of the program cannot be read: it is killed.
            _ => {
                let _ = child.kill().and_then(|()| child.wait());
                return Err(failed("timeout", None));
            }
        }
    };
    let written = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| failed("stdin", None))?;
    // A program that failed may end before it reads its input: what it printed says why.
    if written.is_err() && status.success() {
        return Err(failed("stdin", None));
    }
    let mut out = vec![];
    let mut err = vec![];
    for _ in 0..2 {
        let (which, bytes, limit) = out_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| failed("output_read", None))?
            .map_err(|_| failed("output_read", None))?;
        if bytes.len() as u64 > limit {
            return Err(failed(
                "output_too_large",
                Some(if which { "stdout" } else { "stderr" }),
            ));
        }
        if which {
            out = bytes;
        } else {
            err = bytes;
        }
    }
    use std::os::unix::process::ExitStatusExt;
    let exit = status.code().or_else(|| status.signal().map(|n| 128 + n));
    Ok(Reply {
        success: status.success(),
        exit,
        bytes: if out.is_empty() { err } else { out.clone() },
        stdout: out,
    })
}
pub(crate) fn json_cli(
    args: &[OsString],
    execute: impl FnOnce(&mut Host, &str, &Value) -> Result<(Value, u8), Failure>,
) -> ExitCode {
    let result = (|| {
        if args.len() != 1 {
            return Err(fail("usage", "args", Value::Null));
        }
        let mut bytes = vec![];
        std::io::stdin()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| fail("io_error", "stdin", Value::Null))?;
        if bytes.len() as u64 > LIMIT {
            return Err(fail("input_too_large", "stdin", Value::Null));
        }
        let r = serde_json::from_slice(&bytes)
            .map_err(|_| fail("invalid_input", "stdin", Value::Null))?;
        execute(&mut Host, args[0].to_str().unwrap_or(""), &r)
    })();
    let (value, status, error) = match result {
        Ok((v, status)) => (v, status, false),
        Err(e) => (
            json!({"error":{"code":e.code,"field":e.field,"detail":e.detail}}),
            3,
            true,
        ),
    };
    print_json(&value, !error, status)
}

const CREDENTIALS: &str = "/etc/agent-platform/credentials/";

/// A path examined without following a link (`specs/ap/run.md` R54).
#[derive(Clone, Copy, Debug)]
pub struct Examined {
    pub link: bool,
    pub regular: bool,
    pub uid: u32,
    pub mode: u32,
    /// The effective uid of this process, as `/proc/self/status` gives it.
    pub euid: Option<u32>,
}

/// The second number of the line `Uid:` of a `/proc/<pid>/status` text: the effective uid.
pub fn effective_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

/// The real examination: `lstat` of the path and the effective uid of `/proc/self/status`.
pub fn examine_path(path: &str) -> std::io::Result<Examined> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(path)?;
    let status = std::fs::read_to_string("/proc/self/status").ok();
    Ok(Examined {
        link: m.file_type().is_symlink(),
        regular: m.file_type().is_file(),
        uid: m.uid(),
        mode: m.mode() & 0o7777,
        euid: status.as_deref().and_then(effective_uid),
    })
}

/// Whether `path` has the form of a key file: an absolute path directly under
/// `/etc/agent-platform/credentials/`, exactly one component more, not `.` or `..`, no NUL byte.
pub fn credentials_file(path: &str) -> bool {
    let name = path.strip_prefix(CREDENTIALS).unwrap_or_default();
    !(name.is_empty() || name.contains('/') || name == "." || name == ".." || name.contains('\0'))
}

fn key_unusable(reason: &str) -> Failure {
    fail("key_unusable", "key_file", json!(reason))
}

/// Check ownership/mode and read a single-line ASCII key file (`specs/ap/run.md` R54).
pub fn key_by(
    s: &impl System,
    path: &str,
    examine: impl FnOnce(&str) -> std::io::Result<Examined>,
) -> Result<String, Failure> {
    let e = match examine(path) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(key_unusable("not_found"));
        }
        Err(_) => return Err(key_unusable("not_regular_file")),
    };
    if e.link || !e.regular {
        return Err(key_unusable("not_regular_file"));
    }
    if e.uid != 0 && Some(e.uid) != e.euid {
        return Err(key_unusable("owner_not_trusted"));
    }
    if e.mode & 0o077 != 0 {
        return Err(key_unusable("group_or_other_access"));
    }
    let bytes = s.read(path).map_err(|_| key_unusable("not_found"))?;
    let line = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
    let fits = (1..=256).contains(&line.len()) && line.iter().all(|b| (0x21..=0x7e).contains(b));
    match fits {
        true => String::from_utf8(line.to_vec()).map_err(|_| key_unusable("not_one_line")),
        false => Err(key_unusable("not_one_line")),
    }
}

pub(crate) fn print_json(value: &Value, out: bool, status: u8) -> ExitCode {
    let written = if out {
        writeln!(std::io::stdout(), "{value}")
    } else {
        say_refusal(value.clone())
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}

/// Prints a refusal on standard error in one line, with the command that explains its code where a rule does.
pub(crate) fn say_refusal(v: Value) -> std::io::Result<()> {
    let v = crate::explain::pointed(&mut Host, v);
    writeln!(std::io::stderr(), "{v}")
}

pub(crate) fn refusal_json(e: &Failure) -> Value {
    json!({"error": {"code": e.code, "field": e.field, "detail": e.detail}})
}

/// Whether a systemd unit file exists and is not masked (linked to `/dev/null`) under `dirs`.
fn unit_installed_in(dirs: &[&Path], name: &str) -> bool {
    if name.is_empty() || name.contains('/') || name == "." || name == ".." {
        return false;
    }
    let template = name.split_once('@').and_then(|(head, tail)| {
        tail.rsplit_once('.')
            .map(|(_, ext)| format!("{head}@.{ext}"))
    });
    let present = |unit: &str| {
        dirs.iter().any(|dir| {
            let path = dir.join(unit);
            path.exists()
                && std::fs::read_link(&path).ok().as_deref() != Some(Path::new("/dev/null"))
        })
    };
    present(name) || template.as_deref().is_some_and(present)
}

/// The most bytes of a `gh` reply that a detail keeps: its end, where `gh` says why.
const REPLY: usize = 200;
/// What replaces a credential in a reply.
const REDACTED: &str = "<redacted>";
/// All redaction matchers shared by `redact_full` and `redact`.
/// Ordered outer/longer formats first so a shorter `gh_token` substring inside a JWT or
/// `github_pat_` can never split the outer token and leak trailing bytes.
const MATCHERS: [Matcher; 6] = [
    url_password,
    token_variable,
    jwt,
    github_pat,
    gh_token,
    token_value,
];
/// Redacts every token (`gh[opsur]_`, `github_pat_`), RS256 JWT, URL password, `…TOKEN=` value
/// and value after `token` or `Bearer` with `<redacted>`, without 200-byte truncation.
pub(crate) fn redact_full(bytes: &[u8]) -> String {
    let mut t = String::from_utf8_lossy(bytes).into_owned();
    for find in MATCHERS {
        t = replaced(&t, find);
    }
    t
}
/// The text of a failed `gh` call as a detail may hold it: every token, JWT, password of a URL,
/// `…TOKEN=` value and value after `token` or `Bearer` replaced by `<redacted>`, then its last
/// 200 bytes cut at a character boundary. The one redaction of every `gh` reply that reaches a
/// detail.
pub(crate) fn redact(bytes: &[u8]) -> String {
    let t = redact_full(bytes);
    let mut from = t.len().saturating_sub(REPLY);
    while !t.is_char_boundary(from) {
        from += 1;
    }
    t[from..].to_owned()
}
/// A matcher of the redaction: at byte `i`, the start and the end of the part a match replaces.
type Matcher = fn(&[u8], usize) -> Option<(usize, usize)>;
/// One pass of `find` over `t`: at each character, `find(bytes, i)` gives the start and the end of
/// the part a match starting at `i` replaces, the text before that start kept.
fn replaced(t: &str, find: Matcher) -> String {
    let b = t.as_bytes();
    let (mut out, mut i) = (String::with_capacity(t.len()), 0);
    while i < b.len() {
        if let Some((from, to)) = find(b, i) {
            out.push_str(&t[i..from]);
            out.push_str(REDACTED);
            i = to;
            continue;
        }
        let next = (i + 1..=b.len())
            .find(|j| t.is_char_boundary(*j))
            .unwrap_or(b.len());
        out.push_str(&t[i..next]);
        i = next;
    }
    out
}
/// `[[:space:]]` of a POSIX class: no part of a character of more than one byte.
fn space(c: u8) -> bool {
    b" \t\n\x0b\x0c\r".contains(&c)
}
/// The end of the run from `i` of bytes that `keep` takes.
fn run_of(b: &[u8], i: usize, keep: impl Fn(u8) -> bool) -> usize {
    (i..b.len()).find(|j| !keep(b[*j])).unwrap_or(b.len())
}
/// The end of a run of at least one byte that `keep` takes, from `i`.
fn some(b: &[u8], i: usize, keep: impl Fn(u8) -> bool) -> Option<usize> {
    Some(run_of(b, i, keep)).filter(|end| *end > i)
}
/// True when `i` starts at a left token boundary (start of input, or preceded by a byte other
/// than an ASCII letter, digit, `_`, or `-`).
fn token_boundary(b: &[u8], i: usize) -> bool {
    i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'-')
}
/// `gh[opsur]_[A-Za-z0-9]+` at a left token boundary.
fn gh_token(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !token_boundary(b, i) {
        return None;
    }
    let r = b.get(i..)?;
    let head = r.starts_with(b"gh") && r.get(2).is_some_and(|c| b"opsur".contains(c));
    let end = some(b, i + 4, |c| c.is_ascii_alphanumeric())
        .filter(|_| head && r.get(3) == Some(&b'_'))?;
    Some((i, end))
}
/// `github_pat_[A-Za-z0-9_]+` at a left token boundary.
fn github_pat(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !token_boundary(b, i) {
        return None;
    }
    const P: &[u8] = b"github_pat_";
    let at = b.get(i..)?.starts_with(P).then_some(i + P.len())?;
    let end = some(b, at, |c| c.is_ascii_alphanumeric() || c == b'_')?;
    Some((i, end))
}
/// `eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+` at a left token boundary: compact JWS/JWT
/// (e.g. RS256).
fn jwt(b: &[u8], i: usize) -> Option<(usize, usize)> {
    if !token_boundary(b, i) {
        return None;
    }
    const P: &[u8] = b"eyJ";
    let b64 = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'-';
    let at = b.get(i..)?.starts_with(P).then_some(i + P.len())?;
    let dot1 = some(b, at, b64)?;
    if b.get(dot1) != Some(&b'.') {
        return None;
    }
    let dot2 = some(b, dot1 + 1, b64)?;
    if b.get(dot2) != Some(&b'.') {
        return None;
    }
    let end = some(b, dot2 + 1, b64)?;
    Some((i, end))
}
/// `https?://[^:/@[:space:]]+:[^@[:space:]]+@`: a URL that carries a user and a password.
fn url_password(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let r = b.get(i..)?;
    let at = match () {
        _ if r.starts_with(b"https://") => i + 8,
        _ if r.starts_with(b"http://") => i + 7,
        _ => return None,
    };
    let user = some(b, at, |c| !space(c) && !b":/@".contains(&c))?;
    let pass = some(b, user + 1, |c| !space(c) && c != b'@').filter(|_| b[user] == b':')?;
    (b.get(pass) == Some(&b'@')).then_some((i, pass + 1))
}
/// `[A-Z_]*TOKEN=[^[:space:]]+`: `GH_TOKEN=…`, `GITHUB_TOKEN=…`.
fn token_variable(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let name = run_of(b, i, |c| c.is_ascii_uppercase() || c == b'_');
    if name < i + 5 || &b[name - 5..name] != b"TOKEN" || b.get(name) != Some(&b'=') {
        return None;
    }
    let end = some(b, name + 1, |c| !space(c))?;
    Some((i, end))
}
/// The run of non-space characters after `token` or `Bearer` (any case) and a run of spaces, `:`,
/// `=` or `"`: `Authorization: Bearer …`, `"token": "…"`; the word and the run before it stay.
fn token_value(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let r = b.get(i..)?;
    let word = ["token", "bearer"]
        .iter()
        .find(|w| r.len() >= w.len() && r[..w.len()].eq_ignore_ascii_case(w.as_bytes()))?;
    let value = some(b, i + word.len(), |c| b" :=\"".contains(&c))?;
    let end = some(b, value, |c| !space(c))?;
    Some((value, end))
}

#[cfg(test)]
mod tests {
    use super::{policy_path, redact, redact_full, unit_installed_in};
    use std::path::PathBuf;
    // spec: specs/ap/policy.md#R1
    #[test]
    fn the_policy_path_is_the_variable_when_set_and_not_empty() {
        let default = PathBuf::from("/etc/agent-platform/policy.json");
        assert_eq!(policy_path(None), default);
        assert_eq!(policy_path(Some("".into())), default);
        assert_eq!(
            policy_path(Some("/tmp/p.json".into())),
            PathBuf::from("/tmp/p.json")
        );
    }

    #[test]
    fn unit_installed_checks_unit_files_templates_and_masks() {
        let dir = std::env::temp_dir().join(format!("ap-unit-installed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ap-deliver.service"), b"[Unit]\n").unwrap();
        std::fs::write(dir.join("worker@.service"), b"[Unit]\n").unwrap();
        std::os::unix::fs::symlink("/dev/null", dir.join("masked.service")).unwrap();
        let dirs = [dir.as_path()];
        assert!(unit_installed_in(&dirs, "ap-deliver.service"));
        assert!(unit_installed_in(&dirs, "worker@1.service"));
        assert!(!unit_installed_in(&dirs, "ap-disk-auto-prune.service"));
        assert!(!unit_installed_in(&dirs, "masked.service"));
        assert!(!unit_installed_in(&dirs, "../etc/passwd"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every pattern of the redaction, each replaced whole (or, after `token` and `Bearer`, its
    /// value), and the cut to the last 200 bytes at a character boundary.
    #[test]
    fn a_gh_reply_is_redacted_then_cut() {
        for (said, want) in [
            ("bad ghp_Ab12 end", "bad <redacted> end"),
            (
                "x gho_a ghs_b ghu_c ghr_d",
                "x <redacted> <redacted> <redacted> <redacted>",
            ),
            ("ghx_a gh_b", "ghx_a gh_b"),
            ("p=github_pat_11AB_cd!", "p=<redacted>!"),
            ("at https://me:pw@github.com/x", "at <redacted>github.com/x"),
            ("http://me:p:w@h", "<redacted>h"),
            (
                "https://github.com/x and a@b",
                "https://github.com/x and a@b",
            ),
            ("GH_TOKEN=abc next", "<redacted> next"),
            ("aGITHUB_TOKEN=abc", "a<redacted>"),
            ("TOKEN= x", "TOKEN= <redacted>"),
            (
                "Authorization: Bearer abc.def x",
                "Authorization: Bearer <redacted> x",
            ),
            ("{\"token\": \"abc\"}", "{\"token\": \"<redacted>"),
            ("Token=abc", "Token=<redacted>"),
            ("tokens are fine", "tokens are fine"),
            ("no secret here", "no secret here"),
        ] {
            assert_eq!(redact(said.as_bytes()), want, "{said}");
        }
        let long = format!("{}{}", "é".repeat(150), "x");
        let cut = redact(long.as_bytes());
        assert!(
            cut.len() <= 200 && cut.len() >= 199 && cut.ends_with("éx"),
            "{cut}"
        );
        assert_eq!(redact(b"\xff ok"), "\u{fffd} ok");
    }

    #[test]
    fn redact_full_keeps_full_length_and_scrubs_jwt_and_ghs() {
        let ghs = format!("ghs_{}", "b".repeat(36));
        let pat = format!("github_pat_{}", "a".repeat(30));
        let tok = format!(
            "eyJ{}.eyJ{}.{}",
            "h".repeat(12),
            "p".repeat(16),
            "s".repeat(20)
        );
        let pad = "z".repeat(260);
        let raw = format!("prefix {pad} {ghs} {pat} {tok} suffix");
        let full = redact_full(raw.as_bytes());
        assert!(full.len() > 200, "{full}");
        assert_eq!(
            full,
            format!("prefix {pad} <redacted> <redacted> <redacted> suffix")
        );
        for secret in [&ghs, &pat, &tok] {
            assert!(!full.contains(secret.as_str()));
            assert!(!redact(raw.as_bytes()).contains(secret.as_str()));
        }
        // Two-part or empty-header eyJ is not a JWT.
        assert_eq!(
            redact_full(b"eyJabc.def eyJ.eyJb.c"),
            "eyJabc.def eyJ.eyJb.c"
        );
    }

    #[test]
    fn redact_outer_tokens_containing_ghs_substring_without_trailing_leak() {
        let jwt_with_ghs = format!(
            "eyJ{}.eyJ{}.{}tail_secret",
            "h".repeat(12),
            "p".repeat(16),
            "sig_ghs_12345_"
        );
        let pat_with_ghs = format!(
            "github_pat_{}_ghs_12345_{}",
            "a".repeat(12),
            "tail_secret_pat"
        );
        let raw_jwt = format!("err: {jwt_with_ghs} done");
        let raw_pat = format!("err: {pat_with_ghs} done");
        let red_jwt = redact_full(raw_jwt.as_bytes());
        let red_pat = redact_full(raw_pat.as_bytes());
        assert_eq!(red_jwt, "err: <redacted> done");
        assert_eq!(red_pat, "err: <redacted> done");
        assert!(!red_jwt.contains("tail_secret"));
        assert!(!red_pat.contains("tail_secret_pat"));
        assert_eq!(redact(raw_jwt.as_bytes()), "err: <redacted> done");
        assert_eq!(redact(raw_pat.as_bytes()), "err: <redacted> done");

        // Left token boundary prevents mid-identifier splitting while allowing punctuation delimiters.
        let inner = format!("prefix_ghs_{}", "9".repeat(12));
        assert_eq!(redact_full(inner.as_bytes()), inner);
        let delimited = format!("auth=ghs_{}", "9".repeat(12));
        assert_eq!(redact_full(delimited.as_bytes()), "auth=<redacted>");
    }

    #[test]
    fn read_tail_reads_suffix_only_and_handles_edge_cases() {
        use super::System;
        let dir = std::env::temp_dir().join(format!("ap-read-tail-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let big = dir.join("big.jsonl");
        let payload = format!("{}END-MARKER\n", "a".repeat(20_000));
        std::fs::write(&big, &payload).unwrap();
        let (tail, is_full) = super::Host.read_tail(big.to_str().unwrap(), 1024).unwrap();
        assert!(
            !is_full,
            "20 KiB file must report is_full == false for 1 KiB tail"
        );
        assert_eq!(tail.len(), 1024);
        assert!(tail.ends_with(b"END-MARKER\n"));

        let small = dir.join("small.jsonl");
        std::fs::write(&small, b"hello\n").unwrap();
        let (s_bytes, s_full) = super::Host
            .read_tail(small.to_str().unwrap(), 1024)
            .unwrap();
        assert!(s_full);
        assert_eq!(s_bytes, b"hello\n");

        let empty = dir.join("empty.jsonl");
        std::fs::write(&empty, b"").unwrap();
        let (e_bytes, e_full) = super::Host
            .read_tail(empty.to_str().unwrap(), 1024)
            .unwrap();
        assert!(e_full);
        assert!(e_bytes.is_empty());

        let (z_bytes, z_full) = super::Host.read_tail(big.to_str().unwrap(), 0).unwrap();
        assert!(!z_full);
        assert!(z_bytes.is_empty());

        assert!(super::Host.read_tail(dir.to_str().unwrap(), 1024).is_err());
        let sym = dir.join("sym.jsonl");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&small, &sym).unwrap();
            assert!(
                super::Host.read_tail(sym.to_str().unwrap(), 1024).is_err(),
                "read_tail must reject symlinks (O_NOFOLLOW)"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
