//! The root-owned door service (`ap door serve`, `specs/ap/door.md` R11, R13): one Unix stream
//! socket (`/run/ap-door/door.sock`, mode 0666, override `AP_DOOR_SERVICE`) that authenticates
//! every peer via kernel `SO_PEERCRED`, rejects `uid:0` on store verbs (admitting `uid:0` only on
//! `register_run`/`revoke_run` to mint/revoke SHA-256-hashed 256-bit capabilities in 0700 state),
//! re-reads `<store_dir>/roles.json` on every call with no cache (`specs/ap/roles.md` R9, engine
//! `specs/ont/action.md` R113), and invokes `ont` with an inherited `--door-assertion-fd <n>` pipe
//! and minimal environment (`PATH`, `HOME`, `LANG`, `ONT_ROLE`, `ONT_AGENT`).
use super::{
    Closing, DELIVER_CALL_MS, DELIVER_SERVICE, READ_WITHIN, Refusal, Req, TAG_END, TAG_ERR,
    TAG_OUT, bind, cut, invalid, lock, name_ok, not_admitted, read_line, remove_socket,
};
use crate::check;
use crate::host::{Failure, Reply, error, fail};
use crate::run::stamp;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Default Unix socket path for `ap door serve` (`specs/ap/door.md` R11).
pub const DEFAULT_SERVICE_SOCKET: &str = "/run/ap-door/door.sock";
/// Environment variable overriding `DEFAULT_SERVICE_SOCKET`.
pub const SERVICE_SOCKET_ENV: &str = "AP_DOOR_SERVICE";
/// Default mode-0700 state directory holding hashed per-run capabilities.
const DEFAULT_SERVICE_STATE: &str = "/var/lib/agent-platform/door";
/// Default store directory holding `roles.json` when `ONT_INSTALL_STATE_DIR` is unset.
const DEFAULT_SERVICE_STORE: &str = "/var/lib/ontology-platform/ont/v2";
/// Default declarative rules file read by the door for `deliver_run` scope checks (Design §12.1 I3).
const DEFAULT_ORCHESTRATE_RULES: &str = "/etc/agent-platform/orchestrate-rules.json";
/// Maximum bytes read from `orchestrate-rules.json`.
const RULES_MAX_BYTES: usize = 65_536;
/// Maximum bytes read from the internal `ont search` fact-existence probe.
const SCOPE_PROBE_MAX_BYTES: usize = 65_536;
/// Timeout for the internal `ont search` fact-existence probe.
const SCOPE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default audit JSONL log path (mode 0600).
const DEFAULT_SERVICE_LOG: &str = "/var/lib/agent-platform/door-service.jsonl";
/// File inside the state directory persisting SHA-256 hashes of minted run capabilities.
const CAPS_FILE: &str = "capabilities.json";
/// Maximum concurrent requests before immediate `busy` refusal.
const SERVICE_AT_ONCE: usize = 8;
/// Maximum wall time for one served request (630 seconds).
const SERVICE_BOUND: Duration = Duration::from_secs(630);
/// Maximum stall duration allowed for a single socket write before ending the request `bound`.
const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(5);
/// Short write timeout used when returning `busy` or closing an already-ended connection.
const CLOSING_SHORT_TIMEOUT: Duration = Duration::from_millis(500);
/// Maximum bytes forwarded per stream (`stdout` and `stderr` independently: 2 MiB).
const SERVICE_STREAM_MAX: usize = 2 * 1024 * 1024;
/// Maximum bytes read from `roles.json` (engine `specs/ont/action.md` R113).
const ROLES_MAX_BYTES: usize = 65_536;
/// Raw capability entropy length (256 bits).
const CAPABILITY_BYTES: usize = 32;
/// Maximum bytes accepted in `cwd`.
const CWD_MAX: usize = 4_096;
/// Maximum bytes accepted in `agent`.
const AGENT_MAX: usize = 128;
/// Maximum bytes accepted in `cap`.
const CAP_MAX: usize = 128;
/// Allowed read operations for verb `read`.
const READ_OPS: [&str; 6] = ["get", "search", "aggregate", "log", "describe", "render"];
/// Allowed action operations for verb `action`.
const ACTION_OPS: [&str; 2] = ["validate", "apply"];
/// Audit role allowed to proxy `deliver_run` over the door service socket.
const DELIVER_RULE_ROLE: &str = "rule";
/// Read timeout for client socket calls when waiting on the door service.
const CLIENT_MIN_MS: u64 = 1_000;

/// `ap door --help`.
pub const DOOR_HELP: &str = "Usage: ap door serve [--socket <path>] [--state-dir <dir>] [--store-dir <dir>] [--log <path>] [--rules <path>]\nRuns the root-owned door service on /run/ap-door/door.sock (0666, override AP_DOOR_SERVICE). Authenticates peers via SO_PEERCRED, rejects uid:0 on store verbs (admitting uid:0 only on register_run/revoke_run), re-reads <store_dir>/roles.json per call, checks orchestrate-rules.json and target store fact for deliver_run, and invokes ont with an inherited --door-assertion-fd pipe and minimal environment.\n";

/// Runtime configuration for `ap door serve`.
#[derive(Clone, Debug)]
struct ServiceConfig {
    socket: PathBuf,
    state_dir: PathBuf,
    store_dir: PathBuf,
    log_path: PathBuf,
    rules_path: PathBuf,
}

impl ServiceConfig {
    fn from_args(args: &[OsString]) -> Result<Self, Refusal> {
        let mut socket = std::env::var_os(SERVICE_SOCKET_ENV)
            .filter(|v| !v.is_empty())
            .map_or_else(|| PathBuf::from(DEFAULT_SERVICE_SOCKET), PathBuf::from);
        let mut state_dir = PathBuf::from(DEFAULT_SERVICE_STATE);
        let mut store_dir = default_store_dir();
        let mut log_path = PathBuf::from(DEFAULT_SERVICE_LOG);
        let mut rules_path = PathBuf::from(DEFAULT_ORCHESTRATE_RULES);

        let mut it = args.iter();
        match it.next().and_then(|s| s.to_str()) {
            Some("serve") => {}
            _ => return Err(("usage", "args")),
        }
        while let Some(flag) = it.next() {
            let Some(flag_s) = flag.to_str() else {
                return Err(("usage", "args"));
            };
            let Some(val) = it.next().filter(|v| !v.is_empty()) else {
                return Err(("usage", "args"));
            };
            match flag_s {
                "--socket" => socket = PathBuf::from(val),
                "--state-dir" => state_dir = PathBuf::from(val),
                "--store-dir" => store_dir = PathBuf::from(val),
                "--log" => log_path = PathBuf::from(val),
                "--rules" => rules_path = PathBuf::from(val),
                _ => return Err(("usage", "args")),
            }
        }
        Ok(Self {
            socket,
            state_dir,
            store_dir,
            log_path,
            rules_path,
        })
    }
}

fn default_store_dir() -> PathBuf {
    match std::env::var_os("ONT_INSTALL_STATE_DIR").filter(|v| !v.is_empty()) {
        Some(base) => PathBuf::from(base).join("ont").join("v2"),
        None => PathBuf::from(DEFAULT_SERVICE_STORE),
    }
}

/// Shared state across accepted connections.
struct ServiceShared {
    cfg: ServiceConfig,
    /// Minimal forwarded host environment variables (`PATH`, `HOME`, `LANG`).
    env_vars: Vec<(String, String)>,
    /// Current number of active in-flight connections (`<= SERVICE_AT_ONCE`).
    in_flight: AtomicUsize,
    /// Serializes reads/writes of `<state_dir>/capabilities.json`.
    caps_lock: Mutex<()>,
    /// Serializes audit log appends inside this process.
    log_lock: Mutex<()>,
    stop: AtomicBool,
    handlers: Mutex<Vec<JoinHandle<()>>>,
}

/// Metadata collected for one request's audit line (`door-service.jsonl`).
struct AuditEntry {
    at: SystemTime,
    uid: Option<u32>,
    role: Option<String>,
    verb: Option<&'static str>,
    name: Option<String>,
    run: Option<String>,
}

/// Parsed and form-validated service request.
enum ServiceWhat {
    RegisterRun {
        run: String,
        role: String,
        host: String,
        cwd: String,
    },
    RevokeRun {
        run: String,
    },
    Fn {
        name: String,
        input: Value,
        role: Option<String>,
        agent: Option<String>,
        store: Option<String>,
        run: Option<String>,
        cap: Option<String>,
    },
    Read {
        op: &'static str,
        input: Value,
        role: Option<String>,
        agent: Option<String>,
        store: Option<String>,
        run: Option<String>,
        cap: Option<String>,
    },
    Action {
        op: &'static str,
        input: Value,
        role: Option<String>,
        agent: Option<String>,
        store: Option<String>,
        run: Option<String>,
        cap: Option<String>,
    },
    DeliverRun {
        role: Option<String>,
        rule: Option<String>,
    },
}

/// Entrypoint for `ap door ...`.
pub fn door_cli(args: &[OsString]) -> ExitCode {
    let cfg = match ServiceConfig::from_args(args) {
        Ok(c) => c,
        Err((code, field)) => return super::refuse(code, field, 2),
    };
    if let Err(err) = ensure_state_dir(&cfg.state_dir) {
        let _ = writeln!(
            std::io::stderr(),
            "{}",
            json!({"error": {"code": "door_state_unavailable", "field": "state_dir", "detail": err.kind().to_string()}})
        );
        return ExitCode::from(3);
    }
    if let Err(err) = run_service(cfg) {
        let _ = writeln!(
            std::io::stderr(),
            "{}",
            json!({"error": {"code": "no_door", "field": "socket", "detail": err.kind().to_string()}})
        );
        return ExitCode::from(3);
    }
    ExitCode::SUCCESS
}

fn ensure_state_dir(dir: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(std::io::Error::new(
                    ErrorKind::InvalidInput,
                    "state_dir not a directory",
                ));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        Err(e) => return Err(e),
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

fn bind_service_socket(path: &Path) -> std::io::Result<UnixListener> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_socket() {
            remove_socket(path);
        } else {
            return Err(std::io::Error::new(
                ErrorKind::AlreadyExists,
                "socket path occupied by non-socket",
            ));
        }
    }
    let listener = bind(path)?;
    if let Err(e) = fs::set_permissions(path, fs::Permissions::from_mode(0o666)) {
        drop(listener);
        remove_socket(path);
        return Err(e);
    }
    Ok(listener)
}

fn minimal_host_env() -> Vec<(String, String)> {
    ["PATH", "HOME", "LANG"]
        .into_iter()
        .filter_map(|k| {
            std::env::var(k)
                .ok()
                .filter(|v| !v.is_empty())
                .map(|v| (k.to_owned(), v))
        })
        .collect()
}

fn run_service(cfg: ServiceConfig) -> std::io::Result<()> {
    let listener = bind_service_socket(&cfg.socket)?;
    let shared = Arc::new(ServiceShared {
        cfg,
        env_vars: minimal_host_env(),
        in_flight: AtomicUsize::new(0),
        caps_lock: Mutex::new(()),
        log_lock: Mutex::new(()),
        stop: AtomicBool::new(false),
        handlers: Mutex::new(vec![]),
    });
    let res = accept_loop(&listener, &shared);
    shared.stop.store(true, Ordering::SeqCst);
    let handlers = std::mem::take(&mut *lock(&shared.handlers));
    for h in handlers {
        let _ = h.join();
    }
    drop(listener);
    remove_socket(&shared.cfg.socket);
    res
}

fn is_transient_accept_error(e: &std::io::Error) -> bool {
    if e.kind() == ErrorKind::Interrupted || e.kind() == ErrorKind::ConnectionAborted {
        return true;
    }
    matches!(
        rustix::io::Errno::from_io_error(e),
        Some(
            rustix::io::Errno::MFILE
                | rustix::io::Errno::NFILE
                | rustix::io::Errno::CONNABORTED
                | rustix::io::Errno::NOBUFS
        )
    )
}

fn accept_loop(listener: &UnixListener, shared: &Arc<ServiceShared>) -> std::io::Result<()> {
    for incoming in listener.incoming() {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        let stream = match incoming {
            Ok(s) => s,
            Err(e) if is_transient_accept_error(&e) => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(e) => return Err(e),
        };
        reap_finished(&shared.handlers);
        let peer_uid = match rustix::net::sockopt::socket_peercred(&stream) {
            Ok(cred) => Some(cred.uid.as_raw()),
            Err(_) => None,
        };
        if !try_acquire_slot(&shared.in_flight) {
            let entry = AuditEntry {
                at: SystemTime::now(),
                uid: peer_uid,
                role: None,
                verb: None,
                name: None,
                run: None,
            };
            let closing = Closing::Refused("busy".to_owned(), "door".to_owned());
            write_audit(shared, &entry, &closing);
            send_closing(&stream, &closing, CLOSING_SHORT_TIMEOUT);
            continue;
        }
        let conn_shared = Arc::clone(shared);
        let h = std::thread::spawn(move || {
            serve_connection(&conn_shared, stream, peer_uid);
            conn_shared.in_flight.fetch_sub(1, Ordering::SeqCst);
        });
        lock(&shared.handlers).push(h);
    }
    Ok(())
}

fn try_acquire_slot(counter: &AtomicUsize) -> bool {
    let mut cur = counter.load(Ordering::SeqCst);
    loop {
        if cur >= SERVICE_AT_ONCE {
            return false;
        }
        match counter.compare_exchange_weak(cur, cur + 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
}

fn reap_finished(handlers: &Mutex<Vec<JoinHandle<()>>>) {
    let mut list = lock(handlers);
    let mut i = 0;
    while i < list.len() {
        if list[i].is_finished() {
            let h = list.swap_remove(i);
            let _ = h.join();
        } else {
            i += 1;
        }
    }
}

fn send_frame(stream: &mut UnixStream, tag: u8, bytes: &[u8]) -> std::io::Result<()> {
    let mut head = [tag, 0, 0, 0, 0];
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    head[1..].copy_from_slice(&len.to_be_bytes());
    stream.write_all(&head)?;
    stream.write_all(&bytes[..len as usize])
}

fn send_closing(stream: &UnixStream, closing: &Closing, write_timeout: Duration) {
    if let Ok(mut s) = stream.try_clone() {
        let _ = s.set_write_timeout(Some(write_timeout.max(Duration::from_millis(1))));
        let body = closing.to_json().to_string();
        let _ = send_frame(&mut s, TAG_END, body.as_bytes());
        let _ = s.shutdown(Shutdown::Both);
    } else {
        let _ = stream.shutdown(Shutdown::Both);
    }
}

fn serve_connection(shared: &Arc<ServiceShared>, mut stream: UnixStream, peer_uid: Option<u32>) {
    let at = SystemTime::now();
    let deadline = Instant::now() + SERVICE_BOUND;
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(READ_WITHIN));
    let raw_line = read_line(&mut stream);
    let _ = stream.set_read_timeout(None);
    let init_write_timeout = deadline
        .saturating_duration_since(Instant::now())
        .min(WRITE_STALL_TIMEOUT)
        .max(Duration::from_millis(1));
    let _ = stream.set_write_timeout(Some(init_write_timeout));

    let mut entry = AuditEntry {
        at,
        uid: peer_uid,
        role: None,
        verb: None,
        name: None,
        run: None,
    };

    let Some(uid) = peer_uid else {
        let closing = Closing::Refused("not_admitted".to_owned(), "uid".to_owned());
        write_audit(shared, &entry, &closing);
        send_closing(&stream, &closing, CLOSING_SHORT_TIMEOUT);
        return;
    };

    let parsed = parse_service_request(raw_line.as_deref(), &mut entry);
    let what = match parsed {
        Ok(w) => w,
        Err((code, field)) => {
            let closing = Closing::Refused(code.to_owned(), field.to_owned());
            write_audit(shared, &entry, &closing);
            send_closing(&stream, &closing, CLOSING_SHORT_TIMEOUT);
            return;
        }
    };

    let closing = dispatch_request(shared, &stream, uid, what, &mut entry);
    write_audit(shared, &entry, &closing);
    let close_timeout = match closing {
        Closing::Ended(_) => CLOSING_SHORT_TIMEOUT,
        _ => deadline
            .saturating_duration_since(Instant::now())
            .min(WRITE_STALL_TIMEOUT),
    };
    send_closing(&stream, &closing, close_timeout);
}

fn parse_service_request(
    line: Option<&[u8]>,
    entry: &mut AuditEntry,
) -> Result<ServiceWhat, Refusal> {
    let Some(line) = line else {
        return invalid("request");
    };
    let Ok(Value::Object(o)) = serde_json::from_slice::<Value>(line) else {
        return invalid("request");
    };
    if o.get("door").and_then(Value::as_u64) != Some(1) {
        return invalid("door");
    }
    let verb = match o.get("verb").and_then(Value::as_str) {
        Some("register_run") => "register_run",
        Some("revoke_run") => "revoke_run",
        Some("fn") => "fn",
        Some("read") => "read",
        Some("action") => "action",
        Some("deliver_run") => "deliver_run",
        _ => return invalid("verb"),
    };
    entry.verb = Some(verb);

    match verb {
        "register_run" => parse_register_run(&o, entry),
        "revoke_run" => parse_revoke_run(&o, entry),
        "fn" => parse_fn(&o, entry),
        "read" => parse_read(&o, entry),
        "action" => parse_action(&o, entry),
        "deliver_run" => parse_deliver_run(&o, entry),
        _ => invalid("verb"),
    }
}

fn allow_keys(o: &Map<String, Value>, allowed: &[&str]) -> Result<(), Refusal> {
    if o.keys().any(|k| !allowed.contains(&k.as_str())) {
        return invalid("request");
    }
    Ok(())
}

fn parse_run_key(o: &Map<String, Value>, required: bool) -> Result<Option<String>, Refusal> {
    match o.get("run") {
        None if !required => Ok(None),
        Some(Value::String(s)) if !s.is_empty() && s.len() <= 200 && !s.contains('\0') => {
            Ok(Some(s.clone()))
        }
        _ => invalid("run"),
    }
}

fn parse_role_opt(o: &Map<String, Value>) -> Result<Option<String>, Refusal> {
    match o.get("role") {
        None => Ok(None),
        Some(Value::String(s)) if name_ok(s) => Ok(Some(s.clone())),
        _ => invalid("role"),
    }
}

fn parse_agent_opt(o: &Map<String, Value>) -> Result<Option<String>, Refusal> {
    match o.get("agent") {
        None => Ok(None),
        Some(Value::String(s))
            if !s.is_empty()
                && s.len() <= AGENT_MAX
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:@/-".contains(&b)) =>
        {
            Ok(Some(s.clone()))
        }
        _ => invalid("agent"),
    }
}

fn parse_store_opt(o: &Map<String, Value>) -> Result<Option<String>, Refusal> {
    match o.get("store") {
        None => Ok(None),
        Some(Value::String(s)) if s.starts_with('/') && s.len() <= CWD_MAX && !s.contains('\0') => {
            Ok(Some(s.clone()))
        }
        _ => invalid("store"),
    }
}

fn parse_cap_opt(o: &Map<String, Value>) -> Result<Option<String>, Refusal> {
    match o.get("cap") {
        None => Ok(None),
        Some(Value::String(s))
            if !s.is_empty()
                && s.len() <= CAP_MAX
                && s.bytes().all(|b| (0x21..=0x7e).contains(&b)) =>
        {
            Ok(Some(s.clone()))
        }
        _ => invalid("cap"),
    }
}

fn parse_host_key(v: Option<&Value>) -> Result<String, Refusal> {
    match v.and_then(Value::as_str) {
        Some(s)
            if !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') =>
        {
            Ok(s.to_owned())
        }
        _ => invalid("host"),
    }
}

fn parse_cwd(v: Option<&Value>) -> Result<String, Refusal> {
    match v.and_then(Value::as_str) {
        Some(s) if s.starts_with('/') && s.len() <= CWD_MAX && !s.contains('\0') => {
            Ok(s.to_owned())
        }
        _ => invalid("cwd"),
    }
}

fn parse_register_run(
    o: &Map<String, Value>,
    entry: &mut AuditEntry,
) -> Result<ServiceWhat, Refusal> {
    allow_keys(o, &["door", "verb", "run", "role", "host", "cwd"])?;
    let Some(run) = parse_run_key(o, true)? else {
        return invalid("run");
    };
    entry.run = Some(run.clone());
    let Some(role) = o.get("role").and_then(Value::as_str).filter(|r| name_ok(r)) else {
        return invalid("role");
    };
    entry.role = Some(role.to_owned());
    let host = parse_host_key(o.get("host"))?;
    let cwd = parse_cwd(o.get("cwd"))?;
    Ok(ServiceWhat::RegisterRun {
        run,
        role: role.to_owned(),
        host,
        cwd,
    })
}

fn parse_revoke_run(
    o: &Map<String, Value>,
    entry: &mut AuditEntry,
) -> Result<ServiceWhat, Refusal> {
    allow_keys(o, &["door", "verb", "run"])?;
    let Some(run) = parse_run_key(o, true)? else {
        return invalid("run");
    };
    entry.run = Some(run.clone());
    Ok(ServiceWhat::RevokeRun { run })
}

fn parse_fn(o: &Map<String, Value>, entry: &mut AuditEntry) -> Result<ServiceWhat, Refusal> {
    allow_keys(
        o,
        &[
            "door", "verb", "name", "input", "role", "agent", "store", "run", "cap",
        ],
    )?;
    let Some(name) = o.get("name").and_then(Value::as_str).filter(|n| name_ok(n)) else {
        return invalid("name");
    };
    entry.name = Some(cut(name));
    let Some(input) = o.get("input").filter(|v| v.is_object()) else {
        return invalid("input");
    };
    let role = parse_role_opt(o)?;
    entry.role.clone_from(&role);
    let agent = parse_agent_opt(o)?;
    let store = parse_store_opt(o)?;
    let run = parse_run_key(o, false)?;
    entry.run.clone_from(&run);
    let cap = parse_cap_opt(o)?;
    Ok(ServiceWhat::Fn {
        name: name.to_owned(),
        input: input.clone(),
        role,
        agent,
        store,
        run,
        cap,
    })
}

fn parse_read(o: &Map<String, Value>, entry: &mut AuditEntry) -> Result<ServiceWhat, Refusal> {
    allow_keys(
        o,
        &[
            "door", "verb", "op", "input", "role", "agent", "store", "run", "cap",
        ],
    )?;
    let Some(op) = o
        .get("op")
        .and_then(Value::as_str)
        .and_then(|s| READ_OPS.iter().copied().find(|k| *k == s))
    else {
        return invalid("op");
    };
    entry.name = Some(op.to_owned());
    let Some(input) = o.get("input").filter(|v| v.is_object()) else {
        return invalid("input");
    };
    let role = parse_role_opt(o)?;
    entry.role.clone_from(&role);
    let agent = parse_agent_opt(o)?;
    let store = parse_store_opt(o)?;
    let run = parse_run_key(o, false)?;
    entry.run.clone_from(&run);
    let cap = parse_cap_opt(o)?;
    Ok(ServiceWhat::Read {
        op,
        input: input.clone(),
        role,
        agent,
        store,
        run,
        cap,
    })
}

fn parse_action(o: &Map<String, Value>, entry: &mut AuditEntry) -> Result<ServiceWhat, Refusal> {
    allow_keys(
        o,
        &[
            "door", "verb", "op", "input", "role", "agent", "store", "run", "cap",
        ],
    )?;
    let Some(op) = o
        .get("op")
        .and_then(Value::as_str)
        .and_then(|s| ACTION_OPS.iter().copied().find(|k| *k == s))
    else {
        return invalid("op");
    };
    entry.name = Some(op.to_owned());
    let Some(input) = o.get("input").filter(|v| v.is_object()) else {
        return invalid("input");
    };
    let role = parse_role_opt(o)?;
    entry.role.clone_from(&role);
    let agent = parse_agent_opt(o)?;
    let store = parse_store_opt(o)?;
    let run = parse_run_key(o, false)?;
    entry.run.clone_from(&run);
    let cap = parse_cap_opt(o)?;
    Ok(ServiceWhat::Action {
        op,
        input: input.clone(),
        role,
        agent,
        store,
        run,
        cap,
    })
}

fn parse_rule_name_opt(o: &Map<String, Value>) -> Result<Option<String>, Refusal> {
    match o.get("rule") {
        None => Ok(None),
        Some(Value::String(s))
            if !s.is_empty()
                && s.len() <= 128
                && !s.contains("..")
                && s.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'-' | b'_' | b'.' | b':' | b'/' | b'#')
                }) =>
        {
            Ok(Some(s.clone()))
        }
        _ => invalid("rule"),
    }
}

fn parse_deliver_run(
    o: &Map<String, Value>,
    entry: &mut AuditEntry,
) -> Result<ServiceWhat, Refusal> {
    allow_keys(o, &["door", "verb", "role", "run", "rule"])?;
    let role = parse_role_opt(o)?;
    entry.role.clone_from(&role);
    let run = parse_run_key(o, false)?;
    entry.run.clone_from(&run);
    let rule = parse_rule_name_opt(o)?;
    Ok(ServiceWhat::DeliverRun { role, rule })
}

fn dispatch_request(
    shared: &Arc<ServiceShared>,
    stream: &UnixStream,
    uid: u32,
    what: ServiceWhat,
    entry: &mut AuditEntry,
) -> Closing {
    match what {
        ServiceWhat::RegisterRun {
            run,
            role,
            host,
            cwd,
        } => {
            if uid != 0 {
                return Closing::Refused("not_admitted".to_owned(), "uid".to_owned());
            }
            handle_register_run(shared, stream, &run, &role, &host, &cwd)
        }
        ServiceWhat::RevokeRun { run } => {
            if uid != 0 {
                return Closing::Refused("not_admitted".to_owned(), "uid".to_owned());
            }
            handle_revoke_run(shared, stream, &run)
        }
        ServiceWhat::Fn {
            name,
            input,
            role,
            agent,
            store,
            run,
            cap,
        } => handle_ont_verb(
            shared,
            stream,
            uid,
            OntCall {
                args: vec!["fn".to_owned(), name],
                input,
                role,
                agent,
                store,
                run,
                cap,
                require_role: false,
            },
        ),
        ServiceWhat::Read {
            op,
            input,
            role,
            agent,
            store,
            run,
            cap,
        } => handle_ont_verb(
            shared,
            stream,
            uid,
            OntCall {
                args: vec![op.to_owned()],
                input,
                role,
                agent,
                store,
                run,
                cap,
                require_role: false,
            },
        ),
        ServiceWhat::Action {
            op,
            input,
            role,
            agent,
            store,
            run,
            cap,
        } => {
            let body_role = input.get("role").and_then(Value::as_str).map(str::to_owned);
            if let (Some(top), Some(body)) = (&role, &body_role)
                && top != body
            {
                return Closing::Refused("not_admitted".to_owned(), "role".to_owned());
            }
            let effective_role = role.or(body_role);
            if let Some(r) = &effective_role
                && !name_ok(r)
            {
                return Closing::Refused("invalid_request".to_owned(), "role".to_owned());
            }
            entry.role.clone_from(&effective_role);
            handle_ont_verb(
                shared,
                stream,
                uid,
                OntCall {
                    args: vec![
                        "action".to_owned(),
                        op.to_owned(),
                        "--client".to_owned(),
                        "ap".to_owned(),
                    ],
                    input,
                    role: effective_role,
                    agent,
                    store,
                    run,
                    cap,
                    require_role: true,
                },
            )
        }
        ServiceWhat::DeliverRun { role, rule } => {
            handle_deliver_run(shared, stream, uid, role, rule, entry)
        }
    }
}

struct OntCall {
    args: Vec<String>,
    input: Value,
    role: Option<String>,
    agent: Option<String>,
    store: Option<String>,
    run: Option<String>,
    cap: Option<String>,
    require_role: bool,
}

fn check_store_match(configured: &Path, requested: Option<&str>) -> Result<(), Refusal> {
    let Some(req) = requested else {
        return Ok(());
    };
    let req_canon = fs::canonicalize(req).unwrap_or_else(|_| PathBuf::from(req));
    let cfg_canon = fs::canonicalize(configured).unwrap_or_else(|_| configured.to_path_buf());
    if req_canon != cfg_canon {
        return not_admitted("store");
    }
    Ok(())
}

/// Re-read `<store_dir>/roles.json` on every call with no caching (`specs/ap/roles.md` R9,
/// engine `specs/ont/action.md` R113).
fn admit_uid_role(
    store_dir: &Path,
    uid: u32,
    claimed_role: Option<&str>,
    require_role: bool,
) -> Result<(), Refusal> {
    if uid == 0 || uid == u32::MAX {
        return not_admitted("uid");
    }
    let roles =
        read_roles_file(&store_dir.join("roles.json")).map_err(|()| ("not_admitted", "uid"))?;
    let principal = format!("uid:{uid}");
    let Some(allowed) = roles.get(&principal) else {
        return not_admitted("uid");
    };
    if allowed.is_empty() {
        return not_admitted("uid");
    }
    match claimed_role {
        Some(role) => {
            if !allowed.contains(role) {
                return not_admitted("role");
            }
        }
        None if require_role => return not_admitted("role"),
        None => {}
    }
    Ok(())
}

fn read_roles_file(path: &Path) -> Result<BTreeMap<String, BTreeSet<String>>, ()> {
    use rustix::fs::{FileType, Mode, OFlags};
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| ())?;
    let st = rustix::fs::fstat(&fd).map_err(|_| ())?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(());
    }
    let self_uid = rustix::process::getuid().as_raw();
    if st.st_uid != 0 && st.st_uid != self_uid {
        return Err(());
    }
    if (st.st_mode & 0o022) != 0 {
        return Err(());
    }
    let file = File::from(fd);
    let mut bytes = Vec::new();
    file.take(ROLES_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() > ROLES_MAX_BYTES {
        return Err(());
    }
    let Value::Object(root) = serde_json::from_slice(&bytes).map_err(|_| ())? else {
        return Err(());
    };
    if root.len() != 1 {
        return Err(());
    }
    let Some(Value::Object(principals)) = root.get("principals") else {
        return Err(());
    };
    let mut out = BTreeMap::new();
    for (principal, list) in principals {
        let Some(arr) = list.as_array() else {
            return Err(());
        };
        let mut set = BTreeSet::new();
        for item in arr {
            let Some(role) = item.as_str().filter(|r| name_ok(r)) else {
                return Err(());
            };
            if !set.insert(role.to_owned()) {
                return Err(());
            }
        }
        out.insert(principal.clone(), set);
    }
    Ok(out)
}

fn handle_ont_verb(
    shared: &Arc<ServiceShared>,
    stream: &UnixStream,
    uid: u32,
    call: OntCall,
) -> Closing {
    if let Err((code, field)) = admit_uid_role(
        &shared.cfg.store_dir,
        uid,
        call.role.as_deref(),
        call.require_role,
    ) {
        return Closing::Refused(code.to_owned(), field.to_owned());
    }
    if let Err((code, field)) = check_store_match(&shared.cfg.store_dir, call.store.as_deref()) {
        return Closing::Refused(code.to_owned(), field.to_owned());
    }
    if let Some(cap) = &call.cap {
        let Some(run) = &call.run else {
            return Closing::Refused("not_admitted".to_owned(), "capability".to_owned());
        };
        if !verify_run_capability(shared, run, cap) {
            return Closing::Refused("not_admitted".to_owned(), "capability".to_owned());
        }
    }
    let agent = call.agent.unwrap_or_else(|| format!("uid-{uid}"));
    call_ont_with_assertion(
        shared,
        stream,
        uid,
        &call.args,
        &call.input,
        call.role.as_deref(),
        &agent,
    )
}

fn check_deliver_rule_scope(shared: &Arc<ServiceShared>, uid: u32, req_rule: Option<&str>) -> bool {
    use rustix::fs::{FileType, Mode, OFlags};
    let Ok(fd) = rustix::fs::open(
        &shared.cfg.rules_path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return false;
    };
    let Ok(st) = rustix::fs::fstat(&fd) else {
        return false;
    };
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return false;
    }
    let self_uid = rustix::process::getuid().as_raw();
    if st.st_uid != 0 && st.st_uid != self_uid {
        return false;
    }
    if (st.st_mode & 0o022) != 0 {
        return false;
    }
    let mut bytes = Vec::new();
    if File::from(fd)
        .take(RULES_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > RULES_MAX_BYTES
    {
        return false;
    }
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(rules) = root.get("rules").and_then(Value::as_array) else {
        return false;
    };
    let matched = match req_rule {
        Some(name) => rules
            .iter()
            .find(|r| r.get("name").and_then(Value::as_str) == Some(name)),
        None => rules.iter().find(|r| {
            r.get("effect_action").and_then(Value::as_str) == Some("deliver:run")
                && r.get("enabled").and_then(Value::as_bool) == Some(true)
        }),
    };
    let Some(rule) = matched else {
        return false;
    };
    if rule.get("enabled").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    if rule.get("effect_action").and_then(Value::as_str) != Some("deliver:run") {
        return false;
    }
    if let Some(scope) = rule.get("scope").filter(|v| !v.is_null()) {
        let Some(arr) = scope.as_array() else {
            return false;
        };
        if !arr.iter().any(|item| item.as_str() == Some("deliver:run")) {
            return false;
        }
    }
    if let Some(expiry) = rule.get("expiry").filter(|v| !v.is_null()) {
        let Some(exp_secs) = expiry.as_str().and_then(crate::run::parse_rfc3339) else {
            return false;
        };
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        if exp_secs <= now_secs {
            return false;
        }
    }
    ont_search_has_pending_merge(shared, uid)
}

fn ont_search_has_pending_merge(shared: &Arc<ServiceShared>, uid: u32) -> bool {
    let Ok((read_end, write_end)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
    else {
        return false;
    };
    let fd_num = read_end.as_raw_fd();
    if fd_num < 3 {
        return false;
    }
    let payload = format!("{{\"principal\":\"uid:{uid}\"}}\n");
    let mut writer = File::from(write_end);
    if writer.write_all(payload.as_bytes()).is_err() {
        return false;
    }
    drop(writer);

    let mut cmd = Command::new("ont");
    cmd.args([
        "search",
        "--store",
        &shared.cfg.store_dir.to_string_lossy(),
        "--door-assertion-fd",
        &fd_num.to_string(),
    ]);
    cmd.env_clear();
    for (k, v) in &shared.env_vars {
        cmd.env(k, v);
    }
    cmd.env("ONT_ROLE", DELIVER_RULE_ROLE)
        .env("ONT_AGENT", "ap-door-scope")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);

    let query = json!({
        "object_type": "merge",
        "where": {
            "all": [
                {"eq": ["status", "closed"]},
                {"eq": ["outcome", "landed"]},
                {"unresolved": "installed_at"}
            ]
        },
        "limit": 1
    });
    let mut body = query.to_string().into_bytes();
    body.push(b'\n');

    let spawned = {
        let _launching = crate::host::LAUNCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if rustix::io::fcntl_setfd(&read_end, rustix::io::FdFlags::empty()).is_err() {
            return false;
        }
        let _guard = std::mem::DropGuard::new(&read_end, |fd| {
            let _ = rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC);
        });
        cmd.spawn()
    };
    drop(read_end);

    let Ok(mut child) = spawned else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&body);
    }
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return false;
    };
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .take(SCOPE_PROBE_MAX_BYTES as u64 + 1)
            .read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + SCOPE_PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                super::kill_group(child.id());
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let Ok(out) = reader.join() else {
        return false;
    };
    if !status.is_some_and(|st| st.success()) || out.len() > SCOPE_PROBE_MAX_BYTES {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&out) else {
        return false;
    };
    v["status"] == "ok"
        && v["result"]["basis"]["qualified"] == true
        && v["result"]["objects"]
            .as_array()
            .is_some_and(|objs| !objs.is_empty())
}

fn handle_deliver_run(
    shared: &Arc<ServiceShared>,
    stream: &UnixStream,
    uid: u32,
    role: Option<String>,
    rule: Option<String>,
    entry: &mut AuditEntry,
) -> Closing {
    if let Err((code, field)) = admit_uid_role(&shared.cfg.store_dir, uid, role.as_deref(), true) {
        return Closing::Refused(code.to_owned(), field.to_owned());
    }
    if role.as_deref() != Some(DELIVER_RULE_ROLE) {
        return Closing::Refused("not_admitted".to_owned(), "role".to_owned());
    }
    if !check_deliver_rule_scope(shared, uid, rule.as_deref()) {
        return Closing::Refused("not_admitted".to_owned(), "rule_scope".to_owned());
    }
    entry.name = Some(DELIVER_SERVICE.to_owned());
    let mut cmd = Command::new("systemctl");
    cmd.args(["start", "--no-block", DELIVER_SERVICE])
        .env_clear();
    for (k, v) in &shared.env_vars {
        cmd.env(k, v);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0);
    let req = make_req();
    let deadline = Instant::now() + Duration::from_millis(DELIVER_CALL_MS);
    let closing = run_child_streaming(stream, &req, cmd, None, deadline, None);
    if matches!(closing, Closing::Exit(0))
        && let Ok(mut s) = stream.try_clone()
    {
        let body = json!({"status": "ok", "service": DELIVER_SERVICE}).to_string() + "\n";
        let _ = send_frame(&mut s, TAG_OUT, body.as_bytes());
    }
    closing
}

fn make_req() -> Arc<Req> {
    Arc::new(Req {
        state: Mutex::new((None, vec![])),
        stream: None,
        line: Mutex::new(super::Line {
            at: SystemTime::now(),
            arrival: Instant::now(),
            verb: None,
            name: None,
            why: None,
            host: None,
        }),
        logged: AtomicBool::new(false),
        answered: AtomicBool::new(false),
    })
}

/// Spawn `ont` with an inherited anonymous pipe carrying `{"principal":"uid:<uid>"}\n` over
/// `--door-assertion-fd <n>`. The write end is closed before spawn so non-blocking reads in `ont`
/// receive the complete line and EOF without blocking (PR #836 contract).
fn call_ont_with_assertion(
    shared: &Arc<ServiceShared>,
    stream: &UnixStream,
    uid: u32,
    args: &[String],
    input: &Value,
    role: Option<&str>,
    agent: &str,
) -> Closing {
    let Ok((read_end, write_end)) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
    else {
        return Closing::Exit(127);
    };
    let fd_num = read_end.as_raw_fd();
    if fd_num < 3 {
        return Closing::Exit(127);
    }
    let payload = format!("{{\"principal\":\"uid:{uid}\"}}\n");
    let mut writer = File::from(write_end);
    if writer.write_all(payload.as_bytes()).is_err() {
        return Closing::Exit(127);
    }
    drop(writer);

    let mut cmd = Command::new("ont");
    cmd.args(args)
        .args(["--store", &shared.cfg.store_dir.to_string_lossy()])
        .args(["--door-assertion-fd", &fd_num.to_string()]);
    cmd.env_clear();
    for (k, v) in &shared.env_vars {
        cmd.env(k, v);
    }
    if let Some(r) = role {
        cmd.env("ONT_ROLE", r);
    }
    cmd.env("ONT_AGENT", agent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let mut body = input.to_string().into_bytes();
    body.push(b'\n');
    let req = make_req();
    let deadline = Instant::now() + SERVICE_BOUND;
    run_child_streaming(stream, &req, cmd, Some(body), deadline, Some(read_end))
}

fn run_child_streaming(
    stream: &UnixStream,
    req: &Arc<Req>,
    mut cmd: Command,
    stdin_body: Option<Vec<u8>>,
    deadline: Instant,
    inherit_fd: Option<OwnedFd>,
) -> Closing {
    let done = Arc::new(AtomicBool::new(false));
    if let Ok(mut watch_stream) = stream.try_clone() {
        let (req_w, done_w) = (req.clone(), done.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            loop {
                match watch_stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if !done_w.load(Ordering::SeqCst) {
                req_w.end("client_gone");
            }
        });
    }

    let spawned = {
        let _launching = crate::host::LAUNCH
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _inherit = match inherit_fd.as_ref() {
            Some(fd) => {
                if rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::empty()).is_err() {
                    done.store(true, Ordering::SeqCst);
                    return Closing::Exit(127);
                }
                Some(std::mem::DropGuard::new(fd, |fd| {
                    let _ = rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC);
                }))
            }
            None => None,
        };
        cmd.spawn()
    };
    drop(inherit_fd);

    let Ok(mut child) = spawned else {
        done.store(true, Ordering::SeqCst);
        return Closing::Exit(127);
    };
    let pid = child.id();
    req.started(pid);

    if let (Some(body), Some(mut stdin)) = (stdin_body, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = stdin.write_all(&body);
        });
    }

    let out_stream = Arc::new(Mutex::new(stream.try_clone().ok()));
    let (tx, rx) = mpsc::channel();
    let mut relays = 0usize;
    let pipes: [(Option<Box<dyn Read + Send>>, u8); 2] = [
        (child.stdout.take().map(|p| Box::new(p) as _), TAG_OUT),
        (child.stderr.take().map(|p| Box::new(p) as _), TAG_ERR),
    ];
    for (pipe, tag) in pipes {
        let Some(mut pipe) = pipe else {
            continue;
        };
        relays += 1;
        let (out_stream, req_r, tx) = (out_stream.clone(), req.clone(), tx.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut total = 0usize;
            loop {
                let n = match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let keep = n.min(SERVICE_STREAM_MAX - total);
                if keep > 0 {
                    let mut guard = lock(&out_stream);
                    if req_r.ended().is_some() {
                        *guard = None;
                        break;
                    }
                    if let Some(s) = guard.as_mut() {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            *guard = None;
                            drop(guard);
                            req_r.end("bound");
                            break;
                        }
                        let _ = s.set_write_timeout(Some(left.min(WRITE_STALL_TIMEOUT)));
                        match send_frame(s, tag, &buf[..keep]) {
                            Ok(()) => {}
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    ErrorKind::WouldBlock | ErrorKind::TimedOut
                                ) =>
                            {
                                *guard = None;
                                drop(guard);
                                req_r.end("bound");
                                break;
                            }
                            Err(_) => {
                                *guard = None;
                                drop(guard);
                                req_r.end("client_gone");
                                break;
                            }
                        }
                    }
                    total += keep;
                }
                if keep < n {
                    req_r.end("bound");
                    break;
                }
            }
            let _ = tx.send(());
        });
    }

    let status = loop {
        if let Some(reason) = req.ended() {
            let _ = child.kill();
            let _ = child.wait();
            for _ in 0..relays {
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
            req.finished(pid);
            done.store(true, Ordering::SeqCst);
            return Closing::Ended(reason.to_owned());
        }
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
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
    done.store(true, Ordering::SeqCst);
    if let Some(reason) = req.ended() {
        return Closing::Ended(reason.to_owned());
    }
    Closing::Exit(status.map_or(1, check::code))
}

fn mint_capability_hex() -> std::io::Result<String> {
    let mut buf = [0u8; CAPABILITY_BYTES];
    let mut filled = 0usize;
    while filled < buf.len() {
        match rustix::rand::getrandom(&mut buf[filled..], rustix::rand::GetRandomFlags::empty()) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "getrandom returned 0",
                ));
            }
            Ok(n) => filled += n,
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(std::io::Error::from_raw_os_error(e.raw_os_error())),
        }
    }
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn load_caps_map(state_dir: &Path) -> Result<Map<String, Value>, ()> {
    use rustix::fs::{FileType, Mode, OFlags};
    let path = state_dir.join(CAPS_FILE);
    let fd = match rustix::fs::open(
        &path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(Map::new()),
        Err(_) => return Err(()),
    };
    let st = rustix::fs::fstat(&fd).map_err(|_| ())?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
        return Err(());
    }
    let mut bytes = Vec::new();
    File::from(fd).read_to_end(&mut bytes).map_err(|_| ())?;
    let Ok(Value::Object(mut root)) = serde_json::from_slice::<Value>(&bytes) else {
        return Err(());
    };
    match root.remove("runs") {
        Some(Value::Object(runs)) => Ok(runs),
        None => Ok(Map::new()),
        Some(_) => Err(()),
    }
}

fn save_caps_map(state_dir: &Path, runs: &Map<String, Value>) -> std::io::Result<()> {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    ensure_state_dir(state_dir)?;
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let tmp = state_dir.join(format!(".{CAPS_FILE}.tmp.{}.{seq}", std::process::id()));
    let target = state_dir.join(CAPS_FILE);
    let payload = json!({ "runs": runs }).to_string() + "\n";
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let write_res = file
        .write_all(payload.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn handle_register_run(
    shared: &Arc<ServiceShared>,
    stream: &UnixStream,
    run: &str,
    role: &str,
    host: &str,
    cwd: &str,
) -> Closing {
    let Ok(raw_cap) = mint_capability_hex() else {
        return Closing::Exit(1);
    };
    let cap_sha256 = crate::host::digest(raw_cap.as_bytes());
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    {
        let _guard = lock(&shared.caps_lock);
        let Ok(mut runs) = load_caps_map(&shared.cfg.state_dir) else {
            return Closing::Exit(1);
        };
        if runs.contains_key(run) {
            return Closing::Refused("not_admitted".to_owned(), "run".to_owned());
        }
        runs.insert(
            run.to_owned(),
            json!({
                "cap_sha256": cap_sha256,
                "role": role,
                "host": host,
                "cwd": cwd,
                "registered_at": now_secs,
            }),
        );
        if save_caps_map(&shared.cfg.state_dir, &runs).is_err() {
            return Closing::Exit(1);
        }
    }
    if let Ok(mut s) = stream.try_clone() {
        let body = json!({"status": "ok", "run": run, "capability": raw_cap}).to_string() + "\n";
        let _ = send_frame(&mut s, TAG_OUT, body.as_bytes());
    }
    Closing::Exit(0)
}

fn handle_revoke_run(shared: &Arc<ServiceShared>, stream: &UnixStream, run: &str) -> Closing {
    let revoked = {
        let _guard = lock(&shared.caps_lock);
        let Ok(mut runs) = load_caps_map(&shared.cfg.state_dir) else {
            return Closing::Exit(1);
        };
        let existed = runs.remove(run).is_some();
        if existed && save_caps_map(&shared.cfg.state_dir, &runs).is_err() {
            return Closing::Exit(1);
        }
        existed
    };
    if let Ok(mut s) = stream.try_clone() {
        let body = json!({"status": "ok", "run": run, "revoked": revoked}).to_string() + "\n";
        let _ = send_frame(&mut s, TAG_OUT, body.as_bytes());
    }
    Closing::Exit(0)
}

fn verify_run_capability(shared: &Arc<ServiceShared>, run: &str, raw_cap: &str) -> bool {
    let _guard = lock(&shared.caps_lock);
    let Ok(runs) = load_caps_map(&shared.cfg.state_dir) else {
        return false;
    };
    let Some(stored_hash) = runs
        .get(run)
        .and_then(|v| v.get("cap_sha256"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    let candidate_hash = crate::host::digest(raw_cap.as_bytes());
    eq_hex_ct(stored_hash, &candidate_hash)
}

fn eq_hex_ct(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_audit(shared: &Arc<ServiceShared>, entry: &AuditEntry, closing: &Closing) {
    use rustix::fs::{FileType, Mode, OFlags};
    let (exit, reason) = match closing {
        Closing::Exit(n) => (json!(n), Value::Null),
        Closing::Owed(_) => (json!(0), Value::Null),
        Closing::Here(r) | Closing::Ended(r) => (Value::Null, json!(r)),
        Closing::Refused(code, _) => (Value::Null, json!(code)),
    };
    let line = json!({
        "at": stamp(entry.at),
        "uid": entry.uid,
        "role": entry.role,
        "verb": entry.verb,
        "name": entry.name,
        "run": entry.run,
        "exit": exit,
        "reason": reason,
    });
    let _guard = lock(&shared.log_lock);
    let Ok(fd) = rustix::fs::open(
        &shared.cfg.log_path,
        OFlags::WRONLY
            | OFlags::APPEND
            | OFlags::CREATE
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    ) else {
        return;
    };
    let Ok(st) = rustix::fs::fstat(&fd) else {
        return;
    };
    let self_uid = rustix::process::getuid().as_raw();
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || (st.st_uid != 0 && st.st_uid != self_uid)
        || (st.st_mode & 0o077) != 0
    {
        return;
    }
    let mut file = File::from(fd);
    let _ = file.write_all(format!("{line}\n").as_bytes());
}

/// Client helper used by `crates/ap/src/store.rs` to route non-root store calls through the door
/// service socket (`specs/ap/door.md` R11).
pub fn call_service(socket_path: &Path, request: &Value, ms: u64) -> Result<Reply, Failure> {
    let timeout = Duration::from_millis(ms.max(CLIENT_MIN_MS));
    let mut stream =
        super::connect(socket_path).map_err(|_| error("no_door", "AP_DOOR_SERVICE"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut line = request.to_string().into_bytes();
    line.push(b'\n');
    if let Err(e) = stream.write_all(&line)
        && !matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset)
    {
        return Err(error("no_door", "AP_DOOR_SERVICE"));
    }
    let mut out = Vec::new();
    let mut err = Vec::new();
    let ended = loop {
        let mut head = [0u8; 5];
        if stream.read_exact(&mut head).is_err() {
            break None;
        }
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if len > super::FRAME_MAX {
            break None;
        }
        let mut bytes = vec![0u8; len];
        if stream.read_exact(&mut bytes).is_err() {
            break None;
        }
        match head[0] {
            TAG_OUT => out.extend_from_slice(&bytes),
            TAG_ERR => err.extend_from_slice(&bytes),
            TAG_END => {
                let v: Value = match serde_json::from_slice(&bytes) {
                    Ok(v) => v,
                    Err(_) => break None,
                };
                break Closing::of(&v);
            }
            _ => break None,
        }
    };
    match ended {
        Some(Closing::Exit(n)) => Ok(Reply {
            success: n == 0,
            exit: Some(n),
            bytes: if out.is_empty() { err } else { out.clone() },
            stdout: out,
        }),
        Some(Closing::Refused(code, field)) => {
            let static_code = match code.as_str() {
                "not_admitted" => "not_admitted",
                "busy" => "busy",
                "invalid_request" => "invalid_request",
                _ => "store_refused",
            };
            Err(fail(static_code, &field, json!({"code": code})))
        }
        Some(Closing::Ended(reason)) => Err(fail("no_door", "AP_DOOR_SERVICE", json!(reason))),
        _ => Err(error("no_door", "AP_DOOR_SERVICE")),
    }
}
