#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `action batch`, the refused rows of a batch and of a validate, the busy
//! file and `log` by action id on the second store core
//! (`specs/ont/action-sql.md` R13 to R21, `specs/ont/read-sql.md` R33).
//! Temporary stores on `tests/fixtures/action-work.json`; the command runs
//! in process.
use ont::Context;
use ont_core::{Change, Coverage, Id, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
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
fn id_json(object_type: &str, key: &str) -> Value {
    json!({"object_type":object_type,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn task_id() -> Value {
    id_json("task", "task1")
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
/// The real uid, read from the kernel.
fn kernel_uid() -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with("Uid:")).unwrap();
    line.split_whitespace().nth(1).unwrap().to_string()
}
/// The node name, read from the kernel.
fn kernel_node() -> String {
    let text = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    text.strip_suffix('\n').unwrap_or(&text).to_string()
}
/// The actor of a call of client `cli` without other claims.
fn cli_actor() -> Value {
    json!({"actor_trust":"uid","claimed":["client"],"client":"cli",
        "host":kernel_node(),"principal":format!("uid:{}", kernel_uid())})
}
/// The action id `action.md` R9 derives for client `cli`, no agent.
fn derived(request_id: &str) -> String {
    let mut buf = Vec::new();
    for field in ["cli", "", request_id] {
        buf.extend_from_slice(format!("{}:", field.len()).as_bytes());
        buf.extend_from_slice(field.as_bytes());
    }
    let h = format!("{:x}", Sha256::digest(&buf));
    format!("act-rq-{}", &h[..32])
}
fn item(action_type: &str, parameters: Value, request_id: &str) -> Value {
    json!({"action_type":action_type,"parameters":parameters,"request_id":request_id})
}
fn tag(label: &str, request_id: &str) -> Value {
    item("create_tag", json!({"label":label}), request_id)
}
fn listing(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

/// A present store `p/store.sqlite` and an SQL store `s/` under one root.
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
            "ont-sql-batch-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::fs::create_dir(root.join("s")).unwrap();
        T { root }
    }
    fn store(&self) -> PathBuf {
        self.root.join("p")
    }
    fn dir(&self) -> PathBuf {
        self.root.join("s")
    }
    fn install_sql(&self, bytes: &[u8]) {
        ont_sql::Store::open(&self.dir())
            .unwrap()
            .install_schema(
                bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
    }
    fn install_present(&self, bytes: &[u8]) {
        let file = self.root.join("schema.json");
        std::fs::write(&file, bytes).unwrap();
        let out = ont::run(
            &[
                "--store".to_string(),
                self.store().display().to_string(),
                "schema".into(),
                "install".into(),
                file.display().to_string(),
            ],
            &b""[..],
            0,
            0,
        );
        assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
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
    fn task_present(&self) {
        let id: Id = serde_json::from_value(task_id()).unwrap();
        ont_sql::Store::open(&self.store())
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
    fn outcome(&self, sql: bool, args: &[&str], body: &Value) -> ont::Outcome {
        let (option, path) = if sql {
            ("--sql-store", self.dir())
        } else {
            ("--store", self.store())
        };
        let mut a: Vec<String> = vec![
            option.into(),
            path.display().to_string(),
            "--now".into(),
            NOW.to_string(),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        ont::run(&a, body.to_string().as_bytes(), 0, 0)
    }
    fn sql(&self, args: &[&str], body: &Value) -> (i32, Value) {
        let out = self.outcome(true, args, body);
        let v = serde_json::from_str(out.stdout.trim())
            .unwrap_or_else(|_| panic!("{} {}", out.stdout, out.stderr));
        (out.code, v)
    }
    fn batch(&self, body: Value) -> (i32, Value) {
        self.sql(&["action", "batch"], &body)
    }
    fn apply(&self, body: Value) -> (i32, Value) {
        self.sql(&["action", "apply"], &body)
    }
    fn validate(&self, body: Value) -> (i32, Value) {
        self.sql(&["action", "validate"], &body)
    }
    fn log(&self, body: Value) -> (i32, Value) {
        self.sql(&["log"], &body)
    }
    fn file(&self, domain: &str) -> Connection {
        Connection::open_with_flags(
            self.dir().join(format!("{domain}.sqlite")),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }
    /// Every `action_log` row of a domain file, in `seq` order.
    fn rows(&self, domain: &str) -> Vec<Value> {
        let file = self.file(domain);
        let mut stmt = file
            .prepare("SELECT seq,action_id,action_type,actor,submitted_at,parameters,basis,edits,outcome,code,failed,request_id FROM action_log ORDER BY seq")
            .unwrap();
        let text = |s: Option<String>| -> Value {
            s.map_or(Value::Null, |s| serde_json::from_str(&s).unwrap())
        };
        stmt.query_map([], |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "action_id": r.get::<_, Option<String>>(1)?,
                "action_type": r.get::<_, String>(2)?,
                "actor": text(r.get(3)?),
                "submitted_at": r.get::<_, i64>(4)?,
                "parameters": text(r.get(5)?),
                "basis": text(r.get(6)?),
                "edits": text(r.get(7)?),
                "outcome": r.get::<_, String>(8)?,
                "code": r.get::<_, Option<String>>(9)?,
                "failed": text(r.get(10)?),
                "request_id": r.get::<_, Option<String>>(11)?,
            }))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
    fn rows_of(&self, domain: &str, outcome: &str) -> Vec<Value> {
        self.rows(domain)
            .into_iter()
            .filter(|r| r["outcome"] == outcome)
            .collect()
    }
    /// Every head of a domain file: type, key, revision, retracted.
    fn heads(&self, domain: &str) -> Vec<(String, String, String, i64)> {
        let file = self.file(domain);
        let mut stmt = file
            .prepare("SELECT type,key,revision,retracted FROM heads ORDER BY type,key")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
    fn history(&self, domain: &str) -> i64 {
        self.file(domain)
            .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
            .unwrap()
    }
    fn busy(&self) -> PathBuf {
        self.dir().join("busy.jsonl")
    }
}

/// An SQL store with the work fixture and `task1`.
fn setup() -> T {
    let t = T::new();
    t.install_sql(FIXTURE);
    t.task_sql();
    t
}
/// A note of `task1`, applied on the SQL store.
fn note(t: &T) -> Value {
    let (code, ans) =
        t.apply(json!({"action_type":"record_note","parameters":{"title":"n","task":task_id()}}));
    assert_eq!(code, 0, "{ans}");
    ans["result"]["edits"][0]["id"].clone()
}
/// A probe whose kind is not "note", applied on the SQL store.
fn probe(t: &T) -> Value {
    let (code, ans) = t.apply(
        json!({"action_type":"create_probe","parameters":{"kind":"other","note":"n","count":1}}),
    );
    assert_eq!(code, 0, "{ans}");
    ans["result"]["edits"][0]["id"].clone()
}
/// The batch `b-2` that fails at its last item, `check_probe_kind`.
fn failing_batch(probe: &Value) -> Value {
    json!({"request_id":"b-2","actions":[
        tag("x", "i-1"),
        tag("y", "i-2"),
        item("check_probe_kind", json!({"probe":probe}), "i-3"),
    ]})
}

#[test]
fn action_batch_takes_sql_store_only() {
    // spec: specs/ont/action-sql.md#R13
    let out = ont::run(&["help".to_string()], &b""[..], 0, 0);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let help: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let batch = help["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["command"] == "action batch")
        .unwrap()
        .clone();
    assert_eq!(
        batch["options"],
        json!(["--client", "--sql-store", "--door-assertion-fd"])
    );
    assert_eq!(batch["stdin_json"], true);
    let t = setup();
    let body = json!({"request_id":"b-1","actions":[tag("a", "i-1")]});
    // With `--store` pointing at an empty ont-sql dir (schema not installed), refuses unknown_action.
    let out = t.outcome(false, &["action", "batch"], &body);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(out.code, 2, "{v}");
    assert_eq!(v["code"], "unknown_action");
    // With `--store` too.
    let args: Vec<String> = [
        "--store",
        t.store().to_str().unwrap(),
        "--sql-store",
        t.dir().to_str().unwrap(),
        "action",
        "batch",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let out = ont::run(&args, body.to_string().as_bytes(), 0, 0);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(
        (out.code, v["code"].as_str()),
        (2, Some("invalid_argument"))
    );
    assert_eq!(v["field"], "--sql-store");
    assert!(t.rows("work").is_empty());
    // MCP lists no batch.
    let config = ont::mcp::Config {
        store: t.root.join("p").join("absent.sqlite"),
        now: Some(NOW),
        client: "unit".into(),
        read_only: false,
    };
    let mut wire = Vec::new();
    ont::mcp::serve(
        &config,
        std::io::Cursor::new(br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.to_vec()),
        &mut wire,
    )
    .unwrap();
    let r: Value = serde_json::from_slice(&wire).unwrap();
    let tools = r["result"]["tools"].as_array().unwrap();
    assert!(!tools.is_empty());
    assert!(
        tools
            .iter()
            .all(|t| !t["name"].as_str().unwrap().contains("batch")),
        "{r}"
    );
}

#[test]
fn batch_form_is_checked_before_the_open() {
    // spec: specs/ont/action-sql.md#R13
    let t = T::new();
    let absent = t.root.join("absent");
    let run = |body: &Value| {
        let args: Vec<String> = [
            "--sql-store",
            absent.to_str().unwrap(),
            "--now",
            "1000",
            "action",
            "batch",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let out = ont::run(&args, body.to_string().as_bytes(), 0, 0);
        let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
        assert_eq!(out.code, 2, "{v}");
        v
    };
    let one = || json!([tag("a", "i-1")]);
    let many: Vec<Value> = (0..65).map(|i| tag("a", &format!("i-{i}"))).collect();
    for (body, field, item) in [
        (
            json!({"op":"apply_action","request_id":"b-1","actions":one()}),
            "/op",
            None,
        ),
        (
            json!({"request_id":"bad id","actions":one()}),
            "/request_id",
            None,
        ),
        (
            json!({"request_id":"b/1","actions":one()}),
            "/request_id",
            None,
        ),
        (json!({"request_id":"b-1","actions":[]}), "/actions", None),
        (json!({"request_id":"b-1","actions":many}), "/actions", None),
        (
            json!({"request_id":"b-1","actions":[tag("a", "i/1")]}),
            "/actions/0/request_id",
            None,
        ),
        (
            json!({"request_id":"b-1","actions":[tag("a", "i-1"), tag("b", "i-1")]}),
            "/actions/1/request_id",
            None,
        ),
        (
            json!({"request_id":"b-1","agent":"bad agent","actions":one()}),
            "/agent",
            None,
        ),
    ] {
        let v = run(&body);
        assert_eq!(v["code"], "invalid_request", "{body} {v}");
        assert_eq!(v["field"], field, "{v}");
        assert_eq!(v.get("item").and_then(Value::as_u64), item, "{v}");
    }
    let v = run(&json!({"request_id":"b-1","actions":[tag("a", "i-1"), tag("b", "i-1")]}));
    assert_eq!(v["rule"], "distinct within the batch");
    let v = run(&json!({"request_id":"b-1","actions":[]}));
    assert_eq!(v["rule"], "1 to 64 actions");
    // Unknown members, at the batch and at an item.
    for body in [
        json!({"request_id":"b-1","actions":one(),"extra":1}),
        json!({"request_id":"b-1","actions":[{"action_type":"create_tag","parameters":{},"request_id":"i-1","extra":1}]}),
        json!({"actions":one()}),
    ] {
        assert_eq!(run(&body)["code"], "invalid_request", "{body}");
    }
    // A read only call.
    let mut ctx = Context::new(t.root.join("p").join("store.sqlite"), NOW);
    ctx.read_only = true;
    let req: ont::action::ApplyBatchRequest =
        serde_json::from_value(json!({"request_id":"b-1","actions":one()})).unwrap();
    match ont::action::apply_batch_sql(&ctx, &req, &absent) {
        Err(ont::Failure::Refused(r)) => assert_eq!(r.code, "read_only_call"),
        other => panic!("{other:?}"),
    }
    // An item's parameters too large, past the request's bound by the library.
    ctx.read_only = false;
    let big = item("create_tag", json!({"label":"x".repeat(70_000)}), "i-2");
    let req: ont::action::ApplyBatchRequest =
        serde_json::from_value(json!({"request_id":"b-1","actions":[tag("a", "i-1"), big]}))
            .unwrap();
    match ont::action::apply_batch_sql(&ctx, &req, &absent) {
        Err(ont::Failure::Refused(r)) => {
            assert_eq!(r.code, "invalid_request");
            assert_eq!(r.extra["field"], "/parameters");
            assert_eq!(r.extra["item"], 1);
        }
        other => panic!("{other:?}"),
    }
    // A well-formed batch reaches the open.
    let v = run(&json!({"request_id":"b-1","actions":one()}));
    assert_eq!(v["code"], "store_not_found");
    assert!(!absent.exists());
}

#[test]
fn batch_applies_every_item_in_one_transaction() {
    // spec: specs/ont/action-sql.md#R14
    // spec: specs/ont/action-sql.md#R15
    // spec: specs/ont/action-sql.md#R16
    let t = setup();
    let note = note(&t);
    let (code, ans) = t.batch(json!({"request_id":"b-1","actions":[
        tag("a", "i-1"),
        tag("b", "i-2"),
        item("link_note", json!({"note":note,"task":task_id()}), "i-3"),
    ]}));
    assert_eq!(code, 0, "{ans}");
    assert!(ans["schema"]["work"].is_object(), "{ans}");
    assert!(ans["authorization_revision"].is_u64(), "{ans}");
    let result = &ans["result"];
    assert_eq!(result["outcome"], "applied");
    assert_eq!(result["request_id"], "b-1");
    assert_eq!(result["actor_trust"], "uid");
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    for (i, (action_type, rid)) in [
        ("create_tag", "b-1/i-1"),
        ("create_tag", "b-1/i-2"),
        ("link_note", "b-1/i-3"),
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            items[i].as_object().unwrap().keys().collect::<Vec<_>>(),
            ["action_id", "action_type", "edits", "outcome"]
        );
        assert_eq!(items[i]["outcome"], "applied");
        assert_eq!(items[i]["action_type"], *action_type);
        assert_eq!(items[i]["action_id"], derived(rid));
    }
    // The heads: two tags and the note's new revision.
    let heads = t.heads("work");
    assert_eq!(heads.iter().filter(|h| h.0 == "tag" && h.3 == 0).count(), 2);
    let note_head = heads
        .iter()
        .find(|h| h.0 == "note" && json!(h.1) == note["native_key"])
        .unwrap();
    assert_eq!(note_head.2, items[2]["edits"][0]["revision"]);
    // One applied row an item, each with its own request id and edits.
    let applied = t.rows_of("work", "applied");
    assert_eq!(applied.len(), 4);
    for (i, row) in applied[1..].iter().enumerate() {
        assert_eq!(row["request_id"], format!("b-1/i-{}", i + 1));
        assert_eq!(row["action_id"], items[i]["action_id"]);
        assert_eq!(row["edits"], items[i]["edits"]);
        assert_eq!(row["actor"], cli_actor());
    }
    assert!(t.rows_of("work", "refused").is_empty());
}

#[test]
fn batch_failing_at_its_last_item_leaves_no_edit() {
    // spec: specs/ont/action-sql.md#R14
    // spec: specs/ont/action-sql.md#R17
    let t = setup();
    let probe = probe(&t);
    let (heads, history, applied) = (
        t.heads("work"),
        t.history("work"),
        t.rows_of("work", "applied"),
    );
    let (code, ans) = t.batch(failing_batch(&probe));
    assert_eq!(code, 2, "{ans}");
    assert_eq!(ans["code"], "submission_criteria");
    assert_eq!(ans["item"], 2);
    assert_eq!(ans["failed"], json!(["kind_is_note"]));
    assert_eq!(t.heads("work"), heads);
    assert_eq!(t.history("work"), history);
    assert_eq!(t.rows_of("work", "applied"), applied);
    let refused = t.rows_of("work", "refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    let mut row = refused[0].clone();
    row.as_object_mut().unwrap().remove("seq");
    assert_eq!(
        row,
        json!({
            "action_id": null, "action_type": "check_probe_kind", "actor": cli_actor(),
            "submitted_at": NOW, "parameters": {"probe": probe},
            "basis": {"op":"apply_batch","item":2}, "edits": [], "outcome": "refused",
            "code": "submission_criteria", "failed": ["kind_is_note"], "request_id": "b-2/i-3"
        })
    );
    // A refusal before an item's action type is resolved writes none.
    let (code, ans) = t.batch(json!({"request_id":"b-3","actions":[
        tag("x", "i-1"), item("no_such", json!({}), "i-2"),
    ]}));
    assert_eq!((code, ans["code"].as_str()), (2, Some("unknown_action")));
    assert_eq!(ans["item"], 1);
    assert_eq!(t.rows_of("work", "refused").len(), 1);
}

#[test]
fn batch_items_of_two_domains_are_refused() {
    // spec: specs/ont/action-sql.md#R14
    let t = setup();
    t.install_sql(
        &serde_json::to_vec(&json!({
            "format":"ontology-schema/v1","domain":"desk","version":1,
            "namespace":{"instance":"vps://palantirkc","account":"desk"},
            "scope_keys":[],
            "object_types":{"memo":{"description":"A memo.","owner":"ontology",
                "primary_key":{"from":"$action_id"},"title":"text",
                "properties":{"text":{"type":"string","required":true}}}},
            "action_types":{
                "write_memo":{"description":"Write a memo.",
                    "parameters":{"text":{"type":"string","required":true}},
                    "submission_criteria":[],
                    "rules":[{"create_object":"memo","set":{"text":"$text"}}]}
            },
            "grants":[{"principal":"agent","scope":{},"read":["memo"],"derive":["memo"],
                "actions":["write_memo"]}]
        }))
        .unwrap(),
    );
    let (code, ans) = t.batch(json!({"request_id":"b-1","actions":[
        tag("a", "i-1"),
        item("write_memo", json!({"text":"m"}), "i-2"),
    ]}));
    assert_eq!(code, 2, "{ans}");
    assert_eq!(ans["code"], "batch_domain_mismatch");
    assert_eq!(ans["field"], "/actions/1/action_type");
    assert_eq!(ans["item"], 1);
    assert!(t.rows("work").is_empty());
    assert!(t.rows("desk").is_empty());
    assert_eq!(t.heads("desk"), Vec::new());
    // Each domain alone applies.
    let (code, ans) = t.batch(json!({"request_id":"b-2","actions":[
        item("write_memo", json!({"text":"m"}), "i-1"),
    ]}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(t.rows("desk").len(), 1);
    assert!(t.rows("work").is_empty());
}

#[test]
fn batch_replay_is_already_applied_and_a_mixed_one_reused() {
    // spec: specs/ont/action-sql.md#R15
    // spec: specs/ont/action-sql.md#R17
    let t = setup();
    let first = json!({"request_id":"r-1","actions":[tag("a", "i-1"), tag("b", "i-2")]});
    let (code, applied) = t.batch(first.clone());
    assert_eq!(code, 0, "{applied}");
    let (code, again) = t.batch(first);
    assert_eq!(code, 0, "{again}");
    assert_eq!(again["result"]["outcome"], "already_applied");
    for i in 0..2 {
        let (a, b) = (&applied["result"]["items"][i], &again["result"]["items"][i]);
        assert_eq!(b["outcome"], "already_applied");
        assert_eq!(a["action_id"], b["action_id"]);
        assert_eq!(a["edits"], b["edits"]);
    }
    // A subset of a logged batch's items.
    let (code, subset) = t.batch(json!({"request_id":"r-1","actions":[tag("b", "i-2")]}));
    assert_eq!(code, 0, "{subset}");
    assert_eq!(subset["result"]["outcome"], "already_applied");
    assert_eq!(
        subset["result"]["items"][0]["action_id"],
        applied["result"]["items"][1]["action_id"]
    );
    assert_eq!(t.rows_of("work", "applied").len(), 2);
    // Some applied and some already: reused, rolled back.
    let heads = t.heads("work");
    let (code, mixed) =
        t.batch(json!({"request_id":"r-1","actions":[tag("a", "i-1"), tag("c", "i-3")]}));
    assert_eq!(code, 2, "{mixed}");
    assert_eq!(mixed["code"], "request_id_reused");
    assert_eq!(mixed["item"], 1);
    assert_eq!(t.heads("work"), heads);
    assert_eq!(t.rows_of("work", "applied").len(), 2);
    let refused = t.rows_of("work", "refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["request_id"], "r-1/i-3");
    assert_eq!(refused[0]["code"], "request_id_reused");
    assert_eq!(refused[0]["basis"], json!({"op":"apply_batch","item":1}));
    // The same item id with other parameters is reused.
    let (code, ans) = t.batch(json!({"request_id":"r-1","actions":[tag("other", "i-1")]}));
    assert_eq!((code, ans["code"].as_str()), (2, Some("request_id_reused")));
    assert_eq!(ans["item"], 0);
}

#[test]
fn refused_validate_writes_a_refused_row() {
    // spec: specs/ont/action-sql.md#R17
    let t = setup();
    let bad = json!({"title":42,"task":task_id()});
    let (code, ans) =
        t.validate(json!({"action_type":"record_note","parameters":bad,"request_id":"v-1"}));
    assert_eq!((code, ans["code"].as_str()), (2, Some("invalid_parameter")));
    let rows = t.rows("work");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0],
        json!({
            "seq": 1, "action_id": null, "action_type": "record_note", "actor": cli_actor(),
            "submitted_at": NOW, "parameters": {"task": task_id(), "title": 42},
            "basis": {"op":"validate_action","field":"/parameters/title","parameter":"title"}, "edits": [], "outcome": "refused",
            "code": "invalid_parameter", "failed": null, "request_id": "v-1"
        })
    );
    let unchanged = |t: &T, what: &str| {
        assert_eq!(t.rows("work").len(), 1, "{what}");
        assert!(!t.busy().exists(), "{what}");
        assert!(!t.dir().join("busy.jsonl.lock").exists(), "{what}");
    };
    // Checks an apply makes before its open.
    for (body, code) in [
        (
            json!({"action_type":"record_note","parameters":bad,"agent":"bad agent"}),
            "invalid_request",
        ),
        (
            json!({"action_type":"record_note","parameters":bad,"request_id":"bad/id"}),
            "invalid_request",
        ),
        (
            json!({"action_type":"record_note","parameters":{"title":"x".repeat(70_000),"task":task_id()}}),
            "invalid_request",
        ),
    ] {
        let (exit, ans) = t.validate(body.clone());
        assert_eq!((exit, ans["code"].as_str()), (2, Some(code)), "{body}");
        unchanged(&t, &body.to_string());
    }
    // `valid:false` is no refusal.
    let probe = probe(&t);
    let (code, ans) =
        t.validate(json!({"action_type":"check_probe_kind","parameters":{"probe":probe}}));
    assert_eq!((code, &ans["result"]["valid"]), (0, &json!(false)));
    assert_eq!(t.rows_of("work", "refused").len(), 1);
    // A read only call writes none.
    let mut ctx = Context::new(t.root.join("p").join("store.sqlite"), NOW);
    ctx.read_only = true;
    let req: ont::action::ValidateActionRequest =
        serde_json::from_value(json!({"action_type":"record_note","parameters":bad})).unwrap();
    match ont::action::validate_action_sql(&ctx, &req, &t.dir()) {
        Err(ont::Failure::Refused(r)) => assert_eq!(r.code, "invalid_parameter"),
        other => panic!("{other:?}"),
    }
    assert_eq!(t.rows_of("work", "refused").len(), 1);
    assert!(!t.busy().exists());
    // An action type without a grant, with a request id an apply refuses.
    let u = T::new();
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    schema["action_types"]["secret_tag"] = schema["action_types"]["create_tag"].clone();
    let file = u.root.join("ungranted.json");
    std::fs::write(&file, serde_json::to_vec(&schema).unwrap()).unwrap();
    u.install_sql(&std::fs::read(&file).unwrap());
    let (code, ans) = u.validate(
        json!({"action_type":"secret_tag","parameters":{"label":"a"},"request_id":"x/y"}),
    );
    assert_eq!((code, ans["code"].as_str()), (2, Some("action_forbidden")));
    assert!(u.rows("work").is_empty());
    assert!(!u.busy().exists());
    // Without that request id it is recorded.
    let (code, ans) = u.validate(json!({"action_type":"secret_tag","parameters":{"label":"a"}}));
    assert_eq!((code, ans["code"].as_str()), (2, Some("action_forbidden")));
    assert_eq!(u.rows_of("work", "refused").len(), 1);
}

#[test]
fn busy_store_is_counted_beside_the_store_and_imported_at_next_open() {
    // spec: specs/ont/action-sql.md#R18
    // spec: specs/ont/action-sql.md#R19
    let t = setup();
    let holder = Connection::open(t.dir().join("work.sqlite")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let body =
        json!({"action_type":"create_tag","parameters":{"label":"busy"},"request_id":"busy-1"});
    let (code, ans) = t.apply(body);
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("store_busy")),
        "{ans}"
    );
    let text = std::fs::read_to_string(t.busy()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    let line: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(
        line,
        json!({"action_type":"create_tag","actor":cli_actor(),"basis":[],"code":"store_busy",
            "domain":"work","parameters":{"label":"busy"},"request_id":"busy-1","submitted_at":NOW})
    );
    // Canonical JSON: members in name order, no space.
    assert_eq!(lines[0], line.to_string());
    let mode = std::fs::metadata(t.busy()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    // A read never imports.
    let (code, ans) = t.log(json!({}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(std::fs::read_to_string(t.busy()).unwrap(), text);
    // The next apply imports the line as a refused row, then applies.
    let (code, ans) = t.apply(json!({"action_type":"create_tag","parameters":{"label":"after"}}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(std::fs::read(t.busy()).unwrap(), b"");
    let rows = t.rows("work");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (
            &rows[0]["outcome"],
            &rows[0]["code"],
            &rows[0]["request_id"],
            &rows[0]["basis"]
        ),
        (
            &json!("refused"),
            &json!("store_busy"),
            &json!("busy-1"),
            &json!([])
        )
    );
    assert_eq!(rows[0]["actor"], cli_actor());
    assert_eq!(rows[0]["parameters"], json!({"label":"busy"}));
    assert_eq!(rows[1]["outcome"], "applied");
    // Kept lines and an incomplete tail survive an import; lines that do not
    // decode, or of an unknown domain, are dropped.
    let unknown = line
        .to_string()
        .replace("\"domain\":\"work\"", "\"domain\":\"nope\"");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(t.busy())
        .unwrap();
    file.write_all(format!("not json\n{unknown}\n{line}\n{{\"partial\"").as_bytes())
        .unwrap();
    drop(file);
    let (code, ans) = t.validate(json!({"action_type":"create_tag","parameters":{"label":"v"}}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(std::fs::read_to_string(t.busy()).unwrap(), "{\"partial\"");
    assert_eq!(t.rows_of("work", "refused").len(), 2);
    // A file of another mode is not read.
    std::fs::remove_file(t.busy()).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o644)
        .open(t.busy())
        .unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
    drop(file);
    std::fs::set_permissions(t.busy(), std::fs::Permissions::from_mode(0o644)).unwrap();
    let (code, _) = t.apply(json!({"action_type":"create_tag","parameters":{"label":"z"}}));
    assert_eq!(code, 0);
    assert_eq!(t.rows_of("work", "refused").len(), 2);
    assert_eq!(
        std::fs::read_to_string(t.busy()).unwrap(),
        format!("{line}\n")
    );
}

#[test]
fn refusal_is_read_back_from_log_by_action_id() {
    // spec: specs/ont/read-sql.md#R33
    // spec: specs/ont/action-sql.md#R17
    let t = setup();
    let probe = probe(&t);
    let (code, _) = t.batch(failing_batch(&probe));
    assert_eq!(code, 2);
    let (code, ans) =
        t.log(json!({"outcome":"refused","action_id":derived("b-2/i-3"),"parameters":true}));
    assert_eq!(code, 0, "{ans}");
    let result = &ans["result"];
    assert_eq!(
        result["rows"],
        json!([{
            "action_type":"check_probe_kind","domain":"work","actor":cli_actor(),
            "submitted_at":"1970-01-01T00:16:40Z","outcome":"refused",
            "code":"submission_criteria","failed":["kind_is_note"],"request_id":"b-2/i-3",
            "parameters":{"probe":probe}
        }]),
        "{ans}"
    );
    assert_eq!(result["continuation"], Value::Null);
    assert_eq!(result["scan_limited"], false);
    // Another id lists none: an item that was not refused, a single apply's.
    for other in [derived("b-2/i-1"), derived("b-2"), "act-rq-x".to_string()] {
        let (code, ans) = t.log(json!({"outcome":"refused","action_id":other}));
        assert_eq!(code, 0, "{ans}");
        assert_eq!(ans["result"]["rows"], json!([]), "{other}");
    }
    // The domain, the other filters and a continuation.
    let (_, ans) = t.log(json!({"outcome":"refused","action_id":derived("b-2/i-3"),"domain":"work","action_type":"create_tag"}));
    assert_eq!(ans["result"]["rows"], json!([]));
    let (code, ans) =
        t.log(json!({"outcome":"refused","action_id":derived("b-2/i-3"),"continuation":"l1:r10"}));
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("invalid_continuation"))
    );
    // The applied rows keep their filter by action id.
    let (code, ans) = t.log(json!({"action_id":derived("b-2/i-3")}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["rows"], json!([]));
    // A refused row with field and parameter in basis surfaces them via action_id lookup too.
    let (code, ans) = t.apply(json!({
        "action_type": "create_tag",
        "parameters": {"label": 5},
        "request_id": "bad-param-1"
    }));
    assert_eq!((code, ans["code"].as_str()), (2, Some("invalid_parameter")));
    let (code, ans) = t.log(json!({"outcome":"refused","action_id":derived("bad-param-1")}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["rows"][0]["code"], "invalid_parameter");
    assert_eq!(ans["result"]["rows"][0]["field"], "/parameters/label");
    assert_eq!(ans["result"]["rows"][0]["parameter"], "label");
}

#[test]
fn no_refusals_jsonl_is_written_on_the_second_core() {
    // spec: specs/ont/action-sql.md#R20
    let t = setup();
    std::fs::write(t.dir().join("capture.on"), b"").unwrap();
    let probe = probe(&t);
    let calls = [
        (
            vec!["action", "apply"],
            json!({"action_type":"create_tag","parameters":{"label":5}}),
            2,
        ),
        (
            vec!["action", "validate"],
            json!({"action_type":"create_tag","parameters":{"label":5}}),
            2,
        ),
        (vec!["action", "batch"], failing_batch(&probe), 2),
        (
            vec!["action", "batch"],
            json!({"request_id":"ok","actions":[tag("a", "i-1")]}),
            0,
        ),
        (
            vec!["log"],
            json!({"outcome":"refused","action_id":derived("b-2/i-3")}),
            0,
        ),
        (vec!["log"], json!({"outcome":"refused"}), 0),
    ];
    for (args, body, code) in calls {
        let (exit, ans) = t.sql(&args, &body);
        assert_eq!(exit, code, "{args:?} {ans}");
    }
    assert_eq!(t.rows_of("work", "refused").len(), 3);
    let allowed: BTreeSet<String> = [
        "work.sqlite",
        "work.sqlite-wal",
        "work.sqlite-shm",
        "capture.on",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let written = listing(&t.dir());
    assert!(written.is_subset(&allowed), "{written:?}");
    assert!(listing(&t.root.join("p")).is_empty());
}

#[test]
fn single_apply_answer_is_unchanged() {
    // spec: specs/ont/action-sql.md#R21
    let t = setup();
    t.install_present(FIXTURE);
    t.task_present();
    // The two cores answer alike: the same exit and standard output, but
    // for the present core's `edits_log`.
    let both = |args: &[&str], body: &Value| -> (i32, Value) {
        let present = t.outcome(false, args, body);
        let sql = t.outcome(true, args, body);
        assert_eq!(present.code, sql.code, "{}\n{}", present.stdout, sql.stdout);
        let mut p: Value = serde_json::from_str(present.stdout.trim()).unwrap();
        let s: Value = serde_json::from_str(sql.stdout.trim()).unwrap();
        if let Some(r) = p.get_mut("result").and_then(Value::as_object_mut) {
            r.remove("edits_log");
        }
        assert_eq!(p, s);
        (sql.code, s)
    };
    let bad = json!({"action_type":"create_tag","parameters":{"label":5},"request_id":"bad-1"});
    assert_eq!(both(&["action", "apply"], &bad).0, 2);
    assert_eq!(both(&["action", "validate"], &bad).0, 2);
    // A refused batch and a busy line on the second core only.
    let probe_body =
        json!({"action_type":"create_probe","parameters":{"kind":"other","note":"n","count":1}});
    let (code, probe) = both(&["action", "apply"], &probe_body);
    assert_eq!(code, 0);
    let probe = probe["result"]["edits"][0]["id"].clone();
    assert_eq!(t.batch(failing_batch(&probe)).0, 2);
    let line = json!({"action_type":"create_tag","actor":cli_actor(),"basis":[],"code":"store_busy",
        "domain":"work","parameters":{"label":"q"},"submitted_at":NOW});
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(t.busy())
        .unwrap();
    file.write_all(format!("{line}\n").as_bytes()).unwrap();
    drop(file);
    assert_eq!(t.rows_of("work", "refused").len(), 3);
    // The next apply imports the line and answers as the present core.
    let (code, ans) = both(
        &["action", "apply"],
        &json!({"action_type":"create_tag","parameters":{"label":"same"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(t.rows_of("work", "refused").len(), 4);
    assert_eq!(std::fs::read(t.busy()).unwrap(), b"");
    let (code, ans) = both(
        &["action", "validate"],
        &json!({"action_type":"record_note","parameters":{"title":"t","task":task_id()},"request_id":"v-2"}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["valid"], true);
    let (code, ans) = both(
        &["action", "apply"],
        &json!({"action_type":"record_note","parameters":{"title":"t","task":task_id()},"request_id":"v-2"}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["action_id"], derived("v-2"));
}

#[test]
fn batch_applied_rows_record_elapsed_ms() {
    let t = setup();
    let (code, ans) = t.batch(json!({
        "request_id": "b-elapsed",
        "actions": [tag("a", "i-1"), tag("b", "i-2")]
    }));
    assert_eq!(code, 0, "{ans}");
    let file = t.file("work");
    let mut stmt = file
        .prepare("SELECT outcome, elapsed_ms FROM action_log ORDER BY seq")
        .unwrap();
    let got: Vec<(String, Option<i64>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(got.len(), 2, "{got:?}");
    for (outcome, ms) in got {
        assert_eq!(outcome, "applied");
        assert!(ms.is_some_and(|v| v >= 0), "missing elapsed_ms: {ms:?}");
    }
}

#[test]
fn busy_jsonl_rewrite_keeps_locked_lines_and_uses_temp_file() {
    // spec: specs/ont/action-sql.md#R19
    let t = setup();
    let line = json!({
        "action_type": "create_tag",
        "actor": cli_actor(),
        "basis": [],
        "code": "store_busy",
        "domain": "work",
        "parameters": {"label": "kept"},
        "request_id": "kept-1",
        "submitted_at": NOW
    });
    let initial = format!("not json\n{line}\n{{\"partial\"");
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(t.busy())
        .unwrap();
    file.write_all(initial.as_bytes()).unwrap();
    drop(file);
    std::fs::set_permissions(t.busy(), std::fs::Permissions::from_mode(0o600)).unwrap();

    // Hold BEGIN IMMEDIATE so the import write for `work` is refused `store_busy`.
    let holder = Connection::open(t.dir().join("work.sqlite")).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (code, ans) = t.validate(json!({"action_type":"create_tag","parameters":{"label":"v"}}));
    assert_eq!(code, 0, "{ans}");

    let expected_kept = format!("{line}\n{{\"partial\"");
    assert_eq!(std::fs::read_to_string(t.busy()).unwrap(), expected_kept);
    assert_eq!(
        std::fs::metadata(t.busy()).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let tmp = t.dir().join("busy.jsonl.new");
    assert!(!tmp.exists(), "busy.jsonl.new left behind");

    // A symlink at busy.jsonl.new is refused without modifying busy.jsonl or the target.
    let target = t.root.join("outside.txt");
    std::fs::write(&target, b"keep").unwrap();
    std::os::unix::fs::symlink(&target, &tmp).unwrap();
    let (code, ans) = t.validate(json!({"action_type":"create_tag","parameters":{"label":"v"}}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(std::fs::read_to_string(t.busy()).unwrap(), expected_kept);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
    std::fs::remove_file(&tmp).unwrap();

    // A hard link at busy.jsonl.new is refused without truncating or overwriting the target.
    let linked = t.root.join("linked.txt");
    std::fs::write(&linked, b"keep-hardlink").unwrap();
    std::fs::set_permissions(&linked, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::hard_link(&linked, &tmp).unwrap();
    let (code, ans) = t.validate(json!({"action_type":"create_tag","parameters":{"label":"v"}}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(std::fs::read_to_string(t.busy()).unwrap(), expected_kept);
    assert_eq!(std::fs::read_to_string(&linked).unwrap(), "keep-hardlink");
    std::fs::remove_file(&tmp).unwrap();

    // A wrong-mode busy.jsonl.new is refused without modifying busy.jsonl.
    std::fs::write(&tmp, b"stale").unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (code, ans) = t.validate(json!({"action_type":"create_tag","parameters":{"label":"v"}}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(std::fs::read_to_string(t.busy()).unwrap(), expected_kept);
    assert_eq!(std::fs::read_to_string(&tmp).unwrap(), "stale");
    std::fs::remove_file(&tmp).unwrap();

    // Once the lock clears, the kept line imports and only the trailing partial line stays.
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    let (code, ans) = t.apply(json!({"action_type":"create_tag","parameters":{"label":"after"}}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(std::fs::read(t.busy()).unwrap(), b"{\"partial\"");
    assert!(!tmp.exists(), "busy.jsonl.new left behind");
    let refused = t.rows_of("work", "refused");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0]["request_id"], "kept-1");
}
