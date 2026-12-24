//! Action tests: temporary stores only, through `ont::run` and the
//! public library API.
#![allow(clippy::unwrap_used)]
use ont::{Context, Failure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const FIXTURE: &[u8] = include_bytes!("fixtures/action-work.json");
const EXAMPLE: &[u8] = include_bytes!("../../ont-core/tests/schema-fixtures/example.json");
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
            "ont-action-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        Self(dir)
    }
    fn store(&self) -> String {
        self.0.join("sql").display().to_string()
    }
    fn store_path(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn db(&self) -> PathBuf {
        self.0.join("sql").join("work.sqlite")
    }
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
    fn file(&self, name: &str, bytes: &[u8]) -> String {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).unwrap();
        p.display().to_string()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn run(args: &[&str], stdin: &[u8]) -> (i32, Value) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let out = ont::run(&args, stdin, 0, 0);
    let value: Value = if out.stdout.trim().is_empty() {
        json!({"stderr": out.stderr})
    } else {
        serde_json::from_str(out.stdout.trim()).unwrap()
    };
    (out.code, value)
}
fn run_store(t: &Temp, cmd: &[&str], stdin: &Value) -> (i32, Value) {
    let store = t.store();
    let now = NOW.to_string();
    let mut args: Vec<&str> = vec!["--store", &store, "--now", &now];
    args.extend_from_slice(cmd);
    run(&args, &serde_json::to_vec(stdin).unwrap())
}
fn install(t: &Temp) -> Value {
    install_bytes(t, FIXTURE)
}
fn install_bytes(t: &Temp, bytes: &[u8]) -> Value {
    let pin = ont_sql::Store::open(&t.store_path())
        .unwrap()
        .install_schema(
            bytes,
            &ont_sql::Install {
                installed_at: NOW,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    json!({"status":"ok","pin":pin})
}
fn ns() -> ont_core::Namespace {
    ont_core::Namespace {
        instance: "vps://palantirkc".into(),
        account: "root".into(),
    }
}
fn task_id() -> Value {
    json!({"object_type":"task","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"task1"})
}
fn id_json(object_type: &str, key: &str) -> Value {
    json!({"object_type":object_type,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn append_task(t: &Temp) {
    use ont_core::{Coverage, Knowledge, Lineage, Observation, Scope};
    let mut store = ont_sql::Store::open(&t.store_path()).unwrap();
    let fields = BTreeMap::from([
        (
            "directory".to_string(),
            Knowledge::Value(json!("/tmp/task1")),
        ),
        ("state_sha256".to_string(), Knowledge::Value(json!("abc"))),
        (
            "checkpoint_line".to_string(),
            Knowledge::Value(json!("line")),
        ),
    ]);
    store
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: "task".into(),
                key: "task1".into(),
                scope: Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                observation: Observation {
                    revision: "r1".into(),
                    source_revision: "s1".into(),
                    observed_at: 10,
                    fresh_until: 2000,
                    change: ont_core::Change::Initial,
                    supersedes: None,
                    coverage: Coverage::Complete,
                    fields,
                    lineage: Lineage {
                        artifact_sha256: "a".repeat(64),
                        pointer: "/0".into(),
                    },
                },
                ingested_at: 15,
            })
            .map(|_| ())
        })
        .unwrap();
}
fn setup() -> Temp {
    let t = Temp::new();
    install(&t);
    append_task(&t);
    t
}
fn apply(t: &Temp, body: Value) -> (i32, Value) {
    run_store(t, &["action", "apply"], &body)
}
fn counts(t: &Temp) -> (usize, usize) {
    let conn = ont_sql::rusqlite::Connection::open(t.db()).unwrap();
    let log: usize = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE outcome='applied'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let holds: usize = conn
        .query_row("SELECT count(*) FROM heads WHERE type='hold'", [], |r| {
            r.get(0)
        })
        .unwrap();
    (log, holds)
}

#[test]
fn list_validate_apply_and_failed_criterion_writes_nothing() {
    // spec: specs/ont/action.md#R1
    // spec: specs/ont/action.md#R2
    // spec: specs/ont/action.md#R3
    // spec: specs/ont/action.md#R4
    let t = setup();
    let (code, ans) = run_store(
        &t,
        &["action", "list", "--full"],
        &json!({"op":"list_actions"}),
    );
    assert_eq!(code, 0, "{ans}");
    let names: Vec<&str> = ans["result"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"set_hold"), "{names:?}");
    let set_hold = ans["result"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "set_hold")
        .unwrap();
    assert_eq!(set_hold["edits_object_types"], json!(["hold"]));
    assert_eq!(set_hold["criteria"][0]["code"], "task_not_current");
    // describe lists action types too.
    let (code, ans) = run_store(&t, &["describe"], &json!({}));
    assert_eq!(code, 0, "{ans}");
    assert!(
        ans["result"]["action_types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "set_hold")
    );
    // Validate a good set_hold.
    let body = json!({"op":"validate_action","action_type":"set_hold","agent":"lead-exec",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}});
    let (code, ans) = run_store(&t, &["action", "validate"], &body);
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["valid"], true, "{ans}");
    assert!(
        ans["result"]["criteria"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["passed"] == true)
    );
    assert_eq!(counts(&t), (0, 0), "validate writes nothing");
    // Apply it.
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"set_hold","agent":"lead-exec",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["outcome"], "applied");
    let hold_key = ans["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string();
    // Duplicate active hold: criterion fails, nothing written.
    let before = counts(&t);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(code, 2, "{ans}");
    assert_eq!(ans["code"], "submission_criteria");
    assert_eq!(ans["failed"], json!(["duplicate_active_hold"]));
    assert_eq!(counts(&t), before);
    // Search returns the hold; get shows it.
    let (code, ans) = run_store(
        &t,
        &["search"],
        &json!({"op":"search","object_type":"hold","where":{"eq":["status","active"]}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["objects"].as_array().unwrap().len(), 1);
    let (code, ans) = run_store(&t, &["get"], &json!({"id": id_json("hold", &hold_key)}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(
        ans["result"]["objects"][0]["observations"][0]["fields"]["status"]["value"],
        "active"
    );
}

#[test]
fn expected_conflict_forbidden_and_invalid_parameters() {
    // spec: specs/ont/action.md#R4
    let t = setup();
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(code, 0, "{ans}");
    let hold_key = ans["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string();
    let hold_rev = ans["result"]["edits"][0]["revision"]
        .as_str()
        .unwrap()
        .to_string();
    let expected = json!([{"id": id_json("hold", &hold_key), "revision": hold_rev}]);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"lift_hold",
        "parameters":{"hold": id_json("hold", &hold_key)}, "expected": expected}),
    );
    assert_eq!(code, 0, "{ans}");
    // Second apply with the same expected: revision_conflict.
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"lift_hold",
        "parameters":{"hold": id_json("hold", &hold_key)},
        "expected": [{"id": id_json("hold", &hold_key), "revision": hold_rev}]}),
    );
    assert_eq!(code, 2, "{ans}");
    assert_eq!(ans["code"], "revision_conflict");
    assert_eq!(ans["id"]["native_key"], hold_key);
    // Wrong type and missing required.
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":42,"until":"later"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str(), ans["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("effect")),
        "{ans}"
    );
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"x"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str(), ans["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("until")),
        "{ans}"
    );
    // Missing grant.
    let t2 = Temp::new();
    let mut variant: Value = serde_json::from_slice(FIXTURE).unwrap();
    variant["grants"][0]["actions"] = json!(["record_note"]);
    install_bytes(&t2, &serde_json::to_vec(&variant).unwrap());
    append_task(&t2);
    let (code, ans) = apply(
        &t2,
        json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("action_forbidden")),
        "{ans}"
    );
}

#[test]
fn create_modify_delete_history_and_search() {
    // spec: specs/ont/action.md#R7
    // spec: specs/ont/action.md#R87
    let t = setup();
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_note",
        "parameters":{"title":"first","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    let note_key = ans["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string();
    let note_id = id_json("note", &note_key);
    // Modify through create-or-modify with the note reference.
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"upsert_note",
        "parameters":{"note":note_id,"title":"second","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    // Set then clear the reference.
    let (code, _) = apply(
        &t,
        json!({"op":"apply_action","action_type":"link_note",
        "parameters":{"note":note_id,"task":task_id()}}),
    );
    assert_eq!(code, 0);
    let (code, _) = apply(
        &t,
        json!({"op":"apply_action","action_type":"clear_note_task",
        "parameters":{"note":note_id}}),
    );
    assert_eq!(code, 0);
    // Delete.
    let (code, _) = apply(
        &t,
        json!({"op":"apply_action","action_type":"delete_note",
        "parameters":{"note":note_id}}),
    );
    assert_eq!(code, 0);
    let (code, ans) = run_store(&t, &["get"], &json!({"id": note_id}));
    assert_eq!(code, 0, "{ans}");
    let obs = ans["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap();
    assert!(obs.len() >= 4, "{obs:?}");
    assert_eq!(obs[0]["fields"]["title"]["value"], "first");
    assert_eq!(obs[1]["fields"]["title"]["value"], "second");
    assert_eq!(obs.last().unwrap()["change"], "retraction");
    let (code, ans) = run_store(
        &t,
        &["search"],
        &json!({"op":"search","object_type":"note","where":{"eq":["title","second"]}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["objects"].as_array().unwrap().len(), 0);
}

#[test]
fn create_or_modify_creates_then_modifies_and_tag_key_from_action_id() {
    // spec: specs/ont/action.md#R7
    let t = setup();
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"upsert_note",
        "parameters":{"title":"made","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["edits"][0]["change"], "initial");
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"create_tag",
        "parameters":{"label":"hello"}}),
    );
    assert_eq!(code, 0, "{ans}");
    let mytag = ans["result"]["action_id"].as_str().unwrap().to_string();
    assert_eq!(ans["result"]["edits"][0]["id"]["native_key"], mytag);
    let (code, ans) = run_store(&t, &["get"], &json!({"id": id_json("tag", &mytag)}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(
        ans["result"]["objects"][0]["observations"][0]["fields"]["label"]["value"],
        "hello"
    );
}

#[test]
fn idempotent_retry_reused_validate_equals_apply_and_log_line() {
    // spec: specs/ont/action.md#R18
    // spec: specs/ont/action.md#R9
    // spec: specs/ont/action.md#R10
    // spec: specs/ont/action.md#R11
    let t = setup();
    // validate == apply edits (deterministic allocation, no request_id).
    let (code, v) = run_store(
        &t,
        &["action", "validate"],
        &json!({"op":"validate_action","action_type":"record_note",
        "parameters":{"title":"same","task":task_id()}}),
    );
    assert_eq!(code, 0, "{v}");
    let (code, a) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_note",
        "parameters":{"title":"same","task":task_id()}}),
    );
    assert_eq!(code, 0, "{a}");
    assert_eq!(v["result"]["edits"], a["result"]["edits"]);
    // Idempotent retry with request_id.
    let body = json!({"op":"apply_action","action_type":"record_note","request_id":"req-1",
        "parameters":{"title":"once","task":task_id()}});
    let (code, first) = apply(&t, body.clone());
    assert_eq!(code, 0, "{first}");
    let before = counts(&t);
    let (code, second) = apply(&t, body);
    assert_eq!(code, 0, "{second}");
    assert_eq!(second["result"]["outcome"], "already_applied");
    assert_eq!(second["result"]["action_id"], first["result"]["action_id"]);
    assert_eq!(counts(&t), before, "retry writes nothing");
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_note","request_id":"req-1",
        "parameters":{"title":"different","task":task_id()}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("request_id_reused")),
        "{ans}"
    );
    // Mode 0600 on the domain database file.
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(t.db()).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn source_owned_rule_refused_by_schema_check_and_old_store_opens() {
    let t = Temp::new();
    let mut bad: Value = serde_json::from_slice(FIXTURE).unwrap();
    bad["action_types"]["edit_task"] = json!({
        "parameters": {}, "submission_criteria": [],
        "rules": [{"create_object": "task", "set": {}}]
    });
    bad["grants"][0]["actions"] = json!(["edit_task"]);
    let file = t.file("bad.json", &serde_json::to_vec(&bad).unwrap());
    let (code, ans) = run(&["--store", &t.store(), "schema", "check", &file], b"");
    assert_eq!(code, 2, "{ans}");
    assert!(
        ans.to_string().contains("action_edits_source_owned"),
        "{ans}"
    );
    let mut store = ont_sql::Store::open(&t.store_path()).unwrap();
    store
        .install_schema(
            FIXTURE,
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    drop(store);
    append_task(&t);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_note",
        "parameters":{"title":"old-store","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    let t2 = Temp::new();
    let file = t2.file("example.json", EXAMPLE);
    let (code, ans) = run(&["--store", &t2.store(), "schema", "check", &file], b"");
    assert_eq!(code, 0, "{ans}");
    assert_eq!(
        ans["pin"]["sha256"],
        "1f7c885dc163d8d6ffbaceb573f178bc239d890069effe93c8f1626ee0132ad0"
    );
}

#[test]
fn embedding_uses_only_public_library_items() {
    // spec: specs/ont/schema-language.md#R20
    // spec: specs/ont/schema-language.md#R22
    let t = Temp::new();
    let mut store = ont_sql::Store::open(&t.store_path()).unwrap();
    store
        .install_schema(
            FIXTURE,
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    drop(store);
    append_task(&t);
    let mut ctx = Context::new(t.store_path(), NOW);
    ctx.client = "embed-test".into();
    ctx.agent = Some("embedder".into());
    let list = ont::action::list_actions(
        &ctx,
        &ont::action::ListActionsRequest {
            op: None,
            domain: None,
        },
    )
    .unwrap();
    let ont::Answer::Enveloped { result, .. } = list else {
        panic!("enveloped")
    };
    assert!(
        result["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "set_hold")
    );
    let val = ont::action::validate_action(
        &ctx,
        &ont::action::ValidateActionRequest {
            op: None,
            action_type: "record_note".into(),
            domain: None,
            parameters: json!({"title":"embedded","task":task_id()}),
            agent: None,
            session: Some("s1".into()),
            expected: None,
            request_id: None,
        },
    )
    .unwrap();
    let ont::Answer::Enveloped { result, .. } = val else {
        panic!("enveloped")
    };
    assert_eq!(result["valid"], true);
    let app = ont::action::apply_action(
        &ctx,
        &ont::action::ApplyActionRequest {
            op: None,
            action_type: "record_note".into(),
            domain: None,
            parameters: json!({"title":"embedded","task":task_id()}),
            agent: None,
            session: Some("s1".into()),
            expected: None,
            request_id: None,
        },
    )
    .unwrap();
    let ont::Answer::Enveloped { result, .. } = app else {
        panic!("enveloped")
    };
    assert_eq!(result["outcome"], "applied");
    let note_key = result["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string();
    let got = ont::get::get(
        &ctx,
        &ont::get::GetRequest {
            op: None,
            id: serde_json::from_value(id_json("note", &note_key)).unwrap(),
        },
    )
    .unwrap();
    let ont::Answer::Enveloped { result, .. } = got else {
        panic!("enveloped")
    };
    assert_eq!(
        result["objects"][0]["observations"][0]["fields"]["title"]["value"],
        "embedded"
    );
    let found = ont::search::search(
        &ctx,
        &ont::search::SearchRequest {
            op: None,
            object_type: "note".into(),
            filter: Some(ont::search::Filter::Eq("title".into(), json!("embedded"))),
            limit: None,
            continuation: None,
        },
    )
    .unwrap();
    let ont::Answer::Enveloped { result, .. } = found else {
        panic!("enveloped")
    };
    assert_eq!(result["objects"].as_array().unwrap().len(), 1);
    let actors = t.applied_actors();
    assert_eq!(actors[0]["client"], "embed-test");
    assert_eq!(actors[0]["session"], "s1");
}

fn full_counts(t: &Temp) -> (usize, Vec<usize>) {
    let conn = ont_sql::rusqlite::Connection::open(t.db()).unwrap();
    let log: usize = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE outcome='applied'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let types = ["hold", "note", "tag", "widget", "probe"];
    let heads = types
        .iter()
        .map(|ty| {
            conn.query_row("SELECT count(*) FROM heads WHERE type=?1", [ty], |r| {
                r.get(0)
            })
            .unwrap()
        })
        .collect();
    (log, heads)
}
fn assert_nothing_written(t: &Temp, before: &(usize, Vec<usize>)) {
    assert_eq!(&full_counts(t), before);
}
fn make_note(t: &Temp, title: &str) -> (String, Value) {
    let (code, ans) = apply(
        t,
        json!({"op":"apply_action","action_type":"record_note","parameters":{"title":title,"task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    let key = ans["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string();
    let id = id_json("note", &key);
    (key, id)
}

#[test]
fn b3_criteria_tri_state_and_literal_operands() {
    // spec: specs/ont/action.md#R6
    // spec: specs/ont/action.md#R85
    let t = setup();
    // Missing label property: ge, none and any are unevaluable.
    let (_, note_id) = make_note(&t, "first");
    for action in [
        "check_note_label_ge",
        "check_note_label_none",
        "check_note_label_any",
    ] {
        let before = full_counts(&t);
        let (code, ans) = apply(
            &t,
            json!({"op":"apply_action","action_type":action,"parameters":{"note":note_id}}),
        );
        assert_eq!(
            (code, ans["code"].as_str()),
            (2, Some("criterion_not_evaluable")),
            "{action} {ans}"
        );
        assert_nothing_written(&t, &before);
    }
    // Retracted object: ne is unevaluable.
    let (code, _) = apply(
        &t,
        json!({"op":"apply_action","action_type":"delete_note","parameters":{"note":note_id}}),
    );
    assert_eq!(code, 0);
    let before = full_counts(&t);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"check_note_ne","parameters":{"note":note_id}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("criterion_not_evaluable")),
        "{ans}"
    );
    assert_nothing_written(&t, &before);
    // Reverse hazard and numeric equality on probes.
    let t = setup();
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"create_probe","parameters":{"kind":"hello","note":"hello","count":1}}),
    );
    assert_eq!(code, 0, "{ans}");
    let probe_id = ans["result"]["edits"][0]["id"].clone();
    let before = full_counts(&t);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"check_probe_kind","parameters":{"probe":probe_id}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("submission_criteria")),
        "{ans}"
    );
    assert_nothing_written(&t, &before);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"check_probe_count","parameters":{"probe":probe_id}}),
    );
    assert_eq!(code, 0, "{ans}");
    // Explicit $param.property with two reference parameters.
    let t = setup();
    let (_, note_id) = make_note(&t, "first");
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"check_note_explicit","parameters":{"note":note_id,"task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    // Schema check refuses a bare name with two reference parameters.
    let mut variant: Value = serde_json::from_slice(FIXTURE).unwrap();
    variant["action_types"]["check_multi_bare"] = json!({
        "parameters":{"note":{"type":{"ref":"note"},"required":true},"task":{"type":{"ref":"task"},"required":true}},
        "submission_criteria":[{"code":"x","message":"x","all":[{"eq":["title","first"]}]}],
        "rules":[{"modify_object":"note","set":{"title":"z"}}]
    });
    variant["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!("check_multi_bare"));
    let file = t.file("multi.json", &serde_json::to_vec(&variant).unwrap());
    let (code, ans) = run(&["--store", &t.store(), "schema", "check", &file], b"");
    assert_eq!(code, 2, "{ans}");
}

#[test]
fn b4_pattern_optional_and_create_or_modify_pointer_key() {
    let t = setup();
    let before = full_counts(&t);
    let (code, v) = run_store(
        &t,
        &["action", "validate"],
        &json!({"op":"validate_action","action_type":"record_shout","parameters":{"word":"abc"}}),
    );
    assert_eq!(
        (code, v["code"].as_str(), v["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("word")),
        "{v}"
    );
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_shout","parameters":{"word":"abc"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str(), ans["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("word")),
        "{ans}"
    );
    assert_nothing_written(&t, &before);
    // An absent optional parameter leaves the create property without a value.
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_note_optlabel","parameters":{"title":"x","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    let id = ans["result"]["edits"][0]["id"].clone();
    let (_, note) = run_store(&t, &["get"], &json!({"id":id}));
    assert!(
        note["result"]["objects"][0]["observations"][0]["fields"]
            .get("label")
            .is_none(),
        "{note}"
    );
    // create_or_modify with the key from its required widget reference.
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"upsert_widget","parameters":{"spec":id_json("widget", "w1"),"title":"first"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["edits"][0]["change"], "initial");
    assert_eq!(ans["result"]["edits"][0]["id"]["native_key"], "w1");
    let (code, v) = run_store(
        &t,
        &["action", "validate"],
        &json!({"op":"validate_action","action_type":"upsert_widget","parameters":{"spec":id_json("widget", "w1"),"title":"second"}}),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["result"]["edits"][0]["change"], "update");
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"upsert_widget","parameters":{"spec":id_json("widget", "w1"),"title":"second"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["edits"][0]["change"], "update");
}

#[test]
fn b5_same_request_id_different_agent_is_own_action() {
    // spec: specs/ont/action.md#R9
    // spec: specs/ont/action.md#R12
    let t = setup();
    let body_a = json!({"op":"apply_action","action_type":"record_note","agent":"agent-a","request_id":"shared-1","parameters":{"title":"once","task":task_id()}});
    let (code, a) = apply(&t, body_a.clone());
    assert_eq!(code, 0, "{a}");
    let mut body_b = body_a.clone();
    body_b["agent"] = json!("agent-b");
    let (code, b) = apply(&t, body_b);
    assert_eq!(code, 0, "{b}");
    assert_eq!(b["result"]["outcome"], "applied");
    assert_ne!(b["result"]["action_id"], a["result"]["action_id"]);
    let (code, again) = apply(&t, body_a);
    assert_eq!(code, 0, "{again}");
    assert_eq!(again["result"]["outcome"], "already_applied");
    assert_eq!(again["result"]["action_id"], a["result"]["action_id"]);
    assert_eq!(t.applied_actors().len(), 2);
}

#[test]
fn refusals_write_nothing() {
    // spec: specs/ont/action.md#R4
    let t = setup();
    let (_, note_id) = make_note(&t, "first");
    let cases: Vec<(Value, &str)> = vec![
        (
            json!({"op":"apply_action","action_type":"no_such","parameters":{}}),
            "unknown_action",
        ),
        (
            json!({"op":"apply_action","action_type":"record_note","parameters":{"title":42,"task":task_id()}}),
            "invalid_parameter",
        ),
        (
            json!({"op":"apply_action","action_type":"check_note_ne","parameters":{"note":note_id},"expected":[{"id":note_id,"revision":"stale"}]}),
            "revision_conflict",
        ),
    ];
    for (body, want) in cases {
        let before = full_counts(&t);
        let (code, ans) = apply(&t, body);
        assert_eq!((code, ans["code"].as_str()), (2, Some(want)), "{ans}");
        assert_nothing_written(&t, &before);
    }
    // submission_criteria
    let (code, _) = apply(
        &t,
        json!({"op":"apply_action","action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(code, 0);
    let before = full_counts(&t);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("submission_criteria")),
        "{ans}"
    );
    assert_nothing_written(&t, &before);
    // request_id_reused (same actor, different content)
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_note","request_id":"reuse-1","parameters":{"title":"a","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    let before = full_counts(&t);
    let (code, ans) = apply(
        &t,
        json!({"op":"apply_action","action_type":"record_note","request_id":"reuse-1","parameters":{"title":"b","task":task_id()}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("request_id_reused")),
        "{ans}"
    );
    assert_nothing_written(&t, &before);
    // action_forbidden on a limited grant store
    let t2 = Temp::new();
    let mut variant: Value = serde_json::from_slice(FIXTURE).unwrap();
    variant["grants"][0]["actions"] = json!(["record_note"]);
    install_bytes(&t2, &serde_json::to_vec(&variant).unwrap());
    append_task(&t2);
    let before = full_counts(&t2);
    let (code, ans) = apply(
        &t2,
        json!({"op":"apply_action","action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("action_forbidden")),
        "{ans}"
    );
    assert_nothing_written(&t2, &before);
}

fn refusal_code(f: &Failure) -> &'static str {
    match f {
        Failure::Refused(r) => r.code,
        Failure::Internal(_) => "internal",
    }
}
fn lib_apply(ctx: &Context, body: Value) -> Result<Value, Failure> {
    let req: ont::action::ApplyActionRequest = serde_json::from_value(body).unwrap();
    match ont::action::apply_action(ctx, &req)? {
        ont::Answer::Enveloped { result, .. } => Ok(result),
        _ => panic!("enveloped"),
    }
}

#[test]
fn b6_paged_linked_scan_still_refuses_and_snapshot_too_large() {
    // spec: specs/ont/action.md#R30
    // spec: specs/ont/action.md#R31
    let t = setup();
    let mut key_effect: Vec<(String, String)> = Vec::new();
    for effect in ["merge", "freeze", "audit"] {
        let (code, ans) = apply(
            &t,
            json!({"op":"apply_action","action_type":"set_hold","parameters":{"task":task_id(),"effect":effect,"until":"later"}}),
        );
        assert_eq!(code, 0, "{ans}");
        key_effect.push((
            ans["result"]["edits"][0]["id"]["native_key"]
                .as_str()
                .unwrap()
                .to_string(),
            effect.to_string(),
        ));
    }
    key_effect.sort();
    let deciding = key_effect.last().unwrap().1.clone();
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 100);
    let err = lib_apply(
        &ctx,
        json!({"action_type":"set_hold","parameters":{"task":task_id(),"effect":deciding,"until":"later"}}),
    )
    .unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
    // Hard bound: more scanned heads than the bound refuses, writing nothing.
    let before = full_counts(&t);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 2);
    let err = lib_apply(
        &ctx,
        json!({"action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    )
    .unwrap_err();
    assert_eq!(refusal_code(&err), "snapshot_too_large", "{err:?}");
    assert_nothing_written(&t, &before);
}

#[test]
fn b4_validate_with_request_id_equals_apply_and_actor_bounds() {
    // spec: specs/ont/action.md#R2
    // spec: specs/ont/action.md#R14
    let t = setup();
    let ctx = Context::new(t.store_path(), NOW);
    let vreq = ont::action::ValidateActionRequest {
        op: None,
        action_type: "record_note".into(),
        domain: None,
        parameters: json!({"title":"rid","task":task_id()}),
        agent: Some("agent-a".into()),
        session: None,
        expected: None,
        request_id: Some("val-1".into()),
    };
    let v = ont::action::validate_action(&ctx, &vreq).unwrap();
    let ont::Answer::Enveloped { result: vres, .. } = v else {
        panic!("enveloped")
    };
    let areq = ont::action::ApplyActionRequest {
        op: None,
        action_type: "record_note".into(),
        domain: None,
        parameters: json!({"title":"rid","task":task_id()}),
        agent: Some("agent-a".into()),
        session: None,
        expected: None,
        request_id: Some("val-1".into()),
    };
    let a = ont::action::apply_action(&ctx, &areq).unwrap();
    let ont::Answer::Enveloped { result: ares, .. } = a else {
        panic!("enveloped")
    };
    assert_eq!(vres["edits"], ares["edits"]);
    assert_eq!(ares["outcome"], "applied");
    // Library-path actor bounds.
    let mut bad_ctx = Context::new(t.store_path(), NOW);
    bad_ctx.agent = Some("bad agent!".into());
    let mut no_agent_req = areq.clone();
    no_agent_req.agent = None;
    no_agent_req.request_id = Some("val-2".into());
    let err = ont::action::apply_action(&bad_ctx, &no_agent_req).unwrap_err();
    assert_eq!(refusal_code(&err), "invalid_request");
    let big = json!({"action_type":"record_note","parameters":{"title":"x".repeat(70_000),"task":task_id()}});
    let err = lib_apply(&ctx, big).unwrap_err();
    assert_eq!(refusal_code(&err), "invalid_request");
}

#[test]
fn n2_retry_id_length_prefixed_distinguishes_colon_fields() {
    // spec: specs/ont/action.md#R9
    let t = setup();
    let mut ctx_a = Context::new(t.store_path(), NOW);
    ctx_a.client = "a:b".into();
    let r_a = lib_apply(
        &ctx_a,
        json!({"action_type":"record_note","parameters":{"title":"n2","task":task_id()},"request_id":"n2-rid"}),
    )
    .unwrap();
    let mut ctx_b = Context::new(t.store_path(), NOW);
    ctx_b.client = "a".into();
    let r_b = lib_apply(
        &ctx_b,
        json!({"action_type":"record_note","parameters":{"title":"n2","task":task_id()},"agent":"b:","request_id":"n2-rid"}),
    )
    .unwrap();
    assert_eq!(r_a["outcome"], "applied", "{r_a}");
    assert_eq!(r_b["outcome"], "applied", "{r_b}");
    assert_ne!(r_a["action_id"], r_b["action_id"]);
    assert_eq!(t.applied_actors().len(), 2);
}

fn task_obs() -> ont_core::Observation {
    ont_core::Observation {
        revision: "r1".into(),
        source_revision: "s1".into(),
        observed_at: 10,
        fresh_until: 2000,
        change: ont_core::Change::Initial,
        supersedes: None,
        coverage: ont_core::Coverage::Complete,
        fields: BTreeMap::from([
            (
                "directory".to_string(),
                ont_core::Knowledge::Value(json!("/tmp/task1")),
            ),
            (
                "state_sha256".to_string(),
                ont_core::Knowledge::Value(json!("abc")),
            ),
            (
                "checkpoint_line".to_string(),
                ont_core::Knowledge::Value(json!("line")),
            ),
        ]),
        lineage: ont_core::Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: "/0".into(),
        },
    }
}

fn g4_append_hold(t: &Temp, key: &str, task: Value, partial: bool) {
    let mut observation = task_obs();
    observation.coverage = if partial {
        ont_core::Coverage::Partial
    } else {
        ont_core::Coverage::Complete
    };
    observation.fields = BTreeMap::from([
        ("task".into(), ont_core::Knowledge::Value(task)),
        ("effect".into(), ont_core::Knowledge::Value(json!("merge"))),
        ("until".into(), ont_core::Knowledge::Value(json!("later"))),
        ("status".into(), ont_core::Knowledge::Value(json!("active"))),
    ]);
    let mut store = ont_sql::Store::open(&t.store_path()).unwrap();
    store
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: "hold".into(),
                key: key.into(),
                scope: ont_core::Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                observation,
                ingested_at: NOW,
            })
            .map(|_| ())
        })
        .unwrap();
}
fn g4_setup() -> Temp {
    let t = setup();
    let mut store = ont_sql::Store::open(&t.store_path()).unwrap();
    store
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: "task".into(),
                key: "task2".into(),
                scope: ont_core::Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                observation: task_obs(),
                ingested_at: NOW,
            })
            .map(|_| ())
        })
        .unwrap();
    drop(store);
    for i in 0..40 {
        g4_append_hold(&t, &format!("b{i:02}"), id_json("task", "task2"), false);
    }
    t
}
fn g4_request(task: Value) -> Value {
    json!({"action_type":"set_hold","parameters":{"task":task,"effect":"merge","until":"later"}})
}
#[test]
fn g4_linked_loads_only_the_targets_heads() {
    // spec: specs/ont/action.md#R29
    let t = g4_setup();
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let result = lib_apply(&ctx, g4_request(task_id())).unwrap();
    assert_eq!(result["outcome"], "applied");
}
#[test]
fn g4_linked_still_refuses_on_a_duplicate() {
    let t = g4_setup();
    g4_append_hold(&t, "a", task_id(), false);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let err = lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
}
#[test]
fn g4_partial_head_and_old_version_head_of_the_target_are_judged() {
    // spec: specs/ont/action.md#R29
    let t = g4_setup();
    g4_append_hold(&t, "a-partial", task_id(), true);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let err = lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
    let t = g4_setup();
    g4_append_hold(&t, "a-old", task_id(), false);
    g4_next_version(&t);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let err = lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
}
/// The fixture's schema again, as version 2.
fn g4_next_version(t: &Temp) {
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    schema["version"] = json!(2);
    install_bytes(t, &serde_json::to_vec(&schema).unwrap());
}
#[test]
fn g4_heads_of_an_older_version_with_another_target_are_not_loaded() {
    // spec: specs/ont/action.md#R29
    let t = g4_setup();
    g4_next_version(&t);
    // 40 holds of version 1 on task2; a snapshot of at most 3 heads.
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let result = lib_apply(&ctx, g4_request(task_id())).unwrap();
    assert_eq!(result["outcome"], "applied");
}
#[test]
fn g4_a_list_stored_before_the_property_became_one_reference_is_still_judged() {
    // spec: specs/ont/action.md#R29
    let t = Temp::new();
    let mut listed: Value = serde_json::from_slice(FIXTURE).unwrap();
    listed["object_types"]["hold"]["properties"]["task"]["type"] = json!({"array":{"ref":"task"}});
    listed["link_types"]["hold_task"]["cardinality"] = json!("many_to_many");
    listed["action_types"]["set_hold"]["rules"][0]["set"]["task"] = json!(["$task"]);
    install_bytes(&t, &serde_json::to_vec(&listed).unwrap());
    append_task(&t);
    g4_append_hold(&t, "list", json!([task_id()]), false);
    g4_next_version(&t);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let err = lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
}
#[test]
fn g4_reference_key_order() {
    let t = g4_setup();
    g4_append_hold(&t, "a", task_id(), false);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    for raw in [
        r#"{"object_type":"task","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"task1"}"#,
        r#"{"native_key":"task1","namespace":{"account":"root","instance":"vps://palantirkc"},"object_type":"task"}"#,
    ] {
        let err = lib_apply(&ctx, g4_request(serde_json::from_str(raw).unwrap())).unwrap_err();
        assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
    }
}

#[test]
fn g4_list_reference_retains_type_scan() {
    // spec: specs/ont/action.md#R29
    let t = Temp::new();
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    schema["object_types"]["hold"]["properties"]["task"]["type"] = json!({"array":{"ref":"task"}});
    schema["link_types"]["hold_task"]["cardinality"] = json!("many_to_many");
    schema["action_types"]["set_hold"]["rules"][0]["set"]["task"] = json!(["$task"]);
    install_bytes(&t, &serde_json::to_vec(&schema).unwrap());
    append_task(&t);
    g4_append_hold(&t, "list", json!([task_id()]), false);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let err = lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
}

#[test]
fn g4_link_property_differs_from_target_type() {
    let t = Temp::new();
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    let property = schema["object_types"]["hold"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("task")
        .unwrap();
    schema["object_types"]["hold"]["properties"]["owner_task"] = property;
    schema["link_types"]["hold_task"]["via"] = json!("owner_task");
    let value = schema["action_types"]["set_hold"]["rules"][0]["set"]
        .as_object_mut()
        .unwrap()
        .remove("task")
        .unwrap();
    schema["action_types"]["set_hold"]["rules"][0]["set"]["owner_task"] = value;
    install_bytes(&t, &serde_json::to_vec(&schema).unwrap());
    append_task(&t);
    let mut store = ont_sql::Store::open(&t.store_path()).unwrap();
    store
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: "task".into(),
                key: "task2".into(),
                scope: ont_core::Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                observation: task_obs(),
                ingested_at: NOW,
            })?;
            for i in 0..40 {
                let mut observation = task_obs();
                observation.fields = BTreeMap::from([
                    (
                        "owner_task".into(),
                        ont_core::Knowledge::Value(id_json("task", "task2")),
                    ),
                    ("effect".into(), ont_core::Knowledge::Value(json!("merge"))),
                    ("until".into(), ont_core::Knowledge::Value(json!("later"))),
                    ("status".into(), ont_core::Knowledge::Value(json!("active"))),
                ]);
                w.append(&ont_sql::Edit {
                    object_type: "hold".into(),
                    key: format!("b{i:02}"),
                    scope: ont_core::Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                    observation,
                    ingested_at: NOW,
                })?;
            }
            Ok(())
        })
        .unwrap();
    drop(store);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 3);
    let result = lib_apply(&ctx, g4_request(task_id())).unwrap();
    assert_eq!(result["outcome"], "applied");
    let err = lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
}

#[test]
fn g4_page_merge_keeps_the_smallest_ids() {
    let t = setup();
    let mut store = ont_sql::Store::open(&t.store_path()).unwrap();
    store
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: "task".into(),
                key: "task2".into(),
                scope: ont_core::Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                observation: task_obs(),
                ingested_at: NOW,
            })?;
            for (key, task, effect, fresh_until) in [
                ("a0", task_id(), "merge", 2000),
                ("a1", task_id(), "freeze", 2000),
                ("s0", id_json("task", "task2"), "merge", NOW - 1),
            ] {
                let mut observation = task_obs();
                observation.fresh_until = fresh_until;
                observation.fields = BTreeMap::from([
                    ("task".into(), ont_core::Knowledge::Value(task)),
                    ("effect".into(), ont_core::Knowledge::Value(json!(effect))),
                    ("until".into(), ont_core::Knowledge::Value(json!("later"))),
                    ("status".into(), ont_core::Knowledge::Value(json!("active"))),
                ]);
                w.append(&ont_sql::Edit {
                    object_type: "hold".into(),
                    key: key.into(),
                    scope: ont_core::Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                    observation,
                    ingested_at: NOW,
                })?;
            }
            Ok(())
        })
        .unwrap();
    drop(store);
    let ctx = Context::with_snapshot_bounds(t.store_path(), NOW, 2, 100);
    let err = lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(refusal_code(&err), "submission_criteria", "{err:?}");
    let req = serde_json::from_value(g4_request(task_id())).unwrap();
    let answer = ont::action::validate_action(&ctx, &req).unwrap();
    let ont::Answer::Enveloped { result, .. } = answer else {
        panic!("enveloped")
    };
    assert_eq!(result["valid"], false, "{result}");
}

// ---- sec-actor: the engine's identity, the claim, the default store's clock ----

/// The node name, read by the test from the kernel (not through the engine).
fn kernel_node() -> String {
    let text = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    text.strip_suffix('\n').unwrap_or(&text).to_string()
}
/// The real uid, read by the test from the kernel (not through the engine).
fn kernel_uid() -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with("Uid:")).unwrap();
    line.split_whitespace().nth(1).unwrap().to_string()
}
/// The whole actor the engine builds for a caller with the given claims.
fn expected_actor(
    client: &str,
    agent: Option<&str>,
    session: Option<&str>,
    role: Option<&str>,
) -> Value {
    let mut a = json!({
        "actor_trust":"uid","client":client,
        "host":kernel_node(),"principal":format!("uid:{}", kernel_uid())
    });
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
fn refusal_lines(t: &Temp) -> Vec<Value> {
    let conn = ont_sql::rusqlite::Connection::open(t.db()).unwrap();
    let mut stmt = conn
        .prepare("SELECT actor FROM action_log WHERE outcome='refused' ORDER BY seq ASC")
        .unwrap();
    stmt.query_map([], |r| {
        let s: String = r.get(0)?;
        Ok(json!({"actor": serde_json::from_str::<Value>(&s).unwrap()}))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

#[test]
fn engine_writes_principal_and_host_into_the_actor() {
    // spec: specs/ont/action.md#R101
    // spec: specs/ont/action.md#R102
    let t = setup();
    // Through `ont::run` with the uid arguments 0, 0.
    for (rid, agent, session, role) in [
        ("r1", None, None, None),
        ("r2", Some("ag"), None, None),
        ("r3", Some("ag"), Some("s1"), Some("lead")),
        ("r4", None, Some("s1"), None),
    ] {
        let mut body =
            json!({"action_type":"create_tag","parameters":{"label":rid},"request_id":rid});
        for (name, v) in [("agent", agent), ("session", session), ("role", role)] {
            if let Some(v) = v {
                body[name] = json!(v);
            }
        }
        let (code, ans) = apply(&t, body);
        assert_eq!(code, 0, "{ans}");
        assert_eq!(ans["result"]["actor_trust"], "uid");
        assert!(ans["result"].get("host").is_none() && ans["result"].get("claimed").is_none());
    }
    // Through the library with a Context the test builds.
    let mut ctx = Context::new(t.store_path(), NOW);
    ctx.client = "lib".into();
    ctx.agent = Some("lag".into());
    ctx.role = Some("reviewer".into());
    let req: ont::action::ApplyActionRequest = serde_json::from_value(
        json!({"action_type":"create_tag","parameters":{"label":"l1"},"request_id":"l1","session":"ls"}),
    )
    .unwrap();
    ont::action::apply_action(&ctx, &req).unwrap();
    let ctx = Context::new(t.store_path(), NOW);
    let req: ont::action::ApplyActionRequest = serde_json::from_value(
        json!({"action_type":"create_tag","parameters":{"label":"l2"},"request_id":"l2"}),
    )
    .unwrap();
    ont::action::apply_action(&ctx, &req).unwrap();

    let actors = t.applied_actors();
    let expected = [
        expected_actor("cli", None, None, None),
        expected_actor("cli", Some("ag"), None, None),
        expected_actor("cli", Some("ag"), Some("s1"), Some("lead")),
        expected_actor("cli", None, Some("s1"), None),
        expected_actor("lib", Some("lag"), Some("ls"), Some("reviewer")),
        expected_actor("cli", None, None, None),
    ];
    assert_eq!(actors.len(), expected.len());
    for (entry, want) in actors.iter().zip(expected.iter()) {
        assert_eq!(entry, want);
    }

    // A refused apply records the same host, principal and claimed.
    let (code, _) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":5},"agent":"ag","role":"lead"}),
    );
    assert_eq!(code, 2);
    let ctx = Context::new(t.store_path(), NOW);
    let bad: ont::action::ApplyActionRequest =
        serde_json::from_value(json!({"action_type":"create_tag","parameters":{"label":5}}))
            .unwrap();
    assert!(ont::action::apply_action(&ctx, &bad).is_err());
    let lines = refusal_lines(&t);
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0]["actor"],
        expected_actor("cli", Some("ag"), None, Some("lead"))
    );
    assert_eq!(lines[1]["actor"], expected_actor("cli", None, None, None));
}

#[test]
fn forged_host_and_account_are_recorded_as_the_true_ones() {
    // spec: specs/ont/action.md#R101
    // Set the environment only in a child, never in the threaded test process.
    if std::env::var_os("ONT_FORGE_TEST").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "forged_host_and_account_are_recorded_as_the_true_ones",
                "--nocapture",
            ])
            .env("HOSTNAME", "forged-host")
            .env("USER", "forged-user")
            .env("LOGNAME", "forged-user")
            .env("ONT_HOST", "forged-host")
            .env("ONT_PRINCIPAL", "uid:4242")
            .env("ONT_FORGE_TEST", "1")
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
    assert_eq!(std::env::var("HOSTNAME").unwrap(), "forged-host");
    let t = setup();
    let (code, ans) = apply(
        &t,
        json!({"action_type":"create_tag","parameters":{"label":"f"},"request_id":"f1"}),
    );
    assert_eq!(code, 0, "{ans}");
    let actors = t.applied_actors();
    assert_eq!(actors[0]["host"], json!(kernel_node()));
    assert_eq!(
        actors[0]["principal"],
        json!(format!("uid:{}", kernel_uid()))
    );
    assert_ne!(actors[0]["host"], "forged-host");
    let before = counts(&t);
    for member in ["host", "principal"] {
        let mut body = json!({"action_type":"create_tag","parameters":{"label":"g"}});
        body[member] = json!("forged");
        let (code, ans) = apply(&t, body);
        assert_eq!(
            (code, ans["code"].as_str()),
            (2, Some("invalid_request")),
            "{ans}"
        );
    }
    assert_eq!(counts(&t), before);
}

#[test]
fn criteria_read_the_engine_written_host() {
    // spec: specs/ont/action.md#R103
    let t = Temp::new();
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    let node = kernel_node();
    for (name, operand) in [
        ("this_node_tag", json!({"host":node})),
        ("other_node_tag", json!({"host":"no-such-node-0"})),
        (
            "this_account_tag",
            json!({"principal":format!("uid:{}", kernel_uid())}),
        ),
        ("named_agent_tag", json!("claimed-agent")),
        ("word_agent_tag", json!("agent")),
        (
            "named_principal_tag",
            json!(format!("uid:{}", kernel_uid())),
        ),
        ("other_principal_tag", json!("uid:4000000000")),
        ("claimed_member_tag", json!({"agent":"claimed-agent"})),
    ] {
        schema["action_types"][name] = json!({
            "description":"Create a tag when the actor matches.",
            "parameters":{"label":{"type":"string","required":true}},
            "submission_criteria":[{"code":"actor_matches","message":"The actor does not match.","all":[{"actor":operand}]}],
            "rules":[{"create_object":"tag","set":{"label":"$label"}}]
        });
        schema["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!(name));
    }
    install_bytes(&t, &serde_json::to_vec(&schema).unwrap());
    let go = |action: &str, label: &str, agent: Option<&str>| {
        let mut body = json!({"action_type":action,"parameters":{"label":label}});
        if let Some(a) = agent {
            body["agent"] = json!(a);
        }
        apply(&t, body)
    };
    let (code, ans) = go("this_node_tag", "a", None);
    assert_eq!(code, 0, "{ans}");
    let (code, ans) = go("this_account_tag", "b", None);
    assert_eq!(code, 0, "{ans}");
    let (code, ans) = go("other_node_tag", "c", None);
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("submission_criteria")),
        "{ans}"
    );
    // The string form is the principal alone: a claimed agent equal to the
    // operand, under another principal, holds nothing.
    for (action, label, agent) in [
        ("named_agent_tag", "d", Some("claimed-agent")),
        ("named_agent_tag", "e", None),
        ("other_principal_tag", "f", Some("uid:4000000000")),
        ("word_agent_tag", "g", Some("agent")),
    ] {
        let (code, ans) = go(action, label, agent);
        assert_eq!(
            (code, ans["code"].as_str()),
            (2, Some("submission_criteria")),
            "{action}: {ans}"
        );
        assert_eq!(ans["failed"], json!(["actor_matches"]));
    }
    let (code, ans) = go("named_principal_tag", "h", None);
    assert_eq!(code, 0, "{ans}");
    // The object form still reads the claim.
    let (code, ans) = go("claimed_member_tag", "i", Some("claimed-agent"));
    assert_eq!(code, 0, "{ans}");
}

#[test]
fn now_is_refused_at_the_default_store() {
    // spec: specs/ont/action.md#R104
    let default = ont::DEFAULT_STORE;
    let (dir, file) = default.rsplit_once('/').unwrap();
    let mut spellings = vec![
        default.to_string(),
        format!("{dir}//{file}"),
        format!("{dir}/./{file}"),
    ];
    let t = Temp::new();
    if std::path::Path::new(dir).is_dir() {
        let link = t.0.join("link");
        std::os::unix::fs::symlink(dir, &link).unwrap();
        spellings.push(format!("{}/{file}", link.display()));
    }
    for spelling in &spellings {
        for command in ["describe", "mcp"] {
            let args: Vec<String> = ["--store", spelling, "--now", "1", command]
                .iter()
                .map(|s| s.to_string())
                .collect();
            // Uid arguments 1000, 1000: on any revision the call ends before
            // a store file is opened.
            let out = ont::run(&args, &b"{}"[..], 1000, 1000);
            assert_eq!(out.code, 2, "{spelling} {command}: {}", out.stdout);
            let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
            assert_eq!(v["code"], "now_at_default_store", "{spelling} {command}");
            assert_eq!(v["field"], "--now");
        }
    }
    // `--now` without `--store` is still `now_requires_store`.
    let args: Vec<String> = ["--now", "1", "describe"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = ont::run(&args, &b"{}"[..], 1000, 1000);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(
        (out.code, v["code"].as_str()),
        (2, Some("now_requires_store"))
    );
    // Another store with `--now` is not refused by this rule.
    install(&t);
    let (code, ans) = run_store(&t, &["describe"], &json!({}));
    assert_eq!(code, 0, "{ans}");
    let args: Vec<String> = ["--store", &t.store(), "--now", "1", "describe"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = ont::run(&args, &b"{}"[..], 1000, 1000);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(v["code"], "principal_not_trusted");
}

#[test]
fn modify_object_drops_retired_properties_after_schema_upgrade() {
    // spec: specs/ont/action.md#R117
    let t = setup();
    let (code, set_ans) = run_store(
        &t,
        &["action", "apply"],
        &json!({
            "action_type": "set_hold",
            "request_id": "hold-r117",
            "agent": "lead",
            "parameters": {"task": task_id(), "effect": "merge", "until": "done"}
        }),
    );
    assert_eq!(code, 0, "{set_ans}");
    let hold_id = set_ans["result"]["edits"][0]["id"].clone();
    // Upgrade schema to version 2 removing `task` property from `hold`, `task` OT, and `hold_task` link.
    let mut v2: Value = serde_json::from_slice(FIXTURE).unwrap();
    v2["version"] = json!(v2["version"].as_u64().unwrap() + 1);
    v2["object_types"]["hold"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("task");
    if let Some(note) = v2["object_types"].get_mut("note") {
        note["properties"].as_object_mut().unwrap().remove("task");
    }
    v2["object_types"].as_object_mut().unwrap().remove("task");
    v2["link_types"]
        .as_object_mut()
        .unwrap()
        .retain(|_, l| l["from"] != "task" && l["to"] != "task");
    v2["action_types"]
        .as_object_mut()
        .unwrap()
        .retain(|k, _| k == "lift_hold");
    for g in v2["grants"].as_array_mut().unwrap() {
        for field in ["read", "write", "derive"] {
            if let Some(arr) = g.get_mut(field).and_then(Value::as_array_mut) {
                arr.retain(|x| x != "task");
            }
        }
        if let Some(arr) = g.get_mut("actions").and_then(Value::as_array_mut) {
            arr.retain(|x| x == "lift_hold");
        }
    }
    install_bytes(&t, &serde_json::to_vec(&v2).unwrap());
    // Modifying the pre-existing `hold` (which stored `task` under v1) succeeds and drops `task`.
    let (code, lift_ans) = run_store(
        &t,
        &["action", "apply"],
        &json!({
            "action_type": "lift_hold",
            "request_id": "lift-r117",
            "agent": "lead",
            "parameters": {"hold": hold_id}
        }),
    );
    assert_eq!(code, 0, "{lift_ans}");
    assert_eq!(lift_ans["result"]["outcome"], "applied");
    let (code, got) = run_store(&t, &["get"], &json!({"id": hold_id}));
    assert_eq!(code, 0, "{got}");
    let fields = &got["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["fields"];
    assert_eq!(fields["status"]["value"], "lifted");
    assert!(fields.get("task").is_none());
}

fn work_with_actions(actions: Value) -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(FIXTURE).unwrap();
    for (name, def) in actions.as_object().unwrap() {
        v["action_types"][name] = def.clone();
        v["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!(name));
    }
    serde_json::to_vec(&v).unwrap()
}
fn check_schema_bytes(t: &Temp, bytes: &[u8]) -> (i32, Value) {
    let file = t.file("probe.json", bytes);
    run(&["--store", &t.store(), "schema", "check", &file], b"")
}

fn label_of(t: &Temp, ans: &Value) -> Value {
    let id = ans["result"]["edits"][0]["id"].clone();
    let (code, got) = run_store(t, &["get"], &json!({"id": id}));
    assert_eq!(code, 0, "{got}");
    let observations = got["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap()
        .clone();
    // The observation this answer's edit wrote.
    let revision = &ans["result"]["edits"][0]["revision"];
    observations
        .iter()
        .find(|o| &o["revision"] == revision)
        .unwrap_or_else(|| panic!("{got}"))["fields"]["label"]["value"]
        .clone()
}
/// A library context with no role, whatever `ONT_ROLE` the test runs under.
fn no_role(t: &Temp) -> Context {
    let mut ctx = Context::new(t.store_path(), NOW);
    ctx.role = None;
    ctx
}
fn lib_validate(ctx: &Context, body: Value) -> Result<Value, Failure> {
    let req: ont::action::ValidateActionRequest = serde_json::from_value(body).unwrap();
    match ont::action::validate_action(ctx, &req)? {
        ont::Answer::Enveloped { result, .. } => Ok(result),
        _ => panic!("enveloped"),
    }
}
fn assert_role_unavailable(answer: Result<Value, Failure>) {
    match answer {
        Err(Failure::Refused(r)) => {
            assert_eq!(r.code, "rule_value_unavailable");
            assert_eq!(r.extra["parameter"], "actor");
            assert_eq!(r.extra["property"], "role");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn actor_role_rule_value_writes_the_logged_role() {
    // action.md R120 [draft]: not traced until it is a numbered requirement
    let t = Temp::new();
    install_bytes(
        &t,
        &work_with_actions(json!({
            "note_as_actor": {
                "description": "Create a note that keeps the applying role.",
                "parameters": {"title": {"type": "string", "required": true}},
                "submission_criteria": [],
                "rules": [{"create_object": "note", "set": {
                    "title": "$title", "label": "$actor.role"}}]
            },
            "relabel_as_actor": {
                "description": "Label a note with the applying role.",
                "parameters": {"note": {"type": {"ref": "note"}, "required": true}},
                "submission_criteria": [],
                "rules": [{"modify_object": "note", "set": {"label": "$actor.role"}}]
            },
            "tag_as_actor": {
                "description": "Create or modify a tag labelled with the applying role.",
                "parameters": {},
                "submission_criteria": [],
                "rules": [{"create_or_modify_object": "tag", "set": {"label": "$actor.role"}}]
            },
            "two_notes": {
                "description": "A new note from the role, then a title change of another.",
                "parameters": {
                    "title": {"type": "string", "required": true},
                    "other": {"type": {"ref": "note"}, "required": true}
                },
                "submission_criteria": [],
                "rules": [
                    {"create_object": "note", "set": {"title": "$title", "label": "$actor.role"}},
                    {"modify_object": "note", "target": "$other", "set": {"title": "$title"}}
                ]
            }
        })),
    );
    let body = |action: &str, role: Option<&str>| {
        let mut b = json!({"action_type":action,"parameters":{"title":"n"}});
        if let Some(r) = role {
            b["role"] = json!(r);
        }
        b
    };
    // validate shows the value in the edit of the rule that sets it.
    let (code, v) = run_store(
        &t,
        &["action", "validate"],
        &body("note_as_actor", Some("deliver")),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["result"]["valid"], true, "{v}");
    assert_eq!(
        v["result"]["edits"][0]["values"],
        json!({"label":"deliver"})
    );
    assert_eq!(counts(&t), (0, 0), "validate writes nothing");
    // An action that sets no $actor.role answers as before.
    let (code, v) = run_store(
        &t,
        &["action", "validate"],
        &json!({"action_type":"record_note","role":"deliver",
            "parameters":{"title":"n","task":task_id()}}),
    );
    assert_eq!(code, 0, "{v}");
    assert!(v["result"]["edits"][0].get("values").is_none(), "{v}");
    // apply writes the role the log records; answer and log keep their form.
    let mut req = body("note_as_actor", None);
    req["request_id"] = json!("actor-role-1");
    let mut ctx = no_role(&t);
    ctx.role = Some("deliver".into());
    let ans = json!({"result": lib_apply(&ctx, req.clone()).unwrap()});
    assert_eq!(label_of(&t, &ans), "deliver");
    assert!(ans["result"]["edits"][0].get("values").is_none(), "{ans}");
    assert_eq!(ans["result"]["actor_trust"], "uid");
    let actors = t.applied_actors();
    assert_eq!(actors[0]["role"], "deliver");
    assert_eq!(actors[0]["actor_trust"], "uid");
    let first = ans["result"]["edits"][0]["id"].clone();
    // A replay of the applied request id answers already_applied without
    // judging the role again, even with none.
    let again = lib_apply(&no_role(&t), req).unwrap();
    assert_eq!(again["outcome"], "already_applied", "{again}");
    assert_eq!(again["edits"], ans["result"]["edits"]);
    assert_eq!(t.applied_actors().len(), 1);
    // Another role writes its own; modify and create_or_modify alike.
    let (code, ans) = apply(&t, body("note_as_actor", Some("lead")));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(label_of(&t, &ans), "lead");
    let (code, ans) = apply(
        &t,
        json!({"action_type":"relabel_as_actor","role":"review","parameters":{"note":first}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(label_of(&t, &ans), "review");
    let (code, ans) = apply(
        &t,
        json!({"action_type":"tag_as_actor","role":"deliver","parameters":{}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(label_of(&t, &ans), "deliver");
    // Only the edit of the rule that sets $actor.role has `values`.
    let (code, v) = run_store(
        &t,
        &["action", "validate"],
        &json!({"action_type":"two_notes","role":"deliver",
            "parameters":{"title":"t","other":first}}),
    );
    assert_eq!(code, 0, "{v}");
    let edits = v["result"]["edits"].as_array().unwrap();
    assert_eq!(edits.len(), 2, "{v}");
    assert_eq!(edits[0]["values"], json!({"label":"deliver"}), "{v}");
    assert!(edits[1].get("values").is_none(), "{v}");
    // No role: refused, nothing applied, in validate and apply alike.
    let before = t.applied_actors().len();
    let relabel = json!({"action_type":"relabel_as_actor","parameters":{"note":first}});
    for b in [body("note_as_actor", None), relabel] {
        assert_role_unavailable(lib_validate(&no_role(&t), b.clone()));
        assert_role_unavailable(lib_apply(&no_role(&t), b));
    }
    assert_eq!(t.applied_actors().len(), before);
}

#[test]
fn actor_role_outside_a_top_level_string_set_value_is_not_substituted() {
    // action.md R120 [draft]: not traced until it is a numbered requirement
    let t = Temp::new();
    let with = |extra: Value| {
        let mut v: Value = serde_json::from_slice(&work_with_actions(extra)).unwrap();
        v["object_types"]["note"]["properties"]["labels"] =
            json!({"type": {"array": "string"}, "required": false});
        v["object_types"]["note"]["properties"]["pair"] =
            json!({"type": {"struct": {"who": "string"}}, "required": false});
        serde_json::to_vec(&v).unwrap()
    };
    let probe = |rule: Value, criteria: Value| {
        with(json!({"probe_actor": {
            "description": "Probe.",
            "parameters": {"note": {"type": {"ref": "note"}, "required": true}},
            "submission_criteria": criteria,
            "rules": [rule]
        }}))
    };
    let refused_at = |bytes: &[u8], code: &str, pointer: &str| {
        let (exit, ans) = check_schema_bytes(&t, bytes);
        assert_eq!(exit, 2, "{ans}");
        let found = ans.to_string();
        assert!(found.contains(code), "{code} {ans}");
        assert!(found.contains(pointer), "{pointer} {ans}");
        assert!(
            code == "invalid_rule" || !found.contains("invalid_rule"),
            "{ans}"
        );
    };
    let p = "/action_types/probe_actor";
    // Inside an array, an object or a struct value: the base's refusal.
    refused_at(
        &probe(
            json!({"modify_object": "note", "set": {"labels": ["$actor.role"]}}),
            json!([]),
        ),
        "unknown_parameter",
        &format!("{p}/rules/0/set/labels/0"),
    );
    refused_at(
        &probe(
            json!({"modify_object": "note", "set": {"pair": {"who": "$actor.role"}}}),
            json!([]),
        ),
        "unknown_parameter",
        &format!("{p}/rules/0/set/pair/who"),
    );
    // set_reference, a criterion and a delete rule: the base's refusal.
    refused_at(
        &probe(
            json!({"set_reference": {"object_type": "note", "property": "task",
                "value": "$actor.role"}}),
            json!([]),
        ),
        "unknown_parameter",
        &format!("{p}/rules/0/set_reference/value"),
    );
    refused_at(
        &probe(
            json!({"modify_object": "note", "set": {"label": "x"}}),
            json!([{"code": "c", "message": "m", "all": [{"eq": ["label", "$actor.role"]}]}]),
        ),
        "unknown_parameter",
        &format!("{p}/submission_criteria/0"),
    );
    refused_at(
        &probe(
            json!({"delete_object": "note", "set": {"label": "$actor.role"}}),
            json!([]),
        ),
        "unknown_parameter",
        &format!("{p}/rules/0/set/label"),
    );
    // No other $actor member: the base's refusal.
    for other in ["$actor.trust", "$actor"] {
        refused_at(
            &probe(
                json!({"modify_object": "note", "set": {"label": other}}),
                json!([]),
            ),
            "unknown_parameter",
            &format!("{p}/rules/0/set/label"),
        );
    }
    // A top-level set value whose destination is not a string property.
    for (ty, key) in [("probe", "count"), ("note", "task"), ("note", "missing")] {
        let mut set = json!({"title": "x", "kind": "x", "note": "x", "count": 1});
        if ty == "note" {
            set = json!({"title": "x"});
        }
        set[key] = json!("$actor.role");
        refused_at(
            &with(json!({"probe_actor": {
                "description": "Probe.", "parameters": {}, "submission_criteria": [],
                "rules": [{"create_object": ty, "set": set}]
            }})),
            "invalid_rule",
            &format!("{p}/rules/0/set/{key}"),
        );
    }
    // A string destination, scalar or a value type of base string, holds.
    let (code, ans) = check_schema_bytes(
        &t,
        &with(json!({"probe_actor": {
            "description": "Probe.",
            "parameters": {"task": {"type": {"ref": "task"}, "required": true}},
            "submission_criteria": [],
            "rules": [{"create_object": "hold", "set": {"task": "$task",
                "effect": "$actor.role", "until": "x", "status": "$actor.role"}}]
        }})),
    );
    assert_eq!(code, 0, "{ans}");
    // At run time a string that is not exactly $actor.role is a literal.
    install_bytes(
        &t,
        &with(json!({"literal_actor": {
            "description": "A label that only names the actor.",
            "parameters": {"title": {"type": "string", "required": true}},
            "submission_criteria": [],
            "rules": [{"create_object": "note", "set": {
                "title": "$title", "label": "by $actor.role"}}]
        }})),
    );
    let (code, ans) = apply(
        &t,
        json!({"action_type":"literal_actor","role":"deliver","parameters":{"title":"n"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(label_of(&t, &ans), "by $actor.role");
}

#[test]
fn installed_schema_with_parameter_named_actor_still_opens() {
    // action.md R120 [draft]: not traced until it is a numbered requirement
    let t = Temp::new();
    let mut v: Value = serde_json::from_slice(&work_with_actions(json!({
        "make_seat": {
            "description": "Create a seat.",
            "parameters": {"role": {"type": "string", "required": true}},
            "submission_criteria": [],
            "rules": [{"create_object": "seat", "set": {"role": "$role"}}]
        },
        "note_by_seat": {
            "description": "A note labelled with the role of a seat.",
            "parameters": {
                "title": {"type": "string", "required": true},
                "actor": {"type": {"ref": "seat"}, "required": true}
            },
            "submission_criteria": [],
            "rules": [{"create_object": "note", "set": {
                "title": "$title", "label": "$actor.role"}}]
        }
    })))
    .unwrap();
    v["object_types"]["seat"] = json!({
        "description": "A seat.", "owner": "ontology",
        "primary_key": {"from": "$action_id"}, "title": "role",
        "properties": {"role": {"type": "string", "required": true}}
    });
    for g in ["read", "derive"] {
        v["grants"][0][g]
            .as_array_mut()
            .unwrap()
            .push(json!("seat"));
    }
    let bytes = serde_json::to_vec(&v).unwrap();
    // The parameter `actor` is admitted as on the base.
    let (code, ans) = check_schema_bytes(&t, &bytes);
    assert_eq!(code, 0, "{ans}");
    install_bytes(&t, &bytes);
    // The store opens and the action is listed.
    let (code, ans) = run_store(
        &t,
        &["action", "list", "--full"],
        &json!({"op":"list_actions"}),
    );
    assert_eq!(code, 0, "{ans}");
    assert!(ans.to_string().contains("note_by_seat"), "{ans}");
    let (code, seat) = apply(
        &t,
        json!({"action_type":"make_seat","parameters":{"role":"from-the-seat"}}),
    );
    assert_eq!(code, 0, "{seat}");
    let seat = seat["result"]["edits"][0]["id"].clone();
    // `$actor.role` stays the parameter's property there, whatever the role.
    let req = json!({"action_type":"note_by_seat","role":"deliver",
        "parameters":{"title":"n","actor":seat}});
    let (code, v) = run_store(&t, &["action", "validate"], &req);
    assert_eq!(code, 0, "{v}");
    assert!(v["result"]["edits"][0].get("values").is_none(), "{v}");
    let (code, ans) = apply(&t, req);
    assert_eq!(code, 0, "{ans}");
    assert_eq!(label_of(&t, &ans), "from-the-seat");
}
