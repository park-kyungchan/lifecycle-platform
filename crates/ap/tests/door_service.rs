//! Integration tests for `ap door serve` and non-root `store.rs` routing
//! (`specs/ap/door.md` R11, R13).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    os::unix::{
        fs::{OpenOptionsExt, PermissionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const AP: &str = env!("CARGO_BIN_EXE_ap");
const NOBODY_UID: u32 = 65_534;
const NOBODY_GID: u32 = 65_534;
const TAG_OUT: u8 = 1;
const TAG_ERR: u8 = 2;
const TAG_END: u8 = 3;
/// The variable that names the file of the skips of `./check` (`specs/ap/check.md` R22).
const CHECK_SKIPS: &str = "CHECK_SKIPS";

/// Records a skipped test's declared row id (`ci/skips.json`) when `var` is set and non-empty.
fn skipped(var: &str, id: &str) {
    let Some(path) = std::env::var_os(var).filter(|p| !p.is_empty()) else {
        return;
    };
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .expect(var);
    writeln!(file, "{id}").expect(var);
}

/// The root cases run clients as nobody, so uid 0 is not enough: a user
/// namespace that maps uid 0 alone (the PC check sandbox) cannot switch.
fn is_root() -> bool {
    rustix::process::geteuid().as_raw() == 0
        && std::fs::read_to_string("/proc/self/uid_map").is_ok_and(|m| maps_id(&m, NOBODY_UID))
}

/// Whether a `/proc/<pid>/uid_map` text maps `id` inside the namespace.
fn maps_id(map: &str, id: u32) -> bool {
    map.lines().any(|line| {
        let mut fields = line.split_whitespace().map(str::parse::<u64>);
        matches!(
            (fields.next(), fields.next(), fields.next()),
            (Some(Ok(first)), Some(Ok(_)), Some(Ok(count)))
                if (first..first + count).contains(&u64::from(id))
        )
    })
}

#[test]
fn a_namespace_that_maps_uid_zero_alone_does_not_map_nobody() {
    assert!(!maps_id("         0       1000          1\n", 65534));
    assert!(maps_id("         0          0 4294967295\n", 65534));
    assert!(maps_id("0 100000 1\n65534 165534 1\n", 65534));
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct TempEnv {
    root: PathBuf,
    sock: PathBuf,
    state_dir: PathBuf,
    store_dir: PathBuf,
    bin_dir: PathBuf,
    log_path: PathBuf,
    rules_path: PathBuf,
    merge_flag: PathBuf,
    calls_log: PathBuf,
    systemctl_log: PathBuf,
    sleep_file: PathBuf,
}

impl TempEnv {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ap-door-svc-{name}-{}-{ns}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let sock_dir = root.join("run");
        let state_dir = root.join("state");
        let store_dir = root.join("store");
        let bin_dir = root.join("bin");
        for (dir, mode) in [
            (&root, 0o755),
            (&sock_dir, 0o755),
            (&state_dir, 0o700),
            (&store_dir, 0o755),
            (&bin_dir, 0o755),
        ] {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
        }
        let sock = sock_dir.join("door.sock");
        let log_path = root.join("door-service.jsonl");
        let rules_path = root.join("orchestrate-rules.json");
        let merge_flag = root.join("pending-merge");
        let calls_log = root.join("ont-calls.jsonl");
        let systemctl_log = root.join("systemctl-calls.jsonl");
        let sleep_file = root.join("ont-sleep");
        let env = Self {
            root,
            sock,
            state_dir,
            store_dir,
            bin_dir,
            log_path,
            rules_path,
            merge_flag,
            calls_log,
            systemctl_log,
            sleep_file,
        };
        env.install_stubs();
        env
    }

    fn install_stubs(&self) {
        let ont_script = format!(
            r#"#!/usr/bin/env python3
import json, os, stat, sys, time

argv = sys.argv[1:]
fd = None
if "--door-assertion-fd" in argv:
    i = argv.index("--door-assertion-fd")
    fd_str = argv[i + 1]
    fd = int(fd_str)
    if fd < 3:
        sys.stderr.write(json.dumps({{"status": "refused", "code": "bad_fd"}}) + "\n")
        sys.exit(2)
    target = os.readlink(f"/proc/self/fd/{{fd}}")
    st = os.fstat(fd)
    if not target.startswith("pipe:[") or not stat.S_ISFIFO(st.st_mode):
        sys.stderr.write(json.dumps({{"status": "refused", "code": "not_pipe", "target": target}}) + "\n")
        sys.exit(2)
    os.set_blocking(fd, False)
    chunks = []
    while True:
        chunk = os.read(fd, 512)
        if not chunk:
            break
        chunks.append(chunk)
    assertion = json.loads(b"".join(chunks).decode("utf-8"))
else:
    assertion = None

sleep_path = {sleep_path:?}
if os.path.exists(sleep_path):
    secs = float(open(sleep_path).read().strip())
    time.sleep(secs)

body_raw = sys.stdin.read()
body = json.loads(body_raw) if body_raw.strip() else {{}}
rec = {{
    "argv": argv,
    "env_keys": sorted(os.environ.keys()),
    "env": {{k: os.environ[k] for k in ("ONT_ROLE", "ONT_AGENT") if k in os.environ}},
    "assertion": assertion,
    "body": body,
}}
with open({calls_log:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps(rec) + "\n")

if argv and argv[0] == "fn":
    name = argv[1]
    if "flood_bytes" in body:
        remaining = int(body["flood_bytes"])
        chunk = b"x" * 8192
        while remaining > 0:
            n = min(len(chunk), remaining)
            sys.stdout.buffer.write(chunk[:n])
            sys.stdout.buffer.flush()
            remaining -= n
        sys.exit(0)
    if name == "sql_work_brief":
        ans = {{"brief": "stub-ok", "principal": assertion["principal"] if assertion else None}}
    elif name == "sql_next_units":
        ans = {{"units": []}}
    elif name == "sql_route_model":
        ans = {{"model": "stub"}}
    elif name == "sql_write_set_overlap":
        ans = {{"overlaps": []}}
    else:
        ans = {{"echo": body, "assertion": assertion}}
    sys.stdout.write(json.dumps({{
        "function": name,
        "domain": "work",
        "answer": ans,
        "elapsed_ms": 1,
    }}) + "\n")
elif argv and argv[0] == "get":
    sys.stdout.write(json.dumps({{
        "status": "ok",
        "now": 1795000000,
        "schema": {{"work": {{"version": 51}}}},
        "result": {{
            "object": None,
            "assertion": assertion,
            "observations": [],
        }},
    }}) + "\n")
elif argv and argv[0] == "action":
    sys.stdout.write(json.dumps({{
        "status": "ok",
        "now": 1795000000,
        "schema": {{"work": {{"version": 51}}}},
        "result": {{
            "outcome": "applied" if argv[1] == "apply" else "valid",
            "valid": True,
            "assertion": assertion,
            "edits": [],
        }},
    }}) + "\n")
elif argv and argv[0] == "search":
    objs = [{{"id": {{"object_type": "merge", "native_key": "m-pending"}}}}] if (os.path.exists({merge_flag:?}) and body.get("object_type") == "merge") else []
    sys.stdout.write(json.dumps({{
        "status": "ok",
        "now": 1795000000,
        "schema": {{"work": {{"version": 53}}}},
        "result": {{"assertion": assertion, "op": "search", "basis": {{"qualified": True}}, "objects": objs}},
    }}) + "\n")
else:
    sys.stdout.write(json.dumps({{
        "status": "ok",
        "now": 1795000000,
        "schema": {{"work": {{"version": 53}}}},
        "result": {{"assertion": assertion, "op": argv[0] if argv else None}},
    }}) + "\n")
"#,
            sleep_path = self.sleep_file.to_string_lossy(),
            calls_log = self.calls_log.to_string_lossy(),
            merge_flag = self.merge_flag.to_string_lossy(),
        );
        let ont_path = self.bin_dir.join("ont");
        fs::write(&ont_path, ont_script).unwrap();
        fs::set_permissions(&ont_path, fs::Permissions::from_mode(0o755)).unwrap();

        let sysctl_script = format!(
            r#"#!/usr/bin/env python3
import json, sys
with open({systemctl_log:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
if len(sys.argv) > 1 and sys.argv[1] == "show":
    sys.stdout.write("ActiveState=inactive\nExecMainStatus=0\n")
else:
    sys.stdout.write("queued\n")
"#,
            systemctl_log = self.systemctl_log.to_string_lossy(),
        );
        let sysctl_path = self.bin_dir.join("systemctl");
        fs::write(&sysctl_path, sysctl_script).unwrap();
        fs::set_permissions(&sysctl_path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn write_roles(&self, principals: Value, mode: u32) {
        let path = self.store_dir.join("roles.json");
        let tmp = self.store_dir.join(".roles.json.tmp");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)
            .unwrap();
        f.write_all(json!({ "principals": principals }).to_string().as_bytes())
            .unwrap();
        f.sync_all().unwrap();
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).unwrap();
        fs::rename(&tmp, &path).unwrap();
    }

    fn write_rules(&self, doc: Value, mode: u32) {
        let tmp = self.root.join(".orchestrate-rules.json.tmp");
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)
            .unwrap();
        f.write_all(doc.to_string().as_bytes()).unwrap();
        f.sync_all().unwrap();
        drop(f);
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode)).unwrap();
        fs::rename(&tmp, &self.rules_path).unwrap();
    }

    fn start_daemon(&self) -> DaemonGuard {
        let _ = fs::remove_file(&self.sock);
        let stderr_path = self.root.join("daemon.stderr");
        let stderr_file = fs::File::create(&stderr_path).unwrap();
        let path_env = format!(
            "{}:/usr/local/bin:/usr/bin:/bin",
            self.bin_dir.to_string_lossy()
        );
        let child = Command::new(AP)
            .args([
                "door",
                "serve",
                "--socket",
                self.sock.to_str().unwrap(),
                "--state-dir",
                self.state_dir.to_str().unwrap(),
                "--store-dir",
                self.store_dir.to_str().unwrap(),
                "--log",
                self.log_path.to_str().unwrap(),
                "--rules",
                self.rules_path.to_str().unwrap(),
            ])
            .env_clear()
            .env("PATH", path_env)
            .env("HOME", "/root")
            .env("LANG", "C.UTF-8")
            .env("SECRET_DOOR_ENV", "must-not-leak")
            .env("AP_DOOR", "/must/not/leak")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .unwrap();
        let mut guard = DaemonGuard { child };
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = guard.child.try_wait().unwrap() {
                let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!(
                    "ap door serve exited early ({status}) before socket appeared at {:?}: {stderr}",
                    self.sock
                );
            }
            if self.sock.exists() {
                return guard;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
        panic!(
            "ap door serve socket did not appear at {:?}: {stderr}",
            self.sock
        );
    }

    fn read_jsonl(path: &Path) -> Vec<Value> {
        let Ok(text) = fs::read_to_string(path) else {
            return vec![];
        };
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn send_as_root(&self, raw_line: &str) -> (Vec<u8>, Vec<u8>, Value) {
        send_unix(&self.sock, raw_line)
    }

    fn send_as_nobody(&self, raw_line: &str) -> (Vec<u8>, Vec<u8>, Value) {
        let client_py = r#"
import json, socket, struct, sys

sock_path, payload = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(15)
s.connect(sock_path)
try:
    s.sendall((payload + "\n").encode("utf-8"))
except (BrokenPipeError, ConnectionResetError):
    pass
out, err, end = bytearray(), bytearray(), None
while True:
    head = b""
    while len(head) < 5:
        chunk = s.recv(5 - len(head))
        if not chunk:
            raise RuntimeError("eof before closing frame")
        head += chunk
    tag = head[0]
    length = struct.unpack(">I", head[1:5])[0]
    body = bytearray()
    while len(body) < length:
        chunk = s.recv(length - len(body))
        if not chunk:
            raise RuntimeError("eof inside frame")
        body += chunk
    if tag == 1:
        out.extend(body)
    elif tag == 2:
        err.extend(body)
    elif tag == 3:
        end = json.loads(body.decode("utf-8"))
        break
    else:
        raise RuntimeError(f"bad tag {tag}")
s.close()
sys.stdout.write(json.dumps({
    "out": out.decode("utf-8", "replace"),
    "err": err.decode("utf-8", "replace"),
    "end": end,
}) + "\n")
"#;
        let output = Command::new("setpriv")
            .args([
                &format!("--reuid={NOBODY_UID}"),
                &format!("--regid={NOBODY_GID}"),
                "--clear-groups",
                "python3",
                "-I",
                "-c",
                client_py,
                self.sock.to_str().unwrap(),
                raw_line,
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "nobody client failed: status={:?} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
        (
            parsed["out"].as_str().unwrap().as_bytes().to_vec(),
            parsed["err"].as_str().unwrap().as_bytes().to_vec(),
            parsed["end"].clone(),
        )
    }

    fn run_ap_as_nobody(&self, args: &[&str], path_env: &str) -> Output {
        let ap_copy = self.bin_dir.join("ap");
        fs::copy(AP, &ap_copy).unwrap();
        fs::set_permissions(&ap_copy, fs::Permissions::from_mode(0o755)).unwrap();
        Command::new("setpriv")
            .args([
                &format!("--reuid={NOBODY_UID}"),
                &format!("--regid={NOBODY_GID}"),
                "--clear-groups",
                "env",
                &format!("AP_DOOR_SERVICE={}", self.sock.to_string_lossy()),
                &format!("PATH={path_env}"),
                "ONT_AGENT=ap-client-test",
                ap_copy.to_str().unwrap(),
            ])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct DaemonGuard {
    child: Child,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn send_unix(sock: &Path, raw_line: &str) -> (Vec<u8>, Vec<u8>, Value) {
    let mut s = UnixStream::connect(sock).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(15))).unwrap();
    s.write_all(raw_line.as_bytes()).unwrap();
    s.write_all(b"\n").unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let end = loop {
        let mut head = [0u8; 5];
        s.read_exact(&mut head).unwrap();
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        let mut body = vec![0u8; len];
        s.read_exact(&mut body).unwrap();
        match head[0] {
            TAG_OUT => out.extend_from_slice(&body),
            TAG_ERR => err.extend_from_slice(&body),
            TAG_END => break serde_json::from_slice(&body).unwrap(),
            other => panic!("unexpected frame tag {other}"),
        }
    };
    (out, err, end)
}

// spec: specs/ap/door.md#R11
#[test]
fn r11_cli_help_and_usage() {
    let help = Command::new(AP).args(["door", "--help"]).output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    let text = String::from_utf8(help.stdout).unwrap();
    assert!(text.contains("door serve"), "{text}");

    let bad = Command::new(AP).args(["door", "bogus"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

// spec: specs/ap/door.md#R11
#[test]
fn r11_malformed_frames_and_socket_mode() {
    let env = TempEnv::new("malformed");
    env.write_roles(json!({}), 0o644);
    let _daemon = env.start_daemon();

    let mode = fs::symlink_metadata(&env.sock)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o666, "door socket must be mode 0666");

    let cases = [
        ("not-json", "request"),
        (r#"[]"#, "request"),
        (
            r#"{"door":2,"verb":"fn","name":"sql_work_brief","input":{}}"#,
            "door",
        ),
        (r#"{"door":1,"verb":"bogus"}"#, "verb"),
        (
            r#"{"door":1,"verb":"fn","name":"sql_work_brief","input":{},"extra":1}"#,
            "request",
        ),
        (
            r#"{"door":1,"verb":"fn","name":"BadName","input":{}}"#,
            "name",
        ),
        (r#"{"door":1,"verb":"read","op":"dump","input":{}}"#, "op"),
        (
            r#"{"door":1,"verb":"action","op":"batch","input":{}}"#,
            "op",
        ),
        (
            r#"{"door":1,"verb":"register_run","run":"r1","role":"implementer","host":"pc"}"#,
            "cwd",
        ),
    ];
    for (req, field) in cases {
        let (_, _, end) = env.send_as_root(req);
        assert_eq!(
            end,
            json!({"refused": {"code": "invalid_request", "field": field}}),
            "request={req}"
        );
    }
}

// spec: specs/ap/door.md#R11
#[test]
fn r11_uid_zero_rejected_on_store_verbs_and_admitted_for_run_caps() {
    if !is_root() {
        eprintln!("door_service: skipped (no root that can switch to nobody)");
        skipped(CHECK_SKIPS, "door-service-root");
        return;
    }
    let env = TempEnv::new("uid0");
    env.write_roles(
        json!({
            "uid:0": ["lead", "rule"],
            "uid:65534": ["rule"],
        }),
        0o644,
    );
    let _daemon = env.start_daemon();

    for req in [
        json!({"door": 1, "verb": "fn", "name": "sql_work_brief", "input": {}}),
        json!({"door": 1, "verb": "read", "op": "get", "input": {}}),
        json!({"door": 1, "verb": "action", "op": "validate", "role": "lead", "input": {"role": "lead"}}),
        json!({"door": 1, "verb": "action", "op": "apply", "role": "lead", "input": {"role": "lead"}}),
        json!({"door": 1, "verb": "deliver_run", "role": "rule"}),
    ] {
        let (_, _, end) = env.send_as_root(&req.to_string());
        assert_eq!(
            end,
            json!({"refused": {"code": "not_admitted", "field": "uid"}}),
            "req={req}"
        );
    }
    assert!(TempEnv::read_jsonl(&env.calls_log).is_empty());

    // Non-root cannot register or revoke runs.
    let (_, _, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "register_run", "run": "run-unauth",
            "role": "implementer", "host": "pc", "cwd": "/tmp/wt"
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "uid"}})
    );

    // Root mints a 256-bit capability; only SHA-256 is stored in mode-0600 file in mode-0700 dir.
    let (out, _, end) = env.send_as_root(
        &json!({
            "door": 1, "verb": "register_run", "run": "run-1",
            "role": "implementer", "host": "pc", "cwd": "/tmp/wt"
        })
        .to_string(),
    );
    assert_eq!(end, json!({"exit": 0}));
    let minted: Value = serde_json::from_slice(&out).unwrap();
    let raw_cap = minted["capability"].as_str().unwrap().to_owned();
    assert_eq!(raw_cap.len(), 64);
    assert!(raw_cap.bytes().all(|b| b.is_ascii_hexdigit()));
    let cap_hash = sha256_hex(raw_cap.as_bytes());

    let state_mode = fs::symlink_metadata(&env.state_dir)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(state_mode, 0o700);
    let caps_path = env.state_dir.join("capabilities.json");
    let caps_mode = fs::symlink_metadata(&caps_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(caps_mode, 0o600);
    let caps_text = fs::read_to_string(&caps_path).unwrap();
    assert!(
        !caps_text.contains(&raw_cap),
        "raw cap must never be persisted"
    );
    let caps_json: Value = serde_json::from_str(&caps_text).unwrap();
    assert_eq!(caps_json["runs"]["run-1"]["cap_sha256"], cap_hash);
    assert_eq!(caps_json["runs"]["run-1"]["role"], "implementer");
    assert_eq!(caps_json["runs"]["run-1"]["host"], "pc");
    assert_eq!(caps_json["runs"]["run-1"]["cwd"], "/tmp/wt");

    // Duplicate register_run refused.
    let (_, _, end) = env.send_as_root(
        &json!({
            "door": 1, "verb": "register_run", "run": "run-1",
            "role": "implementer", "host": "pc", "cwd": "/tmp/wt"
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "run"}})
    );

    // Matching cap succeeds; wrong cap and missing run refuse.
    let (_, _, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "fn", "name": "sql_work_brief",
            "input": {"secret_body": "do-not-audit"}, "run": "run-1", "cap": raw_cap
        })
        .to_string(),
    );
    assert_eq!(end, json!({"exit": 0}));

    let (_, _, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "fn", "name": "sql_work_brief",
            "input": {}, "run": "run-1", "cap": "deadbeef"
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "capability"}})
    );

    let (_, _, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "fn", "name": "sql_work_brief",
            "input": {}, "cap": raw_cap
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "capability"}})
    );

    // Revoke removes capability; old cap immediately fails.
    let (_, _, end) =
        env.send_as_nobody(&json!({"door": 1, "verb": "revoke_run", "run": "run-1"}).to_string());
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "uid"}})
    );

    let (out, _, end) =
        env.send_as_root(&json!({"door": 1, "verb": "revoke_run", "run": "run-1"}).to_string());
    assert_eq!(end, json!({"exit": 0}));
    let revoked: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(revoked["revoked"], true);

    let (_, _, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "fn", "name": "sql_work_brief",
            "input": {}, "run": "run-1", "cap": raw_cap
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "capability"}})
    );

    // Verify audit JSONL mode 0600, exact keys, and zero secret/cap/body leakage.
    let log_mode = fs::symlink_metadata(&env.log_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(log_mode, 0o600);
    let log_text = fs::read_to_string(&env.log_path).unwrap();
    assert!(!log_text.contains(&raw_cap), "audit log leaked raw cap");
    assert!(!log_text.contains(&cap_hash), "audit log leaked cap hash");
    assert!(
        !log_text.contains("do-not-audit"),
        "audit log leaked request body"
    );
    let expected_keys: BTreeSet<&str> =
        ["at", "uid", "role", "verb", "name", "run", "exit", "reason"]
            .into_iter()
            .collect();
    for line in TempEnv::read_jsonl(&env.log_path) {
        let keys: BTreeSet<&str> = line
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, expected_keys, "audit line={line}");
    }
}

// spec: specs/ap/door.md#R11
// spec: specs/ap/door.md#R13
#[test]
fn r13_assertion_fd_minimal_env_roles_live_reread_and_deliver_run() {
    if !is_root() {
        eprintln!("door_service: skipped (no root that can switch to nobody)");
        skipped(CHECK_SKIPS, "door-service-root");
        return;
    }
    let env = TempEnv::new("assertion-roles");
    env.write_roles(json!({ "uid:65534": ["rule"] }), 0o644);
    let _daemon = env.start_daemon();

    // 1. fn call verifies --door-assertion-fd pipe + EOF + minimal env.
    let (out, err, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "fn", "name": "sql_work_brief",
            "input": {"parameters": {}}, "role": "rule", "agent": "ap-rule"
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"exit": 0}),
        "stderr={}",
        String::from_utf8_lossy(&err)
    );
    let answer: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(answer["answer"]["principal"], "uid:65534");

    // 2. read ops and action validate/apply work; store mismatch refused.
    for op in ["get", "search", "aggregate", "log", "describe", "render"] {
        let (_, err, end) = env
            .send_as_nobody(&json!({"door": 1, "verb": "read", "op": op, "input": {}}).to_string());
        assert_eq!(
            end,
            json!({"exit": 0}),
            "op={op} stderr={}",
            String::from_utf8_lossy(&err)
        );
    }
    let (_, _, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "read", "op": "get", "input": {}, "store": "/tmp/other-store"
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "store"}})
    );

    let (_, err, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "action", "op": "validate",
            "input": {"role": "rule"}
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"exit": 0}),
        "stderr={}",
        String::from_utf8_lossy(&err)
    );

    let (_, _, end) = env.send_as_nobody(
        &json!({
            "door": 1, "verb": "action", "op": "apply",
            "role": "rule", "input": {"role": "lead"}
        })
        .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "role"}})
    );

    let calls = TempEnv::read_jsonl(&env.calls_log);
    assert_eq!(calls.len(), 8);
    let allowed_env: BTreeSet<&str> = ["HOME", "LANG", "ONT_AGENT", "ONT_ROLE", "PATH"]
        .into_iter()
        .collect();
    for c in &calls {
        assert_eq!(c["assertion"], json!({"principal": "uid:65534"}));
        let keys: BTreeSet<&str> = c["env_keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(keys.is_subset(&allowed_env), "leaked env keys: {keys:?}");
    }
    assert!(
        calls[0]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--door-assertion-fd"))
    );
    assert_eq!(calls[6]["argv"][0], "render");
    assert_eq!(calls[7]["argv"][0], "action");
    assert_eq!(calls[7]["argv"][1], "validate");
    assert_eq!(calls[7]["argv"][2], "--client");
    assert_eq!(calls[7]["argv"][3], "ap");

    // 3. deliver_run proxied over socket for admitted `rule` principal, gated by orchestrate-rules.json
    // and live store fact existence (Design §12.1 I3).
    // 3a. Missing rules file -> refused rule_scope, nothing queued.
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "deliver_run", "role": "rule", "rule": "deliver-run-on-merge", "run": "tick-0"}).to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );
    // 3b. Disabled rule -> refused rule_scope.
    env.write_rules(
        json!({"rules": [{"name": "deliver-run-on-merge", "effect_action": "deliver:run", "enabled": false}]}),
        0o644,
    );
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "deliver_run", "role": "rule", "rule": "deliver-run-on-merge"})
            .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );
    // 3c. Enabled rule with wrong scope -> refused rule_scope.
    env.write_rules(
        json!({"rules": [{"name": "deliver-run-on-merge", "effect_action": "deliver:run", "enabled": true, "scope": ["unit:used"]}]}),
        0o644,
    );
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "deliver_run", "role": "rule", "rule": "deliver-run-on-merge"})
            .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );
    // 3d. Enabled rule with expired timestamp -> refused rule_scope.
    env.write_rules(
        json!({"rules": [{"name": "deliver-run-on-merge", "effect_action": "deliver:run", "enabled": true, "expiry": "2020-01-01T00:00:00Z"}]}),
        0o644,
    );
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "deliver_run", "role": "rule", "rule": "deliver-run-on-merge"})
            .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );
    // 3e. Enabled rule, no pending merge fact in store -> refused rule_scope.
    env.write_rules(
        json!({"rules": [{"name": "deliver-run-on-merge", "effect_action": "deliver:run", "enabled": true, "scope": ["deliver:run"]}]}),
        0o644,
    );
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "deliver_run", "role": "rule", "rule": "deliver-run-on-merge"})
            .to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );
    assert!(TempEnv::read_jsonl(&env.systemctl_log).is_empty());

    // 3f. Enabled rule + pending landed-not-installed merge -> queued.
    fs::write(&env.merge_flag, "1").unwrap();
    let (out, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "deliver_run", "role": "rule", "rule": "deliver-run-on-merge", "run": "tick-1"}).to_string(),
    );
    assert_eq!(end, json!({"exit": 0}));
    assert_eq!(
        serde_json::from_slice::<Value>(&out).unwrap(),
        json!({"status": "ok", "service": "ap-deliver.service"})
    );
    assert_eq!(
        TempEnv::read_jsonl(&env.systemctl_log),
        vec![json!(["start", "--no-block", "ap-deliver.service"])]
    );

    // 4. Live roles.json re-read (no cache): drop uid:65534, then grant lead-only.
    env.write_roles(json!({ "uid:9999": ["rule"] }), 0o644);
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "fn", "name": "sql_work_brief", "input": {}}).to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "uid"}})
    );

    env.write_roles(json!({ "uid:65534": ["lead"] }), 0o644);
    let (_, _, end) =
        env.send_as_nobody(&json!({"door": 1, "verb": "deliver_run", "role": "lead"}).to_string());
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "role"}})
    );

    // Group-writable roles.json is refused (R113).
    env.write_roles(json!({ "uid:65534": ["rule"] }), 0o664);
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "fn", "name": "sql_work_brief", "input": {}}).to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "uid"}})
    );
}

// spec: specs/ap/door.md#R11
#[test]
fn r11_busy_after_eight_concurrent_requests() {
    if !is_root() {
        eprintln!("door_service: skipped (no root that can switch to nobody)");
        skipped(CHECK_SKIPS, "door-service-root");
        return;
    }
    let env = TempEnv::new("busy");
    env.write_roles(json!({ "uid:65534": ["rule"] }), 0o644);
    fs::write(&env.sleep_file, "0.6").unwrap();
    let _daemon = env.start_daemon();

    let mut handles = Vec::new();
    for _ in 0..8 {
        let sock = env.sock.clone();
        handles.push(thread::spawn(move || {
            let output = Command::new("setpriv")
                .args([
                    &format!("--reuid={NOBODY_UID}"),
                    &format!("--regid={NOBODY_GID}"),
                    "--clear-groups",
                    "python3",
                    "-I",
                    "-c",
                    r#"
import json, socket, struct, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(15)
s.connect(sys.argv[1])
s.sendall((json.dumps({"door":1,"verb":"fn","name":"sql_work_brief","input":{}}) + "\n").encode())
while True:
    head = b""
    while len(head) < 5:
        c = s.recv(5 - len(head))
        if not c:
            raise RuntimeError("eof")
        head += c
    n = struct.unpack(">I", head[1:5])[0]
    body = b""
    while len(body) < n:
        c = s.recv(n - len(body))
        if not c:
            raise RuntimeError("eof")
        body += c
    if head[0] == 3:
        sys.stdout.write(body.decode())
        break
"#,
                    sock.to_str().unwrap(),
                ])
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output);
            serde_json::from_slice::<Value>(&output.stdout).unwrap()
        }));
    }

    // Wait until 8 requests are holding slots, then send the 9th.
    thread::sleep(Duration::from_millis(200));
    let (_, _, ninth) = env.send_as_nobody(
        &json!({"door": 1, "verb": "fn", "name": "sql_work_brief", "input": {}}).to_string(),
    );
    assert_eq!(ninth, json!({"refused": {"code": "busy", "field": "door"}}));

    for h in handles {
        let end = h.join().unwrap();
        assert_eq!(end, json!({"exit": 0}));
    }
    let audit = TempEnv::read_jsonl(&env.log_path);
    assert!(
        audit.iter().any(|l| l["reason"] == "busy"),
        "audit={audit:?}"
    );
}

// spec: specs/ap/door.md#R11
// spec: specs/ap/door.md#R13
#[test]
fn r11_store_rs_routes_non_root_ap_over_door_service() {
    if !is_root() {
        eprintln!("door_service: skipped (no root that can switch to nobody)");
        skipped(CHECK_SKIPS, "door-service-root");
        return;
    }
    let env = TempEnv::new("store-route");
    env.write_roles(json!({ "uid:65534": ["watch", "rule"] }), 0o644);
    let _daemon = env.start_daemon();

    // Non-root `ap status --sql-brief` has PATH without `ont`; it can only succeed by routing over AP_DOOR_SERVICE.
    let output = env.run_ap_as_nobody(
        &[
            "status",
            "--sql-brief",
            "--store",
            env.store_dir.to_str().unwrap(),
        ],
        "/nonexistent_dir_no_ont",
    );
    assert!(
        output.status.success(),
        "status={:?} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = TempEnv::read_jsonl(&env.calls_log);
    assert!(!calls.is_empty());
    assert!(
        calls
            .iter()
            .all(|c| c["assertion"] == json!({"principal": "uid:65534"}))
    );
    assert!(
        calls
            .iter()
            .any(|c| c["argv"][0] == "fn" && c["argv"][1] == "sql_work_brief")
    );
}

// spec: specs/ap/door.md#R11
#[test]
fn r11_non_reading_client_times_out_and_releases_slot() {
    if !is_root() {
        eprintln!("door_service: skipped (no root that can switch to nobody)");
        skipped(CHECK_SKIPS, "door-service-root");
        return;
    }
    let env = TempEnv::new("slow-reader");
    env.write_roles(json!({ "uid:65534": ["rule"] }), 0o644);
    let _daemon = env.start_daemon();

    // Send a 1.5 MiB response request (well above AF_UNIX send buffer) and never read from the socket.
    let req = json!({
        "door": 1,
        "verb": "fn",
        "name": "sql_work_brief",
        "input": {"flood_bytes": 1_572_864}
    })
    .to_string();
    let sleeper = Command::new("setpriv")
        .args([
            &format!("--reuid={NOBODY_UID}"),
            &format!("--regid={NOBODY_GID}"),
            "--clear-groups",
            "python3",
            "-I",
            "-c",
            r#"
import socket, sys, time
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
s.sendall((sys.argv[2] + "\n").encode("utf-8"))
time.sleep(20)
"#,
            env.sock.to_str().unwrap(),
            &req,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let _sleeper = DaemonGuard { child: sleeper };
    let started = Instant::now();
    let deadline = started + Duration::from_secs(12);
    let mut saw_bound = false;
    while Instant::now() < deadline {
        let audit = TempEnv::read_jsonl(&env.log_path);
        if audit
            .iter()
            .any(|l| l["verb"] == "fn" && l["reason"] == "bound")
        {
            saw_bound = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(
        saw_bound,
        "non-reading client did not time out as bound within {:?}; audit={:?}",
        started.elapsed(),
        TempEnv::read_jsonl(&env.log_path)
    );

    // Slot must be released immediately so a subsequent request succeeds (not `busy`).
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "fn", "name": "sql_work_brief", "input": {}}).to_string(),
    );
    assert_eq!(end, json!({"exit": 0}));
}

// spec: specs/ap/door.md#R11
#[test]
fn r11_audit_log_refuses_symlink_and_group_writable_file() {
    let env = TempEnv::new("audit-safety");
    env.write_roles(json!({}), 0o644);
    let victim = env.root.join("victim.txt");
    fs::write(&victim, "").unwrap();
    std::os::unix::fs::symlink(&victim, &env.log_path).unwrap();
    let _daemon = env.start_daemon();

    let (_, _, end) = env.send_as_root("not-json");
    assert_eq!(
        end,
        json!({"refused": {"code": "invalid_request", "field": "request"}})
    );
    assert!(fs::read_to_string(&victim).unwrap().is_empty());

    fs::remove_file(&env.log_path).unwrap();
    fs::write(&env.log_path, "").unwrap();
    fs::set_permissions(&env.log_path, fs::Permissions::from_mode(0o660)).unwrap();

    let (_, _, end) = env.send_as_root("not-json");
    assert_eq!(
        end,
        json!({"refused": {"code": "invalid_request", "field": "request"}})
    );
    assert!(fs::read_to_string(&env.log_path).unwrap().is_empty());
}

// spec: specs/ap/door.md#R11
#[test]
fn r11_deliver_run_rules_security_and_defaults() {
    if !is_root() {
        eprintln!("door_service: skipped (no root that can switch to nobody)");
        skipped(CHECK_SKIPS, "door-service-root");
        return;
    }
    let env = TempEnv::new("rules-sec");
    env.write_roles(json!({ "uid:65534": ["rule"] }), 0o644);
    fs::write(&env.merge_flag, "1").unwrap();
    let _daemon = env.start_daemon();

    let good_rules = json!({
        "rules": [{
            "name": "deliver-run-on-merge",
            "effect_action": "deliver:run",
            "enabled": true,
            "expiry": "2099-01-01T00:00:00Z"
        }]
    });

    // Symlink rules file -> refused rule_scope.
    let target = env.root.join("real-rules.json");
    fs::write(&target, good_rules.to_string()).unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&target, &env.rules_path).unwrap();
    let (_, _, end) =
        env.send_as_nobody(&json!({"door": 1, "verb": "deliver_run", "role": "rule"}).to_string());
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );
    fs::remove_file(&env.rules_path).unwrap();

    // World-writable rules file (0666) -> refused rule_scope.
    env.write_rules(good_rules.clone(), 0o666);
    let (_, _, end) =
        env.send_as_nobody(&json!({"door": 1, "verb": "deliver_run", "role": "rule"}).to_string());
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );

    // Non-root-owned rules file -> refused rule_scope.
    env.write_rules(good_rules.clone(), 0o644);
    std::os::unix::fs::chown(&env.rules_path, Some(NOBODY_UID), Some(NOBODY_GID)).unwrap();
    let (_, _, end) =
        env.send_as_nobody(&json!({"door": 1, "verb": "deliver_run", "role": "rule"}).to_string());
    assert_eq!(
        end,
        json!({"refused": {"code": "not_admitted", "field": "rule_scope"}})
    );
    std::os::unix::fs::chown(&env.rules_path, Some(0), Some(0)).unwrap();

    // Path traversal rule name -> invalid_request rule.
    let (_, _, end) = env.send_as_nobody(
        &json!({"door": 1, "verb": "deliver_run", "role": "rule", "rule": "../evil"}).to_string(),
    );
    assert_eq!(
        end,
        json!({"refused": {"code": "invalid_request", "field": "rule"}})
    );

    // Valid root-owned 0644 rules file with future expiry, NO `rule` field in request -> admitted.
    let (out, _, end) =
        env.send_as_nobody(&json!({"door": 1, "verb": "deliver_run", "role": "rule"}).to_string());
    assert_eq!(end, json!({"exit": 0}));
    assert_eq!(
        serde_json::from_slice::<Value>(&out).unwrap(),
        json!({"status": "ok", "service": "ap-deliver.service"})
    );
}

// spec: specs/ap/door.md#R11
// spec: specs/ap/door.md#R13
#[test]
fn r11_orchestrate_routes_non_root_over_door_and_skips_again_rule_scope() {
    if !is_root() {
        eprintln!("door_service: skipped (no root that can switch to nobody)");
        skipped(CHECK_SKIPS, "door-service-root");
        return;
    }
    let env = TempEnv::new("orch-door");
    env.write_roles(json!({ "uid:65534": ["rule"] }), 0o644);
    env.write_rules(
        json!({"rules": [{"name": "deliver-run-on-merge", "effect_action": "deliver:run", "enabled": true}]}),
        0o644,
    );
    let _daemon = env.start_daemon();

    let state_dir = env.root.join("orch-state");
    fs::create_dir_all(&state_dir).unwrap();
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::chown(&state_dir, Some(NOBODY_UID), Some(NOBODY_GID)).unwrap();

    let have_deliver_req = Path::new(ap::door::DELIVER_REQUEST).is_file();
    let mut seed = json!({
        "version": 1,
        "next_seq": 1,
        "next_event_id": 1,
        "sessions": {},
        "rules": {
            "urgent-notify": {
                "name": "urgent-notify",
                "event_kind": "finding_urgent",
                "condition": {"always": true},
                "effect_action": "notify:local",
                "fallback_action": null,
                "enabled": true,
                "cooldown_seconds": 0,
                "last_fired_at": null,
                "max_retries": 3
            },
            "deliver-run-on-merge": {
                "name": "deliver-run-on-merge",
                "event_kind": "unit_merged",
                "condition": {"always": true},
                "effect_action": "deliver:run",
                "fallback_action": "notify:local",
                "enabled": true,
                "cooldown_seconds": 0,
                "last_fired_at": null,
                "max_retries": 3
            }
        },
        "inbox": [],
        "rule_runs": [],
        "idempotency_index": {}
    });
    if have_deliver_req {
        seed["deliver_run"] = json!({
            "rule": "deliver-run-on-merge",
            "event": "level:merge:m-done",
            "coalesced": [],
            "again": false,
            "pass": 1,
            "requested": false,
            "requested_epoch": 1795000000,
            "before": null,
            "retries": 0,
            "finding_tries": 0,
            "from_again": true
        });
    }
    let state_path = state_dir.join("state.json");
    fs::write(&state_path, seed.to_string()).unwrap();
    fs::set_permissions(&state_path, fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::chown(&state_path, Some(NOBODY_UID), Some(NOBODY_GID)).unwrap();

    // Non-root `ap orchestrate tick`: `finding_urgent` search must route via AP_DOOR_SERVICE
    // (stub `ont` is NOT on PATH), and when `/etc/agent-platform/deliver.json` exists,
    // `from_again` deliver_run refused `rule_scope` (no pending merge in store) must conclude as
    // `skipped` / `nothing_left` with zero `open_finding` apply.
    let ap_copy = env.bin_dir.join("ap");
    fs::copy(AP, &ap_copy).unwrap();
    fs::set_permissions(&ap_copy, fs::Permissions::from_mode(0o755)).unwrap();
    let tmp_bin = env.root.join("no-ont-bin");
    fs::create_dir_all(&tmp_bin).unwrap();
    fs::set_permissions(&tmp_bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::copy(env.bin_dir.join("systemctl"), tmp_bin.join("systemctl")).unwrap();
    fs::set_permissions(tmp_bin.join("systemctl"), fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new("setpriv")
        .args([
            &format!("--reuid={NOBODY_UID}"),
            &format!("--regid={NOBODY_GID}"),
            "--clear-groups",
            "env",
            &format!("AP_DOOR_SERVICE={}", env.sock.to_string_lossy()),
            &format!("PATH={}:/usr/bin:/bin", tmp_bin.to_string_lossy()),
            "ONT_ROLE=rule",
            ap_copy.to_str().unwrap(),
            "orchestrate",
            "tick",
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--store",
            env.store_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "status={:?} stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = TempEnv::read_jsonl(&env.calls_log);
    assert!(
        calls.iter().any(
            |c| c["argv"][0] == "search" && c["assertion"] == json!({"principal": "uid:65534"})
        ),
        "expected search via door; calls={calls:?}"
    );
    assert!(
        !calls.iter().any(|c| c["argv"][0] == "action"),
        "expected zero open_finding apply on again rule_scope; calls={calls:?}"
    );
    if have_deliver_req {
        let after: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
        assert!(
            after["deliver_run"].is_null(),
            "deliver_run={}",
            after["deliver_run"]
        );
        let runs = after["rule_runs"].as_array().unwrap();
        assert!(
            runs.iter()
                .any(|r| r["status"] == "skipped" && r["reason"] == "nothing_left"),
            "rule_runs={runs:?}"
        );
    }
}
