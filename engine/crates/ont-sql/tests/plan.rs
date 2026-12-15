//! Schema plans and planned installs on the second store core
//! (`specs/ont/schema-plan.md`): a synthetic domain `shelf` with the types
//! `book` and `crate`, and the made-up domains `alpha` and `beta`;
//! temporary directories only.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::{Connection, OpenFlags};
use ont_sql::{CarriedInstall, Edit, Install, Planned, Refusal, Store, verify_copy};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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
            "ont-sql-plan-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join("store")).unwrap();
        std::fs::create_dir(dir.join("copies")).unwrap();
        Self(dir)
    }
    fn dir(&self) -> PathBuf {
        self.0.join("store")
    }
    fn target(&self) -> PathBuf {
        self.0.join("copies").join("shelf.sqlite")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Version `version` of the synthetic domain `shelf`.
fn shelf(version: u64) -> Value {
    json!({
        "format":"ontology-schema/v1","domain":"shelf","version":version,
        "namespace":{"instance":"test","account":"shelf"},
        "scope_keys":[],
        "value_types":{
            "color":{"base":"string","enum":["red","blue"]},
            "size":{"base":"integer"}
        },
        "object_types":{
            "book":{"owner":"ontology","primary_key":{"from":"$action_id"},"title":"title",
                "properties":{
                    "title":{"type":"string","required":true},
                    "note":{"type":"string"},
                    "summary":{"type":"string","max_bytes":10},
                    "color":{"type":{"value_type":"color"}},
                    "pages":{"type":"integer"},
                    "wide":{"type":"string","max_bytes":5}
                }},
            "crate":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"label":{"type":"string"}}}
        },
        "link_types":{},"action_types":{},"functions":{},
        "grants":[{"principal":"agent","scope":{},"read":["book","crate"],"derive":[],"actions":[]}]
    })
}
fn bytes(v: &Value) -> Vec<u8> {
    serde_json::to_vec_pretty(v).unwrap()
}
/// `shelf` at `version` without the type `crate`.
fn without_crate(version: u64) -> Value {
    let mut v = shelf(version);
    v["object_types"].as_object_mut().unwrap().remove("crate");
    v["grants"][0]["read"] = json!(["book"]);
    v
}
fn install() -> Install {
    Install {
        installed_at: 9,
        ..Install::default()
    }
}
fn accepted(request: &str) -> Install {
    Install {
        installed_at: 9,
        request: Some(request.into()),
        ..Install::default()
    }
}
fn scope() -> Scope {
    Scope::Domain {
        namespace: Namespace {
            instance: "test".into(),
            account: "shelf".into(),
        },
        domain: "shelf".into(),
        keys: BTreeMap::new(),
    }
}
fn obs(
    revision: &str,
    change: Change,
    supersedes: Option<&str>,
    fields: BTreeMap<String, Knowledge>,
) -> Observation {
    Observation {
        revision: revision.into(),
        source_revision: format!("s-{revision}"),
        observed_at: 5,
        fresh_until: 50,
        change,
        supersedes: supersedes.map(str::to_string),
        coverage: Coverage::Complete,
        fields,
        lineage: Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: "/synthetic".into(),
        },
    }
}
type Item<'a> = (&'a str, &'a str, Vec<(&'a str, Value)>);
/// One `initial` of each object, in one transaction.
fn put(store: &mut Store, items: &[Item<'_>]) {
    store
        .write("shelf", |w| {
            for (ty, key, fields) in items {
                let fields = fields
                    .iter()
                    .map(|(k, v)| (k.to_string(), Knowledge::Value(v.clone())))
                    .collect();
                w.append(&Edit {
                    object_type: ty.to_string(),
                    key: key.to_string(),
                    scope: scope(),
                    observation: obs("r1", Change::Initial, None, fields),
                    ingested_at: 7,
                })?;
            }
            Ok(())
        })
        .unwrap();
}
fn retract(store: &mut Store, ty: &str, key: &str) {
    store
        .write("shelf", |w| {
            w.append(&Edit {
                object_type: ty.into(),
                key: key.into(),
                scope: scope(),
                observation: obs("r2", Change::Retraction, Some("r1"), BTreeMap::new()),
                ingested_at: 7,
            })
            .map(|_| ())
        })
        .unwrap();
}
/// Three books and two crates.
fn seeded(t: &Temp) -> Store {
    let mut store = Store::open(&t.dir()).unwrap();
    store.install_schema(&bytes(&shelf(1)), &install()).unwrap();
    put(
        &mut store,
        &[
            (
                "book",
                "b1",
                vec![
                    ("title", json!("one")),
                    ("note", json!("n1")),
                    ("color", json!("blue")),
                    ("summary", json!("123456")),
                    ("pages", json!(1)),
                ],
            ),
            (
                "book",
                "b2",
                vec![
                    ("title", json!("two")),
                    ("color", json!("red")),
                    ("summary", json!("abc")),
                ],
            ),
            ("book", "b3", vec![("title", json!("three"))]),
            ("crate", "c1", vec![("label", json!("x"))]),
            ("crate", "c2", vec![]),
        ],
    );
    store
}
/// `schema_installs`, `heads`, `history` and the views of the file.
fn state(dir: &Path) -> Value {
    let c = Connection::open_with_flags(dir.join("shelf.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let rows = |sql: &str| -> Vec<Value> {
        let mut stmt = c.prepare(sql).unwrap();
        let n = stmt.column_count();
        stmt.query_map([], |r| {
            let mut row = Vec::new();
            for i in 0..n {
                let cell: ont_sql::rusqlite::types::Value = r.get(i)?;
                row.push(match cell {
                    ont_sql::rusqlite::types::Value::Null => Value::Null,
                    ont_sql::rusqlite::types::Value::Integer(i) => json!(i),
                    ont_sql::rusqlite::types::Value::Real(f) => json!(f),
                    ont_sql::rusqlite::types::Value::Text(s) => json!(s),
                    ont_sql::rusqlite::types::Value::Blob(b) => json!(b.len()),
                });
            }
            Ok(Value::Array(row))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    json!({
        "installs": rows("SELECT * FROM schema_installs ORDER BY version"),
        "heads": rows("SELECT * FROM heads ORDER BY type,key"),
        "history": rows("SELECT * FROM history ORDER BY sequence"),
        "views": rows("SELECT name,sql FROM sqlite_schema WHERE type='view' ORDER BY name"),
    })
}
fn refused(result: Result<Planned, Refusal>) -> &'static str {
    result.unwrap_err().code
}
/// `(kind, pointer, breaking, heads)` of each change.
fn summary(plan: &ont_sql::Plan) -> Vec<(&'static str, String, bool, u64)> {
    plan.changes
        .iter()
        .map(|c| (c.kind, c.pointer.clone(), c.breaking, c.heads))
        .collect()
}
fn row(
    kind: &'static str,
    pointer: &str,
    breaking: bool,
    heads: u64,
) -> (&'static str, String, bool, u64) {
    (kind, pointer.to_string(), breaking, heads)
}
fn view_columns(store: &Store, view: &str) -> Option<Vec<String>> {
    let c = store.reader("shelf").unwrap();
    let stmt = c.prepare(&format!("SELECT * FROM \"{view}\"")).ok()?;
    Some(stmt.column_names().iter().map(|s| s.to_string()).collect())
}

#[test]
fn plan_lists_each_change_with_the_heads_it_touches() {
    // spec: specs/ont/schema-plan.md#R3
    // spec: specs/ont/schema-plan.md#R4
    // spec: specs/ont/schema-plan.md#R5
    // spec: specs/ont/schema-plan.md#R6
    // spec: specs/ont/schema-plan.md#R7
    let t = Temp::new();
    let mut store = Store::open(&t.dir()).unwrap();
    let v1 = bytes(&shelf(1));
    // A domain without a file: `from` null, no change, nothing written.
    let first = store.plan_schema(&v1).unwrap();
    let pin1 = ont_core::schema::Schema::check_bytes(&v1, &Default::default())
        .unwrap()
        .pin()
        .clone();
    assert_eq!(
        first.to_value(),
        json!({"domain":"shelf","from":null,"to":{"version":1,"sha256":pin1.sha256},
            "breaking":false,"changes":[],"uncovered":[]})
    );
    assert!(!t.dir().join("shelf.sqlite").exists());
    // A refused candidate is schema_violation with its violations.
    let mut bad = shelf(1);
    bad["migrations"] = json!([{"drop":{"object_type":"book"}}]);
    let e = store.plan_schema(&bytes(&bad)).unwrap_err();
    assert_eq!(e.code, "schema_violation");
    assert_eq!(e.violations[0].code, "invalid_migration");
    store.install_schema(&v1, &install()).unwrap();
    // The installed bytes: no change; another file of a version not above
    // the installed one: schema_version_conflict.
    let same = store.plan_schema(&v1).unwrap();
    assert_eq!(
        same.from,
        Some(ont_sql::PlanPin {
            version: 1,
            sha256: pin1.sha256.clone()
        })
    );
    assert!(same.changes.is_empty() && !same.breaking);
    let mut other = shelf(1);
    other["object_types"]["book"]["description"] = json!("books");
    assert_eq!(
        store.plan_schema(&bytes(&other)).unwrap_err().code,
        "schema_version_conflict"
    );
    // 105 books, two crates, and a retracted one of each.
    let keys: Vec<String> = (0..105).map(|i| format!("b{i:03}")).collect();
    let mut items: Vec<Item<'_>> = Vec::new();
    for (i, key) in keys.iter().enumerate() {
        let mut fields = vec![
            ("title", json!(key)),
            ("color", json!(if i % 2 == 0 { "blue" } else { "red" })),
            ("summary", json!(if i % 7 == 0 { "123456" } else { "abc" })),
        ];
        if i < 3 {
            fields.push(("note", json!("n")));
        }
        if i % 10 == 0 {
            fields.push(("pages", json!(i)));
        }
        items.push(("book", key.as_str(), fields));
    }
    items.push(("book", "zz", vec![("title", json!("gone"))]));
    items.push(("crate", "c1", vec![("label", json!("x"))]));
    items.push(("crate", "c2", vec![]));
    items.push(("crate", "c3", vec![]));
    put(&mut store, &items);
    retract(&mut store, "book", "zz");
    retract(&mut store, "crate", "c3");
    // Version 2: every kind of an object type's members.
    let mut v2 = without_crate(2);
    v2["value_types"]["color"]["enum"] = json!(["red"]);
    v2["grants"][0]["read"] = json!(["book", "box"]);
    v2["object_types"]["box"] =
        json!({"owner":"ontology","primary_key":{"from":"$action_id"},"properties":{}});
    let book = &mut v2["object_types"]["book"]["properties"];
    book.as_object_mut().unwrap().remove("note");
    book["title"]["description"] = json!("the title");
    book["summary"]["max_bytes"] = json!(5);
    book["wide"]["max_bytes"] = json!(50);
    book["pages"]["status"] = json!("deprecated");
    book["isbn"] = json!({"type":"string","required":true});
    book["shelf_no"] = json!({"type":"integer"});
    let plan = store.plan_schema(&bytes(&v2)).unwrap();
    let p = "/object_types/book/properties";
    assert_eq!(
        summary(&plan),
        vec![
            row("changed", "/grants", false, 0),
            row("narrowed", &format!("{p}/color"), true, 53),
            row("required", &format!("{p}/isbn"), true, 105),
            row("removed", &format!("{p}/note"), true, 3),
            row("deprecated", &format!("{p}/pages"), true, 11),
            row("added", &format!("{p}/shelf_no"), false, 0),
            row("narrowed", &format!("{p}/summary"), true, 15),
            row("changed", &format!("{p}/title"), false, 0),
            row("added", "/object_types/box", false, 0),
            row("removed", "/object_types/crate", true, 2),
            row("changed", "/value_types/color", false, 0),
        ]
    );
    // Keys in byte order, cut after 100; additive changes list none.
    assert_eq!(plan.changes[2].keys, keys[..100].to_vec());
    assert_eq!(plan.changes[3].keys, vec!["b000", "b001", "b002"]);
    assert_eq!(plan.changes[9].keys, vec!["c1", "c2"]);
    assert!(plan.changes[5].keys.is_empty() && plan.changes[0].keys.is_empty());
    assert!(plan.changes.iter().all(|c| c.migration.is_none()));
    assert!(plan.breaking);
    assert_eq!(
        plan.uncovered,
        vec![
            format!("{p}/color"),
            format!("{p}/isbn"),
            format!("{p}/note"),
            format!("{p}/pages"),
            format!("{p}/summary"),
            "/object_types/crate".to_string(),
        ]
    );
    // The answer's shape and its digest: stable over two calls.
    let value = plan.to_value();
    assert_eq!(value["from"], json!({"version":1,"sha256":pin1.sha256}));
    assert_eq!(value["to"]["version"], 2);
    let members: Vec<&String> = value["changes"][1].as_object().unwrap().keys().collect();
    assert_eq!(
        members,
        vec!["breaking", "heads", "keys", "kind", "migration", "pointer"]
    );
    let digest = plan.sha256();
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(store.plan_schema(&bytes(&v2)).unwrap().sha256(), digest);
    // Covered: each change names the first migration that covers it.
    let mut covered = v2.clone();
    covered["migrations"] = json!([
        {"drop":{"object_type":"ghost"}},
        {"retire":{"object_type":"crate","with":"archive"}},
        {"drop":{"object_type":"crate"}},
        {"drop":{"object_type":"book","property":"note"}},
        {"retire":{"object_type":"book","property":"pages","with":"deprecate"}},
        {"backfill":{"object_type":"book","property":"isbn","value":"none"}},
        {"narrow":{"object_type":"book","property":"color","value":"red"}},
        {"narrow":{"object_type":"book","property":"summary","value":null}}
    ]);
    let plan2 = store.plan_schema(&bytes(&covered)).unwrap();
    let migrations: Vec<Option<usize>> = plan2.changes.iter().map(|c| c.migration).collect();
    assert_eq!(
        migrations,
        vec![
            None,
            Some(6),
            Some(5),
            Some(3),
            Some(4),
            None,
            Some(7),
            None,
            None,
            Some(1),
            None
        ]
    );
    assert!(plan2.uncovered.is_empty() && plan2.breaking);
    assert_ne!(plan2.sha256(), digest);
    // One more touched head changes the digest.
    put(
        &mut store,
        &[(
            "book",
            "b105",
            vec![("title", json!("x")), ("color", json!("blue"))],
        )],
    );
    let more = store.plan_schema(&bytes(&v2)).unwrap();
    assert_eq!(more.changes[1].heads, 54);
    assert_ne!(more.sha256(), digest);
    // A deprecated type, a changed type and a removed value type.
    let mut v3 = shelf(2);
    v3["object_types"]["book"]["status"] = json!("deprecated");
    v3["object_types"]["crate"]["title"] = json!("label");
    v3["value_types"].as_object_mut().unwrap().remove("size");
    assert_eq!(
        summary(&store.plan_schema(&bytes(&v3)).unwrap()),
        vec![
            row("deprecated", "/object_types/book", true, 106),
            row("changed", "/object_types/crate", false, 0),
            row("removed", "/value_types/size", true, 0),
        ]
    );
    // Namespace and scope keys touch every head of the file.
    let mut v4 = shelf(2);
    v4["namespace"]["account"] = json!("other");
    v4["scope_keys"] = json!(["room"]);
    let plan4 = store.plan_schema(&bytes(&v4)).unwrap();
    assert_eq!(
        summary(&plan4),
        vec![
            row("changed", "/namespace", true, 108),
            row("changed", "/scope_keys", true, 108),
        ]
    );
    assert_eq!(plan4.uncovered, vec!["/namespace", "/scope_keys"]);
    assert_eq!(plan4.changes[0].keys, keys[..100].to_vec());
}

#[test]
fn a_removed_type_or_property_installs_with_drop_and_is_refused_without() {
    // spec: specs/ont/schema-plan.md#R8
    // spec: specs/ont/schema-plan.md#R9
    let t = Temp::new();
    let mut store = seeded(&t);
    let pin1 = store.schema_set().pin("shelf").unwrap().clone();
    let before = state(&t.dir());
    let mut v2 = without_crate(2);
    v2["object_types"]["book"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("note");
    let target = t.target();
    // Without the migrations: migration_missing before any copy.
    let refusal = store.install_planned(&bytes(&v2), &accepted("req-1"), Some(&target));
    assert_eq!(refused(refusal), "migration_missing");
    assert_eq!(state(&t.dir()), before);
    assert!(!target.exists());
    // With them but without the accepting request: plan_not_accepted.
    v2["migrations"] = json!([
        {"drop":{"object_type":"crate"}},
        {"drop":{"object_type":"book","property":"note"}}
    ]);
    let refusal = store.install_planned(&bytes(&v2), &install(), Some(&target));
    assert_eq!(refused(refusal), "plan_not_accepted");
    assert_eq!(state(&t.dir()), before);
    assert!(!target.exists());
    // Accepted: one row a changed head, under version 2.
    let planned = store
        .install_planned(&bytes(&v2), &accepted("req-1"), Some(&target))
        .unwrap();
    let digest = planned.plan.sha256();
    assert!(planned.changed && planned.backed_up);
    assert_eq!(planned.pin.version, 2);
    assert_eq!(planned.migrated, 3);
    verify_copy(&target, &pin1).unwrap();
    for key in ["c1", "c2"] {
        let head = store.head("shelf", "crate", key).unwrap().unwrap();
        assert!(head.retracted && head.fields.is_empty());
        let rows = store.history("shelf", "crate", key).unwrap();
        let last = rows.last().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(last.change, Change::Retraction);
        assert_eq!(last.revision, "schema-2");
        assert_eq!(last.source_revision, digest);
        assert_eq!(last.supersedes.as_deref(), Some("r1"));
        assert_eq!(last.schema.version, 2);
        assert_eq!(last.ingested_at, 9);
        assert_eq!((last.observed_at, last.fresh_until), (5, 50));
        assert_eq!(last.lineage.artifact_sha256, digest);
        assert_eq!(last.lineage.pointer, "/migrations/0");
    }
    let b1 = store.head("shelf", "book", "b1").unwrap().unwrap();
    assert!(!b1.fields.contains_key("note") && b1.fields.contains_key("color"));
    let last = store.history("shelf", "book", "b1").unwrap().pop().unwrap();
    assert_eq!(last.change, Change::Update);
    assert_eq!(last.changes, BTreeMap::from([("note".to_string(), None)]));
    assert_eq!(last.lineage.pointer, "/migrations/1");
    // A head without the property is left as it was.
    assert_eq!(store.history("shelf", "book", "b2").unwrap().len(), 1);
    // The install row holds the digest and the request; the views follow v2.
    let (plan_sha256, request): (Option<String>, Option<String>) = store
        .reader("shelf")
        .unwrap()
        .query_row(
            "SELECT plan_sha256,request FROM schema_installs WHERE version=2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(plan_sha256.as_deref(), Some(digest.as_str()));
    assert_eq!(request.as_deref(), Some("req-1"));
    let columns = view_columns(&store, "object_book").unwrap();
    assert!(!columns.contains(&"note".to_string()) && columns.contains(&"title".to_string()));
    assert_eq!(view_columns(&store, "object_crate"), None);
    // The same bytes again: a no-op, nothing copied.
    std::fs::remove_file(&target).unwrap();
    let again = store
        .install_planned(&bytes(&v2), &install(), Some(&target))
        .unwrap();
    assert!(!again.changed && !again.backed_up && again.migrated == 0);
    assert!(!target.exists());
}

#[test]
fn a_retired_type_installs_with_deprecate_or_archive_and_is_refused_without() {
    // spec: specs/ont/schema-plan.md#R8
    // spec: specs/ont/schema-plan.md#R9
    let t = Temp::new();
    let mut store = seeded(&t);
    let before = state(&t.dir());
    let mut v2 = without_crate(2);
    v2["object_types"]["book"]["properties"]["pages"]["status"] = json!("deprecated");
    let refusal = store.install_planned(&bytes(&v2), &accepted("req-1"), Some(&t.target()));
    assert_eq!(refused(refusal), "migration_missing");
    assert_eq!(state(&t.dir()), before);
    assert!(!t.target().exists());
    v2["migrations"] = json!([
        {"retire":{"object_type":"crate","with":"archive"}},
        {"retire":{"object_type":"book","property":"pages","with":"deprecate"}}
    ]);
    let planned = store
        .install_planned(&bytes(&v2), &accepted("req-1"), None)
        .unwrap();
    assert!(planned.changed && !planned.backed_up);
    assert_eq!(planned.migrated, 0);
    let after = state(&t.dir());
    assert_eq!(after["history"], before["history"]);
    assert_eq!(after["heads"], before["heads"]);
    // The archived heads stay readable by `head`, outside every view.
    let c1 = store.head("shelf", "crate", "c1").unwrap().unwrap();
    assert!(!c1.retracted && c1.revision == "r1");
    assert_eq!(view_columns(&store, "object_crate"), None);
    // Undeprecated is not breaking: no request needed.
    let v3 = without_crate(3);
    let plan = store.plan_schema(&bytes(&v3)).unwrap();
    assert_eq!(
        summary(&plan),
        vec![row(
            "undeprecated",
            "/object_types/book/properties/pages",
            false,
            0
        )]
    );
    store
        .install_planned(&bytes(&v3), &install(), None)
        .unwrap();
    // A deprecated type: refused without retire, installed with it.
    let mut v4 = without_crate(4);
    v4["object_types"]["book"]["status"] = json!("deprecated");
    let refusal = store.install_planned(&bytes(&v4), &accepted("req-2"), None);
    assert_eq!(refused(refusal), "migration_missing");
    v4["migrations"] = json!([{"retire":{"object_type":"book","with":"deprecate"}}]);
    let planned = store
        .install_planned(&bytes(&v4), &accepted("req-2"), None)
        .unwrap();
    assert_eq!(planned.plan.changes[0].heads, 3);
    assert_eq!(planned.plan.changes[0].migration, Some(0));
    assert_eq!(planned.migrated, 0);
    assert_eq!(state(&t.dir())["history"], before["history"]);
}

#[test]
fn a_required_property_installs_with_backfill_and_is_refused_without() {
    // spec: specs/ont/schema-plan.md#R8
    // spec: specs/ont/schema-plan.md#R9
    let t = Temp::new();
    let mut store = seeded(&t);
    let before = state(&t.dir());
    let mut v2 = shelf(2);
    v2["object_types"]["book"]["properties"]["isbn"] = json!({"type":"string","required":true});
    let refusal = store.install_planned(&bytes(&v2), &accepted("req-1"), Some(&t.target()));
    assert_eq!(refused(refusal), "migration_missing");
    assert_eq!(state(&t.dir()), before);
    v2["migrations"] =
        json!([{"backfill":{"object_type":"book","property":"isbn","value":"unknown"}}]);
    let refusal = store.install_planned(&bytes(&v2), &install(), Some(&t.target()));
    assert_eq!(refused(refusal), "plan_not_accepted");
    assert_eq!(state(&t.dir()), before);
    assert!(!t.target().exists());
    let planned = store
        .install_planned(&bytes(&v2), &accepted("req-1"), Some(&t.target()))
        .unwrap();
    assert_eq!(planned.migrated, 3);
    for key in ["b1", "b2", "b3"] {
        let head = store.head("shelf", "book", key).unwrap().unwrap();
        assert_eq!(head.fields["isbn"], Knowledge::Value(json!("unknown")));
        let rows = store.history("shelf", "book", key).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].change, Change::Update);
        assert_eq!(rows[1].lineage.pointer, "/migrations/0");
    }
    // The crates are untouched.
    assert_eq!(store.history("shelf", "crate", "c1").unwrap().len(), 1);
}

#[test]
fn a_narrowed_property_installs_with_narrow_and_is_refused_without() {
    // spec: specs/ont/schema-plan.md#R8
    // spec: specs/ont/schema-plan.md#R9
    let t = Temp::new();
    let mut store = seeded(&t);
    let before = state(&t.dir());
    let mut v2 = shelf(2);
    v2["value_types"]["color"]["enum"] = json!(["red"]);
    let book = &mut v2["object_types"]["book"]["properties"];
    book["summary"]["max_bytes"] = json!(5);
    book["isbn"] = json!({"type":"string","required":true});
    v2["migrations"] =
        json!([{"backfill":{"object_type":"book","property":"isbn","value":"none"}}]);
    let refusal = store.install_planned(&bytes(&v2), &accepted("req-1"), Some(&t.target()));
    assert_eq!(refused(refusal), "migration_missing");
    assert_eq!(state(&t.dir()), before);
    assert!(!t.target().exists());
    v2["migrations"] = json!([
        {"narrow":{"object_type":"book","property":"color","value":"red"}},
        {"narrow":{"object_type":"book","property":"summary","value":null}},
        {"backfill":{"object_type":"book","property":"isbn","value":"none"}}
    ]);
    let planned = store
        .install_planned(&bytes(&v2), &accepted("req-1"), Some(&t.target()))
        .unwrap();
    assert_eq!(planned.migrated, 3);
    // b1: a refused color and summary and no isbn, one row for all three.
    let b1 = store.history("shelf", "book", "b1").unwrap();
    assert_eq!(b1.len(), 2);
    assert_eq!(
        b1[1].changes,
        BTreeMap::from([
            ("color".to_string(), Some(Knowledge::Value(json!("red")))),
            ("isbn".to_string(), Some(Knowledge::Value(json!("none")))),
            ("summary".to_string(), None),
        ])
    );
    assert_eq!(b1[1].lineage.pointer, "/migrations/0");
    // b2: only its missing isbn changes; its admitted values stay.
    let b2 = store.history("shelf", "book", "b2").unwrap();
    assert_eq!(b2.len(), 2);
    assert_eq!(
        b2[1].changes,
        BTreeMap::from([("isbn".to_string(), Some(Knowledge::Value(json!("none"))))])
    );
    assert_eq!(b2[1].lineage.pointer, "/migrations/2");
    let head = store.head("shelf", "book", "b2").unwrap().unwrap();
    assert_eq!(head.fields["color"], Knowledge::Value(json!("red")));
    assert_eq!(head.fields["summary"], Knowledge::Value(json!("abc")));
    // A narrow whose value the new version refuses is refused at check.
    let mut v3 = shelf(3);
    v3["value_types"]["color"]["enum"] = json!(["red"]);
    v3["migrations"] = json!([{"narrow":{"object_type":"book","property":"color","value":"blue"}}]);
    let e = store.plan_schema(&bytes(&v3)).unwrap_err();
    assert_eq!(e.violations[0].code, "invalid_migration");
}

/// A schema of the made-up domain `domain` declaring `types`.
fn tiny(domain: &str, version: u64, types: &[&str]) -> Vec<u8> {
    let object_types: serde_json::Map<String, Value> = types
        .iter()
        .map(|t| {
            (
                t.to_string(),
                json!({"owner":"ontology","primary_key":{"from":"$action_id"},
                    "properties":{"label":{"type":"string"}}}),
            )
        })
        .collect();
    bytes(&json!({
        "format":"ontology-schema/v1","domain":domain,"version":version,
        "namespace":{"instance":"test","account":domain},
        "object_types":object_types,
        "grants":[{"principal":"agent","scope":{},"read":types,"derive":[],"actions":[]}]
    }))
}

#[test]
fn installs_lock_the_directory_and_refuse_a_stale_set() {
    // spec: specs/ont/schema-plan.md#R10
    let t = Temp::new();
    let dir = t.dir();
    let mut setup = Store::open(&dir).unwrap();
    setup
        .install_schema(&tiny("alpha", 1, &["a_thing"]), &install())
        .unwrap();
    setup
        .install_schema(&tiny("beta", 1, &["b_thing"]), &install())
        .unwrap();
    // Two stores add one type name, `extra`, to two domains.
    let mut first = Store::open(&dir).unwrap();
    let mut second = Store::open(&dir).unwrap();
    first
        .install_schema(&tiny("alpha", 2, &["a_thing", "extra"]), &install())
        .unwrap();
    let beta2 = tiny("beta", 2, &["b_thing", "extra"]);
    assert_eq!(
        second.install_schema(&beta2, &install()).unwrap_err().code,
        "store_busy"
    );
    assert_eq!(
        refused(second.install_planned(&beta2, &install(), None)),
        "store_busy"
    );
    // The store still opens, with the first install only.
    let opened = Store::open(&dir).unwrap();
    assert_eq!(opened.schema_set().pin("alpha").unwrap().version, 2);
    assert_eq!(opened.schema_set().pin("beta").unwrap().version, 1);
    // A domain file made after the open is a stale set too.
    let mut third = Store::open(&dir).unwrap();
    first
        .install_schema(&tiny("gamma", 1, &["g_thing"]), &install())
        .unwrap();
    assert_eq!(
        third
            .install_schema(&tiny("beta", 2, &["b_thing", "b_more"]), &install())
            .unwrap_err()
            .code,
        "store_busy"
    );
    // A held lock: every install is store_busy; a plan and an open are not.
    let mut fourth = Store::open(&dir).unwrap();
    let held = std::fs::File::open(&dir).unwrap();
    held.try_lock().unwrap();
    let beta3 = tiny("beta", 2, &["b_thing", "b_more"]);
    assert_eq!(
        fourth.install_schema(&beta3, &install()).unwrap_err().code,
        "store_busy"
    );
    assert_eq!(
        refused(fourth.install_planned(&beta3, &install(), None)),
        "store_busy"
    );
    let delta = tiny("delta", 1, &["d_thing"]);
    let carried = CarriedInstall {
        version: 1,
        sha256: ont_core::schema::Schema::check_bytes(&delta, &Default::default())
            .unwrap()
            .pin()
            .sha256
            .clone(),
        bytes: delta.clone(),
        install: install(),
    };
    assert_eq!(
        fourth
            .carry("delta", std::slice::from_ref(&carried), |_| Ok(()))
            .unwrap_err()
            .code,
        "store_busy"
    );
    assert!(fourth.plan_schema(&beta3).is_ok());
    assert!(Store::open(&dir).is_ok());
    drop(held);
    fourth.install_schema(&beta3, &install()).unwrap();
    fourth.carry("delta", &[carried], |_| Ok(())).unwrap();
    assert_eq!(
        Store::open(&dir).unwrap().domains(),
        vec!["alpha", "beta", "delta", "gamma"]
    );
}

#[test]
fn a_link_at_a_new_domain_file_is_store_path_is_symlink() {
    // spec: specs/ont/schema-plan.md#R11
    let t = Temp::new();
    let mut store = Store::open(&t.dir()).unwrap();
    let link = t.dir().join("shelf.sqlite");
    let elsewhere = t.0.join("elsewhere.sqlite");
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let v1 = bytes(&shelf(1));
    assert_eq!(
        store.install_schema(&v1, &install()).unwrap_err().code,
        "store_path_is_symlink"
    );
    assert_eq!(
        refused(store.install_planned(&v1, &install(), None)),
        "store_path_is_symlink"
    );
    // The link is left; nothing was made at its target.
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(!elsewhere.exists());
    assert!(store.domains().is_empty());
}

/// `shelf` at `version` with the interface `thing`, implemented by `crate`
/// and a type `box`, and a type `hold` that refers to it three ways.
fn held(version: u64) -> Value {
    let mut v = shelf(version);
    v["interfaces"] = json!({"thing":{"properties":{}}});
    let types = &mut v["object_types"];
    types["crate"]["implements"] = json!(["thing"]);
    types["box"] = json!({"owner":"ontology","primary_key":{"from":"$action_id"},
        "implements":["thing"],"properties":{}});
    types["hold"] = json!({"owner":"ontology","primary_key":{"from":"$action_id"},
    "properties":{
        "item":{"type":{"ref":"thing"}},
        "items":{"type":{"array":{"ref":"thing"}}},
        "spot":{"type":{"struct":{"at":{"ref":"thing"}}}}
    }});
    v
}
/// The id of the crate `c1`.
fn crate_c1() -> Value {
    json!({"object_type":"crate","namespace":{"instance":"test","account":"shelf"},"native_key":"c1"})
}
/// The `narrowed` changes of a plan, as `summary` reads them.
fn narrowed_rows(plan: &ont_sql::Plan) -> Vec<(&'static str, String, bool, u64)> {
    summary(plan)
        .into_iter()
        .filter(|c| c.0 == "narrowed")
        .collect()
}

#[test]
fn r4_a_shrunk_interface_narrows_its_references() {
    // spec: specs/ont/schema-plan.md#R4
    // spec: specs/ont/schema-plan.md#R5
    // spec: specs/ont/schema-plan.md#R6
    let t = Temp::new();
    let mut store = Store::open(&t.dir()).unwrap();
    store.install_schema(&bytes(&held(1)), &install()).unwrap();
    let c1 = crate_c1();
    put(
        &mut store,
        &[
            ("crate", "c1", vec![]),
            ("box", "x1", vec![]),
            (
                "hold",
                "h1",
                vec![
                    ("item", c1.clone()),
                    ("items", json!([c1.clone()])),
                    ("spot", json!({"at": c1})),
                ],
            ),
        ],
    );
    let before = state(&t.dir());
    let refs = [
        "/object_types/hold/properties/item",
        "/object_types/hold/properties/items",
        "/object_types/hold/properties/spot",
    ];
    let expected: Vec<_> = refs.iter().map(|p| row("narrowed", p, true, 1)).collect();
    let check = |plan: &ont_sql::Plan| {
        assert_eq!(narrowed_rows(plan), expected);
        for change in plan.changes.iter().filter(|c| c.kind == "narrowed") {
            assert_eq!(change.keys, vec!["h1".to_string()]);
            assert_eq!(change.migration, None);
        }
        assert_eq!(plan.uncovered, refs.map(str::to_string).to_vec());
        assert!(plan.breaking);
    };
    // `crate` no longer implements `thing`.
    let mut shrunk = held(2);
    shrunk["object_types"]["crate"]
        .as_object_mut()
        .unwrap()
        .remove("implements");
    check(&store.plan_schema(&bytes(&shrunk)).unwrap());
    // The interface removed, `thing` an object type of its own.
    let mut gone = held(2);
    gone.as_object_mut().unwrap().remove("interfaces");
    for ty in ["crate", "box"] {
        gone["object_types"][ty]
            .as_object_mut()
            .unwrap()
            .remove("implements");
    }
    gone["object_types"]["thing"] =
        json!({"owner":"ontology","primary_key":{"from":"$action_id"},"properties":{}});
    let plan = store.plan_schema(&bytes(&gone)).unwrap();
    check(&plan);
    let removed: Vec<_> = summary(&plan)
        .into_iter()
        .filter(|c| c.1 == "/interfaces/thing")
        .collect();
    assert_eq!(removed, vec![row("removed", "/interfaces/thing", true, 0)]);
    // The gate: uncovered, then without a request, then installed.
    let refusal = store.install_planned(&bytes(&shrunk), &accepted("req-1"), Some(&t.target()));
    assert_eq!(refused(refusal), "migration_missing");
    assert_eq!(state(&t.dir()), before);
    assert!(!t.target().exists());
    shrunk["migrations"] = json!([
        {"narrow":{"object_type":"hold","property":"item","value":null}},
        {"narrow":{"object_type":"hold","property":"items","value":null}},
        {"narrow":{"object_type":"hold","property":"spot","value":null}}
    ]);
    let plan = store.plan_schema(&bytes(&shrunk)).unwrap();
    assert!(plan.uncovered.is_empty());
    let migrations: Vec<_> = plan
        .changes
        .iter()
        .filter(|c| c.kind == "narrowed")
        .map(|c| c.migration)
        .collect();
    assert_eq!(migrations, vec![Some(0), Some(1), Some(2)]);
    let refusal = store.install_planned(&bytes(&shrunk), &install(), Some(&t.target()));
    assert_eq!(refused(refusal), "plan_not_accepted");
    assert_eq!(state(&t.dir()), before);
    let planned = store
        .install_planned(&bytes(&shrunk), &accepted("req-1"), Some(&t.target()))
        .unwrap();
    assert_eq!(planned.migrated, 1);
    let head = store.head("shelf", "hold", "h1").unwrap().unwrap();
    assert!(head.fields.is_empty(), "{:?}", head.fields);
    // An added implementer narrows nothing.
    let t2 = Temp::new();
    let mut fresh = Store::open(&t2.dir()).unwrap();
    fresh.install_schema(&bytes(&held(1)), &install()).unwrap();
    put(
        &mut fresh,
        &[
            ("crate", "c1", vec![]),
            ("hold", "h1", vec![("item", crate_c1())]),
        ],
    );
    let mut wider = held(2);
    wider["object_types"]["book"]["implements"] = json!(["thing"]);
    let plan = fresh.plan_schema(&bytes(&wider)).unwrap();
    assert!(narrowed_rows(&plan).is_empty(), "{:?}", summary(&plan));
    assert!(!plan.breaking);
    assert!(plan.uncovered.is_empty());
}

#[test]
fn r17_stripping_a_restricted_mark_is_breaking_and_adding_one_is_not() {
    // spec: specs/ont/schema-plan.md#R4
    // spec: specs/ont/schema-plan.md#R17
    let t = Temp::new();
    let mut store = seeded(&t);
    // Adding the mark: one additive change, installed without a request.
    let mut v2 = shelf(2);
    v2["object_types"]["book"]["properties"]["note"]["restricted"] = json!(true);
    let plan = store.plan_schema(&bytes(&v2)).unwrap();
    assert_eq!(
        summary(&plan),
        vec![row(
            "restricted_added",
            "/object_types/book/properties/note",
            false,
            0
        )]
    );
    assert!(!plan.breaking && plan.uncovered.is_empty());
    let planned = store
        .install_planned(&bytes(&v2), &install(), None)
        .unwrap();
    assert!(planned.changed && planned.migrated == 0);
    // Stripping it: breaking, touching no head, covered by no migration and
    // never uncovered; an install without a request is refused.
    let v3 = shelf(3);
    let plan = store.plan_schema(&bytes(&v3)).unwrap();
    assert_eq!(
        summary(&plan),
        vec![row(
            "restricted_removed",
            "/object_types/book/properties/note",
            true,
            0
        )]
    );
    assert!(plan.breaking && plan.uncovered.is_empty());
    assert_eq!(plan.changes[0].migration, None);
    let before = state(&t.dir());
    let refusal = store.install_planned(&bytes(&v3), &install(), None);
    assert_eq!(refused(refusal), "plan_not_accepted");
    assert_eq!(state(&t.dir()), before);
    let planned = store
        .install_planned(&bytes(&v3), &accepted("req-strip"), None)
        .unwrap();
    assert!(planned.changed && planned.plan.breaking);
    // A mark and a description changed together: the mark is R17's change,
    // the description `changed`.
    let mut v4 = shelf(4);
    v4["object_types"]["book"]["properties"]["note"]["restricted"] = json!(true);
    v4["object_types"]["book"]["properties"]["note"]["description"] = json!("A note.");
    let kinds: Vec<&str> = store
        .plan_schema(&bytes(&v4))
        .unwrap()
        .changes
        .iter()
        .map(|c| c.kind)
        .collect();
    assert_eq!(kinds, vec!["changed", "restricted_added"]);
}
