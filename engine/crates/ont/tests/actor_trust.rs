//! Actor trust labels and `--door-assertion-fd` admission
//! (`specs/ont/action.md` R13, R101, R112; `specs/ont/log.md` R1, R2).
#![allow(clippy::unwrap_used)]
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1_760_000_000;
const ONT: &str = env!("CARGO_BIN_EXE_ont");

fn uids() -> (u32, u32) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:")).unwrap();
    let mut f = line.split_whitespace().map(|u| u.parse::<u32>().unwrap());
    (f.next().unwrap(), f.next().unwrap())
}

fn kernel_principal() -> String {
    format!("uid:{}", uids().0)
}

fn is_root() -> bool {
    uids() == (0, 0)
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-actor-trust-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(dir.join("sql"), std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(dir)
    }

    fn store(&self) -> PathBuf {
        self.0.join("sql")
    }

    fn write_file(&self, rel: &str, content: &str, mode: u32) -> PathBuf {
        let path = self.0.join(rel);
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        f.sync_all().unwrap();
        drop(f);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn write_roles(&self, principals: Value) {
        let path = self.store().join("roles.json");
        let _ = std::fs::remove_file(&path);
        self.write_file(
            "sql/roles.json",
            &json!({"principals": principals}).to_string(),
            0o600,
        );
    }

    fn install_role_checked_schema(&self) {
        let action = json!({
            "parameters": { "title": { "type": "string", "required": true } },
            "rules": [{ "create_object": "note", "set": { "title": "$title" } }]
        });
        let schema = json!({
            "format": "ontology-schema/v1",
            "domain": "alpha",
            "version": 1,
            "namespace": { "instance": "test", "account": "root" },
            "object_types": {
                "note": {
                    "owner": "ontology",
                    "primary_key": { "from": "$action_id" },
                    "properties": {
                        "title": { "type": "string", "required": true }
                    }
                }
            },
            "action_types": {
                "add_note": action,
                "lead_only": action
            },
            "grants": [
                { "principal": "agent", "read": ["note"], "actions": [] },
                { "principal": "agent", "role": "rule", "actions": ["add_note"] },
                { "principal": "agent", "role": "lead", "actions": ["add_note", "lead_only"] }
            ]
        });
        let path = self.write_file("alpha.schema.json", &schema.to_string(), 0o644);
        let (code, out) = self.run_in_proc(
            &["schema", "install", path.to_str().unwrap()],
            &json!({}),
            None,
        );
        assert_eq!(code, 0, "{out}");
    }

    fn run_in_proc(&self, args: &[&str], stdin: &Value, role: Option<&str>) -> (i32, Value) {
        let store = self.store().display().to_string();
        let now = NOW.to_string();
        let mut full: Vec<String> = ["--store", store.as_str(), "--now", now.as_str()]
            .into_iter()
            .map(str::to_string)
            .collect();
        full.extend(args.iter().map(|s| s.to_string()));
        let mut body = stdin.clone();
        if let Some(r) = role {
            body["role"] = json!(r);
        }
        let out = ont::run(&full, body.to_string().as_bytes(), 0, 0);
        let val = serde_json::from_str(&out.stdout)
            .unwrap_or_else(|_| panic!("stdout {:?} stderr {:?}", out.stdout, out.stderr));
        (out.code, val)
    }

    fn run_with_door_pipe(&self, payload: &[u8], args: &[&str], stdin: &Value) -> (i32, Value) {
        // Spawn `ont` via python3 so an anonymous pipe fd (>= 3) is inherited without unsafe Rust.
        let script = r#"
import os, subprocess, sys
payload = bytes.fromhex(sys.argv[1])
ont = sys.argv[2]
store = sys.argv[3]
now = sys.argv[4]
stdin_data = sys.argv[5].encode()
extra = sys.argv[6:]
r, w = os.pipe()
os.set_inheritable(r, True)
if payload:
    os.write(w, payload)
os.close(w)
cmd = [ont, "--store", store, "--now", now, "--door-assertion-fd", str(r), *extra]
proc = subprocess.run(cmd, input=stdin_data, pass_fds=(r,), capture_output=True)
os.close(r)
sys.stdout.buffer.write(proc.stdout)
sys.stderr.buffer.write(proc.stderr)
sys.exit(proc.returncode)
"#;
        let hex_payload: String = payload.iter().map(|b| format!("{b:02x}")).collect();
        let out = Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(hex_payload)
            .arg(ONT)
            .arg(self.store())
            .arg(NOW.to_string())
            .arg(stdin.to_string())
            .args(args)
            .output()
            .unwrap();
        let val =
            serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap_or_else(|_| {
                panic!(
                    "code={:?} stdout={:?} stderr={:?}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
            });
        (out.status.code().unwrap_or(-1), val)
    }

    fn run_with_door_memfd(
        &self,
        payload: &[u8],
        seal: bool,
        args: &[&str],
        stdin: &Value,
    ) -> (i32, Value) {
        let script = r#"
import fcntl, os, subprocess, sys
payload = bytes.fromhex(sys.argv[1])
seal = sys.argv[2] == "1"
ont = sys.argv[3]
store = sys.argv[4]
now = sys.argv[5]
stdin_data = sys.argv[6].encode()
extra = sys.argv[7:]
fd = os.memfd_create("door-assertion", os.MFD_ALLOW_SEALING)
os.write(fd, payload)
os.lseek(fd, 0, os.SEEK_SET)
if seal:
    F_ADD_SEALS = 1033
    F_SEAL_SEAL = 0x0001
    F_SEAL_SHRINK = 0x0002
    F_SEAL_GROW = 0x0004
    F_SEAL_WRITE = 0x0008
    fcntl.fcntl(fd, F_ADD_SEALS, F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE)
os.set_inheritable(fd, True)
cmd = [ont, "--store", store, "--now", now, "--door-assertion-fd", str(fd), *extra]
proc = subprocess.run(cmd, input=stdin_data, pass_fds=(fd,), capture_output=True)
os.close(fd)
sys.stdout.buffer.write(proc.stdout)
sys.stderr.buffer.write(proc.stderr)
sys.exit(proc.returncode)
"#;
        let hex_payload: String = payload.iter().map(|b| format!("{b:02x}")).collect();
        let out = Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(hex_payload)
            .arg(if seal { "1" } else { "0" })
            .arg(ONT)
            .arg(self.store())
            .arg(NOW.to_string())
            .arg(stdin.to_string())
            .args(args)
            .output()
            .unwrap();
        let val =
            serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap_or_else(|_| {
                panic!(
                    "code={:?} stdout={:?} stderr={:?}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
            });
        (out.status.code().unwrap_or(-1), val)
    }

    fn run_with_door_path_fd(
        &self,
        path: &std::path::Path,
        args: &[&str],
        stdin: &Value,
    ) -> (i32, Value) {
        let script = r#"
import os, subprocess, sys
path = sys.argv[1]
ont = sys.argv[2]
store = sys.argv[3]
now = sys.argv[4]
stdin_data = sys.argv[5].encode()
extra = sys.argv[6:]
fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
os.set_inheritable(fd, True)
cmd = [ont, "--store", store, "--now", now, "--door-assertion-fd", str(fd), *extra]
proc = subprocess.run(cmd, input=stdin_data, pass_fds=(fd,), capture_output=True)
os.close(fd)
sys.stdout.buffer.write(proc.stdout)
sys.stderr.buffer.write(proc.stderr)
sys.exit(proc.returncode)
"#;
        let out = Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(path)
            .arg(ONT)
            .arg(self.store())
            .arg(NOW.to_string())
            .arg(stdin.to_string())
            .args(args)
            .output()
            .unwrap();
        let val =
            serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap_or_else(|_| {
                panic!(
                    "code={:?} stdout={:?} stderr={:?}",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
            });
        (out.status.code().unwrap_or(-1), val)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn local_root_apply_records_actor_trust_uid() {
    let t = Temp::new();
    let kp = kernel_principal();
    t.install_role_checked_schema();
    t.write_roles(json!({ kp.clone(): ["lead"] }));

    let (code, ans) = t.run_in_proc(
        &["action", "apply"],
        &json!({
            "action_type": "add_note",
            "parameters": { "title": "local" },
            "request_id": "req-uid-1"
        }),
        Some("lead"),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["actor_trust"], "uid");

    let (code, log) = t.run_in_proc(&["log"], &json!({}), None);
    assert_eq!(code, 0, "{log}");
    let rows = log["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["actor"]["principal"], kp);
    assert_eq!(rows[0]["actor"]["actor_trust"], "uid");
}

#[test]
fn door_assertion_valid_records_actor_trust_door_and_principal() {
    if !is_root() {
        eprintln!("skipping: requires real and effective uid 0");
        return;
    }
    let t = Temp::new();
    t.install_role_checked_schema();
    t.write_roles(json!({"uid:970": ["rule"], "uid:971": ["rule"]}));

    let (code, ans) = t.run_with_door_pipe(
        br#"{"principal":"uid:970"}
"#,
        &["action", "apply"],
        &json!({
            "action_type": "add_note",
            "parameters": { "title": "from-pipe" },
            "role": "rule",
            "request_id": "req-door-pipe"
        }),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["actor_trust"], "door");

    let (code, ans) = t.run_with_door_memfd(
        br#"{"principal":"uid:971"}"#,
        true,
        &["action", "apply"],
        &json!({
            "action_type": "add_note",
            "parameters": { "title": "from-memfd" },
            "role": "rule",
            "request_id": "req-door-memfd"
        }),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["actor_trust"], "door");

    let (code, log) = t.run_in_proc(&["log"], &json!({}), None);
    assert_eq!(code, 0, "{log}");
    let rows = log["result"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["actor"]["principal"], "uid:971");
    assert_eq!(rows[0]["actor"]["actor_trust"], "door");
    assert_eq!(rows[1]["actor"]["principal"], "uid:970");
    assert_eq!(rows[1]["actor"]["actor_trust"], "door");
}

#[test]
fn door_assertion_rejects_uid_zero_and_malformed_and_oversized() {
    let t = Temp::new();
    t.install_role_checked_schema();
    t.write_roles(json!({"uid:0": ["lead"], "uid:970": ["rule"]}));

    let req = json!({
        "action_type": "add_note",
        "parameters": { "title": "nope" },
        "role": "rule",
        "request_id": "req-bad"
    });

    // Non-root caller passing --door-assertion-fd must be refused door_not_admitted.
    let store = t.store().display().to_string();
    let now = NOW.to_string();
    let nonroot_args: Vec<String> = [
        "--store",
        store.as_str(),
        "--now",
        now.as_str(),
        "--door-assertion-fd",
        "3",
        "action",
        "apply",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let out = ont::run(&nonroot_args, req.to_string().as_bytes(), 1000, 1000);
    assert_eq!(out.code, 2, "{}", out.stdout);
    let body: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(body["code"], "door_not_admitted", "{body}");
    assert_eq!(body["detail"], "not_root", "{body}");

    // Std fd (< 3), leading zero fd, and missing fd must be rejected with invalid_fd.
    for bad_fd in ["0", "1", "2", "03", "9999"] {
        let args: Vec<String> = [
            "--store",
            store.as_str(),
            "--now",
            now.as_str(),
            "--door-assertion-fd",
            bad_fd,
            "action",
            "apply",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let out = ont::run(&args, req.to_string().as_bytes(), 0, 0);
        assert_eq!(out.code, 2, "{bad_fd}: {}", out.stdout);
        let body: Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(body["code"], "door_not_admitted", "{bad_fd}: {body}");
        assert_eq!(body["detail"], "invalid_fd", "{bad_fd}: {body}");
    }

    if !is_root() {
        eprintln!("skipping subprocess door fd checks: requires real and effective uid 0");
        return;
    }

    // Bad pipe payloads with exact expected refusal detail.
    let oversized = format!(r#"{{"principal":"uid:970","pad":"{}"}}"#, "x".repeat(250));
    let bad_payloads: &[(&str, &[u8], &str)] = &[
        (
            "uid_zero",
            br#"{"principal":"uid:0"}"#,
            "uid_zero_forbidden",
        ),
        (
            "uid_zero_nl",
            b"{\"principal\":\"uid:0\"}\n",
            "uid_zero_forbidden",
        ),
        (
            "uid_max",
            br#"{"principal":"uid:4294967295"}"#,
            "uid_zero_forbidden",
        ),
        (
            "uid_double_zero",
            br#"{"principal":"uid:00"}"#,
            "malformed_assertion",
        ),
        (
            "uid_leading_zero",
            br#"{"principal":"uid:0970"}"#,
            "malformed_assertion",
        ),
        ("empty", b"", "malformed_assertion"),
        ("malformed_json", b"{not json", "malformed_assertion"),
        (
            "extra_field",
            br#"{"principal":"uid:970","role":"lead"}"#,
            "malformed_assertion",
        ),
        (
            "trailing_line",
            b"{\"principal\":\"uid:970\"}\nextra",
            "malformed_assertion",
        ),
        (
            "double_newline",
            b"{\"principal\":\"uid:970\"}\n\n",
            "malformed_assertion",
        ),
        (
            "trailing_bytes",
            b"{\"principal\":\"uid:970\"} junk",
            "malformed_assertion",
        ),
        (
            "ts_principal",
            br#"{"principal":"ts:node"}"#,
            "malformed_assertion",
        ),
        ("oversized", oversized.as_bytes(), "oversized"),
    ];
    for (label, payload, expected_detail) in bad_payloads {
        let (code, body) = t.run_with_door_pipe(payload, &["action", "apply"], &req);
        assert_eq!(code, 2, "{label}: {body}");
        assert_eq!(body["code"], "door_not_admitted", "{label}: {body}");
        assert_eq!(body["detail"], *expected_detail, "{label}: {body}");
    }

    // Unsealed memfd must be rejected.
    let (code, body) = t.run_with_door_memfd(
        br#"{"principal":"uid:970"}"#,
        false,
        &["action", "apply"],
        &req,
    );
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["code"], "door_not_admitted", "{body}");
    assert_eq!(body["detail"], "invalid_stat", "{body}");

    // Regular disk file must be rejected.
    let reg = t.write_file("assertion.json", r#"{"principal":"uid:970"}"#, 0o600);
    let (code, body) = t.run_with_door_path_fd(&reg, &["action", "apply"], &req);
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["code"], "door_not_admitted", "{body}");
    assert_eq!(body["detail"], "invalid_fd", "{body}");

    // Named FIFO on disk must be rejected.
    let fifo = t.0.join("assertion.fifo");
    let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(status.success());
    let (code, body) = t.run_with_door_path_fd(&fifo, &["action", "apply"], &req);
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["code"], "door_not_admitted", "{body}");
    assert_eq!(body["detail"], "invalid_fd", "{body}");
}

#[test]
fn single_role_uid_claiming_lead_is_refused_role_not_admitted() {
    if !is_root() {
        eprintln!("skipping: requires real and effective uid 0");
        return;
    }
    let t = Temp::new();
    t.install_role_checked_schema();
    t.write_roles(json!({"uid:970": ["rule"]}));

    let (code, body) = t.run_with_door_pipe(
        br#"{"principal":"uid:970"}"#,
        &["action", "apply"],
        &json!({
            "action_type": "lead_only",
            "parameters": { "title": "escalate" },
            "role": "lead",
            "request_id": "req-escalate"
        }),
    );
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["code"], "role_not_admitted", "{body}");
    assert_eq!(body["detail"], "role_not_listed", "{body}");

    // Missing roles.json -> roles_file_absent.
    std::fs::remove_file(t.store().join("roles.json")).unwrap();
    let (code, body) = t.run_with_door_pipe(
        br#"{"principal":"uid:970"}"#,
        &["action", "apply"],
        &json!({
            "action_type": "add_note",
            "parameters": { "title": "absent" },
            "role": "rule",
            "request_id": "req-absent"
        }),
    );
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["code"], "role_not_admitted", "{body}");
    assert_eq!(body["detail"], "roles_file_absent", "{body}");

    // Group-writable roles.json -> roles_file_unusable.
    t.write_file(
        "sql/roles.json",
        &json!({"principals": {"uid:970": ["rule"]}}).to_string(),
        0o660,
    );
    let (code, body) = t.run_with_door_pipe(
        br#"{"principal":"uid:970"}"#,
        &["action", "apply"],
        &json!({
            "action_type": "add_note",
            "parameters": { "title": "unusable" },
            "role": "rule",
            "request_id": "req-unusable"
        }),
    );
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["code"], "role_not_admitted", "{body}");
    assert_eq!(body["detail"], "roles_file_unusable", "{body}");
}

#[test]
fn ont_log_filters_by_actor_trust() {
    let t = Temp::new();
    let kp = kernel_principal();
    t.install_role_checked_schema();
    t.write_roles(json!({ kp.clone(): ["lead"], "uid:970": ["rule"] }));

    let (code, ans) = t.run_in_proc(
        &["action", "apply"],
        &json!({
            "action_type": "add_note",
            "parameters": { "title": "root-note" },
            "request_id": "req-log-uid"
        }),
        Some("lead"),
    );
    assert_eq!(code, 0, "{ans}");

    let (code, uid_log) = t.run_in_proc(&["log"], &json!({"actor_trust": "uid"}), None);
    assert_eq!(code, 0, "{uid_log}");
    let uid_rows = uid_log["result"]["rows"].as_array().unwrap();
    assert_eq!(uid_rows.len(), 1);
    assert_eq!(uid_rows[0]["actor"]["actor_trust"], "uid");
    assert_eq!(uid_rows[0]["actor"]["principal"], kp);

    let (code, sr_log) = t.run_in_proc(&["log"], &json!({"actor_trust": "self_reported"}), None);
    assert_eq!(code, 0, "{sr_log}");
    assert_eq!(sr_log["result"]["rows"].as_array().unwrap().len(), 0);

    let (code, bad) = t.run_in_proc(&["log"], &json!({"actor_trust": "invalid"}), None);
    assert_eq!(code, 2, "{bad}");
    assert_eq!(bad["code"], "invalid_request", "{bad}");
    assert_eq!(bad["field"], "/actor_trust", "{bad}");

    if !is_root() {
        eprintln!("skipping door log filter check: requires real and effective uid 0");
        return;
    }

    let (code, ans) = t.run_with_door_pipe(
        br#"{"principal":"uid:970"}"#,
        &["action", "apply"],
        &json!({
            "action_type": "add_note",
            "parameters": { "title": "door-note" },
            "role": "rule",
            "request_id": "req-log-door"
        }),
    );
    assert_eq!(code, 0, "{ans}");

    let (code, door_log) = t.run_in_proc(&["log"], &json!({"actor_trust": "door"}), None);
    assert_eq!(code, 0, "{door_log}");
    let door_rows = door_log["result"]["rows"].as_array().unwrap();
    assert_eq!(door_rows.len(), 1);
    assert_eq!(door_rows[0]["actor"]["actor_trust"], "door");
    assert_eq!(door_rows[0]["actor"]["principal"], "uid:970");
}
