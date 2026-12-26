//! `ont [--sql-store DIR] read`: a list of reads over one open store and one
//! snapshot (`specs/ont/read-sql.md` R48, `fn.md` R28/R29/R32, `cli.md` R16,
//! `store-pg.md` R38). Temporary directories and a Unix-socket mock PG server
//! only; no live store, no Docker.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_sql::rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const NOW: u64 = 1_000_000;
const NS_INSTANCE: &str = "vps://test";
const NS_ACCOUNT: &str = "root";

struct Temp {
    root: PathBuf,
}
impl Temp {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "orl-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("s")).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { root }
    }
    fn dir(&self) -> PathBuf {
        self.root.join("s")
    }
    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
    fn program(&self, name: &str, body: &str) -> String {
        let p = self.path(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        f.sync_all().unwrap();
        drop(f);
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.display().to_string()
    }
    fn install(&self, schema: &Value) {
        let p = self.path(&format!(
            "{}.schema.json",
            schema["domain"].as_str().unwrap()
        ));
        std::fs::write(&p, serde_json::to_vec_pretty(schema).unwrap()).unwrap();
        let out = self.run(&["schema", "install", &p.display().to_string()], b"");
        assert_eq!(out.code, 0, "install failed: {} {}", out.stdout, out.stderr);
    }
    fn run(&self, args: &[&str], stdin: &[u8]) -> ont::Outcome {
        let mut a: Vec<String> = vec![
            "--sql-store".into(),
            self.dir().display().to_string(),
            "--now".into(),
            NOW.to_string(),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        ont::run(&a, stdin, 0, 0)
    }
    fn run_read(&self, body: &[u8]) -> ont::Outcome {
        self.run(&["read"], body)
    }
    fn run_raw(&self, args: &[&str], stdin: &[u8]) -> ont::Outcome {
        let a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        ont::run(&a, stdin, 0, 0)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn desk_schema(program_path: &str, role_checked: bool) -> Value {
    let grants = if role_checked {
        json!([
            {
                "principal": "agent",
                "role": "reader",
                "scope": {},
                "read": ["desk_task"],
                "derive": [],
                "actions": ["create_task"],
                "functions": ["count_tasks", "echo_prog"]
            },
            {
                "principal": "agent",
                "role": "limited",
                "scope": {},
                "read": ["desk_task"],
                "derive": [],
                "actions": ["create_task"],
                "functions": []
            }
        ])
    } else {
        json!([{
            "principal": "agent",
            "scope": {},
            "read": ["desk_task"],
            "derive": [],
            "actions": ["create_task"],
            "functions": ["count_tasks", "bad_sql", "echo_prog"]
        }])
    };
    let mut schema = json!({
        "format": "ontology-schema/v1",
        "domain": "desk",
        "version": 1,
        "pii_classification": "none",
        "namespace": { "instance": NS_INSTANCE, "account": NS_ACCOUNT },
        "object_types": {
            "desk_task": {
                "owner": "ontology",
                "primary_key": { "from": "$action_id" },
                "title": "title",
                "properties": {
                    "title": { "type": "string", "required": true },
                    "minutes": { "type": "integer", "required": false }
                }
            }
        },
        "action_types": {
            "create_task": {
                "description": "Create a task",
                "parameters": {
                    "title": { "type": "string", "required": true },
                    "minutes": { "type": "integer", "required": false }
                },
                "rules": [{
                    "create_object": "desk_task",
                    "set": {
                        "title": "$title",
                        "minutes": "$minutes"
                    }
                }]
            }
        },
        "functions": {
            "count_tasks": {
                "kind": "sql",
                "parameters": {
                    "min_minutes": { "type": "integer", "required": false }
                },
                "returns": "integer",
                "sql": "SELECT count(*) FROM object_desk_task WHERE (:min_minutes IS NULL OR minutes >= :min_minutes)",
                "answer_bytes": 256
            },
            "bad_sql": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT nope FROM object_desk_task",
                "answer_bytes": 256
            },
            "echo_prog": {
                "kind": "program",
                "parameters": {},
                "program": program_path,
                "answer_bytes": 256,
                "timeout_ms": 2000
            }
        },
        "grants": grants
    });
    if role_checked {
        schema["grants"].as_array_mut().unwrap().push(json!({
            "principal": "agent",
            "scope": {},
            "read": [],
            "derive": [],
            "actions": [],
            "functions": []
        }));
    }
    schema
}

fn other_schema() -> Value {
    json!({
        "format": "ontology-schema/v1",
        "domain": "other",
        "version": 1,
        "pii_classification": "none",
        "namespace": { "instance": NS_INSTANCE, "account": NS_ACCOUNT },
        "object_types": {
            "other_note": {
                "owner": "ontology",
                "primary_key": { "from": "$action_id" },
                "title": "body",
                "properties": {
                    "body": { "type": "string", "required": true }
                }
            }
        },
        "action_types": {
            "create_note": {
                "parameters": {
                    "body": { "type": "string", "required": true }
                },
                "rules": [{
                    "create_object": "other_note",
                    "set": { "body": "$body" }
                }]
            }
        },
        "functions": {
            "other_count": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT count(*) FROM object_other_note",
                "answer_bytes": 256
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": ["other_note"],
            "derive": [],
            "actions": ["create_note"],
            "functions": ["other_count"]
        }]
    })
}

fn task_id(key: &str) -> Value {
    json!({
        "object_type": "desk_task",
        "namespace": { "instance": NS_INSTANCE, "account": NS_ACCOUNT },
        "native_key": key
    })
}

fn note_id(key: &str) -> Value {
    json!({
        "object_type": "other_note",
        "namespace": { "instance": NS_INSTANCE, "account": NS_ACCOUNT },
        "native_key": key
    })
}

fn apply_task(t: &Temp, title: &str, minutes: i64, req_id: &str) -> String {
    let body = json!({
        "action_type": "create_task",
        "parameters": { "title": title, "minutes": minutes },
        "request_id": req_id
    });
    let out = t.run(&["action", "apply"], body.to_string().as_bytes());
    assert_eq!(out.code, 0, "apply failed: {} {}", out.stdout, out.stderr);
    let v = parse_json(&out.stdout);
    v["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string()
}

fn parse_json(s: &str) -> Value {
    serde_json::from_str(s.trim()).unwrap_or_else(|e| panic!("bad json {e}: {s}"))
}

type FnCallRow = (String, String, Option<i64>, String, Option<String>);

fn fn_call_rows(dir: &Path, domain: &str) -> Vec<FnCallRow> {
    let conn = Connection::open_with_flags(
        dir.join(format!("{domain}.sqlite")),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut stmt = conn
        .prepare("SELECT function, outcome, action_seq, COALESCE(code, ''), answer FROM fn_calls ORDER BY seq")
        .unwrap();
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(|r| r.unwrap())
    .collect()
}

fn strip_elapsed(v: &Value) -> Value {
    let mut c = v.clone();
    if let Some(m) = c.as_object_mut() {
        m.remove("elapsed_ms");
    }
    c
}

#[test]
fn help_lists_read_with_sql_store_and_terminal_refuses() {
    let t = Temp::new("help");
    let out = t.run_raw(&["read", "--help"], b"");
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let h = parse_json(&out.stdout);
    let cmd = &h["commands"][0];
    assert_eq!(cmd["command"], "read");
    assert_eq!(cmd["stdin_json"], true);
    assert!(
        cmd["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "--sql-store")
    );

    let term = ont::cli::run_from(
        &[
            "--sql-store".into(),
            t.dir().display().to_string(),
            "read".into(),
        ],
        std::io::empty(),
        true,
        0,
        0,
    );
    assert_eq!(term.code, 2, "{} {}", term.stdout, term.stderr);
    let body = parse_json(&term.stdout);
    assert_eq!(body["code"], "invalid_request");
    assert_eq!(body["field"], "");
    assert_eq!(
        body["rule"],
        "a JSON request on standard input, not a terminal"
    );
}

#[test]
fn acceptance_1_parity_with_single_commands_and_refusals() {
    let t = Temp::new("parity");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema(&prog, false));
    let t1 = apply_task(&t, "First", 10, "r1");
    let _t2 = apply_task(&t, "Second", 30, "r2");

    let cases: Vec<(&str, Vec<String>, Vec<u8>, String)> = vec![
        (
            "get",
            vec!["get".into()],
            json!({"id": task_id(&t1)}).to_string().into_bytes(),
            format!(r#"{{"op":"get","request":{}}}"#, json!({"id": task_id(&t1)})),
        ),
        (
            "get_missing",
            vec!["get".into()],
            json!({"id": task_id("nope")}).to_string().into_bytes(),
            format!(r#"{{"op":"get","request":{}}}"#, json!({"id": task_id("nope")})),
        ),
        (
            "get_unknown_type",
            vec!["get".into()],
            json!({"id": {"object_type": "no_such", "namespace": {"instance": NS_INSTANCE, "account": NS_ACCOUNT}, "native_key": "x"}})
                .to_string()
                .into_bytes(),
            r#"{"op":"get","request":{"id":{"object_type":"no_such","namespace":{"instance":"vps://test","account":"root"},"native_key":"x"}}}"#.into(),
        ),
        (
            "get_dup",
            vec!["get".into()],
            br#"{"op":"get","op":"get","id":{"object_type":"desk_task","namespace":{"instance":"vps://test","account":"root"},"native_key":"t1"}}"#.to_vec(),
            r#"{"op":"get","request":{"op":"get","op":"get","id":{"object_type":"desk_task","namespace":{"instance":"vps://test","account":"root"},"native_key":"t1"}}}"#.into(),
        ),
        (
            "search_ok",
            vec!["search".into()],
            json!({"object_type": "desk_task", "limit": 10}).to_string().into_bytes(),
            r#"{"op":"search","request":{"object_type":"desk_task","limit":10}}"#.into(),
        ),
        (
            "search_unknown_type",
            vec!["search".into()],
            json!({"object_type": "no_such"}).to_string().into_bytes(),
            r#"{"op":"search","request":{"object_type":"no_such"}}"#.into(),
        ),
        (
            "search_dup",
            vec!["search".into()],
            br#"{"object_type":"desk_task","object_type":"desk_task"}"#.to_vec(),
            r#"{"op":"search","request":{"object_type":"desk_task","object_type":"desk_task"}}"#.into(),
        ),
        (
            "log_applied",
            vec!["log".into()],
            json!({"domain": "desk", "limit": 10}).to_string().into_bytes(),
            r#"{"op":"log","request":{"domain":"desk","limit":10}}"#.into(),
        ),
        (
            "log_dup",
            vec!["log".into()],
            br#"{"limit":1,"limit":2}"#.to_vec(),
            r#"{"op":"log","request":{"limit":1,"limit":2}}"#.into(),
        ),
        (
            "fn_ok",
            vec!["fn".into(), "count_tasks".into()],
            json!({"parameters": {"min_minutes": 20}}).to_string().into_bytes(),
            r#"{"op":"fn","name":"count_tasks","request":{"parameters":{"min_minutes":20}}}"#.into(),
        ),
        (
            "fn_bad_param",
            vec!["fn".into(), "count_tasks".into()],
            json!({"parameters": {"min_minutes": "nope"}}).to_string().into_bytes(),
            r#"{"op":"fn","name":"count_tasks","request":{"parameters":{"min_minutes":"nope"}}}"#.into(),
        ),
        (
            "fn_unknown",
            vec!["fn".into(), "no_such_fn".into()],
            b"{}".to_vec(),
            r#"{"op":"fn","name":"no_such_fn","request":{}}"#.into(),
        ),
        (
            "fn_sql_refused",
            vec!["fn".into(), "bad_sql".into()],
            b"{}".to_vec(),
            r#"{"op":"fn","name":"bad_sql","request":{}}"#.into(),
        ),
        (
            "fn_dup",
            vec!["fn".into(), "count_tasks".into()],
            br#"{"parameters":{},"parameters":{}}"#.to_vec(),
            r#"{"op":"fn","name":"count_tasks","request":{"parameters":{},"parameters":{}}}"#.into(),
        ),
    ];

    let mut singles = Vec::new();
    for (label, args, stdin, _) in &cases {
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = t.run(&arg_refs, stdin);
        singles.push((label, out.code, parse_json(&out.stdout)));
    }

    let items: Vec<String> = cases.iter().map(|(_, _, _, item)| item.clone()).collect();
    let list_body = format!(r#"{{"domain":"desk","reads":[{}]}}"#, items.join(","));
    let list_out = t.run_read(list_body.as_bytes());
    assert_eq!(list_out.code, 0, "{} {}", list_out.stdout, list_out.stderr);
    let parsed = parse_json(&list_out.stdout);
    assert_eq!(parsed["status"], "ok");
    let answers = parsed["answers"].as_array().unwrap();
    assert_eq!(answers.len(), cases.len());
    for ((label, single_exit, single_val), got) in singles.into_iter().zip(answers) {
        assert_eq!(
            got["exit"].as_i64().unwrap() as i32,
            single_exit,
            "exit mismatch for {label}"
        );
        assert_eq!(
            strip_elapsed(&got["answer"]),
            strip_elapsed(&single_val),
            "answer mismatch for {label}"
        );
    }

    // Cross-domain lookups inside the list (indistinguishable from undeclared) and kind program refusal.
    t.install(&other_schema());
    let extra = json!({
        "domain": "desk",
        "reads": [
            { "op": "get", "request": { "id": note_id("n1") } },
            { "op": "search", "request": { "object_type": "other_note" } },
            { "op": "log", "request": { "domain": "other" } },
            { "op": "fn", "name": "other_count", "request": {} },
            { "op": "fn", "name": "echo_prog", "request": {} },
            { "op": "log", "request": { "limit": 10 } }
        ]
    });
    let before_rows = fn_call_rows(&t.dir(), "desk").len();
    let extra_out = t.run_read(extra.to_string().as_bytes());
    assert_eq!(
        extra_out.code, 0,
        "{} {}",
        extra_out.stdout, extra_out.stderr
    );
    let ea = parse_json(&extra_out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    let expected_codes = [
        "unavailable",
        "unavailable",
        "unknown_domain",
        "unknown_function",
    ];
    for (i, (item, code)) in ea.iter().zip(expected_codes).enumerate() {
        assert_eq!(item["exit"], 2, "item {i}: {item}");
        assert_eq!(item["answer"]["code"], code, "item {i}: {item}");
    }
    assert_eq!(ea[4]["exit"], 2);
    assert_eq!(ea[4]["answer"]["code"], "function_kind_not_in_list");
    assert_eq!(ea[4]["answer"]["function"], "echo_prog");
    assert_eq!(ea[4]["answer"]["domain"], "desk");
    // log without domain reads only the list's domain ("desk").
    assert_eq!(ea[5]["exit"], 0);
    for row in ea[5]["answer"]["result"]["rows"].as_array().unwrap() {
        assert_eq!(row["domain"], "desk");
    }
    // echo_prog wrote a fn_calls row with action_seq NULL (refused before reading seq).
    let rows = fn_call_rows(&t.dir(), "desk");
    assert_eq!(rows.len(), before_rows + 1);
    let last = rows.last().unwrap();
    assert_eq!(last.0, "echo_prog");
    assert_eq!(last.1, "refused");
    assert_eq!(last.2, None);
    assert_eq!(last.3, "function_kind_not_in_list");
}

#[test]
fn acceptance_1_role_not_granted_parity() {
    let t = Temp::new("roles");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema(&prog, true));
    let uid_key = format!("uid:{}", rustix::process::getuid().as_raw());
    std::fs::write(
        t.dir().join("roles.json"),
        json!({"principals": { uid_key: ["reader", "limited"] }})
            .to_string()
            .as_bytes(),
    )
    .unwrap();

    // Temporarily verify parity with ONT_ROLE=limited (not granted count_tasks).
    // Note: run inside a child thread with no parallel env mutation via serial single call.
    // We call directly with env var set only around this test's scoped run? Avoid mutating
    // process env across parallel tests: test via subprocess of the built binary when present,
    // or test with single-threaded env if running in isolation. Here we use ont binary if set,
    // otherwise skip? No, we can spawn std::env::current_exe() as a subprocess!
    if std::env::var_os("ORL_ROLE_CHILD").is_some() {
        let single = t.run(&["fn", "count_tasks"], b"{}");
        let list = t.run_read(
            br#"{"domain":"desk","reads":[{"op":"fn","name":"count_tasks","request":{}}]}"#,
        );
        assert_eq!(single.code, 2, "{}", single.stdout);
        let s = parse_json(&single.stdout);
        assert_eq!(s["code"], "not_granted");
        assert_eq!(list.code, 0, "{}", list.stdout);
        let l = parse_json(&list.stdout);
        assert_eq!(l["answers"][0]["exit"], 2);
        assert_eq!(l["answers"][0]["answer"], s);
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "acceptance_1_role_not_granted_parity",
            "--nocapture",
        ])
        .env("ORL_ROLE_CHILD", "1")
        .env("ONT_ROLE", "limited")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn acceptance_2_write_between_two_reads_is_not_seen() {
    let t = Temp::new("snapshot");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema(&prog, false));
    let t1 = apply_task(&t, "Initial", 5, "r1");
    let created_key = Arc::new(Mutex::new(String::new()));
    let created_hook = Arc::clone(&created_key);

    let body = json!({
        "domain": "desk",
        "reads": [
            { "op": "get", "request": { "id": task_id(&t1) } },
            { "op": "search", "request": { "object_type": "desk_task", "limit": 10 } }
        ]
    });
    let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wrote_hook = Arc::clone(&wrote);
    let dir_hook = t.dir();
    let out = ont::__with_read_hook(
        move |idx| {
            if idx == 0 && !wrote_hook.swap(true, Ordering::Relaxed) {
                let body = json!({
                    "action_type": "create_task",
                    "parameters": { "title": "AfterStart", "minutes": 99 },
                    "request_id": "r2"
                });
                let args = vec![
                    "--sql-store".into(),
                    dir_hook.display().to_string(),
                    "--now".into(),
                    NOW.to_string(),
                    "action".into(),
                    "apply".into(),
                ];
                let res = ont::run(&args, body.to_string().as_bytes(), 0, 0);
                assert_eq!(
                    res.code, 0,
                    "hook apply failed: {} {}",
                    res.stdout, res.stderr
                );
                let v = parse_json(&res.stdout);
                *created_hook.lock().unwrap() = v["result"]["edits"][0]["id"]["native_key"]
                    .as_str()
                    .unwrap()
                    .to_string();
            }
        },
        || t.run_read(body.to_string().as_bytes()),
    );
    assert!(wrote.load(Ordering::Relaxed));
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answers = parse_json(&out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(answers[0]["exit"], 0);
    // Read 1 (search) must NOT see the task written after read 0.
    assert_eq!(answers[1]["exit"], 0);
    let objs = answers[1]["answer"]["result"]["objects"]
        .as_array()
        .unwrap();
    assert_eq!(objs.len(), 1);
    assert_eq!(objs[0]["id"]["native_key"], t1);

    // Outside the list, the new task IS present.
    let k2 = created_key.lock().unwrap().clone();
    let single = t.run(&["get"], json!({"id": task_id(&k2)}).to_string().as_bytes());
    assert_eq!(single.code, 0);
}

#[test]
fn acceptance_3_two_fn_reads_and_read_only() {
    let body = json!({
        "domain": "desk",
        "reads": [
            { "op": "fn", "name": "count_tasks", "request": { "parameters": {} } },
            { "op": "fn", "name": "count_tasks", "request": { "parameters": { "min_minutes": 20 } } }
        ]
    });
    // Child runs read-only against the already-populated store passed via env.
    if let Some(dir) = std::env::var_os("ORL_RO_DIR") {
        let dir = PathBuf::from(dir);
        let args = vec![
            "--sql-store".into(),
            dir.display().to_string(),
            "--now".into(),
            NOW.to_string(),
            "read".into(),
        ];
        let out_ro = ont::run(&args, body.to_string().as_bytes(), 0, 0);
        assert_eq!(out_ro.code, 0, "{} {}", out_ro.stdout, out_ro.stderr);
        assert_eq!(fn_call_rows(&dir, "desk").len(), 2);
        return;
    }

    let t = Temp::new("fnlog");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema(&prog, false));
    apply_task(&t, "One", 10, "r1");
    apply_task(&t, "Two", 25, "r2");

    let out = t.run_read(body.to_string().as_bytes());
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answers = parse_json(&out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(answers[0]["answer"]["answer"], 2);
    assert_eq!(answers[1]["answer"]["answer"], 1);
    let rows = fn_call_rows(&t.dir(), "desk");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "count_tasks");
    assert_eq!(rows[0].1, "answered");
    assert_eq!(rows[0].2, Some(2));
    assert_eq!(rows[1].0, "count_tasks");
    assert_eq!(rows[1].1, "answered");
    assert_eq!(rows[1].2, Some(2));

    // Read-only mode must append no additional fn_calls rows.
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "acceptance_3_two_fn_reads_and_read_only",
            "--nocapture",
        ])
        .env("ORL_RO_DIR", t.dir())
        .env("ONT_FN_READ_ONLY", "1")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn acceptance_4_envelope_and_open_refusals_and_32_vs_33() {
    let t = Temp::new("envelope");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema(&prog, false));

    let bad_bodies: Vec<(&str, Vec<u8>)> = vec![
        ("empty_input", b"".to_vec()),
        ("not_object", br#"[]"#.to_vec()),
        ("bad_json", br#"{"domain":"desk""#.to_vec()),
        ("trailing", br#"{"domain":"desk","reads":[]} x"#.to_vec()),
        ("empty_reads", br#"{"domain":"desk","reads":[]}"#.to_vec()),
        (
            "missing_domain",
            br#"{"reads":[{"op":"log","request":{}}]}"#.to_vec(),
        ),
        ("missing_reads", br#"{"domain":"desk"}"#.to_vec()),
        (
            "unknown_outer",
            br#"{"domain":"desk","reads":[{"op":"log","request":{}}],"extra":1}"#.to_vec(),
        ),
        (
            "dup_outer",
            br#"{"domain":"desk","domain":"desk","reads":[{"op":"log","request":{}}]}"#.to_vec(),
        ),
        (
            "bad_op",
            br#"{"domain":"desk","reads":[{"op":"around","request":{}}]}"#.to_vec(),
        ),
        (
            "unknown_item",
            br#"{"domain":"desk","reads":[{"op":"log","request":{},"extra":1}]}"#.to_vec(),
        ),
        (
            "name_on_get",
            br#"{"domain":"desk","reads":[{"op":"get","name":"x","request":{}}]}"#.to_vec(),
        ),
        (
            "dup_item",
            br#"{"domain":"desk","reads":[{"op":"log","op":"log","request":{}}]}"#.to_vec(),
        ),
        (
            "missing_fn_name",
            br#"{"domain":"desk","reads":[{"op":"fn","request":{}}]}"#.to_vec(),
        ),
        (
            "empty_fn_name",
            br#"{"domain":"desk","reads":[{"op":"fn","name":"","request":{}}]}"#.to_vec(),
        ),
        (
            "item_too_large",
            format!(
                r#"{{"domain":"desk","reads":[{{"op":"log","request":{{"action_type":"{}"}}}}]}}"#,
                "a".repeat(65_600)
            )
            .into_bytes(),
        ),
        (
            "whole_too_large",
            format!(
                r#"{{"domain":"desk","reads":[{}]}}"#,
                (0..5)
                    .map(|_| format!(
                        r#"{{"op":"log","request":{{"action_type":"{}"}}}}"#,
                        "a".repeat(60_000)
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
            .into_bytes(),
        ),
    ];
    for (label, body) in &bad_bodies {
        let out = t.run_read(body);
        assert_eq!(out.code, 2, "{label}: {} {}", out.stdout, out.stderr);
        assert_eq!(
            parse_json(&out.stdout)["code"],
            "invalid_request",
            "{label}: {}",
            out.stdout
        );
    }

    // 32 reads pass; 33 reads are refused.
    let make_n = |n: usize| {
        let items: Vec<String> = (0..n)
            .map(|_| r#"{"op":"log","request":{"limit":1}}"#.to_string())
            .collect();
        format!(r#"{{"domain":"desk","reads":[{}]}}"#, items.join(","))
    };
    let ok32 = t.run_read(make_n(32).as_bytes());
    assert_eq!(ok32.code, 0, "{} {}", ok32.stdout, ok32.stderr);
    assert_eq!(
        parse_json(&ok32.stdout)["answers"]
            .as_array()
            .unwrap()
            .len(),
        32
    );
    let bad33 = t.run_read(make_n(33).as_bytes());
    assert_eq!(bad33.code, 2, "{} {}", bad33.stdout, bad33.stderr);
    assert_eq!(parse_json(&bad33.stdout)["code"], "invalid_request");

    // Open refusals pass through with the same code and exit.
    let missing_dir = t.path("no-such-store");
    let out_missing = t.run_raw(
        &["--sql-store", &missing_dir.display().to_string(), "read"],
        br#"{"domain":"desk","reads":[{"op":"log","request":{}}]}"#,
    );
    assert_eq!(out_missing.code, 2);
    assert_eq!(parse_json(&out_missing.stdout)["code"], "store_not_found");

    let link_dir = t.path("link-store");
    std::os::unix::fs::symlink(t.dir(), &link_dir).unwrap();
    let out_link = t.run_raw(
        &["--sql-store", &link_dir.display().to_string(), "read"],
        br#"{"domain":"desk","reads":[{"op":"log","request":{}}]}"#,
    );
    assert_eq!(out_link.code, 2);
    assert_eq!(
        parse_json(&out_link.stdout)["code"],
        "store_path_is_symlink"
    );

    // Unknown domain refused at snapshot.
    let out_dom = t.run_read(br#"{"domain":"missing","reads":[{"op":"log","request":{}}]}"#);
    assert_eq!(out_dom.code, 2);
    assert_eq!(parse_json(&out_dom.stdout)["code"], "unknown_domain");
}

#[test]
fn acceptance_6_refused_fn_calls_row_does_not_lose_others() {
    let t = Temp::new("fn-row-fail");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema(&prog, false));
    {
        let conn = Connection::open(t.dir().join("desk.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER refuse_bad_sql BEFORE INSERT ON fn_calls
             WHEN NEW.function = 'bad_sql'
             BEGIN SELECT RAISE(ABORT, 'refused_for_test'); END;",
        )
        .unwrap();
    }
    let body = json!({
        "domain": "desk",
        "reads": [
            { "op": "fn", "name": "bad_sql", "request": {} },
            { "op": "fn", "name": "count_tasks", "request": {} }
        ]
    });
    let out = t.run_read(body.to_string().as_bytes());
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answers = parse_json(&out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(answers[0]["exit"], 2);
    assert_eq!(answers[0]["answer"]["code"], "function_sql_refused");
    assert_eq!(answers[1]["exit"], 0);
    assert_eq!(answers[1]["answer"]["answer"], 0);

    // bad_sql row was refused by trigger; count_tasks row MUST still be written.
    let rows = fn_call_rows(&t.dir(), "desk");
    assert_eq!(rows.len(), 1, "rows: {rows:?}");
    assert_eq!(rows[0].0, "count_tasks");
    assert_eq!(rows[0].1, "answered");
}

#[test]
fn timeout_refuses_remaining_reads_in_place() {
    let t = Temp::new("timeout");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema(&prog, false));
    let body = json!({
        "domain": "desk",
        "reads": [
            { "op": "log", "request": { "limit": 1 } },
            { "op": "log", "request": { "limit": 1 } }
        ]
    });
    let out = ont::__with_read_list_timeout(Duration::from_millis(20), || {
        ont::__with_read_hook(
            |idx| {
                if idx == 0 {
                    std::thread::sleep(Duration::from_millis(40));
                }
            },
            || t.run_read(body.to_string().as_bytes()),
        )
    });
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answers = parse_json(&out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(answers[0]["exit"], 0);
    assert_eq!(answers[1]["exit"], 2);
    assert_eq!(answers[1]["answer"]["code"], "read_list_timeout");
}

// ---- Mock PG Unix-socket tests for savepoint recovery & broken connection ----

fn read_be_u32(s: &mut UnixStream) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn send_msg(s: &mut UnixStream, tag: u8, payload: &[u8]) {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(tag);
    frame.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    s.write_all(&frame).unwrap();
}

fn send_rfq(s: &mut UnixStream, status: u8) {
    send_msg(s, b'Z', &[status]);
}

fn send_error(s: &mut UnixStream, sqlstate: &str, msg: &str) {
    let mut p = Vec::new();
    p.push(b'S');
    p.extend_from_slice(b"ERROR\0");
    p.push(b'C');
    p.extend_from_slice(sqlstate.as_bytes());
    p.push(0);
    p.push(b'M');
    p.extend_from_slice(msg.as_bytes());
    p.push(0);
    p.push(0);
    send_msg(s, b'E', &p);
}

fn send_rows(s: &mut UnixStream, cols: &[(&str, u32)], rows: &[Vec<Option<String>>], tag: &str) {
    let mut rd = Vec::new();
    rd.extend_from_slice(&(cols.len() as i16).to_be_bytes());
    for (name, oid) in cols {
        rd.extend_from_slice(name.as_bytes());
        rd.push(0);
        rd.extend_from_slice(&0u32.to_be_bytes());
        rd.extend_from_slice(&0i16.to_be_bytes());
        rd.extend_from_slice(&oid.to_be_bytes());
        rd.extend_from_slice(&(-1i16).to_be_bytes());
        rd.extend_from_slice(&(-1i32).to_be_bytes());
        rd.extend_from_slice(&0i16.to_be_bytes());
    }
    send_msg(s, b'T', &rd);
    for row in rows {
        let mut dr = Vec::new();
        dr.extend_from_slice(&(row.len() as i16).to_be_bytes());
        for cell in row {
            match cell {
                None => dr.extend_from_slice(&(-1i32).to_be_bytes()),
                Some(val) => {
                    dr.extend_from_slice(&(val.len() as i32).to_be_bytes());
                    dr.extend_from_slice(val.as_bytes());
                }
            }
        }
        send_msg(s, b'D', &dr);
    }
    let mut cc = tag.as_bytes().to_vec();
    cc.push(0);
    send_msg(s, b'C', &cc);
}

fn spawn_pg_mock(
    socket_dir: &Path,
    schema_bytes: Vec<u8>,
    fail_first_head_lookup: bool,
    break_first_head_lookup: bool,
    snapshot_version_bump: bool,
) -> (Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    let listener = UnixListener::bind(socket_dir.join(".s.PGSQL.5432")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_t = Arc::clone(&seen);
    let schema_sha = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(&schema_bytes))
    };
    let schema_hex = format!(
        "\\x{}",
        schema_bytes
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let handle = std::thread::spawn(move || {
        // Handle up to 2 concurrent connections: store open + snapshot.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
        for conn_idx in 0..2 {
            let stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            for w in workers {
                                let _ = w.join();
                            }
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => {
                        for w in workers {
                            let _ = w.join();
                        }
                        return;
                    }
                }
            };
            let seen_c = Arc::clone(&seen_t);
            let schema_sha = schema_sha.clone();
            let schema_hex = schema_hex.clone();
            workers.push(std::thread::spawn(move || {
                let mut stream = stream;
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                // Startup message.
                let Ok(len) = read_be_u32(&mut stream) else {
                    return;
                };
                let mut body = vec![0u8; (len - 4) as usize];
                if stream.read_exact(&mut body).is_err() {
                    return;
                }
                send_msg(&mut stream, b'R', &0u32.to_be_bytes());
                send_rfq(&mut stream, b'I');

                let mut tx_status = b'I';
                let mut head_seen = 0usize;
                let mut pending_cols: Option<Vec<(&str, u32)>> = None;
                let mut pending_rows: Option<Vec<Vec<Option<String>>>> = None;
                let mut pending_err: Option<(&str, &str)> = None;
                let mut in_ext_error = false;
                let ver = if conn_idx == 1 && snapshot_version_bump {
                    "2"
                } else {
                    "1"
                };
                loop {
                    let mut tag = [0u8; 1];
                    if stream.read_exact(&mut tag).is_err() {
                        break;
                    }
                    let Ok(len) = read_be_u32(&mut stream) else {
                        break;
                    };
                    let mut payload = vec![0u8; (len - 4) as usize];
                    if stream.read_exact(&mut payload).is_err() {
                        break;
                    }
                    match tag[0] {
                        b'X' => break,
                        b'Q' => {
                            let sql = String::from_utf8_lossy(
                                payload.strip_suffix(&[0]).unwrap_or(&payload),
                            )
                            .to_string();
                            seen_c.lock().unwrap().push(sql.clone());
                            if sql.starts_with("BEGIN") {
                                tx_status = b'T';
                            } else if sql == "ROLLBACK" {
                                tx_status = b'I';
                            } else if sql.starts_with("ROLLBACK TO SAVEPOINT") {
                                tx_status = b'T';
                            }
                            if sql.contains("current_database()") {
                                send_rows(
                                    &mut stream,
                                    &[("current_database", 25)],
                                    &[vec![Some("scratch".into())]],
                                    "SELECT 1",
                                );
                            } else if sql.contains("schema_installs") {
                                let with_bytes = sql.contains("bytes");
                                if with_bytes {
                                    send_rows(
                                        &mut stream,
                                        &[("version", 20), ("sha256", 25), ("bytes", 17)],
                                        &[vec![
                                            Some(ver.into()),
                                            Some(schema_sha.clone()),
                                            Some(schema_hex.clone()),
                                        ]],
                                        "SELECT 1",
                                    );
                                } else {
                                    send_rows(
                                        &mut stream,
                                        &[("version", 20), ("sha256", 25)],
                                        &[vec![Some(ver.into()), Some(schema_sha.clone())]],
                                        "SELECT 1",
                                    );
                                }
                            } else {
                                let mut cc = b"SELECT 0".to_vec();
                                cc.push(0);
                                send_msg(&mut stream, b'C', &cc);
                            }
                            send_rfq(&mut stream, tx_status);
                        }
                        b'P' => {
                            // Parse: stmt\0sql\0...
                            let after_stmt = payload.iter().position(|b| *b == 0).unwrap() + 1;
                            let sql_end =
                                payload[after_stmt..].iter().position(|b| *b == 0).unwrap();
                            let pending_sql =
                                String::from_utf8_lossy(&payload[after_stmt..after_stmt + sql_end])
                                    .to_string();
                            seen_c.lock().unwrap().push(pending_sql.clone());
                            in_ext_error = false;
                            pending_err = None;
                            pending_cols = None;
                            pending_rows = None;
                            if pending_sql.contains("current_database()") {
                                pending_cols = Some(vec![("current_database", 25)]);
                                pending_rows = Some(vec![vec![Some("scratch".into())]]);
                            } else if pending_sql.contains("\"desk_pg\".heads")
                                || pending_sql.contains("\"desk_pg\".\"heads\"")
                            {
                                head_seen += 1;
                                if head_seen == 1 && break_first_head_lookup {
                                    drop(stream);
                                    return;
                                }
                                if head_seen == 1 && fail_first_head_lookup {
                                    pending_err = Some(("42P01", "simulated statement failure"));
                                    tx_status = b'E';
                                    send_error(&mut stream, "42P01", "simulated statement failure");
                                    in_ext_error = true;
                                } else {
                                    pending_cols = Some(vec![
                                        ("fields", 25),
                                        ("revision", 25),
                                        ("sequence", 20),
                                        ("scope", 25),
                                        ("retracted", 16),
                                    ]);
                                    pending_rows = Some(vec![]);
                                }
                            } else if pending_sql.contains("schema_installs") {
                                let with_bytes = pending_sql.contains("bytes");
                                if with_bytes {
                                    pending_cols =
                                        Some(vec![("version", 20), ("sha256", 25), ("bytes", 17)]);
                                    pending_rows = Some(vec![vec![
                                        Some(ver.into()),
                                        Some(schema_sha.clone()),
                                        Some(schema_hex.clone()),
                                    ]]);
                                } else {
                                    pending_cols = Some(vec![("version", 20), ("sha256", 25)]);
                                    pending_rows = Some(vec![vec![
                                        Some(ver.into()),
                                        Some(schema_sha.clone()),
                                    ]]);
                                }
                            } else {
                                pending_cols = Some(vec![]);
                                pending_rows = Some(vec![]);
                            }
                            if !in_ext_error {
                                send_msg(&mut stream, b'1', &[]);
                            }
                        }
                        b'B' => {
                            if !in_ext_error {
                                send_msg(&mut stream, b'2', &[]);
                            }
                        }
                        b'D' => {
                            if !in_ext_error {
                                let cols = pending_cols.clone().unwrap_or_default();
                                let mut rd = Vec::new();
                                rd.extend_from_slice(&(cols.len() as i16).to_be_bytes());
                                for (name, oid) in cols {
                                    rd.extend_from_slice(name.as_bytes());
                                    rd.push(0);
                                    rd.extend_from_slice(&0u32.to_be_bytes());
                                    rd.extend_from_slice(&0i16.to_be_bytes());
                                    rd.extend_from_slice(&oid.to_be_bytes());
                                    rd.extend_from_slice(&(-1i16).to_be_bytes());
                                    rd.extend_from_slice(&(-1i32).to_be_bytes());
                                    rd.extend_from_slice(&0i16.to_be_bytes());
                                }
                                send_msg(&mut stream, b'T', &rd);
                            }
                        }
                        b'E' => {
                            if !in_ext_error {
                                if let Some((code, msg)) = pending_err {
                                    send_error(&mut stream, code, msg);
                                } else {
                                    let rows = pending_rows.clone().unwrap_or_default();
                                    for row in &rows {
                                        let mut dr = Vec::new();
                                        dr.extend_from_slice(&(row.len() as i16).to_be_bytes());
                                        for cell in row {
                                            match cell {
                                                None => {
                                                    dr.extend_from_slice(&(-1i32).to_be_bytes())
                                                }
                                                Some(val) => {
                                                    dr.extend_from_slice(
                                                        &(val.len() as i32).to_be_bytes(),
                                                    );
                                                    dr.extend_from_slice(val.as_bytes());
                                                }
                                            }
                                        }
                                        send_msg(&mut stream, b'D', &dr);
                                    }
                                    let mut cc = format!("SELECT {}", rows.len()).into_bytes();
                                    cc.push(0);
                                    send_msg(&mut stream, b'C', &cc);
                                }
                            }
                        }
                        b'C' => send_msg(&mut stream, b'3', &[]),
                        b'S' => {
                            in_ext_error = false;
                            send_rfq(&mut stream, tx_status);
                        }
                        _ => {}
                    }
                }
            }));
        }
        for w in workers {
            let _ = w.join();
        }
    });
    (seen, handle)
}

#[test]
fn acceptance_6_pg_savepoint_recovery_and_broken_connection() {
    let t = Temp::new("pg-sp");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    let schema = desk_schema(&prog, false);
    let schema_bytes = serde_json::to_vec(&schema).unwrap();
    let marker = json!({
        "backend": "postgresql",
        "socket_dir": t.root.display().to_string(),
        "port": 5432,
        "database": "scratch",
        "user": "ont_engine",
        "domains": [{ "name": "desk", "pg_schema": "desk_pg" }]
    });
    std::fs::write(
        t.dir().join("backend.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();

    let (seen, handle) = spawn_pg_mock(&t.root, schema_bytes.clone(), true, false, false);
    let body = json!({
        "domain": "desk",
        "reads": [
            { "op": "get", "request": { "id": task_id("first") } },
            { "op": "get", "request": { "id": task_id("second") } }
        ]
    });
    let out = t.run_read(body.to_string().as_bytes());
    let _ = handle.join();
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answers = parse_json(&out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    let sqls_dbg = seen.lock().unwrap().clone();
    assert_eq!(
        answers[0]["exit"], 1,
        "ans0={} sqls={sqls_dbg:?}",
        answers[0]
    );
    assert_eq!(answers[0]["answer"]["status"], "internal");
    assert!(
        answers[0]["answer"]["code"]
            .as_str()
            .unwrap()
            .starts_with("store_failure@")
    );
    // Second read succeeded through the savepoint recovery (missing object -> unavailable).
    assert_eq!(answers[1]["exit"], 2);
    assert_eq!(answers[1]["answer"]["code"], "unavailable");
    let sqls = seen.lock().unwrap();
    assert!(sqls.iter().any(|s| s.starts_with("SAVEPOINT ont_read")));
    assert!(
        sqls.iter()
            .any(|s| s.starts_with("ROLLBACK TO SAVEPOINT ont_read"))
    );
    assert!(
        sqls.iter()
            .any(|s| s.starts_with("RELEASE SAVEPOINT ont_read"))
    );

    // Broken connection ends the whole command as store_failure (exit 1).
    let t2 = Temp::new("pg-brk");
    let prog2 = t2.program("echo.sh", "echo '{\"ok\":true}'");
    let schema2 = desk_schema(&prog2, false);
    let schema_bytes2 = serde_json::to_vec(&schema2).unwrap();
    let marker2 = json!({
        "backend": "postgresql",
        "socket_dir": t2.root.display().to_string(),
        "port": 5432,
        "database": "scratch",
        "user": "ont_engine",
        "domains": [{ "name": "desk", "pg_schema": "desk_pg" }]
    });
    std::fs::write(
        t2.dir().join("backend.json"),
        serde_json::to_vec(&marker2).unwrap(),
    )
    .unwrap();
    let (_seen2, handle2) = spawn_pg_mock(&t2.root, schema_bytes2, false, true, false);
    let out2 = t2.run_read(body.to_string().as_bytes());
    let _ = handle2.join();
    assert_eq!(out2.code, 1, "{} {}", out2.stdout, out2.stderr);
    assert!(out2.stderr.starts_with("store_failure@"), "{}", out2.stderr);

    // Schema installed between open and snapshot returns store_busy (exit 2).
    let t3 = Temp::new("pg-busy");
    let prog3 = t3.program("echo.sh", "echo '{\"ok\":true}'");
    let schema3 = desk_schema(&prog3, false);
    let schema_bytes3 = serde_json::to_vec(&schema3).unwrap();
    let marker3 = json!({
        "backend": "postgresql",
        "socket_dir": t3.root.display().to_string(),
        "port": 5432,
        "database": "scratch",
        "user": "ont_engine",
        "domains": [{ "name": "desk", "pg_schema": "desk_pg" }]
    });
    std::fs::write(
        t3.dir().join("backend.json"),
        serde_json::to_vec(&marker3).unwrap(),
    )
    .unwrap();
    let (_seen3, handle3) = spawn_pg_mock(&t3.root, schema_bytes3, false, false, true);
    let out3 = t3.run_read(body.to_string().as_bytes());
    let _ = handle3.join();
    assert_eq!(out3.code, 2, "{} {}", out3.stdout, out3.stderr);
    assert_eq!(parse_json(&out3.stdout)["code"], "store_busy");
}

fn other_schema_rich() -> Value {
    json!({
        "format": "ontology-schema/v1",
        "domain": "other",
        "version": 1,
        "pii_classification": "none",
        "namespace": { "instance": NS_INSTANCE, "account": NS_ACCOUNT },
        "interfaces": {
            "other_iface": {
                "properties": {
                    "body": { "type": "string", "required": true }
                }
            }
        },
        "object_types": {
            "other_note": {
                "owner": "ontology",
                "primary_key": { "from": "$action_id" },
                "title": "body",
                "implements": ["other_iface"],
                "properties": {
                    "body": { "type": "string", "required": true }
                }
            }
        },
        "action_types": {
            "create_note": {
                "parameters": {
                    "body": { "type": "string", "required": true }
                },
                "rules": [{
                    "create_object": "other_note",
                    "set": { "body": "$body" }
                }]
            }
        },
        "functions": {
            "other_count": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT count(*) FROM object_other_note",
                "answer_bytes": 256
            },
            "shared_count": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT 999",
                "answer_bytes": 256
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": ["other_note"],
            "derive": [],
            "actions": ["create_note"],
            "functions": ["other_count", "shared_count"]
        }]
    })
}

fn desk_schema_with_shared(program_path: &str, role_checked: bool) -> Value {
    let mut s = desk_schema(program_path, role_checked);
    s["functions"]["shared_count"] = json!({
        "kind": "sql",
        "parameters": {},
        "returns": "integer",
        "sql": "SELECT count(*) FROM object_desk_task",
        "answer_bytes": 256
    });
    s["grants"][0]["functions"]
        .as_array_mut()
        .unwrap()
        .push(json!("shared_count"));
    s
}

fn apply_note(t: &Temp, body_text: &str, req_id: &str) -> String {
    let body = json!({
        "action_type": "create_note",
        "parameters": { "body": body_text },
        "request_id": req_id
    });
    let out = t.run(&["action", "apply"], body.to_string().as_bytes());
    assert_eq!(
        out.code, 0,
        "apply note failed: {} {}",
        out.stdout, out.stderr
    );
    parse_json(&out.stdout)["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string()
}

fn assert_no_other_leak(label: &str, item_json: &str) {
    for needle in [
        "other",
        "other_note",
        "other_iface",
        "other_count",
        "shared_count_other",
    ] {
        assert!(
            !item_json.contains(needle),
            "{label} leaked {needle:?}: {item_json}"
        );
    }
}

fn check_cross_domain_indistinguishable(t: &Temp, note_key: &str, label: &str) {
    let pairs: Vec<(&str, Value, Value)> = vec![
        (
            "get_type",
            json!({ "op": "get", "request": { "id": note_id(note_key) } }),
            json!({ "op": "get", "request": { "id": {
                "object_type": "no_such_type",
                "namespace": { "instance": NS_INSTANCE, "account": NS_ACCOUNT },
                "native_key": note_key
            } } }),
        ),
        (
            "search_type",
            json!({ "op": "search", "request": { "object_type": "other_note" } }),
            json!({ "op": "search", "request": { "object_type": "no_such_type" } }),
        ),
        (
            "search_interface",
            json!({ "op": "search", "request": { "object_type": "other_iface" } }),
            json!({ "op": "search", "request": { "object_type": "no_such_iface" } }),
        ),
        (
            "log_domain",
            json!({ "op": "log", "request": { "domain": "other" } }),
            json!({ "op": "log", "request": { "domain": "no_such_dom" } }),
        ),
        (
            "fn_other_only",
            json!({ "op": "fn", "name": "other_count", "request": {} }),
            json!({ "op": "fn", "name": "no_such_fn", "request": {} }),
        ),
        (
            "fn_shared_domain_other",
            json!({ "op": "fn", "name": "shared_count", "request": { "domain": "other" } }),
            json!({ "op": "fn", "name": "shared_count", "request": { "domain": "no_such_dom" } }),
        ),
        (
            "fn_desk_domain_other",
            json!({ "op": "fn", "name": "count_tasks", "request": { "domain": "other" } }),
            json!({ "op": "fn", "name": "count_tasks", "request": { "domain": "no_such_dom" } }),
        ),
    ];

    let mut reads = Vec::new();
    for (_, a, b) in &pairs {
        reads.push(a.clone());
        reads.push(b.clone());
    }
    let body = json!({ "domain": "desk", "reads": reads });
    let out = t.run_read(body.to_string().as_bytes());
    assert_eq!(out.code, 0, "{label}: {} {}", out.stdout, out.stderr);
    let answers = parse_json(&out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(answers.len(), pairs.len() * 2);
    for (i, (case_name, _, _)) in pairs.iter().enumerate() {
        let other_raw = serde_json::to_string(&answers[i * 2]).unwrap();
        let unknown_raw = serde_json::to_string(&answers[i * 2 + 1]).unwrap();
        assert_eq!(
            other_raw, unknown_raw,
            "{label}/{case_name} mismatch:\n  other:   {other_raw}\n  unknown: {unknown_raw}"
        );
        assert_no_other_leak(&format!("{label}/{case_name}"), &other_raw);
    }
}

#[test]
fn r48_cross_domain_indistinguishable_and_shared_fn_no_role() {
    // spec: specs/ont/read-sql.md#R48
    let t = Temp::new("r48-norole");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema_with_shared(&prog, false));
    t.install(&other_schema_rich());
    let _t1 = apply_task(&t, "First", 10, "r1");
    let _t2 = apply_task(&t, "Second", 30, "r2");
    let n1 = apply_note(&t, "Secret note", "n1");

    check_cross_domain_indistinguishable(&t, &n1, "no_role");

    // Parity against single commands in a store whose only domain is `desk`.
    let ts = Temp::new("r48-single");
    let prog_s = ts.program("echo.sh", "echo '{\"ok\":true}'");
    ts.install(&desk_schema_with_shared(&prog_s, false));
    let _st1 = apply_task(&ts, "First", 10, "r1");
    let _st2 = apply_task(&ts, "Second", 30, "r2");
    let single_checks: Vec<(&str, Vec<&str>, Vec<u8>, Value)> = vec![
        (
            "get_other",
            vec!["get"],
            json!({ "id": note_id(&n1) }).to_string().into_bytes(),
            json!({ "op": "get", "request": { "id": note_id(&n1) } }),
        ),
        (
            "search_other_type",
            vec!["search"],
            json!({ "object_type": "other_note" })
                .to_string()
                .into_bytes(),
            json!({ "op": "search", "request": { "object_type": "other_note" } }),
        ),
        (
            "search_other_iface",
            vec!["search"],
            json!({ "object_type": "other_iface" })
                .to_string()
                .into_bytes(),
            json!({ "op": "search", "request": { "object_type": "other_iface" } }),
        ),
        (
            "log_other_domain",
            vec!["log"],
            json!({ "domain": "other" }).to_string().into_bytes(),
            json!({ "op": "log", "request": { "domain": "other" } }),
        ),
        (
            "fn_other_only",
            vec!["fn", "other_count"],
            b"{}".to_vec(),
            json!({ "op": "fn", "name": "other_count", "request": {} }),
        ),
        (
            "fn_shared_other_domain",
            vec!["fn", "shared_count"],
            json!({ "domain": "other" }).to_string().into_bytes(),
            json!({ "op": "fn", "name": "shared_count", "request": { "domain": "other" } }),
        ),
    ];
    let p_body = json!({
        "domain": "desk",
        "reads": single_checks.iter().map(|(_, _, _, r)| r.clone()).collect::<Vec<_>>()
    });
    let p_out = t.run_read(p_body.to_string().as_bytes());
    assert_eq!(p_out.code, 0, "{} {}", p_out.stdout, p_out.stderr);
    let p_ans = parse_json(&p_out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    for ((label, args, stdin, _), got) in single_checks.iter().zip(&p_ans) {
        let single_out = ts.run(args, stdin);
        let expected = json!({
            "exit": single_out.code,
            "answer": parse_json(&single_out.stdout),
        });
        assert_eq!(
            serde_json::to_string(got).unwrap(),
            serde_json::to_string(&expected).unwrap(),
            "single-domain parity mismatch for {label}"
        );
    }

    // Single `ont fn shared_count` is ambiguous across both domains.
    let single_amb = t.run(&["fn", "shared_count"], b"{}");
    assert_eq!(single_amb.code, 2, "{}", single_amb.stdout);
    assert_eq!(parse_json(&single_amb.stdout)["code"], "function_ambiguous");

    // Inside `ont read` on `desk`:
    // - shared_count without domain runs desk's declaration (2), not ambiguous.
    // - log without domain reads only desk rows and pins only desk.
    // - count_tasks without domain runs desk's declaration (2).
    let list_body = json!({
        "domain": "desk",
        "reads": [
            { "op": "fn", "name": "shared_count", "request": {} },
            { "op": "fn", "name": "count_tasks", "request": {} },
            { "op": "log", "request": { "limit": 10 } }
        ]
    });
    let out = t.run_read(list_body.to_string().as_bytes());
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answers = parse_json(&out.stdout)["answers"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(answers[0]["exit"], 0, "{}", answers[0]);
    assert_eq!(answers[0]["answer"]["domain"], "desk");
    assert_eq!(answers[0]["answer"]["answer"], 2);
    assert_eq!(answers[1]["exit"], 0, "{}", answers[1]);
    assert_eq!(answers[1]["answer"]["domain"], "desk");
    assert_eq!(answers[1]["answer"]["answer"], 2);
    assert_eq!(answers[2]["exit"], 0, "{}", answers[2]);
    let log_ans = &answers[2]["answer"];
    assert_eq!(
        log_ans["schema"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        vec!["desk"]
    );
    for row in log_ans["result"]["rows"].as_array().unwrap() {
        assert_eq!(row["domain"], "desk");
    }
    assert_no_other_leak("log_no_domain", &serde_json::to_string(log_ans).unwrap());
}

#[test]
fn r48_cross_domain_indistinguishable_with_role() {
    // spec: specs/ont/read-sql.md#R48
    if let (Some(dir), Some(role), Some(note_key)) = (
        std::env::var_os("ORL_R48_DIR"),
        std::env::var_os("ORL_R48_ROLE_NAME"),
        std::env::var_os("ORL_R48_NOTE_KEY"),
    ) {
        let t = Temp {
            root: PathBuf::from(dir).parent().unwrap().to_path_buf(),
        };
        let label = role.to_string_lossy().to_string();
        let note_key = note_key.to_string_lossy().to_string();
        check_cross_domain_indistinguishable(&t, &note_key, &label);
        // Prevent Temp::drop from deleting parent's dir in child.
        std::mem::forget(t);
        return;
    }

    let t = Temp::new("r48-role");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    t.install(&desk_schema_with_shared(&prog, true));
    t.install(&other_schema_rich());
    let n1 = apply_note(&t, "Secret note", "n1");
    let uid_key = format!("uid:{}", rustix::process::getuid().as_raw());
    std::fs::write(
        t.dir().join("roles.json"),
        json!({"principals": { uid_key: ["reader", "limited"] }})
            .to_string()
            .as_bytes(),
    )
    .unwrap();

    for role in ["reader", "limited", "not_admitted_role"] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "r48_cross_domain_indistinguishable_with_role",
                "--nocapture",
            ])
            .env("ORL_R48_DIR", t.dir())
            .env("ORL_R48_ROLE_NAME", role)
            .env("ORL_R48_NOTE_KEY", &n1)
            .env("ONT_ROLE", role)
            .status()
            .unwrap();
        assert!(status.success(), "child failed for role {role}");
    }
}

#[test]
fn r48_pg_broken_connection_writes_no_fn_calls() {
    // spec: specs/ont/read-sql.md#R48
    let t = Temp::new("pg-brk-fn");
    let prog = t.program("echo.sh", "echo '{\"ok\":true}'");
    let schema = desk_schema(&prog, false);
    let schema_bytes = serde_json::to_vec(&schema).unwrap();
    let marker = json!({
        "backend": "postgresql",
        "socket_dir": t.root.display().to_string(),
        "port": 5432,
        "database": "scratch",
        "user": "ont_engine",
        "domains": [{ "name": "desk", "pg_schema": "desk_pg" }]
    });
    std::fs::write(
        t.dir().join("backend.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();

    let (seen, handle) = spawn_pg_mock(&t.root, schema_bytes, false, true, false);
    let body = json!({
        "domain": "desk",
        "reads": [
            { "op": "fn", "name": "echo_prog", "request": {} },
            { "op": "get", "request": { "id": task_id("first") } }
        ]
    });
    let out = t.run_read(body.to_string().as_bytes());
    let _ = handle.join();
    assert_eq!(out.code, 1, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.starts_with("store_failure@"), "{}", out.stderr);
    let sqls = seen.lock().unwrap();
    assert!(
        !sqls
            .iter()
            .any(|s| s.contains("fn_calls") || s.to_ascii_uppercase().contains("INSERT")),
        "expected no fn_calls write after broken connection, saw: {sqls:?}"
    );
}
