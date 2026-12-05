#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `scenario` on the second store core (`specs/ont/scenario.md`): steps
//! run in one transaction and rolled back, with or without a candidate
//! schema. Temporary stores on edits of `tests/fixtures/action-work.json`;
//! the command runs in process.
use ont_core::{Change, Coverage, Id, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const FIXTURE: &[u8] = include_bytes!("fixtures/action-work.json");
const NOW: u64 = 1000;

fn ns() -> Namespace {
    Namespace {
        instance: "vps://palantirkc".into(),
        account: "root".into(),
    }
}
fn task_id() -> Value {
    json!({"object_type":"task","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"task1"})
}
fn task_observation() -> Observation {
    let value = |v: &str| Knowledge::Value(json!(v));
    Observation {
        revision: "r1".into(),
        source_revision: "s1".into(),
        observed_at: 10,
        fresh_until: 2000,
        change: Change::Initial,
        supersedes: None,
        coverage: Coverage::Complete,
        fields: BTreeMap::from([
            ("directory".to_string(), value("/tmp/task1")),
            ("state_sha256".to_string(), value("abc")),
            ("checkpoint_line".to_string(), value("line")),
        ]),
        lineage: Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: "/0".into(),
        },
    }
}

/// The fixture as JSON.
fn fixture() -> Value {
    serde_json::from_slice(FIXTURE).unwrap()
}
fn bytes(schema: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(schema).unwrap()
}
fn push(list: &mut Value, item: &str) {
    list.as_array_mut().unwrap().push(json!(item));
}
fn remove(list: &mut Value, item: &str) {
    list.as_array_mut().unwrap().retain(|v| v != item);
}
/// V2: version 2 with the type `gadget` and the action `create_gadget`.
fn v2() -> Value {
    let mut s = fixture();
    s["version"] = json!(2);
    s["object_types"]["gadget"] = json!({"description":"A gadget.","owner":"ontology",
        "primary_key":{"from":"$action_id"},"title":"label",
        "properties":{"label":{"type":"string","required":true}}});
    s["action_types"]["create_gadget"] = json!({"description":"Create a gadget.",
        "parameters":{"label":{"type":"string","required":true}},"submission_criteria":[],
        "rules":[{"create_object":"gadget","set":{"label":"$label"}}]});
    let grant = &mut s["grants"][0];
    push(&mut grant["read"], "gadget");
    push(&mut grant["derive"], "gadget");
    push(&mut grant["actions"], "create_gadget");
    s
}
/// FN: the fixture with the functions `tag_count` (sql) and
/// `probe_program` (program), both granted.
fn fn_schema() -> Value {
    let mut s = fixture();
    s["functions"] = json!({
        "tag_count":{"kind":"sql","parameters":{},"returns":"integer",
            "sql":"SELECT count(*) FROM object_tag","answer_bytes":64},
        "probe_program":{"parameters":{},"program":"/bin/true","answer_bytes":64,"timeout_ms":1000}
    });
    s["grants"][0]["functions"] = json!(["tag_count", "probe_program"]);
    s
}
/// FNG: FN granting `probe_program` only and not `create_tag`.
fn fng() -> Value {
    let mut s = fn_schema();
    s["grants"][0]["functions"] = json!(["probe_program"]);
    remove(&mut s["grants"][0]["actions"], "create_tag");
    s
}
/// CUT: version 2 without the type `tag` and the actions that create it.
fn cut() -> Value {
    let mut s = fixture();
    s["version"] = json!(2);
    s["object_types"].as_object_mut().unwrap().remove("tag");
    for action in ["create_tag", "record_shout"] {
        s["action_types"].as_object_mut().unwrap().remove(action);
        remove(&mut s["grants"][0]["actions"], action);
    }
    remove(&mut s["grants"][0]["read"], "tag");
    remove(&mut s["grants"][0]["derive"], "tag");
    s
}
/// DESK: the fixture of another domain.
fn desk() -> Value {
    let mut s = fixture();
    s["domain"] = json!("desk");
    s
}
/// SAME: the fixture's version with other bytes.
fn same() -> Value {
    let mut s = fixture();
    s["object_types"]["tag"]["description"] = json!("Another tag.");
    s
}

/// Rows of two text columns.
type Pairs = Vec<(String, String)>;

fn listing(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}
fn sha256_file(path: &Path) -> String {
    format!("{:x}", Sha256::digest(std::fs::read(path).unwrap()))
}

/// An SQL store `s/` under one root, and a present store path `p/`.
struct T {
    root: PathBuf,
}
impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl T {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-sql-scenario-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::fs::create_dir(root.join("s")).unwrap();
        T { root }
    }
    fn dir(&self) -> PathBuf {
        self.root.join("s")
    }
    fn store(&self) -> PathBuf {
        self.root.join("p").join("store.sqlite")
    }
    fn work(&self) -> PathBuf {
        self.dir().join("work.sqlite")
    }
    fn install_sql(&self, schema: &Value, source_path: Option<&str>) {
        ont_sql::Store::open(&self.dir())
            .unwrap()
            .install_schema(
                &bytes(schema),
                &ont_sql::Install {
                    installed_at: 1,
                    source_path: source_path.map(str::to_string),
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
    }
    fn task_sql(&self) {
        let id: Id = serde_json::from_value(task_id()).unwrap();
        ont_sql::Store::open(&self.dir())
            .unwrap()
            .write("work", |w| {
                w.append(&ont_sql::Edit {
                    object_type: id.object_type.clone(),
                    key: id.native_key.clone(),
                    scope: Scope::domain(ns(), "work", BTreeMap::new()).unwrap(),
                    observation: task_observation(),
                    ingested_at: 15,
                })
                .map(|_| ())
            })
            .unwrap();
    }
    /// A file outside DIR holding `schema`.
    fn schema_file(&self, name: &str, schema: &Value) -> String {
        let path = self.root.join(name);
        std::fs::write(&path, bytes(schema)).unwrap();
        path.display().to_string()
    }
    fn run_on(&self, dir: &Path, args: &[&str], body: &Value) -> (i32, Value) {
        let mut a: Vec<String> = vec![
            "--sql-store".into(),
            dir.display().to_string(),
            "--now".into(),
            NOW.to_string(),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        let out = ont::run(&a, body.to_string().as_bytes(), 0, 0);
        let v = serde_json::from_str(out.stdout.trim())
            .unwrap_or_else(|_| panic!("{} {}", out.stdout, out.stderr));
        (out.code, v)
    }
    fn scenario(&self, body: Value) -> (i32, Value) {
        self.run_on(&self.dir(), &["scenario"], &body)
    }
    fn apply(&self, body: Value) -> (i32, Value) {
        self.run_on(&self.dir(), &["action", "apply"], &body)
    }
    fn file(&self) -> Connection {
        Connection::open_with_flags(self.work(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }
    fn count(&self, sql: &str) -> i64 {
        self.file().query_row(sql, [], |r| r.get(0)).unwrap()
    }
    /// The action log, heads and history of `work`, as counts and keys.
    fn rows(&self) -> (Pairs, Pairs, i64) {
        let file = self.file();
        let pairs = |sql: &str| -> Pairs {
            let mut stmt = file.prepare(sql).unwrap();
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let log = pairs("SELECT outcome,action_type FROM action_log ORDER BY seq");
        let heads = pairs("SELECT type,key FROM heads ORDER BY type,key");
        let history = self.count("SELECT count(*) FROM history");
        (log, heads, history)
    }
    /// What must be the same before and after a scenario: the rows, DIR's
    /// listing and the domain file's sha256.
    fn state(&self) -> (Value, BTreeSet<String>, String) {
        let (log, heads, history) = self.rows();
        (
            json!({"log":log,"heads":heads,"history":history,
                "fn_calls":self.count("SELECT count(*) FROM fn_calls"),
                "installs":self.count("SELECT count(*) FROM schema_installs")}),
            listing(&self.dir()),
            sha256_file(&self.work()),
        )
    }
}

/// A store with `schema` and `task1`.
fn setup(schema: &Value) -> T {
    let t = T::new();
    t.install_sql(schema, None);
    t.task_sql();
    t
}
fn tag(label: &str) -> Value {
    json!({"action_type":"create_tag","parameters":{"label":label}})
}
fn call(name: &str) -> Value {
    json!({"fn":name})
}
fn scenario(steps: Value) -> Value {
    json!({"domain":"work","steps":steps})
}
fn refused_at(v: &Value, code: &str, field: &str) {
    assert_eq!(
        (v["code"].as_str(), v["field"].as_str()),
        (Some(code), Some(field)),
        "{v}"
    );
}

#[test]
fn scenario_takes_sql_store_only() {
    // spec: specs/ont/scenario.md#R1
    let out = ont::run(&["help".to_string()], &b""[..], 0, 0);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let help: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let entry = help["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["command"] == "scenario")
        .unwrap()
        .clone();
    assert_eq!(entry["options"], json!(["--client", "--sql-store"]));
    assert_eq!(entry["stdin_json"], true);
    let out = ont::run(
        &["scenario".to_string(), "--help".to_string()],
        &b""[..],
        0,
        0,
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    let t = setup(&fixture());
    let body = scenario(json!([tag("a")]));
    // Without `--sql-store`.
    let args: Vec<String> = ["--store", t.store().to_str().unwrap(), "scenario"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = ont::run(&args, body.to_string().as_bytes(), 0, 0);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(out.code, 2, "{v}");
    refused_at(&v, "invalid_argument", "--sql-store");
    assert_eq!(v["rule"], "scenario takes --sql-store DIR");
    assert!(!t.store().exists());
    // With `--store` too.
    let args: Vec<String> = [
        "--store",
        t.store().to_str().unwrap(),
        "--sql-store",
        t.dir().to_str().unwrap(),
        "scenario",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let out = ont::run(&args, body.to_string().as_bytes(), 0, 0);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(out.code, 2, "{v}");
    refused_at(&v, "invalid_argument", "--sql-store");
    assert_eq!(v["rule"], "use --store PATH or --sql-store DIR, not both");
}

#[test]
fn scenario_request_is_checked_before_the_open() {
    // spec: specs/ont/scenario.md#R1
    // spec: specs/ont/scenario.md#R2
    let t = T::new();
    let missing = t.root.join("missing");
    let on_missing = |body: Value| t.run_on(&missing, &["scenario"], &body);
    let steps = |n: usize| Value::Array((0..n).map(|i| tag(&format!("t{i}"))).collect());
    for (body, field) in [
        (json!({"steps":[tag("a")]}), "/domain"),
        (scenario(json!([])), "/steps"),
        (scenario(steps(65)), "/steps"),
        (
            scenario(json!([{"action_type":"create_tag","fn":"tag_count"}])),
            "/steps/0",
        ),
        (
            scenario(json!([{"fn":"tag_count","parameters":{}}])),
            "/steps/0",
        ),
        (
            json!({"domain":"work","steps":[tag("a")],"extra":1}),
            "/extra",
        ),
        (
            scenario(
                json!([tag("a"), {"action_type":"create_tag","parameters":{"label":"b"},"request_id":"no/slash"}]),
            ),
            "/steps/1/request_id",
        ),
    ] {
        let (code, v) = on_missing(body.clone());
        assert_eq!(code, 2, "{body} {v}");
        refused_at(&v, "invalid_request", field);
    }
    // 64 steps pass the form and reach the open.
    let (code, v) = on_missing(scenario(steps(64)));
    assert_eq!(
        (code, v["code"].as_str()),
        (2, Some("store_not_found")),
        "{v}"
    );
    // A missing candidate file.
    let file = t.root.join("absent.json").display().to_string();
    let (code, v) = on_missing(json!({"domain":"work","schema":file,"steps":[tag("a")]}));
    assert_eq!(code, 2, "{v}");
    assert_eq!(v["code"], "schema_file_unreadable");
    assert_eq!(v["path"], file);
    // Inside a function's program.
    let mut ctx = ont::Context::new(t.store(), NOW);
    ctx.read_only = true;
    let req =
        ont::scenario::ScenarioRequest::parse(scenario(json!([tag("a")])).to_string().as_bytes())
            .unwrap();
    match ont::scenario::run_scenario_sql(&ctx, &req, &missing) {
        Err(ont::Failure::Refused(r)) => assert_eq!(r.code, "read_only_call"),
        _ => panic!("not refused"),
    }
    // A domain without a file.
    t.install_sql(&fixture(), None);
    let before = t.state();
    let (code, v) = t.scenario(json!({"domain":"nope","steps":[tag("a")]}));
    assert_eq!(code, 2, "{v}");
    refused_at(&v, "unknown_domain", "/domain");
    assert_eq!(t.state(), before);
}

#[test]
fn scenario_two_actions_answer_their_edits_and_leave_no_row() {
    // spec: specs/ont/scenario.md#R3
    // spec: specs/ont/scenario.md#R5
    // spec: specs/ont/scenario.md#R7
    // spec: specs/ont/scenario.md#R8
    let t = setup(&fixture());
    let before = t.state();
    let (code, v) = t.scenario(scenario(json!([
        {"action_type":"create_tag","parameters":{"label":"a"},"request_id":"s0"},
        {"action_type":"record_note","parameters":{"title":"n","task":task_id()}}
    ])));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["status"], "ok");
    assert_eq!(v["domain"], "work");
    assert_eq!(v["rolled_back"], true);
    assert_eq!(v["candidate"], false);
    assert_eq!(v["schema"]["version"], 1);
    assert_eq!(v["schema"]["sha256"].as_str().unwrap().len(), 64);
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2);
    for (i, (action_type, object_type)) in [("create_tag", "tag"), ("record_note", "note")]
        .into_iter()
        .enumerate()
    {
        assert_eq!(steps[i]["step"], i);
        assert_eq!(steps[i]["action_type"], action_type);
        assert_eq!(steps[i]["outcome"], "applied", "{v}");
        assert_eq!(steps[i]["edits"][0]["id"]["object_type"], object_type);
        assert!(steps[i].get("functions").is_none());
    }
    // Nothing persists.
    assert_eq!(t.state(), before);
    // The real apply of step 0 has its action id.
    let (code, ans) =
        t.apply(json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"s0"}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["outcome"], "applied");
    assert_eq!(ans["result"]["action_id"], steps[0]["action_id"]);
}

#[test]
fn scenario_refused_step_does_not_stop_the_list() {
    // spec: specs/ont/scenario.md#R5
    // spec: specs/ont/scenario.md#R7
    let t = setup(&fixture());
    let (code, ans) = t.apply(
        json!({"action_type":"create_probe","parameters":{"kind":"other","note":"n","count":1}}),
    );
    assert_eq!(code, 0, "{ans}");
    let probe = ans["result"]["edits"][0]["id"].clone();
    let before = t.state();
    let (code, v) = t.scenario(scenario(json!([
        tag("a"),
        {"action_type":"create_tag","parameters":{}},
        {"action_type":"check_probe_kind","parameters":{"probe":probe}},
        tag("c")
    ])));
    assert_eq!(code, 0, "{v}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    for i in [0, 3] {
        assert_eq!(steps[i]["outcome"], "applied", "{v}");
    }
    for (i, code) in [(1, "invalid_parameter"), (2, "submission_criteria")] {
        assert_eq!(steps[i]["outcome"], "refused", "{v}");
        assert_eq!(steps[i]["refusal"]["code"], code, "{v}");
        assert!(steps[i]["refusal"].get("status").is_none());
        assert!(steps[i]["refusal"].get("trust_limit").is_none());
        assert!(steps[i].get("action_id").is_none());
    }
    assert_eq!(steps[2]["action_type"], "check_probe_kind");
    assert_eq!(steps[2]["refusal"]["failed"], json!(["kind_is_note"]));
    assert_eq!(t.state(), before);
}

#[test]
fn scenario_function_step_reads_the_earlier_steps_edits() {
    // spec: specs/ont/scenario.md#R6
    // spec: specs/ont/scenario.md#R7
    // spec: specs/ont/scenario.md#R8
    let t = setup(&fn_schema());
    let before = t.state();
    let (code, v) = t.scenario(scenario(json!([
        call("tag_count"),
        tag("a"),
        call("tag_count"),
        call("probe_program"),
        {"fn":"tag_count","args":{"x":1}},
        call("nope")
    ])));
    assert_eq!(code, 0, "{v}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps[0]["fn"], "tag_count");
    assert_eq!(
        (steps[0]["outcome"].as_str(), &steps[0]["answer"]),
        (Some("answered"), &json!(0)),
        "{v}"
    );
    assert_eq!(steps[1]["outcome"], "applied", "{v}");
    assert_eq!(
        (steps[2]["outcome"].as_str(), &steps[2]["answer"]),
        (Some("answered"), &json!(1)),
        "{v}"
    );
    for (i, code) in [
        (3, "function_kind_unsupported"),
        (4, "invalid_parameter"),
        (5, "unknown_function"),
    ] {
        let refusal = &steps[i]["refusal"];
        assert_eq!(steps[i]["outcome"], "refused", "{v}");
        assert_eq!(refusal["code"], code, "{v}");
        assert_eq!(refusal["function"], steps[i]["fn"], "{v}");
        assert_eq!(refusal["domain"], "work", "{v}");
    }
    assert_eq!(steps[3]["refusal"]["kind"], "program");
    assert_eq!(steps[4]["refusal"]["field"], "/parameters/x");
    // No fn_calls row, row or tag head stays.
    assert_eq!(t.state(), before);
    assert_eq!(t.count("SELECT count(*) FROM heads WHERE type='tag'"), 0);
}

#[test]
fn scenario_grants_apply_as_to_apply_and_fn() {
    // spec: specs/ont/scenario.md#R5
    // spec: specs/ont/scenario.md#R6
    let t = setup(&fng());
    let before = t.state();
    let (code, v) = t.scenario(scenario(json!([
        tag("a"),
        call("tag_count"),
        call("probe_program")
    ])));
    assert_eq!(code, 0, "{v}");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps[0]["refusal"]["code"], "not_granted", "{v}");
    assert_eq!(steps[1]["refusal"]["code"], "not_granted", "{v}");
    assert_eq!(steps[1]["refusal"]["function"], "tag_count");
    assert_eq!(
        steps[2]["refusal"]["code"], "function_kind_unsupported",
        "{v}"
    );
    // No refusals.jsonl, busy.jsonl or refused row.
    for dir in [t.dir(), t.root.join("p")] {
        assert!(!dir.join("refusals.jsonl").exists());
        assert!(!dir.join("busy.jsonl").exists());
    }
    assert_eq!(t.state(), before);
}

#[test]
fn scenario_with_a_candidate_schema_creates_an_object_of_a_new_type() {
    // spec: specs/ont/scenario.md#R4
    // spec: specs/ont/scenario.md#R7
    // spec: specs/ont/scenario.md#R8
    let t = T::new();
    t.install_sql(&fixture(), Some("action-work.json"));
    t.task_sql();
    let file = t.schema_file("v2.json", &v2());
    let before = t.state();
    let steps = json!([
        {"action_type":"create_gadget","parameters":{"label":"g"}},
        tag("t")
    ]);
    let (code, v) = t.scenario(json!({"domain":"work","schema":file,"steps":steps}));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["candidate"], true);
    assert_eq!(v["schema"]["version"], 2);
    let answered = v["steps"].as_array().unwrap();
    assert_eq!(answered[0]["outcome"], "applied", "{v}");
    assert_eq!(answered[0]["edits"][0]["id"]["object_type"], "gadget");
    assert_eq!(answered[1]["outcome"], "applied", "{v}");
    // The domain's file and DIR are untouched: no `.scenario-` name.
    assert_eq!(t.state(), before);
    assert!(
        listing(&t.dir())
            .iter()
            .all(|n| !n.starts_with(".scenario-"))
    );
    assert_eq!(
        t.count("SELECT count(*) FROM schema_installs WHERE version=1"),
        1
    );
    assert_eq!(t.count("SELECT count(*) FROM heads WHERE type='gadget'"), 0);
    // Without the candidate the new action is unknown.
    let (code, v) = t.scenario(json!({"domain":"work","steps":steps}));
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["candidate"], false);
    assert_eq!(v["steps"][0]["outcome"], "refused", "{v}");
    assert_eq!(v["steps"][0]["refusal"]["code"], "unknown_action");
    assert_eq!(v["steps"][1]["outcome"], "applied", "{v}");
    assert_eq!(t.state(), before);
}

#[test]
fn scenario_candidate_refusal_runs_no_step_and_removes_the_copy() {
    // spec: specs/ont/scenario.md#R2
    // spec: specs/ont/scenario.md#R4
    // spec: specs/ont/scenario.md#R7
    // spec: specs/ont/scenario.md#R8
    let t = setup(&fixture());
    let with = |name: &str, schema: &Value| json!({"domain":"work","schema":t.schema_file(name, schema),"steps":[tag("a")]});
    let before = t.state();
    let (code, v) = t.scenario(with("desk.json", &desk()));
    assert_eq!(code, 2, "{v}");
    refused_at(&v, "invalid_request", "/schema");
    assert!(v.get("steps").is_none());
    assert_eq!(t.state(), before);
    let (code, v) = t.scenario(with("same.json", &same()));
    assert_eq!(
        (code, v["code"].as_str()),
        (2, Some("schema_version_conflict")),
        "{v}"
    );
    assert!(v.get("steps").is_none());
    assert_eq!(t.state(), before);
    // A tag head makes the cut uncovered.
    let (code, ans) = t.apply(tag("a"));
    assert_eq!(code, 0, "{ans}");
    let before = t.state();
    let (code, v) = t.scenario(with("cut.json", &cut()));
    assert_eq!(
        (code, v["code"].as_str()),
        (2, Some("migration_missing")),
        "{v}"
    );
    assert!(v.get("steps").is_none());
    assert_eq!(t.state(), before);
    let absent = t.root.join("absent.json").display().to_string();
    let (code, v) = t.scenario(json!({"domain":"work","schema":absent,"steps":[tag("a")]}));
    assert_eq!(
        (code, v["code"].as_str()),
        (2, Some("schema_file_unreadable")),
        "{v}"
    );
    assert_eq!(t.state(), before);
}
