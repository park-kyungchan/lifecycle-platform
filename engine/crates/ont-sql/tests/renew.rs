//! `Write::renew` (`specs/ont/store-sql.md` R38): the renewal of a head in
//! place. The synthetic domain `desk`, temporary directories only.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::types::Value as Sql;
use ont_sql::{Edit, Install, Store};
use serde_json::json;
use std::collections::BTreeMap;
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
            "ont-sql-renew-{}-{nonce}-{}",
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

fn namespace() -> Namespace {
    Namespace {
        instance: "test".into(),
        account: "root".into(),
    }
}

/// A store of the synthetic domain `desk` with one type.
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

/// One edit of `desk_task` `key` at time `at` (fresh for 10 s).
fn edit(key: &str, revision: &str, change: Change, supersedes: Option<&str>, at: u64) -> Edit {
    let fields = if change == Change::Retraction {
        BTreeMap::new()
    } else {
        BTreeMap::from([(
            "title".to_string(),
            Knowledge::Value(json!(format!("{key} {revision}"))),
        )])
    };
    Edit {
        object_type: "desk_task".into(),
        key: key.into(),
        scope: Scope::domain(namespace(), "desk", BTreeMap::new()).unwrap(),
        observation: Observation {
            revision: revision.into(),
            source_revision: "a".repeat(64),
            observed_at: at,
            fresh_until: at + 10,
            change,
            supersedes: supersedes.map(str::to_string),
            coverage: Coverage::Complete,
            fields,
            lineage: Lineage {
                artifact_sha256: "b".repeat(64),
                pointer: String::new(),
            },
        },
        ingested_at: at,
    }
}

/// Every row of a table, columns as SQLite holds them, with the column names.
fn rows(store: &Store, table: &str) -> (Vec<String>, Vec<Vec<Sql>>) {
    let reader = store.reader("desk").unwrap();
    let order = if table == "history" {
        "sequence"
    } else {
        "type,key"
    };
    let mut stmt = reader
        .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
        .unwrap();
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let n = names.len();
    let all = stmt
        .query_map([], |r| (0..n).map(|i| r.get::<_, Sql>(i)).collect())
        .unwrap()
        .map(Result::unwrap)
        .collect();
    (names, all)
}

#[test]
fn renew_changes_two_columns_of_one_row() {
    // spec: specs/ont/store-sql.md#R38
    let t = Temp::new();
    let mut store = store(&t);
    store
        .write("desk", |w| {
            w.append(&edit("k", "r0@10", Change::Initial, None, 10))?;
            w.append(&edit("k", "r1@20", Change::Update, Some("r0@10"), 20))?;
            w.append(&edit("other", "r0@20", Change::Initial, None, 20))
        })
        .unwrap();
    let (names, before) = rows(&store, "history");
    let (_, heads_before) = rows(&store, "heads");
    store
        .write("desk", |w| w.renew("desk_task", "k", 50, 150))
        .unwrap();
    let (_, after) = rows(&store, "history");
    let (_, heads_after) = rows(&store, "heads");
    assert_eq!(heads_after, heads_before, "the heads stay");
    assert_eq!(after.len(), before.len(), "no row is added");
    let column = |name: &str| names.iter().position(|n| n == name).unwrap();
    let (observed, fresh) = (column("observed_at"), column("fresh_until"));
    // The head of `k` is its second row (sequence 2).
    let head_row = 1;
    for (i, (a, b)) in after.iter().zip(&before).enumerate() {
        for (j, (x, y)) in a.iter().zip(b).enumerate() {
            if i == head_row && j == observed {
                assert_eq!(*x, Sql::Integer(50));
            } else if i == head_row && j == fresh {
                assert_eq!(*x, Sql::Integer(150));
            } else {
                assert_eq!(x, y, "row {i} column {}", names[j]);
            }
        }
    }
    // The reads see the renewed head: same revision and sequence.
    let snapshot = store.snapshot("desk").unwrap();
    let head = snapshot.head("desk_task", "k").unwrap().unwrap();
    assert_eq!((head.revision.as_str(), head.sequence), ("r1@20", 2));
    let row = snapshot.head_row(&head).unwrap();
    assert_eq!(
        (row.observed_at, row.fresh_until, row.ingested_at),
        (50, 150, 20)
    );
    let history = snapshot.history("desk_task", "k").unwrap();
    let folded = ont_sql::fold(&history);
    assert_eq!(folded.len(), 2);
    assert_eq!(folded[1].fields, head.fields);
    assert_eq!(folded[0].observed_at, 10);
}

#[test]
fn renew_refuses_as_the_present_core() {
    // spec: specs/ont/store-sql.md#R38
    let t = Temp::new();
    let mut store = store(&t);
    store
        .write("desk", |w| {
            w.append(&edit("k", "r0@20", Change::Initial, None, 20))?;
            w.append(&edit("gone", "r0@20", Change::Initial, None, 20))?;
            w.append(&edit(
                "gone",
                "r1@30",
                Change::Retraction,
                Some("r0@20"),
                30,
            ))
        })
        .unwrap();
    let before = (rows(&store, "history"), rows(&store, "heads"));
    // The codes of `ont-store`'s renewal, as strings: this crate does not
    // depend on `ont-store`.
    for (key, observed_at, fresh_until, code) in [
        ("nope", 50, 150, "revision_conflict"),
        ("gone", 50, 150, "revision_conflict"),
        ("k", 19, 150, "renewal_goes_back"),
        ("k", 50, 40, "invalid_evidence"),
    ] {
        let refused = store
            .write("desk", |w| {
                w.renew("desk_task", key, observed_at, fresh_until)
            })
            .unwrap_err();
        assert_eq!(refused.code, code, "{key} {observed_at} {fresh_until}");
        assert!(refused.violations.is_empty());
        assert_eq!(
            (rows(&store, "history"), rows(&store, "heads")),
            before,
            "{code}: nothing written"
        );
    }
    // The same time as the head's is not going back.
    store
        .write("desk", |w| w.renew("desk_task", "k", 20, 40))
        .unwrap();
}
