//! The reads a function value of an action makes inside its transaction
//! (`specs/ont/store-sql.md` R37): the synthetic domain `desk`, temporary
//! directories only.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_sql::{ActionRow, Install, Store};
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-sql-in-action-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A store of the synthetic domain `desk`: one type, one action.
fn store(t: &Temp) -> Store {
    let schema = json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{"desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
            "properties":{"title":{"type":"string","required":true}}}},
        "action_types":{"create_task":{"parameters":{"title":{"type":"string","required":true}},
            "rules":[{"create_object":"desk_task","set":{"title":"$title"}}]}}});
    let mut store = Store::open(&t.0).unwrap();
    store
        .install_schema(
            schema.to_string().as_bytes(),
            &Install {
                installed_at: 1,
                ..Install::default()
            },
        )
        .unwrap();
    store
}

/// An applied row (with an action id) or a refused one.
fn action(id: Option<&str>) -> ActionRow {
    ActionRow {
        action_id: id.map(str::to_string),
        action_type: "create_task".into(),
        actor: json!({"principal": "agent"}),
        submitted_at: 42,
        parameters: json!({}),
        basis: json!([]),
        edits: Vec::new(),
        outcome: if id.is_some() { "applied" } else { "refused" }.into(),
        code: id.is_none().then(|| "not_granted".to_string()),
        failed: None,
        request_id: None,
        elapsed_ms: None,
        functions: Vec::new(),
    }
}

#[test]
fn write_last_applied_seq_reads_the_transaction() {
    // spec: specs/ont/store-sql.md#R37
    let t = Temp::new();
    let mut store = store(&t);
    // None before any action; a refused row is not counted.
    let seen = store
        .write("desk", |w| {
            let before = w.last_applied_seq()?;
            w.log_action(&action(None))?;
            let after_refused = w.last_applied_seq()?;
            Ok((before, after_refused))
        })
        .unwrap();
    assert_eq!(seen, (None, None));
    // Inside the transaction its own applied row is read, before the commit.
    let seen = store
        .write("desk", |w| {
            let seq = w.log_action(&action(Some("a1")))?;
            let own = w.last_applied_seq()?;
            w.log_action(&action(None))?;
            Ok((seq, own, w.last_applied_seq()?))
        })
        .unwrap();
    assert_eq!(seen, (2, Some(2), Some(2)));
    // A rolled back transaction leaves the committed state.
    let refused = store.write("desk", |w| {
        w.log_action(&action(Some("a2")))?;
        assert_eq!(w.last_applied_seq()?, Some(4));
        Err::<(), _>(ont_sql::Refusal {
            code: "rolled_back",
            violations: Vec::new(),
        })
    });
    assert!(refused.is_err());
    assert_eq!(
        store.write("desk", |w| w.last_applied_seq()).unwrap(),
        Some(2)
    );
    assert_eq!(
        store.snapshot("desk").unwrap().last_applied_seq().unwrap(),
        Some(2)
    );
}
