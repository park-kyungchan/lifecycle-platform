#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A rule that edits an object an earlier rule of the same action deleted
//! (`specs/ont/action.md` R118). Temporary present stores and the synthetic
//! schema `rule-order.json`, written by the tests from
//! `tests/fixtures/action-work.json`; the command runs in process.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const FIXTURE: &[u8] = include_bytes!("fixtures/action-work.json");

/// `rule-order.json`: the work fixture plus three action types and their
/// grant entries. `delete_then_link` sets a reference of the note it has
/// just deleted; `link_then_delete` is the same rules reversed;
/// `recreate_widget` deletes a widget, creates it again and modifies it.
fn rule_order() -> Value {
    let mut s: Value = serde_json::from_slice(FIXTURE).unwrap();
    let note_task = json!({
        "note":{"type":{"ref":"note"},"required":true},
        "task":{"type":{"ref":"task"},"required":true}
    });
    let delete = json!({"delete_object":"note"});
    let link = json!({"set_reference":{"object_type":"note","property":"task","value":"$task"}});
    let at = s["action_types"].as_object_mut().unwrap();
    at.insert(
        "delete_then_link".into(),
        json!({"description":"Delete a note, then set its task.","parameters":note_task,
            "submission_criteria":[],"rules":[delete,link]}),
    );
    at.insert(
        "link_then_delete".into(),
        json!({"description":"Set a note's task, then delete it.","parameters":note_task,
            "submission_criteria":[],"rules":[link,delete]}),
    );
    at.insert(
        "recreate_widget".into(),
        json!({"description":"Delete a widget, create it again and name it.",
            "parameters":{"spec":{"type":{"ref":"widget"},"required":true},
                "title":{"type":"string","required":true}},
            "submission_criteria":[],
            "rules":[{"delete_object":"widget"},
                {"create_object":"widget","set":{"name":"$title"}},
                {"modify_object":"widget","set":{"name":"$title"}}]}),
    );
    let actions = s["grants"][0]["actions"].as_array_mut().unwrap();
    for name in ["delete_then_link", "link_then_delete", "recreate_widget"] {
        actions.push(json!(name));
    }
    s
}

/// `rule-order.json` without `delete_then_link`, its one violation.
fn clean_order() -> Value {
    let mut s = rule_order();
    s["action_types"]
        .as_object_mut()
        .unwrap()
        .remove("delete_then_link");
    s["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .retain(|a| a != "delete_then_link");
    s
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
            "ont-rule-order-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn run(&self, cmd: &[&str], body: &Value) -> (i32, Value) {
        let mut args = vec![
            "--store".to_string(),
            self.0.join("store.sqlite").display().to_string(),
            "--now".into(),
            "1000".into(),
        ];
        args.extend(cmd.iter().map(|s| s.to_string()));
        let out = ont::run(&args, body.to_string().as_bytes(), 0, 0);
        let value = serde_json::from_str(&out.stdout)
            .unwrap_or_else(|_| panic!("stdout {:?} stderr {:?}", out.stdout, out.stderr));
        (out.code, value)
    }
    fn file(&self, s: &Value) -> String {
        let p = self.0.join("rule-order.json");
        std::fs::write(&p, s.to_string()).unwrap();
        p.display().to_string()
    }
    fn check(&self, s: &Value) -> Value {
        self.run(&["schema", "check", &self.file(s)], &json!({})).1
    }
    fn install(&self, s: &Value) -> Value {
        self.run(&["schema", "install", &self.file(s)], &json!({}))
            .1
    }
    fn apply(&self, action: &str, parameters: Value) -> (i32, Value) {
        self.run(
            &["action", "apply"],
            &json!({"action_type":action,"parameters":parameters}),
        )
    }
    fn validate(&self, action: &str, parameters: Value) -> (i32, Value) {
        self.run(
            &["action", "validate"],
            &json!({"action_type":action,"parameters":parameters}),
        )
    }
    /// The task the notes of the fixture refer to, appended to the store.
    fn task(&self) -> Value {
        let id = json!({"object_type":"task","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"task1"});
        let ns = ont_core::Namespace {
            instance: "vps://palantirkc".into(),
            account: "root".into(),
        };
        let scope = ont_core::Scope::domain(ns, "work", BTreeMap::new()).unwrap();
        let value = |v: &str| ont_core::Knowledge::Value(json!(v));
        let observation = ont_core::Observation {
            revision: "r1".into(),
            source_revision: "s1".into(),
            observed_at: 10,
            fresh_until: 2000,
            change: ont_core::Change::Initial,
            supersedes: None,
            coverage: ont_core::Coverage::Complete,
            fields: BTreeMap::from([
                ("directory".to_string(), value("/tmp/task1")),
                ("state_sha256".to_string(), value("abc")),
                ("checkpoint_line".to_string(), value("line")),
            ]),
            lineage: ont_core::Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        };
        ont_store::Store::open_schema_existing_writable(&self.0.join("store.sqlite"))
            .unwrap()
            .append_schema(
                &[ont_store::Append {
                    id: serde_json::from_value(id.clone()).unwrap(),
                    scope,
                    observation,
                }],
                15,
            )
            .unwrap();
        id
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn violations(answer: &Value) -> BTreeSet<(String, String)> {
    answer["violations"]
        .as_array()
        .unwrap_or_else(|| panic!("{answer}"))
        .iter()
        .map(|v| {
            (
                v["code"].as_str().unwrap().to_string(),
                v["pointer"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn schema_check_refuses_an_edit_after_a_delete_of_its_target() {
    // spec: specs/ont/action.md#R118
    let t = Temp::new();
    let expected = BTreeSet::from([(
        "rule_after_delete".to_string(),
        "/action_types/delete_then_link/rules/1".to_string(),
    )]);
    let answer = t.check(&rule_order());
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(answer["clean"], false, "{answer}");
    assert_eq!(violations(&answer), expected, "{answer}");
    // A new install takes the same check.
    let answer = t.install(&rule_order());
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(violations(&answer), expected, "{answer}");
    // One violation per rule, however many deletes precede it; a delete of
    // another parameter's object refuses nothing.
    let mut s = clean_order();
    s["action_types"]["twice"] = json!({"parameters":{"note":{"type":{"ref":"note"},"required":true}},
        "rules":[{"delete_object":"note"},{"delete_object":"note"},
            {"modify_object":"note","set":{"title":"x"}}]});
    s["action_types"]["other_target"] = json!({"parameters":{
            "a":{"type":{"ref":"note"},"required":true},"b":{"type":{"ref":"note"},"required":true}},
        "rules":[{"delete_object":"note","target":"$a"},
            {"modify_object":"note","target":"$b","set":{"title":"x"}}]});
    let answer = t.check(&s);
    assert_eq!(
        violations(&answer),
        BTreeSet::from([
            (
                "rule_after_delete".to_string(),
                "/action_types/twice/rules/1".to_string()
            ),
            (
                "rule_after_delete".to_string(),
                "/action_types/twice/rules/2".to_string()
            ),
        ]),
        "{answer}"
    );
}

#[test]
fn delete_after_an_edit_is_accepted() {
    // spec: specs/ont/action.md#R118
    let t = Temp::new();
    let answer = t.check(&clean_order());
    assert_eq!(answer["status"], "ok", "{answer}");
    assert_eq!(answer["clean"], true, "{answer}");
    // Installed, the edit and then the delete apply.
    assert_eq!(t.install(&clean_order())["status"], "ok");
    let task = t.task();
    let (code, note) = t.apply("record_note", json!({"title":"n","task":task}));
    assert_eq!(code, 0, "{note}");
    let note = note["result"]["edits"][0]["id"].clone();
    let (code, out) = t.apply("link_then_delete", json!({"note":note,"task":task}));
    assert_eq!(code, 0, "{out}");
}

#[test]
fn delete_create_edit_is_accepted() {
    // spec: specs/ont/action.md#R118
    let t = Temp::new();
    let s = clean_order();
    assert!(s["action_types"].get("recreate_widget").is_some());
    let answer = t.check(&s);
    assert_eq!(answer["clean"], true, "{answer}");
    assert_eq!(t.install(&s)["status"], "ok");
    let widget = json!({"object_type":"widget","namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":"w1"});
    let (code, out) = t.apply("upsert_widget", json!({"spec":widget,"title":"old"}));
    assert_eq!(code, 0, "{out}");
    let parameters = json!({"spec":widget,"title":"new"});
    let (code, out) = t.validate("recreate_widget", parameters.clone());
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["result"]["valid"], true, "{out}");
    let (code, out) = t.apply("recreate_widget", parameters);
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["result"]["outcome"], "applied", "{out}");
}

#[test]
fn installed_bytes_with_the_order_still_open() {
    // spec: specs/ont/action.md#R118
    let bytes = rule_order().to_string().into_bytes();
    assert!(
        ont_core::schema::Schema::check_installed_bytes(&bytes, &BTreeSet::new()).is_ok(),
        "installed bytes keep rule_after_delete"
    );
    // Planted into a present store as bytes installed before the rule.
    let t = Temp::new();
    assert_eq!(t.install(&clean_order())["status"], "ok");
    let sha = format!("{:x}", Sha256::digest(&bytes));
    let db = rusqlite::Connection::open(t.0.join("store.sqlite")).unwrap();
    db.execute(
        "UPDATE schema_installs SET bytes=?1,sha256=?2",
        rusqlite::params![bytes, sha],
    )
    .unwrap();
    db.execute(
        "UPDATE candidate_generation SET projected=mutation,semantics_projected=mutation",
        [],
    )
    .unwrap();
    drop(db);
    // The store opens; the action refuses at run time as before.
    let (code, d) = t.run(&["describe"], &json!({}));
    assert_eq!(code, 0, "{d}");
    let task = t.task();
    let (code, note) = t.apply("record_note", json!({"title":"n","task":task}));
    assert_eq!(code, 0, "{note}");
    let note = note["result"]["edits"][0]["id"].clone();
    let (code, out) = t.apply("delete_then_link", json!({"note":note,"task":task}));
    assert_eq!(code, 2, "{out}");
    assert_eq!(out["code"], "rule_reference_unavailable", "{out}");
}
