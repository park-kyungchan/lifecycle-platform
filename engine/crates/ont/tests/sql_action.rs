#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Actions on the second store core (`specs/ont/action-sql.md`): the action
//! tests of `tests/action.rs` ported to a pair of stores, a present store and
//! an SQL store with the same schema bytes, the same appends with the same
//! `ingested_at` and equal roles files. Every validate and apply runs on both
//! cores and the answers are compared (R9); the reads of the present store
//! the originals assert become reads of the domain file's `action_log` and
//! `heads`.
use ont::{Answer, Context, Failure};
use ont_core::schema::{PropertyType, Schema};
use ont_core::{Change, Coverage, Id, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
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
fn id_json(object_type: &str, key: &str) -> Value {
    json!({"object_type":object_type,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn id(object_type: &str, key: &str) -> Id {
    serde_json::from_value(id_json(object_type, key)).unwrap()
}
fn work_scope() -> Scope {
    Scope::domain(ns(), "work", BTreeMap::new()).unwrap()
}
/// The observation of `task1` of `tests/action.rs`'s `append_task`.
fn task_observation() -> Observation {
    Observation {
        revision: "r1".into(),
        source_revision: "s1".into(),
        observed_at: 10,
        fresh_until: 2000,
        change: Change::Initial,
        supersedes: None,
        coverage: Coverage::Complete,
        fields: BTreeMap::from([
            (
                "directory".to_string(),
                Knowledge::Value(json!("/tmp/task1")),
            ),
            ("state_sha256".to_string(), Knowledge::Value(json!("abc"))),
            (
                "checkpoint_line".to_string(),
                Knowledge::Value(json!("line")),
            ),
        ]),
        lineage: Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: "/0".into(),
        },
    }
}
/// An active hold on `task`, as `tests/action.rs`'s `g4_append_hold`.
fn hold_observation(task: Value, partial: bool) -> Observation {
    let mut observation = task_observation();
    observation.coverage = if partial {
        Coverage::Partial
    } else {
        Coverage::Complete
    };
    observation.fields = BTreeMap::from([
        ("task".into(), Knowledge::Value(task)),
        ("effect".into(), Knowledge::Value(json!("merge"))),
        ("until".into(), Knowledge::Value(json!("later"))),
        ("status".into(), Knowledge::Value(json!("active"))),
    ]);
    observation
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

/// The two answers of one call, asserted equal as `action-sql.md` R9: the
/// same exit code; at 0 and 2 the same standard output but for
/// `edits_log`; at 1 the same code of `code@file:line`.
fn same(present: &ont::Outcome, sql: &ont::Outcome, what: &str) -> (i32, Value) {
    assert_eq!(
        present.code, sql.code,
        "{what}\npresent: {}{}\nsql: {}{}",
        present.stdout, present.stderr, sql.stdout, sql.stderr
    );
    if present.code == 1 {
        let code = |e: &str| e.split('@').next().unwrap_or_default().to_string();
        assert_eq!(code(&present.stderr), code(&sql.stderr), "{what}");
        return (1, json!({"stderr": sql.stderr}));
    }
    let mut p: Value = serde_json::from_str(present.stdout.trim()).unwrap();
    let s: Value = serde_json::from_str(sql.stdout.trim()).unwrap();
    let had_log = p
        .get_mut("result")
        .and_then(Value::as_object_mut)
        .and_then(|r| r.remove("edits_log"))
        .is_some();
    if had_log {
        assert_eq!(p, s, "{what}");
        assert!(s["result"].get("edits_log").is_none(), "{what}");
    } else {
        assert_eq!(present.stdout, sql.stdout, "{what}");
    }
    (sql.code, s)
}

/// A library answer as JSON: the envelope without `edits_log`, or the refusal.
fn lib_value(answer: Result<Answer, Failure>) -> Result<Value, Value> {
    match answer {
        Ok(Answer::Enveloped {
            pins,
            revision,
            mut result,
        }) => {
            if let Some(r) = result.as_object_mut() {
                r.remove("edits_log");
            }
            Ok(json!({"pins":pins,"revision":revision,"result":result}))
        }
        Ok(_) => panic!("enveloped"),
        Err(Failure::Refused(r)) => Err(json!({"code":r.code,"extra":r.extra})),
        Err(Failure::Internal(i)) => Err(json!({"code":format!("internal:{}", i.code)})),
    }
}

/// A present store `p/store.sqlite` and an SQL store `s/` under one root.
struct Pair {
    root: PathBuf,
}
impl Drop for Pair {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl Pair {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-sql-action-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::fs::create_dir(root.join("s")).unwrap();
        Pair { root }
    }
    fn store(&self) -> PathBuf {
        self.root.join("p")
    }
    fn dir(&self) -> PathBuf {
        self.root.join("s")
    }
    /// The same schema bytes installed in both stores.
    fn install(&self, bytes: &[u8]) {
        for dir in [self.store(), self.dir()] {
            ont_sql::Store::open(&dir)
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
    }
    /// One append, the same in both stores.
    fn put(&self, domain: &str, id: Id, scope: Scope, observation: Observation, ingested_at: u64) {
        for dir in [self.store(), self.dir()] {
            ont_sql::Store::open(&dir)
                .unwrap()
                .write(domain, |w| {
                    w.append(&ont_sql::Edit {
                        object_type: id.object_type.clone(),
                        key: id.native_key.clone(),
                        scope: scope.clone(),
                        observation: observation.clone(),
                        ingested_at,
                    })
                    .map(|_| ())
                })
                .unwrap();
        }
    }
    fn append_task(&self) {
        self.put(
            "work",
            id("task", "task1"),
            work_scope(),
            task_observation(),
            15,
        );
    }
    /// The same `roles.json`, mode 0600, beside each store.
    fn roles(&self, text: &str) {
        for path in [
            self.root.join("p").join("roles.json"),
            self.dir().join("roles.json"),
        ] {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(text.as_bytes()).unwrap();
            file.sync_all().unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    fn outcome(&self, sql: bool, args: &[&str], stdin: &[u8]) -> ont::Outcome {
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
        ont::run(&a, stdin, 0, 0)
    }
    /// The call on both cores, compared (R9).
    fn call(&self, args: &[&str], body: &Value) -> (i32, Value) {
        let stdin = serde_json::to_vec(body).unwrap();
        let present = self.outcome(false, args, &stdin);
        let sql = self.outcome(true, args, &stdin);
        same(&present, &sql, &format!("{args:?} {body}"))
    }
    fn apply(&self, body: Value) -> (i32, Value) {
        self.call(&["action", "apply"], &body)
    }
    fn validate(&self, body: Value) -> (i32, Value) {
        self.call(&["action", "validate"], &body)
    }
    /// A command of the present core only (`action list`, `schema check`).
    fn present(&self, args: &[&str], body: &Value) -> (i32, Value) {
        let out = self.outcome(false, args, &serde_json::to_vec(body).unwrap());
        (out.code, serde_json::from_str(out.stdout.trim()).unwrap())
    }
    /// The context of the SQL core: its `store` is no file of either store.
    fn sql_ctx(&self, ctx: &Context) -> Context {
        let mut c = ctx.clone();
        c.store = self.root.join("no-store").join("store.sqlite");
        c
    }
    /// `apply_action` and `apply_action_sql` with the same context, compared.
    fn lib_apply(&self, ctx: &Context, body: Value) -> Result<Value, String> {
        let req: ont::action::ApplyActionRequest = serde_json::from_value(body).unwrap();
        let present = lib_value(ont::action::apply_action(ctx, &req));
        let sql = lib_value(ont::action::apply_action_sql(
            &self.sql_ctx(ctx),
            &req,
            &self.dir(),
        ));
        assert_eq!(present, sql, "{req:?}");
        match sql {
            Ok(v) => Ok(v["result"].clone()),
            Err(e) => Err(e["code"].as_str().unwrap().to_string()),
        }
    }
    /// `validate_action` and `validate_action_sql`, compared.
    fn lib_validate(&self, ctx: &Context, body: Value) -> Result<Value, String> {
        let req: ont::action::ValidateActionRequest = serde_json::from_value(body).unwrap();
        let present = lib_value(ont::action::validate_action(ctx, &req));
        let sql = lib_value(ont::action::validate_action_sql(
            &self.sql_ctx(ctx),
            &req,
            &self.dir(),
        ));
        assert_eq!(present, sql, "{req:?}");
        match sql {
            Ok(v) => Ok(v["result"].clone()),
            Err(e) => Err(e["code"].as_str().unwrap().to_string()),
        }
    }
    /// A read-only connection to a domain file of the SQL store.
    fn file(&self, domain: &str) -> Connection {
        Connection::open_with_flags(
            self.dir().join(format!("{domain}.sqlite")),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }
    fn count(&self, domain: &str, sql: &str, value: &str) -> usize {
        let n: i64 = self
            .file(domain)
            .query_row(sql, params![value], |r| r.get(0))
            .unwrap();
        usize::try_from(n).unwrap()
    }
    /// The applied rows of `work`'s `action_log`.
    fn applied(&self) -> usize {
        self.count(
            "work",
            "SELECT COUNT(*) FROM action_log WHERE outcome=?1",
            "applied",
        )
    }
    /// The live heads of a type of `work`.
    fn heads(&self, ty: &str) -> usize {
        self.count(
            "work",
            "SELECT COUNT(*) FROM heads WHERE type=?1 AND retracted=0",
            ty,
        )
    }
    /// `counts` of `tests/action.rs`: applied rows and live holds.
    fn counts(&self) -> (usize, usize) {
        (self.applied(), self.heads("hold"))
    }
    /// `full_counts` of `tests/action.rs`: applied rows and live heads.
    fn full_counts(&self) -> (usize, Vec<usize>) {
        let heads = ["hold", "note", "tag", "widget", "probe"]
            .iter()
            .map(|ty| self.heads(ty))
            .collect();
        (self.applied(), heads)
    }
    /// Every `action_log` row of a domain file, in `seq` order.
    fn rows(&self, domain: &str) -> Vec<Value> {
        let file = self.file(domain);
        let mut stmt = file
            .prepare("SELECT seq,action_id,action_type,domain,schema_domain,schema_version,actor,submitted_at,parameters,basis,edits,outcome,code,failed,request_id,elapsed_ms,functions FROM action_log ORDER BY seq")
            .unwrap();
        let text = |s: Option<String>| -> Value {
            s.map_or(Value::Null, |s| serde_json::from_str(&s).unwrap())
        };
        stmt.query_map([], |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "action_id": r.get::<_, Option<String>>(1)?,
                "action_type": r.get::<_, String>(2)?,
                "domain": r.get::<_, String>(3)?,
                "schema_domain": r.get::<_, String>(4)?,
                "schema_version": r.get::<_, i64>(5)?,
                "actor": text(r.get(6)?),
                "submitted_at": r.get::<_, i64>(7)?,
                "parameters": text(r.get(8)?),
                "basis": text(r.get(9)?),
                "edits": text(r.get(10)?),
                "outcome": r.get::<_, String>(11)?,
                "code": r.get::<_, Option<String>>(12)?,
                "failed": text(r.get(13)?),
                "request_id": r.get::<_, Option<String>>(14)?,
                "elapsed_ms": r.get::<_, Option<i64>>(15)?,
                "functions": text(r.get(16)?),
            }))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }
    /// The rows of one outcome.
    fn rows_of(&self, domain: &str, outcome: &str) -> Vec<Value> {
        self.rows(domain)
            .into_iter()
            .filter(|r| r["outcome"] == outcome)
            .collect()
    }
}

fn setup() -> Pair {
    let t = Pair::new();
    t.install(FIXTURE);
    t.append_task();
    t
}
fn make_note(t: &Pair, title: &str) -> (String, Value) {
    let (code, ans) = t.apply(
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
fn g4_append_hold(t: &Pair, key: &str, task: Value, partial: bool) {
    t.put(
        "work",
        id("hold", key),
        work_scope(),
        hold_observation(task, partial),
        NOW,
    );
}
fn g4_setup() -> Pair {
    let t = setup();
    t.put(
        "work",
        id("task", "task2"),
        work_scope(),
        task_observation(),
        NOW,
    );
    for i in 0..40 {
        g4_append_hold(&t, &format!("b{i:02}"), id_json("task", "task2"), false);
    }
    t
}
fn g4_request(task: Value) -> Value {
    json!({"action_type":"set_hold","parameters":{"task":task,"effect":"merge","until":"later"}})
}
fn bounded(t: &Pair, page: usize, max: usize) -> Context {
    Context::with_snapshot_bounds(t.store(), NOW, page, max)
}

#[test]
fn sql_list_validate_apply_and_failed_criterion_writes_nothing() {
    // spec: specs/ont/action-sql.md#R3
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R9
    let t = setup();
    // `action list` stays on the present core.
    let (code, ans) = t.present(&["action", "list", "--full"], &json!({"op":"list_actions"}));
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
    let (code, ans) = t.call(&["describe"], &json!({}));
    assert_eq!(code, 0, "{ans}");
    assert!(
        ans["result"]["action_types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "set_hold")
    );
    // Validate a good set_hold.
    let (code, ans) = t.validate(
        json!({"op":"validate_action","action_type":"set_hold","agent":"lead-exec",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["valid"], true, "{ans}");
    assert!(
        ans["result"]["criteria"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["passed"] == true)
    );
    assert_eq!(t.counts(), (0, 0), "validate writes nothing");
    // Apply it.
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"set_hold","agent":"lead-exec",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["outcome"], "applied");
    let hold_key = ans["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string();
    // Duplicate active hold: criterion fails, nothing applied.
    let before = t.counts();
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}));
    assert_eq!(code, 2, "{ans}");
    assert_eq!(ans["code"], "submission_criteria");
    assert_eq!(ans["failed"], json!(["duplicate_active_hold"]));
    assert_eq!(t.counts(), before);
    // Search returns the hold; get shows it.
    let (code, ans) = t.call(
        &["search"],
        &json!({"op":"search","object_type":"hold","where":{"eq":["status","active"]}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["objects"].as_array().unwrap().len(), 1);
    let (code, ans) = t.call(&["get"], &json!({"id": id_json("hold", &hold_key)}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(
        ans["result"]["objects"][0]["observations"][0]["fields"]["status"]["value"],
        "active"
    );
}

#[test]
fn sql_expected_conflict_forbidden_and_invalid_parameters() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R9
    let t = setup();
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}));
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
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"lift_hold",
        "parameters":{"hold": id_json("hold", &hold_key)}, "expected": expected}));
    assert_eq!(code, 0, "{ans}");
    // Second apply with the same expected: revision_conflict.
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"lift_hold",
        "parameters":{"hold": id_json("hold", &hold_key)},
        "expected": [{"id": id_json("hold", &hold_key), "revision": hold_rev}]}));
    assert_eq!(code, 2, "{ans}");
    assert_eq!(ans["code"], "revision_conflict");
    assert_eq!(ans["id"]["native_key"], hold_key);
    // Wrong type and missing required.
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":42,"until":"later"}}));
    assert_eq!(
        (code, ans["code"].as_str(), ans["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("effect")),
        "{ans}"
    );
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"x"}}));
    assert_eq!(
        (code, ans["code"].as_str(), ans["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("until")),
        "{ans}"
    );
    // Missing grant.
    let t2 = Pair::new();
    let mut variant: Value = serde_json::from_slice(FIXTURE).unwrap();
    variant["grants"][0]["actions"] = json!(["record_note"]);
    t2.install(&serde_json::to_vec(&variant).unwrap());
    t2.append_task();
    let (code, ans) = t2.apply(json!({"op":"apply_action","action_type":"set_hold",
        "parameters":{"task":task_id(),"effect":"merge","until":"later"}}));
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("action_forbidden")),
        "{ans}"
    );
}

#[test]
fn sql_create_modify_delete_history_and_search() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R8
    let t = setup();
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"record_note",
        "parameters":{"title":"first","task":task_id()}}));
    assert_eq!(code, 0, "{ans}");
    let note_key = ans["result"]["edits"][0]["id"]["native_key"]
        .as_str()
        .unwrap()
        .to_string();
    let note_id = id_json("note", &note_key);
    // Modify through create-or-modify with the note reference.
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"upsert_note",
        "parameters":{"note":note_id,"title":"second","task":task_id()}}));
    assert_eq!(code, 0, "{ans}");
    // Set then clear the reference.
    let (code, _) = t.apply(json!({"op":"apply_action","action_type":"link_note",
        "parameters":{"note":note_id,"task":task_id()}}));
    assert_eq!(code, 0);
    let (code, _) = t.apply(json!({"op":"apply_action","action_type":"clear_note_task",
        "parameters":{"note":note_id}}));
    assert_eq!(code, 0);
    // Delete.
    let (code, _) = t.apply(json!({"op":"apply_action","action_type":"delete_note",
        "parameters":{"note":note_id}}));
    assert_eq!(code, 0);
    let (code, ans) = t.call(&["get"], &json!({"id": note_id}));
    assert_eq!(code, 0, "{ans}");
    let obs = ans["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap();
    assert!(obs.len() >= 4, "{obs:?}");
    assert_eq!(obs[0]["fields"]["title"]["value"], "first");
    assert_eq!(obs[1]["fields"]["title"]["value"], "second");
    assert_eq!(obs.last().unwrap()["change"], "retraction");
    let (code, ans) = t.call(
        &["search"],
        &json!({"op":"search","object_type":"note","where":{"eq":["title","second"]}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["objects"].as_array().unwrap().len(), 0);
}

#[test]
fn sql_create_or_modify_creates_then_modifies_and_tag_key_from_action_id() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R8
    let t = setup();
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"upsert_note",
        "parameters":{"title":"made","task":task_id()}}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["edits"][0]["change"], "initial");
    let (code, ans) = t.apply(json!({"op":"apply_action","action_type":"create_tag",
        "parameters":{"label":"hello"}}));
    assert_eq!(code, 0, "{ans}");
    let mytag = ans["result"]["action_id"].as_str().unwrap().to_string();
    assert_eq!(ans["result"]["edits"][0]["id"]["native_key"], mytag);
    let (code, ans) = t.call(&["get"], &json!({"id": id_json("tag", &mytag)}));
    assert_eq!(code, 0, "{ans}");
    assert_eq!(
        ans["result"]["objects"][0]["observations"][0]["fields"]["label"]["value"],
        "hello"
    );
}

#[test]
fn sql_idempotent_retry_reused_validate_equals_apply_and_log_line() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R5
    // spec: specs/ont/action-sql.md#R8
    let t = setup();
    // validate == apply edits (deterministic allocation, no request_id).
    let (code, v) = t.validate(json!({"op":"validate_action","action_type":"record_note",
        "parameters":{"title":"same","task":task_id()}}));
    assert_eq!(code, 0, "{v}");
    let (code, a) = t.apply(json!({"op":"apply_action","action_type":"record_note",
        "parameters":{"title":"same","task":task_id()}}));
    assert_eq!(code, 0, "{a}");
    assert_eq!(v["result"]["edits"], a["result"]["edits"]);
    // Idempotent retry with request_id.
    let body = json!({"op":"apply_action","action_type":"record_note","request_id":"req-1",
        "parameters":{"title":"once","task":task_id()}});
    let (code, first) = t.apply(body.clone());
    assert_eq!(code, 0, "{first}");
    let before = t.counts();
    let (code, second) = t.apply(body);
    assert_eq!(code, 0, "{second}");
    assert_eq!(second["result"]["outcome"], "already_applied");
    assert_eq!(second["result"]["action_id"], first["result"]["action_id"]);
    assert_eq!(second["result"]["edits"], first["result"]["edits"]);
    assert_eq!(t.counts(), before, "retry writes nothing");
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"record_note","request_id":"req-1",
        "parameters":{"title":"different","task":task_id()}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("request_id_reused")),
        "{ans}"
    );
    // The applied row's edits equal the answer's (edits.jsonl's line on the
    // present core).
    let applied = t.rows_of("work", "applied");
    assert_eq!(applied.len(), 2);
    assert_eq!(applied[0]["edits"], a["result"]["edits"]);
    assert_eq!(applied[1]["action_id"], first["result"]["action_id"]);
    assert_eq!(applied[1]["edits"], first["result"]["edits"]);
    assert_eq!(applied[1]["request_id"], "req-1");
    // The domain file has mode 0600.
    assert_eq!(
        std::fs::metadata(t.dir().join("work.sqlite"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn sql_b3_criteria_tri_state_and_literal_operands() {
    // spec: specs/ont/action-sql.md#R7
    // spec: specs/ont/action-sql.md#R9
    let t = setup();
    // Missing label property: ge, none and any are unevaluable.
    let (_, note_id) = make_note(&t, "first");
    for action in [
        "check_note_label_ge",
        "check_note_label_none",
        "check_note_label_any",
    ] {
        let before = t.full_counts();
        let (code, ans) = t
            .apply(json!({"op":"apply_action","action_type":action,"parameters":{"note":note_id}}));
        assert_eq!(
            (code, ans["code"].as_str()),
            (2, Some("criterion_not_evaluable")),
            "{action} {ans}"
        );
        assert_eq!(t.full_counts(), before);
    }
    // Retracted object: ne is unevaluable.
    let (code, _) = t.apply(
        json!({"op":"apply_action","action_type":"delete_note","parameters":{"note":note_id}}),
    );
    assert_eq!(code, 0);
    let before = t.full_counts();
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"check_note_ne","parameters":{"note":note_id}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("criterion_not_evaluable")),
        "{ans}"
    );
    assert_eq!(t.full_counts(), before);
    // Reverse hazard and numeric equality on probes.
    let t = setup();
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"create_probe","parameters":{"kind":"hello","note":"hello","count":1}}),
    );
    assert_eq!(code, 0, "{ans}");
    let probe_id = ans["result"]["edits"][0]["id"].clone();
    let before = t.full_counts();
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"check_probe_kind","parameters":{"probe":probe_id}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("submission_criteria")),
        "{ans}"
    );
    assert_eq!(t.full_counts(), before);
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"check_probe_count","parameters":{"probe":probe_id}}),
    );
    assert_eq!(code, 0, "{ans}");
    // Explicit $param.property with two reference parameters.
    let t = setup();
    let (_, note_id) = make_note(&t, "first");
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"check_note_explicit","parameters":{"note":note_id,"task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    // Schema check (present core only) refuses a bare name with two
    // reference parameters.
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
    let file = t.root.join("multi.json");
    std::fs::write(&file, serde_json::to_vec(&variant).unwrap()).unwrap();
    let (code, ans) = t.present(&["schema", "check", file.to_str().unwrap()], &json!({}));
    assert_eq!(code, 2, "{ans}");
}

#[test]
fn sql_b4_pattern_optional_and_create_or_modify_pointer_key() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R9
    let t = setup();
    let before = t.full_counts();
    let (code, v) = t.validate(
        json!({"op":"validate_action","action_type":"record_shout","parameters":{"word":"abc"}}),
    );
    assert_eq!(
        (code, v["code"].as_str(), v["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("word")),
        "{v}"
    );
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"record_shout","parameters":{"word":"abc"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str(), ans["parameter"].as_str()),
        (2, Some("invalid_parameter"), Some("word")),
        "{ans}"
    );
    assert_eq!(t.full_counts(), before);
    // An absent optional parameter leaves the create property without a value.
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"record_note_optlabel","parameters":{"title":"x","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    let id = ans["result"]["edits"][0]["id"].clone();
    let (_, note) = t.call(&["get"], &json!({"id":id}));
    assert!(
        note["result"]["objects"][0]["observations"][0]["fields"]
            .get("label")
            .is_none(),
        "{note}"
    );
    // create_or_modify with the key from its required widget reference.
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"upsert_widget","parameters":{"spec":id_json("widget", "w1"),"title":"first"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["edits"][0]["change"], "initial");
    assert_eq!(ans["result"]["edits"][0]["id"]["native_key"], "w1");
    let (code, v) = t.validate(
        json!({"op":"validate_action","action_type":"upsert_widget","parameters":{"spec":id_json("widget", "w1"),"title":"second"}}),
    );
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["result"]["edits"][0]["change"], "update");
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"upsert_widget","parameters":{"spec":id_json("widget", "w1"),"title":"second"}}),
    );
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["result"]["edits"][0]["change"], "update");
}

#[test]
fn sql_b5_same_request_id_different_agent_is_own_action() {
    // spec: specs/ont/action-sql.md#R5
    let t = setup();
    let body_a = json!({"op":"apply_action","action_type":"record_note","agent":"agent-a","request_id":"shared-1","parameters":{"title":"once","task":task_id()}});
    let (code, a) = t.apply(body_a.clone());
    assert_eq!(code, 0, "{a}");
    let mut body_b = body_a.clone();
    body_b["agent"] = json!("agent-b");
    let (code, b) = t.apply(body_b);
    assert_eq!(code, 0, "{b}");
    assert_eq!(b["result"]["outcome"], "applied");
    assert_ne!(b["result"]["action_id"], a["result"]["action_id"]);
    let (code, again) = t.apply(body_a);
    assert_eq!(code, 0, "{again}");
    assert_eq!(again["result"]["outcome"], "already_applied");
    assert_eq!(again["result"]["action_id"], a["result"]["action_id"]);
    assert_eq!(t.applied(), 2);
}

#[test]
fn sql_refusals_write_nothing() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R10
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
        let before = t.full_counts();
        let (code, ans) = t.apply(body);
        assert_eq!((code, ans["code"].as_str()), (2, Some(want)), "{ans}");
        assert_eq!(t.full_counts(), before);
    }
    // submission_criteria
    let (code, _) = t.apply(
        json!({"op":"apply_action","action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(code, 0);
    let before = t.full_counts();
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("submission_criteria")),
        "{ans}"
    );
    assert_eq!(t.full_counts(), before);
    // request_id_reused (same actor, different content)
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"record_note","request_id":"reuse-1","parameters":{"title":"a","task":task_id()}}),
    );
    assert_eq!(code, 0, "{ans}");
    let before = t.full_counts();
    let (code, ans) = t.apply(
        json!({"op":"apply_action","action_type":"record_note","request_id":"reuse-1","parameters":{"title":"b","task":task_id()}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("request_id_reused")),
        "{ans}"
    );
    assert_eq!(t.full_counts(), before);
    // action_forbidden on a limited grant store
    let t2 = Pair::new();
    let mut variant: Value = serde_json::from_slice(FIXTURE).unwrap();
    variant["grants"][0]["actions"] = json!(["record_note"]);
    t2.install(&serde_json::to_vec(&variant).unwrap());
    t2.append_task();
    let before = t2.full_counts();
    let (code, ans) = t2.apply(
        json!({"op":"apply_action","action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("action_forbidden")),
        "{ans}"
    );
    assert_eq!(t2.full_counts(), before);
}

#[test]
fn sql_b6_paged_linked_scan_still_refuses_and_snapshot_too_large() {
    // spec: specs/ont/action-sql.md#R7
    let t = setup();
    let mut key_effect: Vec<(String, String)> = Vec::new();
    for effect in ["merge", "freeze", "audit"] {
        let (code, ans) = t.apply(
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
    let err = t
        .lib_apply(
            &bounded(&t, 2, 100),
            json!({"action_type":"set_hold","parameters":{"task":task_id(),"effect":deciding,"until":"later"}}),
        )
        .unwrap_err();
    assert_eq!(err, "submission_criteria");
    // Hard bound: more scanned heads than the bound refuses, writing nothing.
    let before = t.full_counts();
    let err = t
        .lib_apply(
            &bounded(&t, 2, 2),
            json!({"action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}}),
        )
        .unwrap_err();
    assert_eq!(err, "snapshot_too_large");
    assert_eq!(t.full_counts(), before);
}

#[test]
fn sql_b4_validate_with_request_id_equals_apply_and_actor_bounds() {
    // spec: specs/ont/action-sql.md#R3
    // spec: specs/ont/action-sql.md#R4
    let t = setup();
    let ctx = Context::new(t.store(), NOW);
    let body = json!({"action_type":"record_note","parameters":{"title":"rid","task":task_id()},
        "agent":"agent-a","request_id":"val-1"});
    let v = t.lib_validate(&ctx, body.clone()).unwrap();
    let a = t.lib_apply(&ctx, body).unwrap();
    assert_eq!(v["edits"], a["edits"]);
    assert_eq!(a["outcome"], "applied");
    // Library-path actor bounds.
    let mut bad_ctx = Context::new(t.store(), NOW);
    bad_ctx.agent = Some("bad agent!".into());
    let err = t
        .lib_apply(
            &bad_ctx,
            json!({"action_type":"record_note","parameters":{"title":"rid","task":task_id()},"request_id":"val-2"}),
        )
        .unwrap_err();
    assert_eq!(err, "invalid_request");
    let big = json!({"action_type":"record_note","parameters":{"title":"x".repeat(70_000),"task":task_id()}});
    assert_eq!(t.lib_apply(&ctx, big).unwrap_err(), "invalid_request");
}

#[test]
fn sql_n2_retry_id_length_prefixed_distinguishes_colon_fields() {
    // spec: specs/ont/action-sql.md#R5
    let t = setup();
    let mut ctx_a = Context::new(t.store(), NOW);
    ctx_a.client = "a:b".into();
    let r_a = t
        .lib_apply(
            &ctx_a,
            json!({"action_type":"record_note","parameters":{"title":"n2","task":task_id()},"request_id":"n2-rid"}),
        )
        .unwrap();
    let mut ctx_b = Context::new(t.store(), NOW);
    ctx_b.client = "a".into();
    let r_b = t
        .lib_apply(
            &ctx_b,
            json!({"action_type":"record_note","parameters":{"title":"n2","task":task_id()},"agent":"b:","request_id":"n2-rid"}),
        )
        .unwrap();
    assert_eq!(r_a["outcome"], "applied", "{r_a}");
    assert_eq!(r_b["outcome"], "applied", "{r_b}");
    assert_ne!(r_a["action_id"], r_b["action_id"]);
    assert_eq!(t.applied(), 2);
}

#[test]
fn sql_g4_linked_loads_only_the_targets_heads() {
    // spec: specs/ont/action-sql.md#R7
    let t = g4_setup();
    let result = t
        .lib_apply(&bounded(&t, 2, 3), g4_request(task_id()))
        .unwrap();
    assert_eq!(result["outcome"], "applied");
}

#[test]
fn sql_g4_linked_still_refuses_on_a_duplicate() {
    // spec: specs/ont/action-sql.md#R7
    let t = g4_setup();
    g4_append_hold(&t, "a", task_id(), false);
    let err = t
        .lib_apply(&bounded(&t, 2, 3), g4_request(task_id()))
        .unwrap_err();
    assert_eq!(err, "submission_criteria");
}

#[test]
fn sql_g4_partial_head_is_still_counted() {
    // spec: specs/ont/action-sql.md#R7
    let t = g4_setup();
    g4_append_hold(&t, "a-partial", task_id(), true);
    let err = t
        .lib_apply(&bounded(&t, 2, 3), g4_request(task_id()))
        .unwrap_err();
    assert_eq!(err, "submission_criteria");
}

#[test]
fn sql_g4_reference_key_order() {
    // spec: specs/ont/action-sql.md#R7
    let t = g4_setup();
    g4_append_hold(&t, "a", task_id(), false);
    let ctx = bounded(&t, 2, 3);
    for raw in [
        r#"{"object_type":"task","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"task1"}"#,
        r#"{"native_key":"task1","namespace":{"account":"root","instance":"vps://palantirkc"},"object_type":"task"}"#,
    ] {
        let err = t
            .lib_apply(&ctx, g4_request(serde_json::from_str(raw).unwrap()))
            .unwrap_err();
        assert_eq!(err, "submission_criteria");
    }
}

#[test]
fn sql_g4_list_reference_retains_type_scan() {
    // spec: specs/ont/action-sql.md#R7
    let t = Pair::new();
    let mut schema: Value = serde_json::from_slice(FIXTURE).unwrap();
    schema["object_types"]["hold"]["properties"]["task"]["type"] = json!({"array":{"ref":"task"}});
    schema["link_types"]["hold_task"]["cardinality"] = json!("many_to_many");
    schema["action_types"]["set_hold"]["rules"][0]["set"]["task"] = json!(["$task"]);
    t.install(&serde_json::to_vec(&schema).unwrap());
    t.append_task();
    g4_append_hold(&t, "list", json!([task_id()]), false);
    let err = t
        .lib_apply(&bounded(&t, 2, 3), g4_request(task_id()))
        .unwrap_err();
    assert_eq!(err, "submission_criteria");
}

#[test]
fn sql_g4_link_property_differs_from_target_type() {
    // spec: specs/ont/action-sql.md#R7
    let t = Pair::new();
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
    t.install(&serde_json::to_vec(&schema).unwrap());
    t.append_task();
    t.put(
        "work",
        id("task", "task2"),
        work_scope(),
        task_observation(),
        NOW,
    );
    for i in 0..40 {
        let mut observation = task_observation();
        observation.fields = BTreeMap::from([
            (
                "owner_task".into(),
                Knowledge::Value(id_json("task", "task2")),
            ),
            ("effect".into(), Knowledge::Value(json!("merge"))),
            ("until".into(), Knowledge::Value(json!("later"))),
            ("status".into(), Knowledge::Value(json!("active"))),
        ]);
        t.put(
            "work",
            id("hold", &format!("b{i:02}")),
            work_scope(),
            observation,
            NOW,
        );
    }
    let ctx = bounded(&t, 2, 3);
    let result = t.lib_apply(&ctx, g4_request(task_id())).unwrap();
    assert_eq!(result["outcome"], "applied");
    let err = t.lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(err, "submission_criteria");
}

#[test]
fn sql_g4_page_merge_keeps_the_smallest_ids() {
    // spec: specs/ont/action-sql.md#R7
    let t = setup();
    t.put(
        "work",
        id("task", "task2"),
        work_scope(),
        task_observation(),
        NOW,
    );
    // The matching stream supplies a0/a1; merging stale s0 must retain a0/a1
    // on page one and return s0 on page two, rather than skipping a0.
    for (key, task, effect, fresh_until) in [
        ("a0", task_id(), "merge", 2000),
        ("a1", task_id(), "freeze", 2000),
        ("s0", id_json("task", "task2"), "merge", NOW - 1),
    ] {
        let mut observation = hold_observation(task, false);
        observation.fresh_until = fresh_until;
        observation
            .fields
            .insert("effect".into(), Knowledge::Value(json!(effect)));
        t.put("work", id("hold", key), work_scope(), observation, NOW);
    }
    let ctx = bounded(&t, 2, 100);
    let err = t.lib_apply(&ctx, g4_request(task_id())).unwrap_err();
    assert_eq!(err, "submission_criteria");
    let result = t.lib_validate(&ctx, g4_request(task_id())).unwrap();
    assert_eq!(result["valid"], false, "{result}");
}

#[test]
fn sql_engine_writes_principal_and_host_into_the_actor() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R10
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
        let (code, ans) = t.apply(body);
        assert_eq!(code, 0, "{ans}");
        assert_eq!(ans["result"]["actor_trust"], "uid");
        assert!(ans["result"].get("host").is_none() && ans["result"].get("claimed").is_none());
    }
    // Through the library with a Context the test builds.
    let mut ctx = Context::new(t.store(), NOW);
    ctx.client = "lib".into();
    ctx.agent = Some("lag".into());
    ctx.role = Some("reviewer".into());
    t.lib_apply(
        &ctx,
        json!({"action_type":"create_tag","parameters":{"label":"l1"},"request_id":"l1","session":"ls"}),
    )
    .unwrap();
    let ctx = Context::new(t.store(), NOW);
    t.lib_apply(
        &ctx,
        json!({"action_type":"create_tag","parameters":{"label":"l2"},"request_id":"l2"}),
    )
    .unwrap();
    let log = t.rows_of("work", "applied");
    let expected = [
        expected_actor("cli", None, None, None),
        expected_actor("cli", Some("ag"), None, None),
        expected_actor("cli", Some("ag"), Some("s1"), Some("lead")),
        expected_actor("cli", None, Some("s1"), None),
        expected_actor("lib", Some("lag"), Some("ls"), Some("reviewer")),
        expected_actor("cli", None, None, None),
    ];
    assert_eq!(log.len(), expected.len());
    for (row, want) in log.iter().zip(expected.iter()) {
        assert_eq!(&row["actor"], want);
    }
    // Each row's request id is the request's.
    let rids: Vec<&str> = log
        .iter()
        .map(|r| r["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(rids, ["r1", "r2", "r3", "r4", "l1", "l2"]);
    // A refused apply records the same host, principal and claimed.
    let (code, _) = t.apply(
        json!({"action_type":"create_tag","parameters":{"label":5},"agent":"ag","role":"lead"}),
    );
    assert_eq!(code, 2);
    assert!(
        t.lib_apply(
            &Context::new(t.store(), NOW),
            json!({"action_type":"create_tag","parameters":{"label":5}})
        )
        .is_err()
    );
    let refused = t.rows_of("work", "refused");
    assert_eq!(refused.len(), 2);
    assert_eq!(
        refused[0]["actor"],
        expected_actor("cli", Some("ag"), None, Some("lead"))
    );
    assert_eq!(refused[1]["actor"], expected_actor("cli", None, None, None));
}

#[test]
fn sql_forged_host_and_account_are_recorded_as_the_true_ones() {
    // spec: specs/ont/action-sql.md#R4
    // Set the environment only in a child, never in the threaded test process.
    if std::env::var_os("ONT_FORGE_TEST").is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sql_forged_host_and_account_are_recorded_as_the_true_ones",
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
    let (code, ans) =
        t.apply(json!({"action_type":"create_tag","parameters":{"label":"f"},"request_id":"f1"}));
    assert_eq!(code, 0, "{ans}");
    let log = t.rows_of("work", "applied");
    assert_eq!(log[0]["actor"]["host"], json!(kernel_node()));
    assert_eq!(
        log[0]["actor"]["principal"],
        json!(format!("uid:{}", kernel_uid()))
    );
    assert_ne!(log[0]["actor"]["host"], "forged-host");
    let before = t.counts();
    for member in ["host", "principal"] {
        let mut body = json!({"action_type":"create_tag","parameters":{"label":"g"}});
        body[member] = json!("forged");
        let (code, ans) = t.apply(body);
        assert_eq!(
            (code, ans["code"].as_str()),
            (2, Some("invalid_request")),
            "{ans}"
        );
    }
    assert_eq!(t.counts(), before);
}

#[test]
fn sql_criteria_read_the_engine_written_host() {
    // spec: specs/ont/action-sql.md#R9
    let t = Pair::new();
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
    t.install(&serde_json::to_vec(&schema).unwrap());
    let go = |action: &str, label: &str, agent: Option<&str>| {
        let mut body = json!({"action_type":action,"parameters":{"label":label}});
        if let Some(a) = agent {
            body["agent"] = json!(a);
        }
        t.apply(body)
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
fn sql_modify_object_drops_retired_properties_after_schema_upgrade() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R9
    let t = setup();
    let (code, set_ans) = t.apply(json!({
        "action_type": "set_hold",
        "request_id": "hold-r117",
        "agent": "lead",
        "parameters": {"task": task_id(), "effect": "merge", "until": "done"}
    }));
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
    t.install(&serde_json::to_vec(&v2).unwrap());
    // Modifying the pre-existing `hold` (which stored `task` under v1) succeeds and drops `task`.
    let (code, lift_ans) = t.apply(json!({
        "action_type": "lift_hold",
        "request_id": "lift-r117",
        "agent": "lead",
        "parameters": {"hold": hold_id}
    }));
    assert_eq!(code, 0, "{lift_ans}");
    assert_eq!(lift_ans["result"]["outcome"], "applied");
    let (code, got) = t.call(&["get"], &json!({"id": hold_id}));
    assert_eq!(code, 0, "{got}");
    let fields = &got["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["fields"];
    assert_eq!(fields["status"]["value"], "lifted");
    assert!(fields.get("task").is_none());
}

// ---- The second core's own rules ----

/// The entries of a directory, by name.
fn listing(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn sql_store_is_taken_by_action_validate_and_apply() {
    // spec: specs/ont/action-sql.md#R1
    // spec: specs/ont/action-sql.md#R2
    // spec: specs/ont/action-sql.md#R12
    let out = ont::run(&["help".to_string()], &b""[..], 0, 0);
    assert_eq!(out.code, 0, "{}", out.stdout);
    let help: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let options = |name: &str| {
        help["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["command"] == name)
            .unwrap()["options"]
            .clone()
    };
    assert_eq!(
        options("action validate"),
        json!(["--client", "--sql-store", "--door-assertion-fd"])
    );
    assert_eq!(
        options("action apply"),
        json!(["--client", "--sql-store", "--door-assertion-fd"])
    );
    assert_eq!(
        options("action list"),
        json!(["--client", "--door-assertion-fd", "--full"])
    );
    assert_eq!(options("mcp"), json!(["--client", "--sql-store"]));
    let t = setup();
    // `action list` does not take it.
    let out = t.outcome(true, &["action", "list"], b"{}");
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(
        (out.code, v["code"].as_str()),
        (2, Some("invalid_argument"))
    );
    assert!(out.stdout.contains("--sql-store"), "{}", out.stdout);
    // With `--store` it stays refused.
    let args: Vec<String> = [
        "--store",
        t.store().to_str().unwrap(),
        "--sql-store",
        t.dir().to_str().unwrap(),
        "action",
        "apply",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let out = ont::run(&args, &b"{}"[..], 0, 0);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(
        (out.code, v["code"].as_str()),
        (2, Some("invalid_argument"))
    );
    assert!(out.stdout.contains("--sql-store"), "{}", out.stdout);
    // Capture is removed; a capture.on sentinel creates no capture.jsonl.
    for dir in [t.store(), t.dir()] {
        std::fs::write(dir.join("capture.on"), b"").unwrap();
    }
    let tag = json!({"action_type":"create_tag","parameters":{"label":"sql"},"request_id":"cap-1"});
    let refused = json!({"action_type":"create_tag","parameters":{"label":5}});
    for (args, body, code) in [
        (["action", "validate"], &tag, 0),
        (["action", "apply"], &tag, 0),
        (["action", "apply"], &refused, 2),
    ] {
        let out = t.outcome(true, &args, &serde_json::to_vec(body).unwrap());
        assert_eq!(out.code, code, "{}{}", out.stdout, out.stderr);
    }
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
    assert_eq!(t.applied(), 1);
    let out = t.outcome(
        false,
        &["action", "apply"],
        &serde_json::to_vec(&tag).unwrap(),
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(!t.store().join("capture.jsonl").exists());
}

#[test]
fn refusal_rows_are_written_in_the_domain_file() {
    // spec: specs/ont/action-sql.md#R10
    // spec: specs/ont/action-sql.md#R11
    let t = setup();
    let log_refused = || {
        let out = t.outcome(
            true,
            &["log"],
            br#"{"outcome":"refused","parameters":true}"#,
        );
        assert_eq!(out.code, 0, "{}", out.stdout);
        let mut v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
        v["result"].take()
    };
    assert_eq!(log_refused()["rows"], json!([]));
    let hold = |rid: &str| {
        json!({"action_type":"set_hold","agent":"ag","request_id":rid,
            "parameters":{"until":"later","effect":"merge","task":task_id()}})
    };
    let (code, ans) = t.apply(hold("r-1"));
    assert_eq!(code, 0, "{ans}");
    // A refusal is recorded in action_log and readable via `ont log` with `outcome:"refused"`.
    let (code, ans) = t.apply(hold("r-2"));
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("submission_criteria"))
    );
    let rows = t.rows("work");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows[0]["elapsed_ms"].is_u64(),
        "applied row must record elapsed_ms: {rows:?}"
    );
    let expected_actor_val = expected_actor("cli", Some("ag"), None, None);
    let expected_params = json!({"effect":"merge","task":task_id(),"until":"later"});
    assert_eq!(
        rows[1],
        json!({
            "seq": 2, "action_id": null, "action_type": "set_hold",
            "domain": "work", "schema_domain": "work", "schema_version": 1,
            "actor": expected_actor_val, "submitted_at": NOW,
            "parameters": expected_params, "basis": [], "edits": [],
            "outcome": "refused", "code": "submission_criteria",
            "failed": ["duplicate_active_hold"], "request_id": "r-2",
            "elapsed_ms": null, "functions": []
        })
    );
    let logged = log_refused();
    assert_eq!(logged["rows"].as_array().unwrap().len(), 1, "{logged}");
    assert_eq!(logged["rows"][0]["action_type"], "set_hold");
    assert_eq!(logged["rows"][0]["code"], "submission_criteria");
    assert_eq!(
        logged["rows"][0]["failed"],
        json!(["duplicate_active_hold"])
    );
    assert_eq!(logged["rows"][0]["actor"], expected_actor_val);
    assert_eq!(logged["rows"][0]["parameters"], expected_params);
    // A recorded code other than submission_criteria has no `failed`.
    let (code, ans) =
        t.apply(json!({"action_type":"record_note","parameters":{"title":42,"task":task_id()}}));
    assert_eq!((code, ans["code"].as_str()), (2, Some("invalid_parameter")));
    let last = t.rows("work").pop().unwrap();
    assert_eq!(
        (&last["code"], &last["failed"], &last["request_id"]),
        (&json!("invalid_parameter"), &Value::Null, &Value::Null)
    );
    assert_eq!(
        last["basis"],
        json!({"field":"/parameters/title","parameter":"title"})
    );
    // The codes of action.md R94, a replay and validate write none.
    let before = t.rows("work").len();
    let none = [
        json!({"action_type":"no_such","parameters":{}}),
        json!({"action_type":"create_tag","agent":"bad agent!","parameters":{"label":"x"}}),
        json!({"action_type":"create_tag","request_id":"bad id!","parameters":{"label":"x"}}),
        hold("r-1"),
    ];
    for body in none {
        let (code, ans) = t.apply(body.clone());
        assert!(
            code == 2 || ans["result"]["outcome"] == "already_applied",
            "{ans}"
        );
    }
    let (code, ans) = t.validate(hold("r-3"));
    assert_eq!((code, &ans["result"]["valid"]), (0, &json!(false)));
    assert_eq!(t.rows("work").len(), before);
    // Each file counts its seq alone; log lists both refused rows newest-first.
    let seqs: Vec<i64> = t
        .rows("work")
        .iter()
        .map(|r| r["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
    let logged = log_refused();
    assert_eq!(logged["rows"].as_array().unwrap().len(), 2, "{logged}");
    assert_eq!(logged["rows"][0]["code"], "invalid_parameter");
    assert_eq!(logged["rows"][0]["field"], "/parameters/title");
    assert_eq!(logged["rows"][0]["parameter"], "title");
    assert_eq!(logged["rows"][1]["code"], "submission_criteria");
    assert!(logged["rows"][1].get("field").is_none());
    assert!(logged["rows"][1].get("parameter").is_none());
    assert!(!t.dir().join("refusals.jsonl").exists());
}

/// A second domain `desk` with one type `memo`.
fn desk_schema() -> Vec<u8> {
    serde_json::to_vec(&json!({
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
    .unwrap()
}

#[test]
fn request_id_and_action_count_span_every_domain_file() {
    // spec: specs/ont/action-sql.md#R5
    // spec: specs/ont/action-sql.md#R6
    let t = setup();
    t.install(&desk_schema());
    let tag = |label: &str, rid: Option<&str>| {
        let mut b = json!({"action_type":"create_tag","parameters":{"label":label}});
        if let Some(r) = rid {
            b["request_id"] = json!(r);
        }
        b
    };
    let memo = |text: &str, rid: Option<&str>| {
        let mut b = json!({"action_type":"write_memo","parameters":{"text":text}});
        if let Some(r) = rid {
            b["request_id"] = json!(r);
        }
        b
    };
    // A request id of work reused in desk is request_id_reused.
    let (code, ans) = t.apply(tag("a", Some("rid-1")));
    assert_eq!(code, 0, "{ans}");
    let (code, ans) = t.apply(memo("m", Some("rid-1")));
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("request_id_reused")),
        "{ans}"
    );
    // The action ids, allocated from the count of every file, are the
    // present core's (compared by `apply` and `validate`).
    let (code, v) = t.validate(memo("m", None));
    assert_eq!(code, 0, "{v}");
    let (code, m) = t.apply(memo("m", None));
    assert_eq!(code, 0, "{m}");
    assert_eq!(v["result"]["edits"], m["result"]["edits"]);
    let (code, ans) = t.apply(tag("b", None));
    assert_eq!(code, 0, "{ans}");
    // The same memo again is another action: the count went up in work.
    let (code, m2) = t.apply(memo("m", None));
    assert_eq!(code, 0, "{m2}");
    assert_ne!(m2["result"]["action_id"], m["result"]["action_id"]);
    // A request id of desk replays in desk and is reused in work.
    let (code, first) = t.apply(memo("n", Some("rid-2")));
    assert_eq!(code, 0, "{first}");
    let (code, again) = t.apply(memo("n", Some("rid-2")));
    assert_eq!(code, 0, "{again}");
    assert_eq!(again["result"]["outcome"], "already_applied");
    assert_eq!(again["result"]["edits"], first["result"]["edits"]);
    let (code, ans) = t.apply(tag("n", Some("rid-2")));
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("request_id_reused")),
        "{ans}"
    );
    let applied = |domain: &str| {
        t.count(
            domain,
            "SELECT COUNT(*) FROM action_log WHERE outcome=?1",
            "applied",
        )
    };
    assert_eq!((applied("work"), applied("desk")), (2, 3));
}

#[test]
fn other_domain_heads_are_read_in_one_snapshot() {
    // spec: specs/ont/action-sql.md#R4
    // spec: specs/ont/action-sql.md#R7
    let t = setup();
    t.install(&desk_schema());
    // A memo of desk expecting a revision of work's task1: the head is read
    // in a snapshot of work's file, alike on both cores.
    let memo = |text: &str, revision: &str| {
        json!({"action_type":"write_memo","parameters":{"text":text},
            "expected":[{"id":task_id(),"revision":revision}]})
    };
    let (code, ans) = t.validate(memo("v", "r1"));
    assert_eq!((code, &ans["result"]["valid"]), (0, &json!(true)), "{ans}");
    let (code, ans) = t.apply(memo("a", "r1"));
    assert_eq!(code, 0, "{ans}");
    let (code, ans) = t.apply(memo("b", "stale"));
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("revision_conflict")),
        "{ans}"
    );
    // While a write holds work's file with task1's next revision, an apply
    // of desk reads work's committed head in its snapshot: it is not
    // blocked and does not see the held revision.
    let ctx = Context::new(t.root.join("no-store").join("store.sqlite"), NOW);
    let sql_apply = |body: Value| -> Result<Value, String> {
        let req: ont::action::ApplyActionRequest = serde_json::from_value(body).unwrap();
        match lib_value(ont::action::apply_action_sql(&ctx, &req, &t.dir())) {
            Ok(v) => Ok(v["result"].clone()),
            Err(e) => Err(e["code"].as_str().unwrap().to_string()),
        }
    };
    let mut next = task_observation();
    next.revision = "r2".into();
    next.change = Change::Update;
    next.supersedes = Some("r1".into());
    next.fields
        .insert("checkpoint_line".into(), Knowledge::Value(json!("next")));
    let mut held = ont_sql::Store::open(&t.dir()).unwrap();
    held.write("work", |w| {
        w.append(&ont_sql::Edit {
            object_type: "task".into(),
            key: "task1".into(),
            scope: work_scope(),
            observation: next.clone(),
            ingested_at: NOW,
        })?;
        assert_eq!(sql_apply(memo("c", "r1")).unwrap()["outcome"], "applied");
        assert_eq!(sql_apply(memo("d", "r2")).unwrap_err(), "revision_conflict");
        Ok(())
    })
    .unwrap();
    // After the commit the next revision is read.
    assert_eq!(sql_apply(memo("e", "r2")).unwrap()["outcome"], "applied");
    assert_eq!(sql_apply(memo("f", "r1")).unwrap_err(), "revision_conflict");
}

#[test]
fn linked_criterion_reads_old_version_heads_alike() {
    // spec: specs/ont/action-sql.md#R7
    // spec: specs/ont/action-sql.md#R9
    let fixture: Value = serde_json::from_slice(FIXTURE).unwrap();
    // The fixture at `version` with hold.task of type `ty`, without the link
    // hold_task and the action types naming hold, nor their grant entries.
    let old = |version: u64, ty: Value| {
        let mut s = fixture.clone();
        s["version"] = json!(version);
        s["object_types"]["hold"]["properties"]["task"]["type"] = ty;
        s["link_types"].as_object_mut().unwrap().remove("hold_task");
        let gone = ["set_hold", "lift_hold", "check_note_label_any"];
        for name in gone {
            s["action_types"].as_object_mut().unwrap().remove(name);
        }
        for g in s["grants"].as_array_mut().unwrap() {
            g["actions"]
                .as_array_mut()
                .unwrap()
                .retain(|a| !gone.iter().any(|n| a == n));
        }
        serde_json::to_vec(&s).unwrap()
    };
    let t = Pair::new();
    for (version, ty, task) in [
        (1, json!("string"), json!("task1")),
        (2, json!("integer"), json!(7)),
        (3, json!({"struct":{"x":"string"}}), json!({"x":"y"})),
    ] {
        t.install(&old(version, ty));
        if version == 1 {
            t.append_task();
        }
        g4_append_hold(&t, &format!("h{version}"), task, false);
    }
    let mut v4 = fixture.clone();
    v4["version"] = json!(4);
    t.install(&serde_json::to_vec(&v4).unwrap());
    let body = json!({"action_type":"set_hold","parameters":{"task":task_id(),"effect":"merge","until":"later"}});
    for (code, ans) in [t.validate(body.clone()), t.apply(body)] {
        assert!(code == 0 || code == 2, "{ans}");
        assert!(!ans.to_string().contains("store_failure"), "{ans}");
    }
}

/// The candidates a scalar or pattern parameter is tried with, in order.
fn candidates() -> Vec<Value> {
    vec![
        json!("fixture"),
        json!(1),
        json!(true),
        json!("1"),
        json!("2026-01-01"),
        json!("2026-01-01T00:00:00Z"),
        json!("0".repeat(64)),
        json!("0".repeat(40)),
        json!("/fixture"),
    ]
}
/// A value of a declared parameter type (`action-sql.md` R9's test).
fn sample(schema: &Schema, ty: &PropertyType) -> Value {
    match ty {
        PropertyType::Ref(r) => {
            json!({"object_type":r.target,"namespace":schema.namespace,"native_key":"fixture"})
        }
        PropertyType::Array(a) => json!([sample(schema, &a.array)]),
        PropertyType::Struct(s) => Value::Object(
            s.struct_
                .iter()
                .map(|(name, ty)| (name.clone(), sample(schema, ty)))
                .collect(),
        ),
        PropertyType::ValueType(v)
            if schema
                .value_types
                .get(&v.value_type)
                .and_then(|d| d.enum_values.as_ref())
                .is_some_and(|e| !e.is_empty()) =>
        {
            schema.value_types[&v.value_type]
                .enum_values
                .as_ref()
                .unwrap()[0]
                .clone()
        }
        _ => candidates()
            .into_iter()
            .find(|c| schema.validate_value(ty, c).is_ok())
            .unwrap_or_else(|| json!("fixture")),
    }
}

#[test]
fn work_schema_action_types_validate_alike_on_both_cores() {
    // spec: specs/ont/action-sql.md#R9
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
    let bytes = std::fs::read(&path).unwrap();
    let schema = Schema::parse(&bytes).unwrap();
    let t = Pair::new();
    t.install(&bytes);
    let roles: BTreeSet<&String> = schema
        .grants
        .iter()
        .filter_map(|g| g.role.as_ref())
        .collect();
    t.roles(&json!({"principals":{format!("uid:{}", kernel_uid()):roles}}).to_string());
    let bodies: Vec<Value> = schema
        .action_types
        .iter()
        .map(|(name, at)| {
            let parameters: serde_json::Map<String, Value> = at
                .parameters
                .iter()
                .filter(|(_, p)| p.required)
                .map(|(p, def)| (p.clone(), sample(&schema, &def.ty)))
                .collect();
            let mut body = json!({"action_type":name,"parameters":parameters});
            let role = schema
                .grants
                .iter()
                .find(|g| g.role.is_some() && g.actions.contains(name))
                .and_then(|g| g.role.clone());
            if let Some(role) = role {
                body["role"] = json!(role);
            }
            body
        })
        .collect();
    assert!(!bodies.is_empty());
    let mut applies = 0;
    for body in &bodies {
        let (code, ans) = t.validate(body.clone());
        assert!(code == 0 || code == 2, "{body} {ans}");
        if code == 0 && ans["result"]["valid"] == true {
            let (code, ans) = t.apply(body.clone());
            assert!(code == 0 || code == 2, "{body} {ans}");
            if code == 0 {
                applies += 1;
            }
        }
    }
    for body in &bodies {
        let (code, ans) = t.validate(body.clone());
        assert!(code == 0 || code == 2, "{body} {ans}");
    }
    assert!(applies >= 1, "no action type applied");
}

#[test]
fn validate_opens_read_only_and_records_refusal_when_writable() {
    // spec: specs/ont/action-sql.md#R28
    let t = Pair::new();
    t.install(FIXTURE);
    // Outside a read-only sandbox, a refused action validate still records its
    // refused row in the domain's action_log by opening only that domain RW.
    let (code, ans) = t.validate(json!({
        "action_type": "create_tag",
        "parameters": {},
        "request_id": "val-ro-1"
    }));
    assert_eq!(code, 2, "{ans}");
    assert_eq!(ans["code"], "invalid_parameter", "{ans}");
    let conn = Connection::open_with_flags(
        t.dir().join("work.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM action_log WHERE outcome='refused' AND request_id='val-ro-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn action_options_categories_fn_failure_and_validate_parity() {
    // spec: specs/ont/action-sql.md#R29
    // spec: specs/ont/action-sql.md#R30
    // spec: specs/ont/action-sql.md#R31
    let schema = json!({
        "format": "ontology-schema/v1",
        "domain": "work",
        "version": 1,
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "scope_keys": [],
        "interfaces": {
            "labeled": {
                "properties": {
                    "state": {"type": "string", "required": true},
                    "label": {"type": "string", "required": true}
                }
            }
        },
        "object_types": {
            "item": {
                "description": "An item.",
                "owner": "ontology",
                "implements": ["labeled"],
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "state": {"type": "string", "required": true},
                    "label": {"type": "string", "required": true},
                    "opt_prop": {"type": "string", "required": false},
                    "opt_ref": {"type": {"ref": "other"}, "required": false}
                }
            },
            "other": {
                "description": "Another type.",
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "label": {"type": "string", "required": true}
                }
            },
            "keyed": {
                "description": "Pointer-keyed type.",
                "owner": "ontology",
                "primary_key": {"from": "/native_key"},
                "properties": {
                    "label": {"type": "string", "required": true}
                }
            },
            "iface_note": {
                "description": "Note referencing an interface.",
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "target": {"type": {"ref": "labeled"}, "required": true},
                    "note": {"type": "string", "required": true}
                }
            }
        },
        "functions": {
            "fn_ok": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT 1",
                "answer_bytes": 64
            },
            "fn_bad": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT 'not-an-int'",
                "answer_bytes": 64
            }
        },
        "action_types": {
            "ready_clean": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "must_be_open", "message": "Item must be open.", "all": [{"eq": ["$item.state", "open"]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "updated"}}]
            },
            "blocked_first": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "first_fail", "message": "First failure.", "all": [{"eq": ["$item.state", "closed"]}]},
                    {"code": "second_fail", "message": "Second failure.", "all": [{"eq": ["$item.label", "other"]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "x"}}]
            },
            "needs_other": {
                "parameters": {
                    "item": {"type": {"ref": "item"}, "required": true},
                    "reason": {"type": "string", "required": true}
                },
                "submission_criteria": [
                    {"code": "must_be_open", "message": "Item must be open.", "all": [{"eq": ["$item.state", "open"]}]},
                    {"code": "reason_set", "message": "Reason required.", "none": [{"eq": ["$reason", ""]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "$reason"}}]
            },
            "ambiguous_pair": {
                "parameters": {
                    "a": {"type": {"ref": "item"}, "required": true},
                    "b": {"type": {"ref": "item"}, "required": true}
                },
                "rules": [{"modify_object": "item", "target": "$a", "set": {"label": "x"}}]
            },
            "fn_ok_action": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "fn_check", "message": "Function must return 1.", "all": [{"eq": [{"fn": "fn_ok", "args": {}}, 1]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "ok"}}]
            },
            "fn_fail_action": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "fn_broken", "message": "Function broken.", "all": [{"eq": [{"fn": "fn_bad", "args": {}}, 1]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "ok"}}]
            },
            "missing_prop_action": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "opt_needed", "message": "Needs optional prop.", "all": [{"eq": ["$item.opt_prop", "yes"]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "ok"}}]
            },
            "stale_rule_action": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "rules": [{"modify_object": "item", "set": {"label": "$item.label"}}]
            },
            "stale_set_ref_missing": {
                "parameters": {
                    "item": {"type": {"ref": "item"}, "required": true},
                    "reason": {"type": "string", "required": true}
                },
                "rules": [{"set_reference": {"object_type": "item", "property": "opt_ref", "value": "$item.opt_ref"}}]
            },
            "stale_and_fail": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "must_be_closed", "message": "Must be closed.", "all": [{"eq": ["$item.state", "closed"]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "$item.label"}}]
            },
            "stale_and_refuse_and_fail": {
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "must_be_closed", "message": "Must be closed.", "all": [{"eq": ["$item.state", "closed"]}]},
                    {"code": "fn_broken", "message": "Function broken.", "all": [{"eq": [{"fn": "fn_bad", "args": {}}, 1]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "$item.label"}}]
            },
            "other_only_action": {
                "parameters": {"other": {"type": {"ref": "other"}, "required": true}},
                "rules": [{"modify_object": "other", "set": {"label": "x"}}]
            },
            "opt_param_crit_action": {
                "parameters": {
                    "item": {"type": {"ref": "item"}, "required": true},
                    "opt_note": {"type": "string", "required": false}
                },
                "submission_criteria": [
                    {"code": "opt_param_check", "message": "Optional param check.", "all": [{"eq": ["$opt_note", "ok"]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "ok"}}]
            },
            "iface_ready_action": {
                "parameters": {"target": {"type": {"ref": "labeled"}, "required": true}},
                "rules": [{"create_object": "iface_note", "set": {"target": "$target", "note": "iface"}}]
            },
            "create_existing_key": {
                "parameters": {"keyed": {"type": {"ref": "keyed"}, "required": true}},
                "rules": [{"create_object": "keyed", "set": {"label": "dup"}}]
            },
            "create_skippable_set": {
                "parameters": {
                    "keyed": {"type": {"ref": "keyed"}, "required": true},
                    "label": {"type": "string", "required": true}
                },
                "rules": [{"create_object": "keyed", "set": {"label": "$label"}}]
            },
            "opt_ref_only": {
                "parameters": {
                    "other": {"type": {"ref": "other"}, "required": true},
                    "opt_item": {"type": {"ref": "item"}, "required": false}
                },
                "rules": [{"modify_object": "other", "set": {"label": "x"}}]
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": ["item", "other", "keyed", "iface_note"],
            "derive": [],
            "actions": [
                "ready_clean", "blocked_first", "needs_other", "ambiguous_pair",
                "fn_ok_action", "fn_fail_action", "missing_prop_action", "stale_rule_action",
                "stale_set_ref_missing", "stale_and_fail", "stale_and_refuse_and_fail",
                "other_only_action", "opt_param_crit_action", "iface_ready_action",
                "create_existing_key", "create_skippable_set", "opt_ref_only"
            ],
            "functions": ["fn_ok", "fn_bad"]
        }]
    });
    let t = Pair::new();
    let bytes = serde_json::to_vec(&schema).unwrap();
    ont_sql::Store::open(&t.dir())
        .unwrap()
        .install_schema(
            &bytes,
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    let put_item = |key: &str, state: &str, fresh_until: u64| {
        let mut obs = task_observation();
        obs.fresh_until = fresh_until;
        obs.fields = BTreeMap::from([
            ("state".into(), Knowledge::Value(json!(state))),
            ("label".into(), Knowledge::Value(json!("demo"))),
        ]);
        ont_sql::Store::open(&t.dir())
            .unwrap()
            .write("work", |w| {
                w.append(&ont_sql::Edit {
                    object_type: "item".into(),
                    key: key.into(),
                    scope: work_scope(),
                    observation: obs,
                    ingested_at: 10,
                })
                .map(|_| ())
            })
            .unwrap();
    };
    put_item("open1", "open", 2000);
    put_item("stale1", "open", 500);

    let item_id = id_json("item", "open1");
    let req = serde_json::to_vec(&json!({"id": item_id})).unwrap();
    let out = t.outcome(true, &["action", "options"], &req);
    assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    let ans: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    let ready = ans["result"]["ready"].as_array().unwrap();
    let blocked = ans["result"]["blocked"].as_array().unwrap();
    let ambiguous = ans["result"]["ambiguous"].as_array().unwrap();

    let find = |list: &[Value], name: &str| {
        list.iter()
            .find(|e| e["action_type"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("missing {name} in {ans}"))
    };
    assert_eq!(find(ready, "ready_clean")["missing"], json!([]));
    assert_eq!(find(ready, "ready_clean")["undecided"], json!([]));
    assert_eq!(find(ready, "fn_ok_action")["undecided"], json!([]));
    // R31: a refusing p-only criterion goes to blocked, never undecided.
    assert_eq!(
        find(blocked, "fn_fail_action")["code"],
        "function_answer_invalid"
    );
    // R31: missing_prop_action refuses criterion_not_evaluable.
    assert_eq!(
        find(blocked, "missing_prop_action")["code"],
        "criterion_not_evaluable"
    );
    // R30: naming an action with no required ref admitting the type gives invalid_parameter
    // in blocked and names any optional admitting parameter.
    let no_req = t.outcome(
        true,
        &["action", "options"],
        &serde_json::to_vec(&json!({"id": item_id, "action_type": "other_only_action"})).unwrap(),
    );
    assert_eq!(no_req.code, 0, "{}", no_req.stdout);
    let no_req_ans: Value = serde_json::from_str(no_req.stdout.trim()).unwrap();
    assert_eq!(
        no_req_ans["result"]["blocked"][0]["code"], "invalid_parameter",
        "{no_req_ans}"
    );
    let opt_only = t.outcome(
        true,
        &["action", "options"],
        &serde_json::to_vec(&json!({"id": item_id, "action_type": "opt_ref_only"})).unwrap(),
    );
    assert_eq!(opt_only.code, 0, "{}", opt_only.stdout);
    let opt_only_ans: Value = serde_json::from_str(opt_only.stdout.trim()).unwrap();
    assert_eq!(
        opt_only_ans["result"]["blocked"][0]["code"], "invalid_parameter",
        "{opt_only_ans}"
    );
    assert!(
        opt_only_ans["result"]["blocked"][0]["message"]
            .as_str()
            .unwrap()
            .contains("opt_item"),
        "{opt_only_ans}"
    );
    // Failed criterion is valid:false (no refusal) in action validate, while
    // action options puts the first failing criterion's code and message in blocked.
    let bf_val = t.outcome(
        true,
        &["action", "validate"],
        &serde_json::to_vec(
            &json!({"action_type": "blocked_first", "parameters": {"item": item_id}}),
        )
        .unwrap(),
    );
    assert_eq!(bf_val.code, 0, "{}", bf_val.stdout);
    let bf_ans: Value = serde_json::from_str(bf_val.stdout.trim()).unwrap();
    assert_eq!(bf_ans["result"]["valid"], false, "{bf_ans}");
    assert_eq!(bf_ans["result"]["criteria"][0]["code"], "first_fail");
    assert_eq!(bf_ans["result"]["criteria"][0]["passed"], false);
    assert_eq!(
        find(ready, "needs_other")["missing"],
        json!([{"name": "reason", "type": "string"}])
    );
    assert_eq!(
        find(ready, "needs_other")["undecided"],
        json!(["reason_set"])
    );
    assert_eq!(find(ready, "opt_param_crit_action")["missing"], json!([]));
    assert_eq!(
        find(ready, "opt_param_crit_action")["undecided"],
        json!(["opt_param_check"])
    );
    assert_eq!(find(ready, "iface_ready_action")["missing"], json!([]));
    assert_eq!(find(ready, "iface_ready_action")["undecided"], json!([]));
    assert!(
        !ready
            .iter()
            .chain(blocked.iter())
            .chain(ambiguous.iter())
            .any(|e| e["action_type"] == "other_only_action"),
        "{ans}"
    );
    assert_eq!(find(blocked, "blocked_first")["code"], "first_fail");
    assert_eq!(find(blocked, "blocked_first")["message"], "First failure.");
    assert_eq!(
        find(ambiguous, "ambiguous_pair")["parameters"],
        json!(["a", "b"])
    );

    // Every action in ready with nothing missing and nothing undecided validates valid: true.
    for entry in ready {
        if entry["missing"].as_array().unwrap().is_empty()
            && entry["undecided"].as_array().unwrap().is_empty()
        {
            let name = entry["action_type"].as_str().unwrap();
            let param = entry["parameter"].as_str().unwrap();
            let vbody = json!({"action_type": name, "parameters": {param: item_id}});
            let vout = t.outcome(
                true,
                &["action", "validate"],
                &serde_json::to_vec(&vbody).unwrap(),
            );
            assert_eq!(vout.code, 0, "{name}: {}", vout.stdout);
            let vans: Value = serde_json::from_str(vout.stdout.trim()).unwrap();
            assert_eq!(vans["result"]["valid"], true, "{name}: {vans}");
        }
    }

    // R31: stale value in set, set_reference (with non-empty missing), and order:
    // (1) refusal > (2) rule_value_stale > (3) first failing criterion.
    let stale_req = serde_json::to_vec(&json!({"id": id_json("item", "stale1")})).unwrap();
    let sout = t.outcome(true, &["action", "options"], &stale_req);
    assert_eq!(sout.code, 0, "{}", sout.stdout);
    let sans: Value = serde_json::from_str(sout.stdout.trim()).unwrap();
    let sblocked = sans["result"]["blocked"].as_array().unwrap();
    assert_eq!(
        find(sblocked, "stale_rule_action")["code"],
        "rule_value_stale"
    );
    assert_eq!(
        find(sblocked, "stale_set_ref_missing")["code"],
        "rule_value_stale"
    );
    assert_eq!(find(sblocked, "stale_and_fail")["code"], "rule_value_stale");
    assert_eq!(
        find(sblocked, "stale_and_refuse_and_fail")["code"],
        "function_answer_invalid"
    );
    // R31: message fallback yields a non-empty message (hint/rule/code when message absent).
    let mp = find(blocked, "missing_prop_action");
    assert!(
        mp["message"].as_str().is_some_and(|m| !m.is_empty()),
        "{mp}"
    );

    // R29: store selection (--store DIR, both flags, legacy default, symlink, non-directory).
    let body = serde_json::to_vec(&json!({"op": "action_options", "id": item_id})).unwrap();
    let run = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        ont::run(&args, body.as_slice(), 0, 0)
    };
    let dir_s = t.dir().display().to_string();
    let now_s = NOW.to_string();
    let via_store = run(&["--store", &dir_s, "--now", &now_s, "action", "options"]);
    assert_eq!(
        via_store.code, 0,
        "{}{}",
        via_store.stdout, via_store.stderr
    );
    let both = run(&[
        "--store",
        &dir_s,
        "--sql-store",
        &dir_s,
        "action",
        "options",
    ]);
    assert_eq!(both.code, 2, "{}", both.stdout);
    assert_eq!(
        serde_json::from_str::<Value>(both.stdout.trim()).unwrap()["field"],
        "--sql-store"
    );
    let legacy = run(&["--store", ont::LEGACY_DEFAULT_STORE, "action", "options"]);
    assert_eq!(legacy.code, 2, "{}", legacy.stdout);
    let legacy_v: Value = serde_json::from_str(legacy.stdout.trim()).unwrap();
    assert_eq!(
        (legacy_v["code"].as_str(), legacy_v["field"].as_str()),
        (Some("store_format_old"), Some("--store")),
        "{legacy_v}"
    );
    let link = t.root.join("link");
    std::os::unix::fs::symlink(t.dir(), &link).unwrap();
    let file = t.root.join("plain");
    std::fs::write(&file, b"x").unwrap();
    let (link_s, file_s) = (link.display().to_string(), file.display().to_string());
    for (flag, path, expected) in [
        ("--store", link_s.as_str(), "store_path_is_symlink"),
        ("--sql-store", link_s.as_str(), "store_path_is_symlink"),
        ("--store", file_s.as_str(), "store_not_found"),
        ("--sql-store", file_s.as_str(), "store_not_found"),
    ] {
        let out = run(&[flag, path, "action", "options"]);
        assert_eq!(out.code, 2, "{flag} {path}: {}", out.stdout);
        let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
        assert_eq!(v["code"], expected, "{flag} {path}: {v}");
    }

    // Writes nothing: no action_log row, no fn_calls row, no busy.jsonl file.
    let conn = Connection::open_with_flags(
        t.dir().join("work.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let stale_only_check: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM action_log WHERE action_type='stale_rule_action'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stale_only_check, 0);
    let fn_calls: i64 = conn
        .query_row("SELECT COUNT(*) FROM fn_calls", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fn_calls, 0);
    let opts_logs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM action_log WHERE action_type='fn_fail_action'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(opts_logs, 0);
    assert!(!t.dir().join("busy.jsonl").exists());

    // Creating an object whose pointer key already exists is blocked, not ready.
    let mut kobs = task_observation();
    kobs.fields = BTreeMap::from([("label".into(), Knowledge::Value(json!("existing")))]);
    ont_sql::Store::open(&t.dir())
        .unwrap()
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: "keyed".into(),
                key: "k1".into(),
                scope: work_scope(),
                observation: kobs,
                ingested_at: 10,
            })
            .map(|_| ())
        })
        .unwrap();
    let kout = t.outcome(
        true,
        &["action", "options"],
        &serde_json::to_vec(&json!({"id": id_json("keyed", "k1")})).unwrap(),
    );
    assert_eq!(kout.code, 0, "{}", kout.stdout);
    let kans: Value = serde_json::from_str(kout.stdout.trim()).unwrap();
    assert_eq!(
        find(
            kans["result"]["blocked"].as_array().unwrap(),
            "create_existing_key"
        )["code"],
        "revision_conflict"
    );
    // R31: create_object keyed by p on a live object is NOT revision_conflict
    // when all set values can be skipped.
    assert!(
        kans["result"]["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action_type"] == "create_skippable_set"),
        "{kans}"
    );

    // Undeclared action_type refuses unknown_action at /action_type.
    let uout = t.outcome(
        true,
        &["action", "options"],
        &serde_json::to_vec(&json!({"id": item_id, "action_type": "no_such_action"})).unwrap(),
    );
    assert_eq!(uout.code, 2, "{}", uout.stdout);
    let uans: Value = serde_json::from_str(uout.stdout.trim()).unwrap();
    assert_eq!(uans["code"], "unknown_action", "{uans}");
    assert_eq!(uans["field"], "/action_type", "{uans}");

    // Missing and invalid ids return the refusal ont get gives.
    for bad_id in [
        id_json("item", "absent"),
        json!({"object_type":"item","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":""}),
    ] {
        let body = serde_json::to_vec(&json!({"id": bad_id})).unwrap();
        let g = t.outcome(true, &["get"], &body);
        let o = t.outcome(true, &["action", "options"], &body);
        assert_eq!(g.code, o.code, "{bad_id}");
        let gv: Value = serde_json::from_str(g.stdout.trim()).unwrap();
        let ov: Value = serde_json::from_str(o.stdout.trim()).unwrap();
        assert_eq!(gv["code"], ov["code"], "{bad_id}");
        assert_eq!(gv["field"], ov["field"], "{bad_id}");
        assert_eq!(gv["rule"], ov["rule"], "{bad_id}");
    }

    // R31 + action.md R118: delete_object followed by modify_object is refused
    // at schema install (rule_after_delete), so plant it as pre-existing
    // installed bytes (as rule_order.rs does) and verify action options blocks
    // it with rule_reference_unavailable.
    {
        use sha2::{Digest, Sha256};
        let mut legacy = schema.clone();
        legacy["action_types"]["delete_then_modify"] = json!({
            "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
            "rules": [
                {"delete_object": "item"},
                {"modify_object": "item", "set": {"label": "after"}}
            ]
        });
        legacy["grants"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(json!("delete_then_modify"));
        let legacy_bytes = serde_json::to_vec(&legacy).unwrap();
        assert!(
            ont_core::schema::Schema::check_installed_bytes(&legacy_bytes, &BTreeSet::new())
                .is_ok(),
            "installed bytes exempt rule_after_delete"
        );
        let t2 = Pair::new();
        ont_sql::Store::open(&t2.dir())
            .unwrap()
            .install_schema(
                &bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        let mut obs = task_observation();
        obs.fields = BTreeMap::from([
            ("state".into(), Knowledge::Value(json!("open"))),
            ("label".into(), Knowledge::Value(json!("demo"))),
        ]);
        ont_sql::Store::open(&t2.dir())
            .unwrap()
            .write("work", |w| {
                w.append(&ont_sql::Edit {
                    object_type: "item".into(),
                    key: "open1".into(),
                    scope: work_scope(),
                    observation: obs,
                    ingested_at: 10,
                })
                .map(|_| ())
            })
            .unwrap();
        let sha = format!("{:x}", Sha256::digest(&legacy_bytes));
        let db = Connection::open(t2.dir().join("work.sqlite")).unwrap();
        db.execute(
            "UPDATE schema_installs SET bytes=?1,sha256=?2",
            rusqlite::params![legacy_bytes, sha],
        )
        .unwrap();
        drop(db);
        let out = t2.outcome(
            true,
            &["action", "options"],
            &serde_json::to_vec(&json!({"id": item_id, "action_type": "delete_then_modify"}))
                .unwrap(),
        );
        assert_eq!(out.code, 0, "{}", out.stdout);
        let ans: Value = serde_json::from_str(out.stdout.trim()).unwrap();
        assert_eq!(
            ans["result"]["blocked"][0]["code"], "rule_reference_unavailable",
            "{ans}"
        );
    }
}

#[test]
fn action_options_truncates_over_6000_bytes_and_names_action_type() {
    // spec: specs/ont/action-sql.md#R32
    let msg = "m".repeat(140);
    let huge_msg = "h".repeat(6_500);
    let mut action_types = serde_json::Map::new();
    let mut granted = Vec::new();
    for i in 0..40 {
        let name = format!("a{i:02}");
        granted.push(json!(name));
        action_types.insert(
            name,
            json!({
                "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
                "submission_criteria": [
                    {"code": "blocked_code", "message": msg, "all": [{"eq": ["$item.state", "closed"]}]}
                ],
                "rules": [{"modify_object": "item", "set": {"label": "x"}}]
            }),
        );
    }
    granted.push(json!("huge_one"));
    action_types.insert(
        "huge_one".into(),
        json!({
            "parameters": {"item": {"type": {"ref": "item"}, "required": true}},
            "submission_criteria": [
                {"code": "huge_code", "message": huge_msg, "all": [{"eq": ["$item.state", "closed"]}]}
            ],
            "rules": [{"modify_object": "item", "set": {"label": "x"}}]
        }),
    );
    granted.push(json!("ambig_drop"));
    action_types.insert(
        "ambig_drop".into(),
        json!({
            "parameters": {
                "a": {"type": {"ref": "item"}, "required": true},
                "b": {"type": {"ref": "item"}, "required": true}
            },
            "rules": [{"modify_object": "item", "target": "$a", "set": {"label": "x"}}]
        }),
    );
    let schema = json!({
        "format": "ontology-schema/v1",
        "domain": "work",
        "version": 1,
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "scope_keys": [],
        "object_types": {
            "item": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "state": {"type": "string", "required": true},
                    "label": {"type": "string", "required": true}
                }
            }
        },
        "action_types": action_types,
        "grants": [{"principal": "agent", "scope": {}, "read": ["item"], "derive": [], "actions": granted}]
    });
    let t = Pair::new();
    ont_sql::Store::open(&t.dir())
        .unwrap()
        .install_schema(
            &serde_json::to_vec(&schema).unwrap(),
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    let mut obs = task_observation();
    obs.fields = BTreeMap::from([
        ("state".into(), Knowledge::Value(json!("open"))),
        ("label".into(), Knowledge::Value(json!("demo"))),
    ]);
    ont_sql::Store::open(&t.dir())
        .unwrap()
        .write("work", |w| {
            w.append(&ont_sql::Edit {
                object_type: "item".into(),
                key: "i1".into(),
                scope: work_scope(),
                observation: obs,
                ingested_at: 10,
            })
            .map(|_| ())
        })
        .unwrap();
    let item_id = id_json("item", "i1");
    let out = t.outcome(
        true,
        &["action", "options"],
        &serde_json::to_vec(&json!({"id": item_id})).unwrap(),
    );
    assert_eq!(out.code, 0, "{}", out.stdout);
    assert!(
        out.stdout.len() <= ont::action::MAX_OPTIONS_BYTES,
        "len {}",
        out.stdout.len()
    );
    let ans: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(ans["result"]["truncated"], true, "{ans}");
    assert!(ans["result"]["omitted"].as_u64().unwrap() > 0, "{ans}");
    assert!(
        ans["result"]["hint"]
            .as_str()
            .unwrap()
            .contains("action_type"),
        "{ans}"
    );
    // Drop order removes ambiguous before blocked or ready.
    assert_eq!(ans["result"]["ambiguous"], json!([]));
    // Asking for one action whose answer exceeds 6,000 bytes is never cut and
    // sets neither truncated nor omitted nor hint.
    let one = t.outcome(
        true,
        &["action", "options"],
        &serde_json::to_vec(&json!({"id": item_id, "action_type": "huge_one"})).unwrap(),
    );
    assert_eq!(one.code, 0, "{}", one.stdout);
    assert!(
        one.stdout.len() > ont::action::MAX_OPTIONS_BYTES,
        "len {}",
        one.stdout.len()
    );
    let one_ans: Value = serde_json::from_str(one.stdout.trim()).unwrap();
    assert!(one_ans["result"].get("truncated").is_none(), "{one_ans}");
    assert!(one_ans["result"].get("omitted").is_none(), "{one_ans}");
    assert!(one_ans["result"].get("hint").is_none(), "{one_ans}");
    assert_eq!(one_ans["result"]["blocked"][0]["action_type"], "huge_one");
    assert_eq!(
        one_ans["result"]["blocked"][0]["message"]
            .as_str()
            .unwrap()
            .len(),
        6_500
    );
}

#[test]
fn action_options_work_schema_parity_and_role_filtering() {
    // spec: specs/ont/action-sql.md#R30
    // spec: specs/ont/action-sql.md#R31
    // spec: specs/ont/action-sql.md#R32
    let req_line = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "ont_action_options",
            "arguments": {"id": id_json("intent", "absent"), "role": "lead"}
        }
    });
    if let Some(dir) = std::env::var_os("ONT_ACTION_OPTIONS_MCP_DIR") {
        let dir = PathBuf::from(dir);
        let config = ont::mcp::Config {
            store: dir.clone(),
            now: Some(NOW),
            client: "test".into(),
            read_only: false,
        };
        let mut out = Vec::new();
        ont::mcp::serve_sql(
            &config,
            &dir,
            std::io::Cursor::new(format!("{req_line}\n").into_bytes()),
            &mut out,
        )
        .unwrap();
        let rpc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(rpc["result"]["isError"], true, "{rpc}");
        let text = rpc["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["code"], "role_not_admitted", "{body}");
        assert_eq!(body["detail"], "not_server_role", "{body}");
        return;
    }
    let work_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
    let bytes = std::fs::read(&work_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", work_path.display()));
    let t = Pair::new();
    ont_sql::Store::open(&t.dir())
        .unwrap()
        .install_schema(
            &bytes,
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    let uid = kernel_uid();
    t.roles(&format!(
        "{{\"principals\":{{\"uid:{uid}\":[\"lead\",\"watch\"]}}}}"
    ));
    let put = |ty: &str, key: &str, fields: BTreeMap<String, Knowledge>| {
        let mut obs = task_observation();
        obs.fields = fields;
        ont_sql::Store::open(&t.dir())
            .unwrap()
            .write("work", |w| {
                w.append(&ont_sql::Edit {
                    object_type: ty.into(),
                    key: key.into(),
                    scope: work_scope(),
                    observation: obs,
                    ingested_at: 10,
                })
                .map(|_| ())
            })
            .unwrap();
    };
    put(
        "intent",
        "int1",
        BTreeMap::from([
            ("outcome".into(), Knowledge::Value(json!("demo"))),
            ("first_user".into(), Knowledge::Value(json!("lead"))),
            (
                "origin".into(),
                Knowledge::Value(id_json("request", "req1")),
            ),
            ("status".into(), Knowledge::Value(json!("draft"))),
            (
                "amended_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
        ]),
    );
    put(
        "finding",
        "find1",
        BTreeMap::from([
            ("kind".into(), Knowledge::Value(json!("note"))),
            ("detector".into(), Knowledge::Value(json!("test"))),
            ("summary".into(), Knowledge::Value(json!("demo"))),
            ("severity".into(), Knowledge::Value(json!("info"))),
            ("state".into(), Knowledge::Value(json!("open"))),
            (
                "first_seen_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
            (
                "last_seen_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
        ]),
    );
    put(
        "unit",
        "u1",
        BTreeMap::from([
            ("lane".into(), Knowledge::Value(json!("small"))),
            ("class".into(), Knowledge::Value(json!("plain"))),
            ("objective".into(), Knowledge::Value(json!("demo"))),
            ("state".into(), Knowledge::Value(json!("draft"))),
            (
                "added_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
            (
                "amended_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
            ("rounds".into(), Knowledge::Value(json!(0))),
            ("writers".into(), Knowledge::Value(json!([]))),
        ]),
    );
    put(
        "offload_archive",
        "arch1",
        BTreeMap::from([
            (
                "archive_class".into(),
                Knowledge::Value(json!("archive-cold")),
            ),
            ("state".into(), Knowledge::Value(json!("uploaded"))),
            ("word_target".into(), Knowledge::Value(json!("demo"))),
            (
                "updated_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
        ]),
    );
    put(
        "principle",
        "p01",
        BTreeMap::from([
            ("order_key".into(), Knowledge::Value(json!("01"))),
            ("statement".into(), Knowledge::Value(json!("demo"))),
            ("requests".into(), Knowledge::Value(json!([]))),
            ("status".into(), Knowledge::Value(json!("current"))),
            (
                "recorded_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
            (
                "amended_at".into(),
                Knowledge::Value(json!("2026-01-01T00:00:00Z")),
            ),
        ]),
    );

    let mut lead_ctx = Context::new(t.dir(), NOW);
    lead_ctx.role = Some("lead".into());
    let mut compared_pairs = 0usize;
    let mut ready_validated = 0usize;
    for (ty, key) in [
        ("intent", "int1"),
        ("finding", "find1"),
        ("unit", "u1"),
        ("offload_archive", "arch1"),
        ("principle", "p01"),
    ] {
        let oid = id_json(ty, key);
        let req = ont::action::ActionOptionsRequest::parse(
            &serde_json::to_vec(&json!({"id": oid})).unwrap(),
        )
        .unwrap();
        let ans = ont::action::action_options_sql(&lead_ctx, &req, &t.dir()).unwrap();
        let Answer::Enveloped {
            pins,
            revision,
            result,
        } = ans
        else {
            panic!("expected enveloped");
        };
        let schema_json: serde_json::Map<String, Value> = pins
            .iter()
            .map(|(d, p)| (d.clone(), json!({"version": p.version, "sha256": p.sha256})))
            .collect();
        let encoded = json!({
            "status":"ok","authorization_revision":revision,"now":NOW,
            "schema":schema_json,"trust_limit":ont::TRUST_LIMIT,"result":result
        })
        .to_string();
        assert!(
            encoded.len() < ont::action::MAX_OPTIONS_BYTES,
            "{ty} size {}",
            encoded.len()
        );
        assert!(result.get("truncated").is_none(), "{ty}: {result}");
        if ty == "finding" {
            let open = result["blocked"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["action_type"] == "open_finding")
                .unwrap_or_else(|| {
                    panic!("open_finding must be blocked on existing finding: {result}")
                });
            assert_eq!(open["code"], "revision_conflict", "{open}");
        }
        for entry in result["ready"].as_array().unwrap() {
            if entry["missing"].as_array().unwrap().is_empty()
                && entry["undecided"].as_array().unwrap().is_empty()
            {
                let name = entry["action_type"].as_str().unwrap();
                let param = entry["parameter"].as_str().unwrap();
                let vreq = ont::action::ValidateActionRequest::parse(
                    &serde_json::to_vec(&json!({"action_type": name, "parameters": {param: oid}}))
                        .unwrap(),
                )
                .unwrap();
                let vans = ont::action::validate_action_sql(&lead_ctx, &vreq, &t.dir()).unwrap();
                let Answer::Enveloped {
                    result: vresult, ..
                } = vans
                else {
                    panic!("expected enveloped");
                };
                assert_eq!(vresult["valid"], true, "{ty} {name}: {vresult}");
                ready_validated += 1;
            }
        }
        compared_pairs += result["ready"].as_array().unwrap().len()
            + result["blocked"].as_array().unwrap().len()
            + result["ambiguous"].as_array().unwrap().len();
    }
    eprintln!("parity compared_pairs={compared_pairs} ready_validated={ready_validated}");

    // Role filtering: watch cannot amend_intent_metadata.
    let mut watch_ctx = Context::new(t.dir(), NOW);
    watch_ctx.role = Some("watch".into());
    let wreq = ont::action::ActionOptionsRequest::parse(
        &serde_json::to_vec(&json!({"id": id_json("intent", "int1")})).unwrap(),
    )
    .unwrap();
    let Answer::Enveloped {
        result: wresult, ..
    } = ont::action::action_options_sql(&watch_ctx, &wreq, &t.dir()).unwrap()
    else {
        panic!("expected enveloped");
    };
    assert!(
        !wresult["ready"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action_type"] == "amend_intent_metadata"),
        "{wresult}"
    );
    assert!(
        !wresult["blocked"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action_type"] == "amend_intent_metadata"),
        "{wresult}"
    );
    let wone = ont::action::ActionOptionsRequest::parse(
        &serde_json::to_vec(
            &json!({"id": id_json("intent", "int1"), "action_type": "amend_intent_metadata"}),
        )
        .unwrap(),
    )
    .unwrap();
    let Answer::Enveloped {
        result: woneres, ..
    } = ont::action::action_options_sql(&watch_ctx, &wone, &t.dir()).unwrap()
    else {
        panic!("expected enveloped");
    };
    assert_eq!(woneres["blocked"][0]["code"], "not_granted", "{woneres}");

    // Server role mismatch is refused role_not_admitted before reading the object.
    // Re-run via serve_sql with ONT_ROLE=watch in a child so this runs under non-root CI too
    // (the ont binary refuses non-root uids with principal_not_trusted).
    let child_out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "action_options_work_schema_parity_and_role_filtering",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env("ONT_ACTION_OPTIONS_MCP_DIR", t.dir())
        .env_remove("ONT_AGENT")
        .env_remove("ONT_FN_READ_ONLY")
        .env("ONT_ROLE", "watch")
        .output()
        .unwrap();
    let child_stdout = String::from_utf8_lossy(&child_out.stdout);
    assert!(
        child_out.status.success() && child_stdout.contains("test result: ok. 1 passed;"),
        "{child_stdout}\n{}",
        String::from_utf8_lossy(&child_out.stderr)
    );
    if kernel_uid() == "0" {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ont"))
            .args([
                "--sql-store",
                t.dir().to_str().unwrap(),
                "--now",
                &NOW.to_string(),
                "mcp",
            ])
            .env_remove("ONT_AGENT")
            .env_remove("ONT_FN_READ_ONLY")
            .env("ONT_ROLE", "watch")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(
            child.stdin.as_mut().unwrap(),
            format!("{req_line}\n").as_bytes(),
        )
        .unwrap();
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let rpc: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(rpc["result"]["isError"], true, "{rpc}");
        let text = rpc["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["code"], "role_not_admitted", "{body}");
        assert_eq!(body["detail"], "not_server_role", "{body}");
    }
}

#[test]
fn cross_domain_replay_sees_commit_made_while_waiting_for_write_lock() {
    // spec: specs/ont/action-sql.md#R5
    let t = Pair::new();
    t.install(FIXTURE);
    t.install(&desk_schema());
    let dir = t.dir();
    let work_db = dir.join("work.sqlite");
    // Hold work's write lock so the apply on work blocks inside Store::write.
    let holder = Connection::open_with_flags(&work_db, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let worker_dir = dir.clone();
    let handle = std::thread::spawn(move || {
        let args = vec![
            "--sql-store".to_string(),
            worker_dir.display().to_string(),
            "--now".to_string(),
            NOW.to_string(),
            "action".to_string(),
            "apply".to_string(),
        ];
        let body = serde_json::to_vec(&json!({
            "action_type": "create_tag",
            "parameters": {"label": "a"},
            "request_id": "race-rid"
        }))
        .unwrap();
        ont::run(&args, body.as_slice(), 0, 0)
    });
    // Let the worker pass open and block on work's write lock.
    std::thread::sleep(std::time::Duration::from_millis(250));
    // Commit the same request_id in desk while work's write lock is still held.
    let desk_args = vec![
        "--sql-store".to_string(),
        dir.display().to_string(),
        "--now".to_string(),
        NOW.to_string(),
        "action".to_string(),
        "apply".to_string(),
    ];
    let desk_body = serde_json::to_vec(&json!({
        "action_type": "write_memo",
        "parameters": {"text": "m"},
        "request_id": "race-rid"
    }))
    .unwrap();
    let desk_out = ont::run(&desk_args, desk_body.as_slice(), 0, 0);
    assert_eq!(desk_out.code, 0, "{} {}", desk_out.stdout, desk_out.stderr);
    // Release work's write lock so the worker enters its transaction and checks replay.
    holder.execute_batch("COMMIT").unwrap();
    drop(holder);
    let work_out = handle.join().unwrap();
    let work_ans: Value = serde_json::from_str(work_out.stdout.trim()).unwrap();
    assert_eq!(
        (work_out.code, work_ans["code"].as_str()),
        (2, Some("request_id_reused")),
        "{work_ans}"
    );
}

// spec: specs/ont/action-sql.md#R19
#[test]
fn validate_skips_busy_import_when_lock_is_held() {
    use std::os::unix::fs::PermissionsExt;
    let t = Pair::new();
    t.install(include_bytes!("fixtures/action-work.json"));
    let busy_path = t.dir().join("busy.jsonl");
    let busy_bytes = b"{\"domain\":\"work\"}\n".to_vec();
    std::fs::write(&busy_path, &busy_bytes).unwrap();
    std::fs::set_permissions(&busy_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let lock_path = t.dir().join("busy.jsonl.lock");
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::LockExclusive).unwrap();

    let start = std::time::Instant::now();
    let args = vec![
        "--sql-store".to_string(),
        t.dir().display().to_string(),
        "--now".to_string(),
        NOW.to_string(),
        "action".to_string(),
        "validate".to_string(),
    ];
    let body = serde_json::to_vec(&json!({
        "action_type": "create_tag",
        "parameters": {"label": "a"}
    }))
    .unwrap();
    let out = ont::run(&args, body.as_slice(), 0, 0);
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(1),
        "validate blocked on busy.jsonl.lock for {:?}",
        start.elapsed()
    );
    assert_eq!(std::fs::read(&busy_path).unwrap(), busy_bytes);
    drop(lock_file);
}
