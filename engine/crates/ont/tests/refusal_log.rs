//! Refusal records (`action_log WHERE outcome='refused'`), the action-log read
//! `ont log` / `ont_log`, and the actor's `role`: temporary `ont-sql` stores only.
#![allow(clippy::unwrap_used)]
use ont::{Context, Failure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const FIXTURE: &[u8] = include_bytes!("fixtures/action-work.json");
const NOW: u64 = 1000;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-refusal-log-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        Self(dir)
    }
    fn store(&self) -> String {
        self.0.join("sql").display().to_string()
    }
    fn db(&self) -> PathBuf {
        self.0.join("sql").join("work.sqlite")
    }
    /// Refused `action_log` rows in `seq` order.
    fn refused_rows(&self) -> Vec<Value> {
        if !self.db().exists() {
            return Vec::new();
        }
        let conn = ont_sql::rusqlite::Connection::open(self.db()).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT action_type, actor, code, failed, parameters, request_id, schema_version, submitted_at
                 FROM action_log WHERE outcome='refused' ORDER BY seq ASC",
            )
            .unwrap();
        stmt.query_map([], |r| {
            let actor: String = r.get(1)?;
            let failed: Option<String> = r.get(3)?;
            let params: String = r.get(4)?;
            let req_id: Option<String> = r.get(5)?;
            let mut obj = json!({
                "action_type": r.get::<_, String>(0)?,
                "actor": serde_json::from_str::<Value>(&actor).unwrap(),
                "code": r.get::<_, Option<String>>(2)?,
                "domain": "work",
                "outcome": "refused",
                "parameters": serde_json::from_str::<Value>(&params).unwrap(),
                "schema_version": r.get::<_, u64>(6)?,
                "submitted_at": r.get::<_, u64>(7)?,
            });
            if let Some(f) = failed {
                obj["failed"] = serde_json::from_str::<Value>(&f).unwrap();
            }
            if let Some(id) = req_id {
                obj["request_id"] = json!(id);
            }
            Ok(obj)
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
    /// Applied `action_log` actors in `seq` order.
    fn applied_actors(&self) -> Vec<Value> {
        let conn = ont_sql::rusqlite::Connection::open(self.db()).unwrap();
        let mut stmt = conn
            .prepare("SELECT actor FROM action_log WHERE outcome='applied' ORDER BY seq ASC")
            .unwrap();
        stmt.query_map([], |r| {
            let s: String = r.get(0)?;
            Ok(serde_json::from_str::<Value>(&s).unwrap())
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One command at `now`: (exit code, stdout, stderr).
fn raw(t: &Temp, now: u64, cmd: &[&str], stdin: &[u8]) -> (i32, String, String) {
    let now = now.to_string();
    let store = t.store();
    let mut args: Vec<String> = ["--store", &store, "--now", &now]
        .iter()
        .map(|s| s.to_string())
        .collect();
    args.extend(cmd.iter().map(|s| s.to_string()));
    let out = ont::run(&args, stdin, 0, 0);
    (out.code, out.stdout, out.stderr)
}
fn run_at(t: &Temp, now: u64, cmd: &[&str], stdin: &Value) -> (i32, Value) {
    let (code, stdout, stderr) = raw(t, now, cmd, stdin.to_string().as_bytes());
    let value = if stdout.trim().is_empty() {
        json!({ "stderr": stderr })
    } else {
        serde_json::from_str(stdout.trim()).unwrap()
    };
    (code, value)
}
fn run(t: &Temp, cmd: &[&str], stdin: &Value) -> (i32, Value) {
    run_at(t, NOW, cmd, stdin)
}
fn apply(t: &Temp, request: Value) -> (i32, Value) {
    run(t, &["action", "apply"], &request)
}
fn log(t: &Temp, request: Value) -> Value {
    let (code, answer) = run(t, &["log"], &request);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["status"], "ok", "{answer}");
    answer["result"].clone()
}
fn fixture() -> Value {
    serde_json::from_slice(FIXTURE).unwrap()
}
fn install(t: &Temp, schema: &Value) {
    let mut store = ont_sql::Store::open(Path::new(&t.store())).unwrap();
    store
        .install_schema(
            &serde_json::to_vec(schema).unwrap(),
            &ont_sql::Install {
                installed_at: NOW,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
}
/// The fixture plus `lead_tag`, whose criterion is the actor's role `lead`.
fn with_lead_tag(mut schema: Value) -> Value {
    schema["action_types"]["lead_tag"] = json!({
        "description":"Create a tag; only a lead may.",
        "parameters":{"label":{"type":"string","required":true}},
        "submission_criteria":[{"code":"lead_only","message":"Only a lead may.","all":[{"actor":{"role":"lead"}}]}],
        "rules":[{"create_object":"tag","set":{"label":"$label"}}]
    });
    schema["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!("lead_tag"));
    schema
}
fn installed() -> Temp {
    let t = Temp::new();
    install(&t, &with_lead_tag(fixture()));
    t
}
/// A probe with `kind` "x": `check_probe_kind` on it fails `kind_is_note`.
fn probe(t: &Temp) -> Value {
    let (code, answer) = apply(
        t,
        json!({"action_type":"create_probe","parameters":{"kind":"x","note":"n","count":1},"request_id":"probe-1"}),
    );
    assert_eq!(code, 0, "{answer}");
    answer["result"]["edits"][0]["id"].clone()
}
/// The node name, read by the test from the kernel (not through the engine).
fn node() -> String {
    let text = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    text.strip_suffix('\n').unwrap_or(&text).to_string()
}
/// The real uid, read by the test from the kernel (not through the engine).
fn uid() -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with("Uid:")).unwrap();
    line.split_whitespace().nth(1).unwrap().to_string()
}
/// The whole actor the engine builds for a caller that claims the given members.
fn actor(agent: Option<&str>, session: Option<&str>, role: Option<&str>) -> Value {
    let mut a = json!({"actor_trust":"uid","client":"cli","host":node(),"principal":format!("uid:{}", uid())});
    let mut claimed = vec!["client"];
    for (name, value) in [("agent", agent), ("role", role), ("session", session)] {
        if let Some(v) = value {
            a[name] = json!(v);
            claimed.push(name);
        }
    }
    claimed.sort_unstable();
    a["claimed"] = json!(claimed);
    a
}

#[test]
fn refused_applies_record_one_row_each_in_action_log() {
    // spec: specs/ont/action.md#R91
    // spec: specs/ont/action.md#R93
    let t = installed();
    let id = probe(&t);
    let (code, _) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":5},"agent":"a1"}),
    );
    assert_eq!(code, 2);
    let (code, answer) = apply(
        &t,
        json!({"action_type":"check_probe_kind","parameters":{"probe":id},"request_id":"k1","session":"s1","role":"lead"}),
    );
    assert_eq!(answer["code"], "submission_criteria", "{answer}");
    assert_eq!(code, 2);
    let (_, answer) = apply(
        &t,
        json!({"action_type":"check_probe_kind","parameters":{"probe":id},"expected":[{"id":id,"revision":"r9"}]}),
    );
    assert_eq!(answer["code"], "revision_conflict", "{answer}");
    let (code, _) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"t1"}),
    );
    assert_eq!(code, 0);
    let (_, answer) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"b"},"request_id":"t1"}),
    );
    assert_eq!(answer["code"], "request_id_reused", "{answer}");
    let (_, answer) = apply(&t, json!({"action_type":"create_tag","parameters":[]}));
    assert_eq!(answer["code"], "invalid_request", "{answer}");
    assert_eq!(answer["field"], "/parameters", "{answer}");

    let rows = t.refused_rows();
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(
        rows[0],
        json!({
            "action_type": "create_tag",
            "actor": actor(Some("a1"), None, None),
            "code": "invalid_parameter",
            "domain": "work",
            "outcome": "refused",
            "parameters": {"label": 5},
            "schema_version": 1,
            "submitted_at": 1000
        })
    );
    assert_eq!(
        rows[1],
        json!({
            "action_type": "check_probe_kind",
            "actor": actor(None, Some("s1"), Some("lead")),
            "code": "submission_criteria",
            "domain": "work",
            "failed": ["kind_is_note"],
            "outcome": "refused",
            "parameters": {"probe": id},
            "request_id": "k1",
            "schema_version": 1,
            "submitted_at": 1000
        })
    );
    let codes: Vec<&str> = rows.iter().map(|r| r["code"].as_str().unwrap()).collect();
    assert_eq!(
        codes,
        [
            "invalid_parameter",
            "submission_criteria",
            "revision_conflict",
            "request_id_reused",
            "invalid_request"
        ]
    );
    for row in &rows {
        assert!(row.get("failed").is_none() || row["code"] == "submission_criteria");
    }
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(t.db()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_grant_refusal_is_recorded() {
    // spec: specs/ont/action.md#R91
    let t = Temp::new();
    let mut schema = fixture();
    schema["grants"][0]["actions"] = json!(["create_probe"]);
    install(&t, &schema);
    let (_, answer) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"x"}}),
    );
    assert_eq!(answer["code"], "action_forbidden", "{answer}");
    let rows = t.refused_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["code"], "action_forbidden");
}

#[test]
fn nothing_is_recorded_before_the_type_is_known_for_validate_or_a_replay() {
    // spec: specs/ont/action.md#R94
    let t = installed();
    for (request, code, field) in [
        (
            json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"bad id"}),
            "invalid_request",
            "/request_id",
        ),
        (
            json!({"action_type":"create_tag","parameters":{"label":"a"},"agent":"bad agent"}),
            "invalid_request",
            "/agent",
        ),
        (
            json!({"action_type":"create_tag","parameters":{"label":"a"},"role":"bad role"}),
            "invalid_request",
            "/role",
        ),
        (
            json!({"action_type":"no_such_action","parameters":{}}),
            "unknown_action",
            "/action_type",
        ),
        (json!({"parameters":{}}), "invalid_request", "/action_type"),
    ] {
        let (exit, answer) = apply(&t, request);
        assert_eq!(exit, 2);
        assert_eq!(answer["code"], code, "{answer}");
        assert_eq!(answer["field"], field, "{answer}");
    }
    let id = probe(&t);
    let (code, answer) = run(
        &t,
        &["action", "validate"],
        &json!({"action_type":"check_probe_kind","parameters":{"probe":id}}),
    );
    assert_eq!(
        (code, &answer["result"]["valid"]),
        (0, &json!(false)),
        "{answer}"
    );
    let request =
        json!({"action_type":"create_tag","parameters":{"label":"once"},"request_id":"r1"});
    assert_eq!(apply(&t, request.clone()).1["result"]["outcome"], "applied");
    assert_eq!(apply(&t, request).1["result"]["outcome"], "already_applied");
    assert!(t.refused_rows().is_empty());
}

#[test]
fn store_busy_is_not_recorded() {
    // spec: specs/ont/action.md#R94
    let t = installed();
    let sql = rusqlite::Connection::open(t.db()).unwrap();
    sql.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (_, answer) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"ok"}}),
    );
    assert_eq!(answer["code"], "store_busy", "{answer}");
    sql.execute_batch("ROLLBACK").unwrap();
    assert!(t.refused_rows().is_empty());
}

#[test]
fn the_library_and_the_mcp_tool_record() {
    // spec: specs/ont/action.md#R92
    let t = installed();
    let mut ctx = Context::new(PathBuf::from(t.store()), NOW);
    ctx.client = "domain-server".into();
    ctx.role = Some("lib-role".into());
    let request = ont::action::ApplyActionRequest {
        op: None,
        action_type: "create_tag".into(),
        domain: None,
        parameters: json!({"label":5}),
        agent: None,
        session: None,
        expected: None,
        request_id: None,
    };
    match ont::action::apply_action(&ctx, &request) {
        Err(Failure::Refused(r)) => assert_eq!(r.code, "invalid_parameter"),
        other => panic!("{other:?}"),
    }
    let config = ont::mcp::Config {
        store: t.store().into(),
        now: Some(NOW),
        client: "test".into(),
        read_only: false,
    };
    let mut server = ont::mcp::Server::new(config, &ont::cli::execute);
    let response = server
        .handle_line(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ont_action_apply",
                "arguments":{"action_type":"create_tag","parameters":{"label":6},"request_id":"m1","role":"mcp-role"}}})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(response["result"]["isError"], true, "{response}");
    let rows = t.refused_rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["actor"]["client"], "domain-server");
    assert_eq!(rows[0]["actor"]["role"], "lib-role");
    assert_eq!(rows[1]["actor"]["client"], "test");
    assert_eq!(rows[1]["actor"]["role"], "mcp-role");
    assert_eq!(rows[1]["request_id"], "m1");
}

#[test]
fn log_reads_applied_rows_newest_first_from_the_table() {
    // spec: specs/ont/log.md#R1
    // spec: specs/ont/log.md#R3
    // spec: specs/ont/log.md#R7
    // spec: specs/ont/log.md#R10
    // spec: specs/ont/log.md#R11
    let t = installed();
    let mut applied = Vec::new();
    for (now, label, role) in [
        (1000, "a", None),
        (2000, "b", Some("verifier")),
        (3000, "c", None),
    ] {
        let mut request = json!({"action_type":"create_tag","parameters":{"label":label},"request_id":label,"agent":"ag"});
        if let Some(role) = role {
            request["role"] = json!(role);
        }
        let (code, answer) = run_at(&t, now, &["action", "apply"], &request);
        assert_eq!(code, 0, "{answer}");
        applied.push(answer["result"].clone());
    }
    let result = log(&t, json!({}));
    let rows = result["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0],
        json!({"action_type":"create_tag","domain":"work",
            "actor":actor(Some("ag"), None, None),
            "submitted_at":"1970-01-01T00:50:00Z","outcome":"applied",
            "action_id":applied[2]["action_id"],"edits":applied[2]["edits"]})
    );
    assert_eq!(rows[1]["actor"]["role"], "verifier");
    assert_eq!(rows[2]["action_id"], applied[0]["action_id"]);
    assert_eq!(result["continuation"], Value::Null);
    assert_eq!(result["withheld"], 0);
    assert_eq!(result["skipped"], 0);
    assert_eq!(result["scan_limited"], false);
    let with = log(&t, json!({"parameters":true,"limit":1}));
    assert_eq!(with["rows"][0]["parameters"], json!({"label":"c"}));
    assert!(rows.iter().all(|r| r.get("parameters").is_none()));
}

#[test]
fn log_filters_pages_and_refuses_malformed_requests() {
    // spec: specs/ont/log.md#R1
    // spec: specs/ont/log.md#R2
    // spec: specs/ont/log.md#R12
    let t = installed();
    for (now, label, role) in [
        (1000, "a", "lead"),
        (2000, "b", "verifier"),
        (3000, "c", "lead"),
    ] {
        let (code, answer) = run_at(
            &t,
            now,
            &["action", "apply"],
            &json!({"action_type":"create_tag","parameters":{"label":label},"request_id":label,"role":role}),
        );
        assert_eq!(code, 0, "{answer}");
    }
    let labels = |result: &Value| -> Vec<String> {
        result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["parameters"]["label"].as_str().unwrap().to_string())
            .collect()
    };
    let p = |extra: Value| {
        let mut request = json!({"parameters":true});
        for (k, v) in extra.as_object().unwrap() {
            request[k] = v.clone();
        }
        log(&t, request)
    };
    assert_eq!(labels(&p(json!({"actor":{"role":"lead"}}))), ["c", "a"]);
    assert_eq!(
        labels(&p(json!({"actor":{"role":"lead","client":"cli"}}))),
        ["c", "a"]
    );
    assert_eq!(
        labels(&p(json!({"actor":{"agent":"nobody"}}))),
        Vec::<String>::new()
    );
    assert_eq!(
        labels(&p(
            json!({"since":"1970-01-01T00:33:20Z","until":"1970-01-01T00:50:00Z"})
        )),
        ["b"]
    );
    assert_eq!(
        labels(&p(json!({"since":"1970-01-01T00:33:20Z"}))),
        ["c", "b"]
    );
    assert_eq!(
        labels(&p(json!({"action_type":"create_probe"}))),
        Vec::<String>::new()
    );
    assert_eq!(
        labels(&p(json!({"action_type":"create_tag","outcome":"applied"}))),
        ["c", "b", "a"]
    );
    let mut seen = Vec::new();
    let mut continuation = Value::Null;
    loop {
        let result = p(json!({"limit":1,"continuation":continuation}));
        seen.extend(labels(&result));
        continuation = result["continuation"].clone();
        if continuation.is_null() {
            break;
        }
    }
    assert_eq!(seen, ["c", "b", "a"]);
    let refused_token = {
        apply(
            &t,
            json!({"action_type":"create_tag","parameters":{"label":5}}),
        );
        apply(
            &t,
            json!({"action_type":"create_tag","parameters":{"label":6}}),
        );
        log(&t, json!({"outcome":"refused","limit":1}))["continuation"].clone()
    };
    assert!(refused_token.is_string());
    for (request, code, field) in [
        (json!({"unknown":1}), "invalid_request", ""),
        (json!({"outcome":"maybe"}), "invalid_request", "/outcome"),
        (json!({"since":"2026-11-17"}), "invalid_request", "/since"),
        (
            json!({"until":"2026-02-30T00:00:00Z"}),
            "invalid_request",
            "/until",
        ),
        (json!({"actor":{"role":5}}), "invalid_request", ""),
        (json!({"parameters":"yes"}), "invalid_request", ""),
        (json!({"limit":0}), "invalid_request", "/limit"),
        (json!({"limit":1001}), "limit_too_large", "/limit"),
        (
            json!({"continuation":"garbage"}),
            "invalid_continuation",
            "/continuation",
        ),
        (
            json!({"continuation":refused_token}),
            "invalid_continuation",
            "/continuation",
        ),
    ] {
        let (exit, answer) = run(&t, &["log"], &request);
        assert_eq!(exit, 2, "{request}");
        assert_eq!(answer["code"], code, "{request}: {answer}");
        if !field.is_empty() {
            assert_eq!(answer["field"], field, "{request}: {answer}");
        } else {
            assert!(answer["field"].is_string(), "{request}: {answer}");
        }
    }
}

#[test]
fn log_reads_refusals_from_action_log() {
    // spec: specs/ont/log.md#R4
    // spec: specs/ont/log.md#R11
    let t = installed();
    let empty = log(&t, json!({"outcome":"refused"}));
    assert_eq!(empty["rows"], json!([]));
    assert_eq!(empty["skipped"], 0);
    let id = probe(&t);
    apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":5},"agent":"a1"}),
    );
    run_at(
        &t,
        2000,
        &["action", "apply"],
        &json!({"action_type":"check_probe_kind","parameters":{"probe":id},"request_id":"k1","role":"lead"}),
    );
    let result = log(&t, json!({"outcome":"refused"}));
    assert_eq!(result["skipped"], 0, "{result}");
    let rows = result["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0],
        json!({"action_type":"check_probe_kind","domain":"work",
            "actor":actor(None, None, Some("lead")),
            "submitted_at":"1970-01-01T00:33:20Z","outcome":"refused","code":"submission_criteria",
            "failed":["kind_is_note"],"request_id":"k1"})
    );
    assert_eq!(
        rows[1],
        json!({"action_type":"create_tag","domain":"work",
            "actor":actor(Some("a1"), None, None),
            "submitted_at":"1970-01-01T00:16:40Z","outcome":"refused","code":"invalid_parameter",
            "field":"/parameters/label","parameter":"label"})
    );
    let with = log(&t, json!({"outcome":"refused","parameters":true}));
    assert_eq!(with["rows"][1]["parameters"], json!({"label":5}));
}

fn version(mut schema: Value, version: u64, actions: &[&str], read: &[&str]) -> Value {
    schema["version"] = json!(version);
    schema["grants"][0]["actions"] = json!(actions);
    schema["grants"][0]["read"] = json!(read);
    schema["grants"][0]["derive"] = json!(read);
    schema
}

#[test]
fn log_withholds_rows_outside_the_grants_and_keeps_removed_types_readable() {
    // spec: specs/ont/log.md#R5
    // spec: specs/ont/log.md#R6
    // spec: specs/ont/log.md#R7
    let t = Temp::new();
    install(&t, &fixture());
    let id = probe(&t);
    apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"t1"}),
    );
    apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":5}}),
    );
    apply(
        &t,
        json!({"action_type":"check_probe_kind","parameters":{"probe":id}}),
    );
    let all = ["task", "hold", "note", "tag", "widget", "probe"];
    let kinds = |result: &Value| -> Vec<String> {
        result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["action_type"].as_str().unwrap().to_string())
            .collect()
    };
    let applied = log(&t, json!({}));
    assert_eq!(kinds(&applied), ["create_tag", "create_probe"]);
    assert_eq!(applied["withheld"], 0);
    // Version 2: no grant of create_tag, no read grant of probe.
    let actions = ["create_probe", "check_probe_kind"];
    install(&t, &version(fixture(), 2, &actions, &all[..5]));
    let applied = log(&t, json!({}));
    assert_eq!(kinds(&applied), Vec::<String>::new());
    assert_eq!(applied["withheld"], 2, "{applied}");
    let refused = log(&t, json!({"outcome":"refused"}));
    assert_eq!(kinds(&refused), ["check_probe_kind"]);
    assert_eq!(refused["withheld"], 1, "{refused}");
    assert_eq!(
        log(&t, json!({"action_type":"create_probe"}))["withheld"],
        1
    );
    // Version 3 removes create_tag: its rows are admitted by the read grant
    // of their edits (tag) alone; probe stays unreadable.
    let mut v3 = version(fixture(), 3, &actions, &all[..5]);
    v3["action_types"]
        .as_object_mut()
        .unwrap()
        .remove("create_tag");
    install(&t, &v3);
    let applied = log(&t, json!({}));
    assert_eq!(kinds(&applied), ["create_tag"]);
    assert_eq!(applied["withheld"], 1);
    let refused = log(&t, json!({"outcome":"refused"}));
    assert_eq!(kinds(&refused), ["check_probe_kind", "create_tag"]);
    assert_eq!(refused["withheld"], 0);
    let refused = log(&t, json!({"outcome":"refused","parameters":true}));
    let rows = refused["rows"].as_array().unwrap();
    assert_eq!(rows[1]["action_type"], "create_tag");
    assert!(rows[1].get("parameters").is_none(), "{}", rows[1]);
    assert_eq!(rows[1]["parameters_withheld"], true);
    assert_eq!(rows[0]["parameters"], json!({"probe":id}));
    assert!(rows[0].get("parameters_withheld").is_none());
    let plain = log(&t, json!({"outcome":"refused"}));
    assert_eq!(plain["rows"][1]["parameters_withheld"], true);
    assert!(plain["rows"][1].get("parameters").is_none());
}

#[test]
fn log_stops_at_the_scan_bound() {
    // spec: specs/ont/log.md#R8
    // spec: specs/ont/log.md#R9
    let t = installed();
    let mut store = ont_sql::Store::open(Path::new(&t.store())).unwrap();
    store
        .write("work", |w| {
            for _ in 0..10_002 {
                w.log_action(&ont_sql::ActionRow {
                    action_id: None,
                    action_type: "create_tag".into(),
                    actor: json!({"actor_trust":"self_reported","client":"cli","principal":"agent"}),
                    submitted_at: 1000,
                    parameters: json!({"label": 5}),
                    basis: json!([]),
                    edits: Vec::new(),
                    outcome: "refused".into(),
                    code: Some("invalid_parameter".into()),
                    failed: None,
                    request_id: None,
                    elapsed_ms: None,
                    functions: Vec::new(),
                })?;
            }
            Ok(())
        })
        .unwrap();
    drop(store);
    // `action_type` pushes down to SQL (`specs/ont/read-sql.md#R20`) and selects 0 rows.
    let pushed_empty = log(&t, json!({"outcome":"refused","action_type":"none"}));
    assert_eq!(pushed_empty["rows"], json!([]));
    assert_eq!(pushed_empty["scan_limited"], false, "{pushed_empty}");
    assert!(pushed_empty["continuation"].is_null(), "{pushed_empty}");
    // Unpushed `actor` filter hits the scan bound on the SQL-selected rows.
    let mut continuation = Value::Null;
    for call in 0..2 {
        let result = log(
            &t,
            json!({"outcome":"refused","actor":{"role":"nobody"},"continuation":continuation}),
        );
        assert_eq!(result["rows"], json!([]));
        assert_eq!(result["scan_limited"], call == 0, "{call}: {result}");
        continuation = result["continuation"].clone();
        assert_eq!(continuation.is_null(), call == 1, "{call}: {result}");
    }
    let page = log(&t, json!({"outcome":"refused","limit":1000}));
    assert_eq!(page["rows"].as_array().unwrap().len(), 1000);
    assert_eq!(page["scan_limited"], false);
    assert!(page["continuation"].is_string());
}

#[test]
fn help_lists_log_with_its_fields() {
    let out = ont::run(&["help".into()], &b""[..], 0, 0);
    let help: Value = serde_json::from_str(&out.stdout).unwrap();
    let entry = help["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["command"] == "log")
        .unwrap()
        .clone();
    assert_eq!(entry["stdin_json"], true);
    let fields = entry["fields"].as_str().unwrap();
    for member in [
        "outcome?",
        "applied|refused",
        "action_type?",
        "since?",
        "until?",
        "actor?",
        "parameters?",
        "limit?: 1-1000",
        "continuation?",
    ] {
        assert!(fields.contains(member), "{member}: {fields}");
    }
    let out = ont::run(&["log".into(), "--help".into()], &b""[..], 0, 0);
    let sub: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(sub["commands"], json!([entry]));
}

#[test]
fn the_mcp_tool_answers_what_the_subcommand_prints() {
    // spec: specs/ont/log.md#R1
    let t = installed();
    apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"t1"}),
    );
    apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":5}}),
    );
    let config = ont::mcp::Config {
        store: t.store().into(),
        now: Some(NOW),
        client: "test".into(),
        read_only: false,
    };
    let mut server = ont::mcp::Server::new(config, &ont::cli::execute);
    for request in [
        json!({}),
        json!({"outcome":"refused","parameters":true}),
        json!({"limit":0}),
    ] {
        let response = server
            .handle_line(
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ont_log","arguments":request}})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
        let (code, stdout, _) = raw(&t, NOW, &["log"], request.to_string().as_bytes());
        assert_eq!(
            response["result"]["content"][0]["text"].as_str().unwrap(),
            stdout.trim_end()
        );
        assert_eq!(response["result"]["isError"], code != 0);
    }
}

#[test]
fn the_role_comes_from_the_request_or_the_environment() {
    // spec: specs/ont/action.md#R12
    // spec: specs/ont/action.md#R15
    // spec: specs/ont/action.md#R17
    if std::env::var_os("ONT_ROLE_TEST").is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_role_comes_from_the_request_or_the_environment",
                "--nocapture",
            ])
            .env("ONT_ROLE", "env-role")
            .env("ONT_ROLE_TEST", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let t = installed();
    for (request_id, role) in [
        ("e1", None),
        ("e2", Some(json!("req-role"))),
        ("e3", Some(Value::Null)),
    ] {
        let mut request = json!({"action_type":"create_tag","parameters":{"label":request_id},"request_id":request_id});
        if let Some(role) = role {
            request["role"] = role;
        }
        let (code, answer) = apply(&t, request);
        assert_eq!(code, 0, "{answer}");
        assert_eq!(answer["result"]["actor_trust"], "uid");
    }
    let actors = t.applied_actors();
    let roles: Vec<&str> = actors.iter().map(|a| a["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["env-role", "req-role", "env-role"]);
    apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":5},"role":"req-role"}),
    );
    apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":6}}),
    );
    let rows = t.refused_rows();
    assert_eq!(rows[0]["actor"]["role"], "req-role");
    assert_eq!(rows[1]["actor"]["role"], "env-role");
    // MCP: the call's `role` wins; without it, the environment.
    let config = ont::mcp::Config {
        store: t.store().into(),
        now: Some(NOW),
        client: "test".into(),
        read_only: false,
    };
    let mut server = ont::mcp::Server::new(config, &ont::cli::execute);
    for (request_id, role) in [("m1", Some("mcp-role")), ("m2", None)] {
        let mut arguments = json!({"action_type":"create_tag","parameters":{"label":request_id},"request_id":request_id});
        if let Some(role) = role {
            arguments["role"] = json!(role);
        }
        server
            .handle_line(
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ont_action_apply","arguments":arguments}})
                    .to_string()
                    .as_bytes(),
            )
            .unwrap();
    }
    let actors = t.applied_actors();
    let roles: Vec<&str> = actors[3..]
        .iter()
        .map(|a| a["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["mcp-role", "env-role"]);
}

#[test]
fn the_role_has_the_bounds_of_agent() {
    // spec: specs/ont/action.md#R14
    // spec: specs/ont/action.md#R17
    let t = installed();
    let long = "r".repeat(65);
    for role in [
        json!(""),
        json!("a b"),
        json!(long),
        json!(5),
        json!(["lead"]),
    ] {
        for verb in ["apply", "validate"] {
            let (code, answer) = run(
                &t,
                &["action", verb],
                &json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"r1","role":role}),
            );
            assert_eq!(code, 2, "{role}");
            assert_eq!(answer["status"], "refused", "{verb} {role}: {answer}");
            assert_eq!(answer["code"], "invalid_request", "{verb} {role}: {answer}");
            assert_eq!(answer["field"], "/role", "{verb} {role}: {answer}");
            assert_eq!(
                answer["rule"], "1 to 64 ASCII characters: letters, digits, '.', '_', ':', '-'",
                "{verb} {role}: {answer}"
            );
            assert!(answer.get("trust_limit").is_none(), "{answer}");
            assert!(
                answer["hint"]
                    .as_str()
                    .is_some_and(|h| h.contains("action_type: string")),
                "{verb} {role}: {answer}"
            );
        }
    }
    let (code, _) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"r1","role":"a.b_c:d-1"}),
    );
    assert_eq!(code, 0);
    let config = ont::mcp::Config {
        store: t.store().into(),
        now: Some(NOW),
        client: "test".into(),
        read_only: false,
    };
    let mut server = ont::mcp::Server::new(config, &ont::cli::execute);
    for role in [json!(5), json!("a b")] {
        let response = server
            .handle_line(
                json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ont_action_validate",
                    "arguments":{"action_type":"create_tag","parameters":{"label":"a"},"role":role}}})
                .to_string()
                .as_bytes(),
            )
            .unwrap();
        let text: Value =
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(text["field"], "/role", "{text}");
    }
    let mut ctx = Context::new(PathBuf::from(t.store()), NOW);
    ctx.role = Some("bad role".into());
    let request = ont::action::ValidateActionRequest {
        op: None,
        action_type: "create_tag".into(),
        domain: None,
        parameters: json!({"label":"a"}),
        agent: None,
        session: None,
        expected: None,
        request_id: None,
    };
    match ont::action::validate_action(&ctx, &request) {
        Err(Failure::Refused(r)) => assert_eq!(r.extra["field"], "/role"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_role_criterion_holds_for_that_actor() {
    // spec: specs/ont/action.md#R6
    // spec: specs/ont/action.md#R15
    let t = installed();
    let request = |role: Option<&str>| {
        let mut r = json!({"action_type":"lead_tag","parameters":{"label":"l"},"request_id":"l1"});
        if let Some(role) = role {
            r["role"] = json!(role);
        }
        r
    };
    for (role, valid) in [(None, false), (Some("worker"), false), (Some("lead"), true)] {
        let (_, answer) = run(&t, &["action", "validate"], &request(role));
        assert_eq!(answer["result"]["valid"], valid, "{role:?} {answer}");
    }
    let (code, answer) = apply(&t, request(Some("worker")));
    assert_eq!(code, 2);
    assert_eq!(answer["failed"], json!(["lead_only"]), "{answer}");
    let (code, answer) = apply(&t, request(Some("lead")));
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["result"]["outcome"], "applied");
}

#[test]
fn without_a_role_ids_and_lines_are_as_before() {
    // spec: specs/ont/action.md#R16
    let with = installed();
    let without = installed();
    let request = json!({"action_type":"create_tag","parameters":{"label":"same"},"request_id":"same","agent":"ag"});
    let mut with_role = request.clone();
    with_role["role"] = json!("lead");
    let (_, a) = apply(&with, with_role);
    let (_, b) = apply(&without, request);
    assert_eq!(a["result"]["action_id"], b["result"]["action_id"]);
    assert_eq!(a["result"]["edits"], b["result"]["edits"]);
    assert_eq!(a["result"]["actor_trust"], "uid");
    let without_actor = without.applied_actors().remove(0);
    assert_eq!(without_actor, actor(Some("ag"), None, None));
    let with_actor = with.applied_actors().remove(0);
    assert_eq!(with_actor["role"], "lead");
    assert_eq!(with_actor["actor_trust"], "uid");
}

#[test]
fn log_rows_carry_the_host_and_filter_by_it() {
    // spec: specs/ont/log.md#R13
    // spec: specs/ont/log.md#R1
    let t = installed();
    let (code, answer) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"h1","agent":"ag"}),
    );
    assert_eq!(code, 0, "{answer}");
    let (code, _) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":5},"request_id":"h2"}),
    );
    assert_eq!(code, 2);
    // An old-form actor (no host, no claimed) stored in action_log.
    let mut store = ont_sql::Store::open(Path::new(&t.store())).unwrap();
    store
        .write("work", |w| {
            w.log_action(&ont_sql::ActionRow {
                action_id: None,
                action_type: "create_tag".into(),
                actor: json!({"actor_trust":"self_reported","client":"cli","principal":"agent"}),
                submitted_at: 900,
                parameters: json!({"label": 5}),
                basis: json!([]),
                edits: Vec::new(),
                outcome: "refused".into(),
                code: Some("invalid_parameter".into()),
                failed: None,
                request_id: Some("old1".into()),
                elapsed_ms: None,
                functions: Vec::new(),
            })
            .map(|_| ())
        })
        .unwrap();
    drop(store);

    let here = json!({"host":node()});
    let applied = log(&t, json!({"actor":here}));
    assert_eq!(applied["rows"].as_array().unwrap().len(), 1, "{applied}");
    assert_eq!(applied["rows"][0]["actor"], actor(Some("ag"), None, None));
    let refused = log(&t, json!({"outcome":"refused","actor":here}));
    let rows = refused["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{refused}");
    assert_eq!(rows[0]["request_id"], "h2");
    assert_eq!(rows[0]["actor"], actor(None, None, None));
    for outcome in ["applied", "refused"] {
        let none = log(
            &t,
            json!({"outcome":outcome,"actor":{"host":"no-such-node-0"}}),
        );
        assert_eq!(none["rows"], json!([]), "{none}");
    }
    let all = log(&t, json!({"outcome":"refused"}));
    let rows = all["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{all}");
    let old_row = rows.iter().find(|r| r["request_id"] == "old1").unwrap();
    assert_eq!(
        old_row["actor"],
        json!({"actor_trust":"self_reported","client":"cli","principal":"agent"})
    );
    assert!(old_row["actor"].get("host").is_none() && old_row["actor"].get("claimed").is_none());
}
