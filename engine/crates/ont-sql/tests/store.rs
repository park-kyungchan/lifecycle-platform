//! The second store core: synthetic schemas of the made-up domains `alpha`
//! and `beta`, temporary directories only.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::{Connection, params};
use ont_sql::{
    ActionLogQuery, ActionRow, DomainRead, DomainWrite, Edit, FnCall, HEADS_BY_KEYS_MAX,
    HeadAccess, HeadWithRow, Install, InstallProvenance, LoggedAction, Refusal,
    RefusedActionsQuery, SqlCell, Store, StoreBackend, fold,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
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
            "ont-sql-{}-{nonce}-{}",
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

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
    )
    .unwrap()
}
fn alpha() -> Vec<u8> {
    fixture("alpha.schema.json")
}
fn install() -> Install {
    Install {
        installed_at: 1,
        ..Install::default()
    }
}
fn store_with(dir: &Path, schemas: &[&str]) -> Store {
    let mut store = Store::open(dir).unwrap();
    for name in schemas {
        store.install_schema(&fixture(name), &install()).unwrap();
    }
    store
}
fn namespace(account: &str) -> Namespace {
    Namespace {
        instance: "test".into(),
        account: account.into(),
    }
}
fn scope() -> Scope {
    Scope::Domain {
        namespace: namespace("alpha"),
        domain: "alpha".into(),
        keys: BTreeMap::from([("team".to_string(), "red".to_string())]),
    }
}
fn value(v: Value) -> Knowledge {
    Knowledge::Value(v)
}
fn fields(items: &[(&str, Knowledge)]) -> BTreeMap<String, Knowledge> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}
fn obs(
    revision: &str,
    change: Change,
    supersedes: Option<&str>,
    fields: BTreeMap<String, Knowledge>,
) -> Observation {
    Observation {
        revision: revision.into(),
        source_revision: format!("src-{revision}"),
        observed_at: 10,
        fresh_until: 20,
        change,
        supersedes: supersedes.map(str::to_string),
        coverage: Coverage::Complete,
        fields,
        lineage: Lineage {
            artifact_sha256: "0".repeat(64),
            pointer: format!("/{revision}"),
        },
    }
}
fn edit(object_type: &str, key: &str, observation: Observation) -> Edit {
    Edit {
        object_type: object_type.into(),
        key: key.into(),
        scope: scope(),
        observation,
        ingested_at: 30,
    }
}
fn append(store: &mut Store, e: &Edit) -> Result<i64, Refusal> {
    store.write("alpha", |w| w.append(e))
}
fn shelf_ref(key: &str) -> Value {
    json!({"object_type": "shelf", "namespace": {"instance": "test", "account": "alpha"}, "native_key": key})
}
fn shelf(store: &mut Store, key: &str) -> i64 {
    let e = edit(
        "shelf",
        key,
        obs(
            "r1",
            Change::Initial,
            None,
            fields(&[("label", value(json!(key)))]),
        ),
    );
    append(store, &e).unwrap()
}
fn columns(c: &Connection, view: &str) -> Vec<String> {
    let stmt = c.prepare(&format!("SELECT * FROM \"{view}\"")).unwrap();
    stmt.column_names().iter().map(|s| s.to_string()).collect()
}
fn strings(c: &Connection, sql: &str) -> Vec<String> {
    let mut stmt = c.prepare(sql).unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
fn count(c: &Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}
fn code(r: Result<i64, Refusal>) -> (String, Vec<(String, String)>) {
    let e = r.unwrap_err();
    (
        e.code.to_string(),
        e.violations
            .iter()
            .map(|v| (v.code.to_string(), v.pointer.clone()))
            .collect(),
    )
}
fn refuse(store: &mut Store, e: Edit) -> (String, Vec<(String, String)>) {
    code(append(store, &e))
}
fn violation(c: &str, p: &str) -> (String, Vec<(String, String)>) {
    (
        "schema_violation".into(),
        vec![(c.to_string(), p.to_string())],
    )
}
fn plain(c: &str) -> (String, Vec<(String, String)>) {
    (c.to_string(), Vec::new())
}

#[test]
fn fold_absent_key_missing_and_value() {
    // spec: specs/ont/store-sql.md#R9
    // spec: specs/ont/store-sql.md#R10
    // spec: specs/ont/store-sql.md#R11
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let o1 = obs(
        "r1",
        Change::Initial,
        None,
        fields(&[("a", value(json!(1))), ("b", value(json!("x")))]),
    );
    let o2 = obs(
        "r2",
        Change::Update,
        Some("r1"),
        fields(&[("a", value(json!(2))), ("b", Knowledge::Missing)]),
    );
    let o3 = obs(
        "r3",
        Change::Update,
        Some("r2"),
        fields(&[("a", value(json!(2)))]),
    );
    for o in [&o1, &o2, &o3] {
        append(&mut store, &edit("tag", "k1", o.clone())).unwrap();
    }
    let rows = store.history("alpha", "tag", "k1").unwrap();
    let changes: Vec<_> = rows.iter().map(|r| r.changes.clone()).collect();
    assert_eq!(
        changes,
        vec![
            BTreeMap::from([
                ("a".to_string(), Some(value(json!(1)))),
                ("b".to_string(), Some(value(json!("x")))),
            ]),
            BTreeMap::from([
                ("a".to_string(), Some(value(json!(2)))),
                ("b".to_string(), Some(Knowledge::Missing)),
            ]),
            BTreeMap::from([("b".to_string(), None)]),
        ]
    );
    assert_eq!(fold(&rows), vec![o1.clone(), o2.clone(), o3.clone()]);
    let head = store.head("alpha", "tag", "k1").unwrap().unwrap();
    assert_eq!(head.fields, o3.fields);
    assert_eq!(head.fields, fold(&rows).last().unwrap().fields);
    assert_eq!(head.sequence, rows[2].sequence);
    assert!(!head.retracted);
    // spec: specs/ont/store-sql.md#R18
    let reader = store.reader("alpha").unwrap();
    let (a, b): (Option<i64>, Option<String>) = reader
        .query_row("SELECT a, b FROM object_tag WHERE _key='k1'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((a, b), (Some(2), None));
    // A retraction, then an initial.
    let o4 = obs("r4", Change::Retraction, Some("r3"), BTreeMap::new());
    let o5 = obs(
        "r5",
        Change::Initial,
        None,
        fields(&[("b", value(json!("y")))]),
    );
    append(&mut store, &edit("tag", "k1", o4.clone())).unwrap();
    let retracted = store.head("alpha", "tag", "k1").unwrap().unwrap();
    assert!(retracted.retracted);
    assert!(retracted.fields.is_empty());
    assert_eq!(count(&reader, "SELECT count(*) FROM object_tag"), 0);
    append(&mut store, &edit("tag", "k1", o5.clone())).unwrap();
    let rows = store.history("alpha", "tag", "k1").unwrap();
    assert_eq!(rows[3].changes, BTreeMap::from([("a".to_string(), None)]));
    assert_eq!(
        rows[4].changes,
        BTreeMap::from([("b".to_string(), Some(value(json!("y"))))])
    );
    assert_eq!(fold(&rows), vec![o1, o2, o3, o4, o5.clone()]);
    let head = store.head("alpha", "tag", "k1").unwrap().unwrap();
    assert!(!head.retracted);
    assert_eq!(head.fields, o5.fields);
    let (a, b): (Option<i64>, Option<String>) = reader
        .query_row("SELECT a, b FROM object_tag WHERE _key='k1'", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((a, b), (None, Some("y".to_string())));
    assert!(store.history("alpha", "tag", "nope").unwrap().is_empty());
    assert!(store.head("alpha", "tag", "nope").unwrap().is_none());
    assert_eq!(
        store.history("gamma", "tag", "k1").unwrap_err().code,
        "unknown_domain"
    );
    assert_eq!(
        store.head("gamma", "tag", "k1").unwrap_err().code,
        "unknown_domain"
    );
}

#[test]
fn head_and_history_in_one_transaction() {
    // spec: specs/ont/store-sql.md#R12
    // spec: specs/ont/store-sql.md#R14
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let e1 = edit(
        "shelf",
        "s1",
        obs(
            "r1",
            Change::Initial,
            None,
            fields(&[("label", value(json!("one")))]),
        ),
    );
    let refused = store.write("alpha", |w| {
        w.append(&e1)?;
        Err::<(), _>(Refusal {
            code: "invalid_request",
            violations: Vec::new(),
        })
    });
    assert_eq!(refused.unwrap_err().code, "invalid_request");
    let reader = store.reader("alpha").unwrap();
    assert_eq!(count(&reader, "SELECT count(*) FROM heads"), 0);
    assert_eq!(count(&reader, "SELECT count(*) FROM history"), 0);
    let moved = edit(
        "shelf",
        "s1",
        obs(
            "r2",
            Change::Update,
            Some("zz"),
            fields(&[("label", value(json!("two")))]),
        ),
    );
    let refused = store.write("alpha", |w| {
        w.append(&e1)?;
        w.append(&moved)
    });
    assert_eq!(refused.unwrap_err().code, "revision_conflict");
    assert_eq!(count(&reader, "SELECT count(*) FROM heads"), 0);
    assert_eq!(count(&reader, "SELECT count(*) FROM history"), 0);
    let e2 = edit(
        "shelf",
        "s1",
        obs(
            "r2",
            Change::Update,
            Some("r1"),
            fields(&[("label", value(json!("two")))]),
        ),
    );
    let seqs = store
        .write("alpha", |w| Ok((w.append(&e1)?, w.append(&e2)?)))
        .unwrap();
    let (last_seq, last_rev): (i64, String) = reader
        .query_row(
            "SELECT sequence, revision FROM history ORDER BY sequence DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let (head_seq, head_rev): (i64, String) = reader
        .query_row(
            "SELECT sequence, revision FROM heads WHERE type='shelf' AND key='s1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((head_seq, head_rev.as_str()), (last_seq, last_rev.as_str()));
    assert_eq!((seqs.1, "r2"), (last_seq, last_rev.as_str()));
    assert_eq!(count(&reader, "SELECT count(*) FROM history"), 2);
    assert_eq!(
        store.write("gamma", |_| Ok(())).unwrap_err().code,
        "unknown_domain"
    );
}

#[test]
fn trial_rolls_back_and_a_step_rolls_back_to_its_savepoint() {
    // spec: specs/ont/store-sql.md#R39
    // spec: specs/ont/store-sql.md#R40
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let label = |v: &str| fields(&[("label", value(json!(v)))]);
    let e1 = edit(
        "shelf",
        "s1",
        obs("r1", Change::Initial, None, label("one")),
    );
    let e2 = edit(
        "shelf",
        "s2",
        obs("r1", Change::Initial, None, label("two")),
    );
    let history = |w: &ont_sql::Write<'_>| -> i64 {
        w.connection()
            .query_row("SELECT count(*) FROM history", [], |r| r.get(0))
            .unwrap()
    };
    let answer = store
        .trial("alpha", |w| {
            w.append(&e1)?;
            w.begin_step()?;
            w.append(&e2)?;
            let in_step = history(w);
            w.end_step(false)?;
            let after_step = history(w);
            // A kept step keeps its rows inside the transaction.
            w.begin_step()?;
            let nested = w.begin_step().unwrap_err().code;
            w.append(&e2)?;
            w.end_step(true)?;
            let kept = history(w);
            let without = w.end_step(true).unwrap_err().code;
            Ok((in_step, after_step, kept, nested, without))
        })
        .unwrap();
    assert_eq!(answer, (2, 1, 2, "store_failure", "store_failure"));
    let reader = store.reader("alpha").unwrap();
    assert_eq!(count(&reader, "SELECT count(*) FROM history"), 0);
    assert_eq!(count(&reader, "SELECT count(*) FROM heads"), 0);
    // A refusal of `f` is the answer, rolled back too.
    let refused = store.trial("alpha", |w| {
        w.append(&e1)?;
        Err::<(), _>(Refusal {
            code: "invalid_request",
            violations: Vec::new(),
        })
    });
    assert_eq!(refused.unwrap_err().code, "invalid_request");
    assert_eq!(count(&reader, "SELECT count(*) FROM history"), 0);
    assert_eq!(
        store.trial("gamma", |_| Ok(())).unwrap_err().code,
        "unknown_domain"
    );
    // The store still writes.
    append(&mut store, &e1).unwrap();
    assert_eq!(count(&reader, "SELECT count(*) FROM history"), 1);
}

#[test]
fn install_makes_object_and_link_views() {
    // spec: specs/ont/store-sql.md#R18
    // spec: specs/ont/store-sql.md#R19
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let reader = store.reader("alpha").unwrap();
    let head = ["_key", "_revision", "_sequence", "_scope"];
    let with = |props: &[&str]| -> Vec<String> {
        head.iter()
            .chain(props.iter())
            .map(|s| s.to_string())
            .collect()
    };
    assert_eq!(columns(&reader, "object_shelf"), with(&["label"]));
    assert_eq!(
        columns(&reader, "object_item"),
        with(&["backups", "count", "name", "shelf"])
    );
    assert_eq!(columns(&reader, "object_tag"), with(&["a", "b"]));
    for link in ["link_item_shelf", "link_item_backup"] {
        assert_eq!(columns(&reader, link), ["_from_key", "_to_type", "_to_key"]);
    }
    shelf(&mut store, "s1");
    shelf(&mut store, "s2");
    let item = |key: &str| {
        edit(
            "item",
            key,
            obs(
                "r1",
                Change::Initial,
                None,
                fields(&[
                    ("name", value(json!(key))),
                    ("shelf", value(shelf_ref("s1"))),
                    ("backups", value(json!([shelf_ref("s1"), shelf_ref("s2")]))),
                ]),
            ),
        )
    };
    append(&mut store, &item("i1")).unwrap();
    append(&mut store, &item("i2")).unwrap();
    append(
        &mut store,
        &edit(
            "item",
            "i2",
            obs("r2", Change::Retraction, Some("r1"), BTreeMap::new()),
        ),
    )
    .unwrap();
    append(
        &mut store,
        &edit(
            "shelf",
            "s2",
            obs("r2", Change::Retraction, Some("r1"), BTreeMap::new()),
        ),
    )
    .unwrap();
    let links = |view: &str| -> Vec<(String, String, String)> {
        let mut stmt = reader
            .prepare(&format!(
                "SELECT _from_key, _to_type, _to_key FROM {view} ORDER BY 1, 3"
            ))
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let row = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
    assert_eq!(links("link_item_shelf"), vec![row("i1", "shelf", "s1")]);
    assert_eq!(
        links("link_item_backup"),
        vec![row("i1", "shelf", "s1"), row("i1", "shelf", "s2")]
    );
    assert_eq!(strings(&reader, "SELECT _key FROM object_shelf"), ["s1"]);
    assert_eq!(strings(&reader, "SELECT _key FROM object_item"), ["i1"]);
    assert_eq!(strings(&reader, "SELECT name FROM object_item"), ["i1"]);
    // spec: specs/ont/store-sql.md#R17
    append(
        &mut store,
        &edit(
            "tag",
            "t1",
            obs("r1", Change::Initial, None, BTreeMap::new()),
        ),
    )
    .unwrap();
    store
        .install_schema(&fixture("alpha.v2.schema.json"), &install())
        .unwrap();
    assert_eq!(
        count(
            &reader,
            "SELECT count(*) FROM sqlite_schema WHERE type='view' AND name='object_tag'"
        ),
        0
    );
    assert_eq!(
        strings(
            &reader,
            "SELECT name FROM sqlite_schema WHERE type='view' ORDER BY name"
        ),
        [
            "link_item_backup",
            "link_item_shelf",
            "object_item",
            "object_shelf"
        ]
    );
    assert_eq!(
        count(&reader, "SELECT count(*) FROM heads WHERE type='tag'"),
        1
    );
    assert_eq!(
        code(append(
            &mut store,
            &edit(
                "tag",
                "t1",
                obs("r2", Change::Update, Some("r1"), BTreeMap::new())
            ),
        )),
        violation("unknown_type", "/object_types/tag")
    );
}

#[test]
fn file_per_domain_in_wal_mode() {
    // spec: specs/ont/store-sql.md#R1
    // spec: specs/ont/store-sql.md#R2
    // spec: specs/ont/store-sql.md#R3
    // spec: specs/ont/store-sql.md#R7
    // spec: specs/ont/store-sql.md#R8
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json", "beta.schema.json"]);
    shelf(&mut store, "s1");
    let mut names: Vec<String> = std::fs::read_dir(&t.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.ends_with(".sqlite"))
        .collect();
    names.sort();
    assert_eq!(names, ["alpha.sqlite", "beta.sqlite"]);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    for domain in ["alpha", "beta"] {
        let path = t.0.join(format!("{domain}.sqlite"));
        assert_eq!(mode(&path), 0o600, "{domain}");
        let reader = store.reader(domain).unwrap();
        assert_eq!(strings(&reader, "PRAGMA journal_mode"), ["wal"], "{domain}");
        assert_eq!(count(&reader, "PRAGMA application_id"), 1_330_533_459);
        assert_eq!(count(&reader, "PRAGMA user_version"), 2);
        assert_eq!(count(&reader, "PRAGMA page_size"), 16_384);
        let mut tables = strings(
            &reader,
            "SELECT name FROM sqlite_schema WHERE type='table' AND substr(name,1,7)<>'sqlite_'",
        );
        tables.sort();
        assert_eq!(
            tables,
            [
                "action_edits",
                "action_log",
                "fn_calls",
                "heads",
                "history",
                "schema_installs"
            ]
        );
    }
    assert_eq!(mode(&t.0.join("alpha.sqlite-wal")), 0o600);
    // spec: specs/ont/store-sql.md#R20
    let reader = store.reader("alpha").unwrap();
    assert!(reader.execute("DELETE FROM heads", []).is_err());
    assert_eq!(store.reader("gamma").unwrap_err().code, "unknown_domain");
    drop(reader);
    drop(store);
    // A reopen reads both files.
    let store = Store::open(&t.0).unwrap();
    assert_eq!(store.domains(), ["alpha", "beta"]);
    assert_eq!(
        store
            .head("alpha", "shelf", "s1")
            .unwrap()
            .unwrap()
            .revision,
        "r1"
    );
    drop(store);
    // A symbolic link at the directory or at its parent.
    let links = Temp::new();
    let link = links.0.join("link");
    std::os::unix::fs::symlink(&t.0, &link).unwrap();
    assert_eq!(
        Store::open(&link).err().unwrap().code,
        "store_path_is_symlink"
    );
    let parent_link = links.0.join("parent");
    std::os::unix::fs::symlink(&links.0, &parent_link).unwrap();
    assert_eq!(
        Store::open(&parent_link.join("link")).err().unwrap().code,
        "store_path_is_symlink"
    );
    // A missing or non-directory path.
    assert_eq!(
        Store::open(&links.0.join("missing")).err().unwrap().code,
        "store_not_found"
    );
    std::fs::write(links.0.join("plain"), b"x").unwrap();
    assert_eq!(
        Store::open(&links.0.join("plain")).err().unwrap().code,
        "store_not_found"
    );
    assert!(!links.0.join("missing").exists());
    // A symbolic link at a sidecar of a domain file.
    let side = t.0.join("alpha.sqlite-journal");
    std::os::unix::fs::symlink(links.0.join("nowhere"), &side).unwrap();
    assert_eq!(
        Store::open(&t.0).err().unwrap().code,
        "store_path_is_symlink"
    );
    std::fs::remove_file(&side).unwrap();
    // A directory named like a domain file.
    std::fs::create_dir(t.0.join("gamma.sqlite")).unwrap();
    assert_eq!(Store::open(&t.0).err().unwrap().code, "store_failure");
    std::fs::remove_dir(t.0.join("gamma.sqlite")).unwrap();
    // Names that are not domain names are ignored.
    std::fs::write(t.0.join("Not-A-Domain.sqlite"), b"junk").unwrap();
    std::fs::write(t.0.join("notes.txt"), b"junk").unwrap();
    assert_eq!(Store::open(&t.0).unwrap().domains(), ["alpha", "beta"]);
    // A foreign x.sqlite: a non-database, an empty file, a rollback-mode database.
    let rollback = {
        let f = Temp::new();
        let p = f.0.join("x.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
            .unwrap();
        drop(c);
        std::fs::read(&p).unwrap()
    };
    let wal_alpha = {
        // The right identity in rollback mode.
        let f = Temp::new();
        let p = f.0.join("x.sqlite");
        let c = Connection::open(&p).unwrap();
        c.execute_batch(include_str!("../schema.sql")).unwrap();
        drop(c);
        std::fs::read(&p).unwrap()
    };
    for bytes in [
        b"not a database at all, just some bytes".to_vec(),
        Vec::new(),
        rollback,
        wal_alpha,
    ] {
        let f = Temp::new();
        let p = f.0.join("x.sqlite");
        std::fs::write(&p, &bytes).unwrap();
        assert_eq!(Store::open(&f.0).err().unwrap().code, "store_failure");
        assert_eq!(std::fs::read(&p).unwrap(), bytes);
    }
    // A refused install creates no file.
    let f = Temp::new();
    let mut store = Store::open(&f.0).unwrap();
    let bad = br#"{"format": "ontology-schema/v1", "domain": "gamma", "version": 0, "namespace": {"instance": "test", "account": "gamma"}}"#;
    assert_eq!(
        store.install_schema(bad, &install()).unwrap_err().code,
        "schema_violation"
    );
    assert_eq!(std::fs::read_dir(&f.0).unwrap().count(), 0);
    // A file that exists before a first install.
    std::fs::write(f.0.join("alpha.sqlite"), b"").unwrap();
    assert_eq!(
        store.install_schema(&alpha(), &install()).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(std::fs::read(f.0.join("alpha.sqlite")).unwrap(), b"");
}

#[test]
fn install_records_installer() {
    // spec: specs/ont/store-sql.md#R17
    // spec: specs/ont/store-sql.md#R14
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    let who = Install {
        installed_at: 7,
        source_repository: Some("repo".into()),
        source_commit: Some("commit".into()),
        source_path: Some("schema.json".into()),
        principal: Some("principal".into()),
        host: Some("host".into()),
        role: Some("role".into()),
        client: Some("client".into()),
        plan_sha256: Some("plan".into()),
        request: Some("request".into()),
    };
    let pin = store.install_schema(&alpha(), &who).unwrap();
    assert_eq!(pin.domain, "alpha");
    assert_eq!(pin.version, 1);
    let reader = store.reader("alpha").unwrap();
    let read_back = |c: &Connection| -> (i64, String, Vec<u8>, i64, Vec<Option<String>>) {
        c.query_row(
            "SELECT version,sha256,bytes,installed_at,source_repository,source_commit,source_path,principal,host,role,client,plan_sha256,request FROM schema_installs",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    (4..13).map(|i| r.get(i)).collect::<Result<_, _>>()?,
                ))
            },
        )
        .unwrap()
    };
    let row = read_back(&reader);
    assert_eq!(row.0, 1);
    assert_eq!(row.1, pin.sha256);
    assert_eq!(row.1.len(), 64);
    assert!(
        row.1
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert_eq!(row.2, alpha());
    assert_eq!(row.3, 7);
    assert_eq!(
        row.4,
        [
            "repo",
            "commit",
            "schema.json",
            "principal",
            "host",
            "role",
            "client",
            "plan",
            "request"
        ]
        .map(|s| Some(s.to_string()))
    );
    // Equal bytes: a no-op that answers the same pin.
    assert_eq!(store.install_schema(&alpha(), &install()).unwrap(), pin);
    assert_eq!(count(&reader, "SELECT count(*) FROM schema_installs"), 1);
    assert_eq!(read_back(&reader).3, 7);
    // Other bytes, same version.
    let mut other = alpha();
    other.push(b'\n');
    assert_eq!(
        store.install_schema(&other, &install()).unwrap_err().code,
        "schema_version_conflict"
    );
    assert_eq!(count(&reader, "SELECT count(*) FROM schema_installs"), 1);
    // A history row's schema is the install it was written under.
    shelf(&mut store, "s1");
    let v2 = store
        .install_schema(&fixture("alpha.v2.schema.json"), &install())
        .unwrap();
    assert_eq!(v2.version, 2);
    append(
        &mut store,
        &edit(
            "shelf",
            "s1",
            obs(
                "r2",
                Change::Update,
                Some("r1"),
                fields(&[("label", value(json!("two")))]),
            ),
        ),
    )
    .unwrap();
    let rows = store.history("alpha", "shelf", "s1").unwrap();
    assert_eq!(rows[0].schema, pin);
    assert_eq!(rows[1].schema, v2);
    // A version not above the latest.
    assert_eq!(
        store.install_schema(&alpha(), &install()).unwrap_err().code,
        "schema_version_conflict"
    );
    // The type names of another domain.
    let clash = String::from_utf8(fixture("beta.schema.json"))
        .unwrap()
        .replace("\"note\"", "\"shelf\"");
    let refused = store
        .install_schema(clash.as_bytes(), &install())
        .unwrap_err();
    assert_eq!(refused.code, "schema_violation");
    assert!(
        refused
            .violations
            .iter()
            .any(|v| v.code == "duplicate_type_name")
    );
    assert!(!t.0.join("beta.sqlite").exists());
}

#[test]
fn action_log_records_refusals_and_functions() {
    // spec: specs/ont/store-sql.md#R15
    // spec: specs/ont/store-sql.md#R16
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let s1 = shelf(&mut store, "s1");
    let s2 = shelf(&mut store, "s2");
    let s3 = shelf(&mut store, "s3");
    let applied = ActionRow {
        action_id: Some("act-1".into()),
        action_type: "add_shelf".into(),
        actor: json!({"principal": "agent"}),
        submitted_at: 40,
        parameters: json!({"label": "one"}),
        basis: json!([]),
        edits: vec![s1, s2],
        outcome: "applied".into(),
        code: None,
        failed: None,
        request_id: Some("rq-0".into()),
        elapsed_ms: Some(12),
        functions: vec![json!({"function": "echo"})],
    };
    let seq = store.write("alpha", |w| w.log_action(&applied)).unwrap();
    let reader = store.reader("alpha").unwrap();
    let (domain, schema_domain, version, edits, elapsed, functions): (
        String,
        String,
        i64,
        String,
        i64,
        String,
    ) = reader
        .query_row(
            "SELECT domain,schema_domain,schema_version,edits,elapsed_ms,functions FROM action_log WHERE seq=?1",
            params![seq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .unwrap();
    assert_eq!(
        (domain.as_str(), schema_domain.as_str(), version),
        ("alpha", "alpha", 1)
    );
    let edits: Value = serde_json::from_str(&edits).unwrap();
    assert_eq!(
        edits,
        json!([
            {"id": shelf_ref("s1"), "revision": "r1", "change": "initial"},
            {"id": shelf_ref("s2"), "revision": "r1", "change": "initial"}
        ])
    );
    assert_eq!(elapsed, 12);
    assert_eq!(
        serde_json::from_str::<Value>(&functions).unwrap(),
        json!([{"function": "echo"}])
    );
    let mut stmt = reader
        .prepare("SELECT e.ordinal, h.sequence, h.key FROM action_edits e JOIN history h ON h.sequence=e.history_sequence WHERE e.action_seq=?1 ORDER BY e.ordinal")
        .unwrap();
    let joined: Vec<(i64, i64, String)> = stmt
        .query_map(params![seq], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        joined,
        [(0, s1, "s1".to_string()), (1, s2, "s2".to_string())]
    );
    // A refused row.
    let refused = ActionRow {
        action_id: None,
        edits: Vec::new(),
        outcome: "refused".into(),
        code: Some("submission_criteria".into()),
        failed: Some(json!(["shelf_exists"])),
        request_id: Some("rq-1".into()),
        elapsed_ms: Some(3),
        functions: Vec::new(),
        ..applied.clone()
    };
    let rseq = store.write("alpha", |w| w.log_action(&refused)).unwrap();
    let back: (Option<String>, String, String, String, String, i64, String) = reader
        .query_row(
            "SELECT action_id,edits,code,failed,request_id,elapsed_ms,functions FROM action_log WHERE seq=?1",
            params![rseq],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .unwrap();
    assert_eq!(
        back,
        (
            None,
            "[]".to_string(),
            "submission_criteria".to_string(),
            "[\"shelf_exists\"]".to_string(),
            "rq-1".to_string(),
            3,
            "[]".to_string()
        )
    );
    // Refusals of the log.
    let log = |store: &mut Store, row: &ActionRow| store.write("alpha", |w| w.log_action(row));
    let again = ActionRow {
        edits: Vec::new(),
        ..applied.clone()
    };
    assert_eq!(code(log(&mut store, &again)), plain("duplicate_action_id"));
    for edits in [vec![9999], vec![s1], vec![s3, s3]] {
        let row = ActionRow {
            action_id: Some("act-2".into()),
            edits,
            ..applied.clone()
        };
        assert_eq!(code(log(&mut store, &row)), plain("unknown_edit"));
    }
    for row in [
        ActionRow {
            action_id: Some("act-3".into()),
            ..refused.clone()
        },
        ActionRow {
            edits: vec![s3],
            ..refused.clone()
        },
        ActionRow {
            code: None,
            ..refused.clone()
        },
        ActionRow {
            action_id: Some("act-4".into()),
            failed: Some(json!([])),
            edits: Vec::new(),
            ..applied.clone()
        },
        ActionRow {
            outcome: "done".into(),
            ..applied.clone()
        },
    ] {
        assert_eq!(code(log(&mut store, &row)), plain("invalid_action_row"));
    }
    assert_eq!(count(&reader, "SELECT count(*) FROM action_log"), 2);
    assert_eq!(count(&reader, "SELECT count(*) FROM action_edits"), 2);
    // Function calls.
    let call = FnCall {
        function: "echo".into(),
        kind: "program".into(),
        text_sha256: "a".repeat(64),
        actor: json!({"principal": "agent"}),
        called_at: 50,
        parameters_sha256: "b".repeat(64),
        answer: Ok(json!({"word": "hi"})),
        elapsed_ms: 5,
        action_seq: Some(1),
    };
    let c1 = store.write("alpha", |w| w.log_fn_call(&call)).unwrap();
    let failed = FnCall {
        answer: Err("function_timeout".into()),
        elapsed_ms: 0,
        action_seq: None,
        ..call.clone()
    };
    let c2 = store.write("alpha", |w| w.log_fn_call(&failed)).unwrap();
    let mut stmt = reader
        .prepare(
            "SELECT seq,function,schema_version,answer,code,elapsed_ms FROM fn_calls ORDER BY seq",
        )
        .unwrap();
    type Call = (
        i64,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<i64>,
    );
    let calls: Vec<Call> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        calls,
        [
            (
                c1,
                "echo".to_string(),
                1,
                Some("{\"word\":\"hi\"}".to_string()),
                None,
                Some(5)
            ),
            (
                c2,
                "echo".to_string(),
                1,
                None,
                Some("function_timeout".to_string()),
                Some(0)
            ),
        ]
    );
    let unknown = FnCall {
        function: "nope".into(),
        ..call.clone()
    };
    assert_eq!(
        code(store.write("alpha", |w| w.log_fn_call(&unknown))),
        plain("unknown_function")
    );
    for bad in [
        FnCall {
            kind: "sql".into(),
            ..call.clone()
        },
        FnCall {
            text_sha256: "A".repeat(64),
            ..call.clone()
        },
        FnCall {
            parameters_sha256: "b".repeat(63),
            ..call
        },
    ] {
        assert_eq!(
            code(store.write("alpha", |w| w.log_fn_call(&bad))),
            plain("invalid_fn_call")
        );
    }
}

#[test]
fn append_checks_in_order() {
    // spec: specs/ont/store-sql.md#R13
    // spec: specs/ont/store-sql.md#R21
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json", "beta.schema.json"]);
    let label = || fields(&[("label", value(json!("x")))]);
    let initial = || obs("r1", Change::Initial, None, label());
    // (a)
    let big = fields(&[("label", value(json!("x".repeat(70_000))))]);
    assert_eq!(
        refuse(
            &mut store,
            edit("shelf", "s1", obs("r1", Change::Initial, None, big))
        ),
        plain("observation_too_large")
    );
    // (b)
    assert_eq!(
        refuse(&mut store, edit("shelf", "", initial())),
        plain("invalid_request")
    );
    // (b2) before (c): an initial with supersedes.
    let mut o = initial();
    o.supersedes = Some("r0".into());
    o.revision = String::new();
    assert_eq!(
        refuse(&mut store, edit("shelf", "s1", o)),
        violation("invalid_change_kind", "/supersedes")
    );
    // (c)
    let mut o = initial();
    o.fresh_until = 1;
    assert_eq!(
        refuse(&mut store, edit("shelf", "s1", o)),
        plain("invalid_evidence")
    );
    // (d): a type of another domain, and an unknown one.
    assert_eq!(
        refuse(&mut store, edit("note", "n1", initial())),
        violation("unknown_type", "/object_types/note")
    );
    assert_eq!(
        refuse(&mut store, edit("a/b~c", "n1", initial())),
        violation("unknown_type", "/object_types/a~1b~0c")
    );
    // (e)
    let with_scope = |scope: Scope| Edit {
        scope,
        ..edit("shelf", "s1", initial())
    };
    let keys = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);
    assert_eq!(
        refuse(
            &mut store,
            with_scope(Scope::Program {
                namespace: namespace("alpha"),
                program_key: "p".into()
            })
        ),
        violation("scope_domain_mismatch", "/scope")
    );
    assert_eq!(
        refuse(
            &mut store,
            with_scope(Scope::Domain {
                namespace: namespace("alpha"),
                domain: "beta".into(),
                keys: keys("team", "red")
            })
        ),
        violation("scope_domain_mismatch", "/scope/domain")
    );
    assert_eq!(
        refuse(
            &mut store,
            with_scope(Scope::Domain {
                namespace: namespace("beta"),
                domain: "alpha".into(),
                keys: keys("team", "red")
            })
        ),
        violation("scope_namespace_mismatch", "/scope/namespace")
    );
    for k in [keys("team", ""), keys("desk", "red"), BTreeMap::new()] {
        assert_eq!(
            refuse(
                &mut store,
                with_scope(Scope::Domain {
                    namespace: namespace("alpha"),
                    domain: "alpha".into(),
                    keys: k
                })
            ),
            violation("scope_keys_mismatch", "/scope/keys")
        );
    }
    // (f)
    assert_eq!(
        refuse(
            &mut store,
            edit(
                "shelf",
                "s1",
                obs("r1", Change::Backfill, Some("r0"), label())
            )
        ),
        violation("invalid_change_kind", "/change")
    );
    // (g)
    assert_eq!(
        refuse(
            &mut store,
            edit(
                "shelf",
                "s1",
                obs("r1", Change::Initial, None, BTreeMap::new())
            )
        ),
        violation("missing_required_property", "/fields/label")
    );
    let foreign = json!({"object_type": "shelf", "namespace": {"instance": "test", "account": "beta"}, "native_key": "s1"});
    assert_eq!(
        refuse(
            &mut store,
            edit(
                "item",
                "i1",
                obs(
                    "r1",
                    Change::Initial,
                    None,
                    fields(&[
                        ("name", value(json!("i"))),
                        ("backups", value(json!([foreign])))
                    ])
                )
            )
        ),
        violation("ref_namespace_mismatch", "/fields/backups")
    );
    // Integers out of range.
    let mut o = initial();
    o.observed_at = u64::MAX;
    o.fresh_until = u64::MAX;
    assert_eq!(
        refuse(&mut store, edit("shelf", "s1", o)),
        plain("value_out_of_range")
    );
    // (h) to (k).
    append(&mut store, &edit("shelf", "s1", initial())).unwrap();
    let next = |revision: &str, change: Change, supersedes: &str| {
        edit(
            "shelf",
            "s1",
            obs(revision, change, Some(supersedes), label()),
        )
    };
    assert_eq!(
        refuse(&mut store, next("r1", Change::Update, "r1")),
        plain("duplicate_revision")
    );
    let blue = Scope::Domain {
        namespace: namespace("alpha"),
        domain: "alpha".into(),
        keys: keys("team", "blue"),
    };
    assert_eq!(
        refuse(
            &mut store,
            Edit {
                scope: blue.clone(),
                ..next("r2", Change::Update, "r1")
            }
        ),
        plain("scope_conflict")
    );
    assert_eq!(
        refuse(
            &mut store,
            edit("shelf", "s1", obs("r2", Change::Initial, None, label()))
        ),
        plain("revision_conflict")
    );
    assert_eq!(
        refuse(&mut store, next("r2", Change::Update, "zz")),
        plain("revision_conflict")
    );
    assert_eq!(
        refuse(
            &mut store,
            edit(
                "shelf",
                "s9",
                obs("r2", Change::Update, Some("r1"), label())
            )
        ),
        plain("revision_conflict")
    );
    let other = edit(
        "shelf",
        "s1",
        obs(
            "r2",
            Change::Refresh,
            Some("r1"),
            fields(&[("label", value(json!("y")))]),
        ),
    );
    assert_eq!(
        refuse(&mut store, other),
        violation("refresh_fields_differ", "/fields")
    );
    append(&mut store, &next("r2", Change::Refresh, "r1")).unwrap();
    append(
        &mut store,
        &edit(
            "shelf",
            "s1",
            obs("r3", Change::Retraction, Some("r2"), BTreeMap::new()),
        ),
    )
    .unwrap();
    // A retracted head takes only an initial, in the same scope.
    assert_eq!(
        refuse(&mut store, next("r4", Change::Update, "r3")),
        plain("revision_conflict")
    );
    assert_eq!(
        refuse(
            &mut store,
            Edit {
                scope: blue,
                ..edit("shelf", "s1", obs("r4", Change::Initial, None, label()))
            }
        ),
        plain("scope_conflict")
    );
    append(
        &mut store,
        &edit("shelf", "s1", obs("r4", Change::Initial, None, label())),
    )
    .unwrap();
}

#[test]
fn open_verifies_pins() {
    // spec: specs/ont/store-sql.md#R5
    let t = Temp::new();
    drop(store_with(&t.0, &["alpha.schema.json", "beta.schema.json"]));
    let raw = Connection::open_with_flags(
        t.0.join("beta.sqlite"),
        ont_sql::rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    raw.execute(
        "UPDATE schema_installs SET sha256=?1",
        params!["0".repeat(64)],
    )
    .unwrap();
    assert_eq!(Store::open(&t.0).err().unwrap().code, "schema_pin_mismatch");
    raw.execute(
        "UPDATE schema_installs SET bytes=?1",
        params![b"{".to_vec()],
    )
    .unwrap();
    let refused = Store::open(&t.0).err().unwrap();
    assert_eq!(refused.code, "schema_violation");
    assert_eq!(refused.violations[0].code, "invalid_schema");
}

#[test]
fn write_rereads_a_newer_install() {
    // spec: specs/ont/store-sql.md#R6
    let t = Temp::new();
    let mut first = store_with(&t.0, &["alpha.schema.json"]);
    let mut second = Store::open(&t.0).unwrap();
    first
        .install_schema(&fixture("alpha.v2.schema.json"), &install())
        .unwrap();
    assert_eq!(second.schema_set().pin("alpha").unwrap().version, 1);
    let tag = edit(
        "tag",
        "t1",
        obs("r1", Change::Initial, None, BTreeMap::new()),
    );
    assert_eq!(
        code(append(&mut second, &tag)),
        violation("unknown_type", "/object_types/tag")
    );
    // A refused transaction does not change the cache.
    assert_eq!(second.schema_set().pin("alpha").unwrap().version, 1);
    let s = shelf(&mut second, "s1");
    assert_eq!(second.schema_set().pin("alpha").unwrap().version, 2);
    assert_eq!(
        second.history("alpha", "shelf", "s1").unwrap()[0]
            .schema
            .version,
        2
    );
    assert!(s > 0);
    // An install through the stale store sees the newer version.
    let mut third = Store::open(&t.0).unwrap();
    let v3 = String::from_utf8(fixture("alpha.v2.schema.json"))
        .unwrap()
        .replace("\"version\": 2", "\"version\": 3");
    first.install_schema(v3.as_bytes(), &install()).unwrap();
    assert_eq!(
        third
            .install_schema(&fixture("alpha.v2.schema.json"), &install())
            .unwrap_err()
            .code,
        "schema_version_conflict"
    );
    assert_eq!(third.schema_set().pin("alpha").unwrap().version, 2);
}

#[test]
fn backup_to_copies_a_domain_file_and_verify_copy_reads_its_pin() {
    // spec: specs/ont/store-sql.md#R26
    // spec: specs/ont/store-sql.md#R27
    let t = Temp::new();
    let dir = t.0.join("store");
    let copies = t.0.join("copies");
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&copies).unwrap();
    let mut store = store_with(&dir, &["alpha.schema.json", "beta.schema.json"]);
    shelf(&mut store, "s1");
    let alpha = store.schema_set().pin("alpha").unwrap().clone();
    let beta = store.schema_set().pin("beta").unwrap().clone();
    let copy = copies.join("alpha.sqlite");
    store.backup_to("alpha", &copy).unwrap();
    // An unknown domain is refused before the target is looked at; an
    // existing target before any write.
    let before = std::fs::read(&copy).unwrap();
    assert_eq!(
        store.backup_to("gamma", &copy).unwrap_err().code,
        "unknown_domain"
    );
    assert_eq!(
        store.backup_to("alpha", &copy).unwrap_err().code,
        "backup_target_exists"
    );
    let link = copies.join("link.sqlite");
    std::os::unix::fs::symlink(copies.join("absent"), &link).unwrap();
    assert_eq!(
        store.backup_to("alpha", &link).unwrap_err().code,
        "store_path_is_symlink"
    );
    assert_eq!(std::fs::read(&copy).unwrap(), before);
    // The copy is put in WAL mode and its pin read back.
    ont_sql::verify_copy(&copy, &alpha).unwrap();
    let c = Connection::open(&copy).unwrap();
    let mode: String = c
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    drop(c);
    let reopened = copies.join("reopened");
    std::fs::create_dir(&reopened).unwrap();
    std::fs::copy(&copy, reopened.join("alpha.sqlite")).unwrap();
    let copied = Store::open(&reopened).unwrap();
    assert_eq!(copied.schema_set().pin("alpha"), Some(&alpha));
    assert_eq!(copied.history("alpha", "shelf", "s1").unwrap().len(), 1);
    // Another pin, version or sha256 is a mismatch.
    let mut later = alpha.clone();
    later.version += 1;
    let mut other = alpha.clone();
    other.sha256 = "0".repeat(64);
    for pin in [&beta, &later, &other] {
        assert_eq!(
            ont_sql::verify_copy(&copy, pin).unwrap_err().code,
            "backup_pin_mismatch"
        );
    }
    // A missing copy is never created.
    let missing = copies.join("missing.sqlite");
    assert_eq!(
        ont_sql::verify_copy(&missing, &alpha).unwrap_err().code,
        "store_failure"
    );
    assert!(!missing.exists());
}

#[test]
fn backup_to_and_verify_copy_refuse_foreign_sidecars() {
    // spec: specs/ont/store-sql.md#R26
    // spec: specs/ont/store-sql.md#R27
    let t = Temp::new();
    let dir = t.0.join("store");
    let copies = t.0.join("copies");
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&copies).unwrap();
    let store = store_with(&dir, &["alpha.schema.json"]);
    let alpha = store.schema_set().pin("alpha").unwrap().clone();
    assert_eq!(store.dir(), std::fs::canonicalize(&dir).unwrap());
    let listing = |d: &Path| {
        let mut names: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let foreign = t.0.join("foreign");
    std::fs::write(&foreign, b"foreign").unwrap();
    for suffix in ["-wal", "-shm", "-journal"] {
        let target = copies.join("copy.sqlite");
        let side = copies.join(format!("copy.sqlite{suffix}"));
        // A link beside an absent target.
        std::os::unix::fs::symlink(&foreign, &side).unwrap();
        assert_eq!(
            store.backup_to("alpha", &target).unwrap_err().code,
            "store_path_is_symlink",
            "{suffix}"
        );
        assert_eq!(listing(&copies), [format!("copy.sqlite{suffix}")]);
        std::fs::remove_file(&side).unwrap();
        // A regular file beside an absent target.
        std::fs::write(&side, b"other").unwrap();
        assert_eq!(
            store.backup_to("alpha", &target).unwrap_err().code,
            "backup_target_exists",
            "{suffix}"
        );
        assert_eq!(listing(&copies), [format!("copy.sqlite{suffix}")]);
        assert_eq!(std::fs::read(&side).unwrap(), b"other");
        std::fs::remove_file(&side).unwrap();
    }
    assert_eq!(std::fs::read(&foreign).unwrap(), b"foreign");
    // A copy beside a sidecar link is not opened.
    let copy = copies.join("good.sqlite");
    store.backup_to("alpha", &copy).unwrap();
    let side = copies.join("good.sqlite-shm");
    std::os::unix::fs::symlink(&foreign, &side).unwrap();
    assert_eq!(
        ont_sql::verify_copy(&copy, &alpha).unwrap_err().code,
        "store_path_is_symlink"
    );
    let link = copies.join("linked.sqlite");
    std::os::unix::fs::symlink(&copy, &link).unwrap();
    assert_eq!(
        ont_sql::verify_copy(&link, &alpha).unwrap_err().code,
        "store_path_is_symlink"
    );
    std::fs::remove_file(&side).unwrap();
    ont_sql::verify_copy(&copy, &alpha).unwrap();
    assert_eq!(std::fs::read(&foreign).unwrap(), b"foreign");
}

// ---- The reads of an apply on this core (R28 to R31) and the ports of
// ont-store's action log and transaction tests ----

/// An applied row of `alpha` with no edit.
fn applied(action_id: &str) -> ActionRow {
    ActionRow {
        action_id: Some(action_id.into()),
        action_type: "add_shelf".into(),
        actor: json!({"principal": "agent"}),
        submitted_at: 42,
        parameters: json!({}),
        basis: json!([]),
        edits: Vec::new(),
        outcome: "applied".into(),
        code: None,
        failed: None,
        request_id: None,
        elapsed_ms: None,
        functions: Vec::new(),
    }
}
/// The row `find_action` answers for `applied(action_id)` logged at `seq`.
fn logged(seq: i64, action_id: &str) -> LoggedAction {
    LoggedAction {
        seq,
        domain: "alpha".into(),
        action_id: action_id.into(),
        action_type: "add_shelf".into(),
        schema_version: 1,
        actor: json!({"principal": "agent"}),
        submitted_at: 42,
        parameters: json!({}),
        basis: json!([]),
        edits: json!([]),
        request_id: None,
    }
}
fn log(store: &mut Store, row: &ActionRow) -> Result<i64, Refusal> {
    store.write("alpha", |w| w.log_action(row))
}
fn label_obs(revision: &str, change: Change, supersedes: Option<&str>, label: &str) -> Observation {
    obs(
        revision,
        change,
        supersedes,
        fields(&[("label", value(json!(label)))]),
    )
}

#[test]
fn ported_action_log_assigns_seq_and_reads_back() {
    // spec: specs/ont/store-sql.md#R15
    // spec: specs/ont/store-sql.md#R30
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let mut first = applied("act-1");
    first.parameters = json!({"effect": "x"});
    first.actor = json!({"principal": "agent", "agent": "lead"});
    assert_eq!(log(&mut store, &first).unwrap(), 1);
    assert_eq!(log(&mut store, &applied("act-2")).unwrap(), 2);
    let snapshot = store.snapshot("alpha").unwrap();
    assert_eq!(snapshot.action_count().unwrap(), 2);
    let mut want = logged(1, "act-1");
    want.parameters = json!({"effect": "x"});
    want.actor = json!({"principal": "agent", "agent": "lead"});
    assert_eq!(snapshot.find_action("act-1").unwrap(), Some(want));
    assert_eq!(
        snapshot.find_action("act-2").unwrap().map(|r| r.seq),
        Some(2)
    );
}

#[test]
fn ported_write_transaction_is_atomic_and_sees_its_own_appends() {
    // spec: specs/ont/store-sql.md#R12
    // spec: specs/ont/store-sql.md#R28
    // spec: specs/ont/store-sql.md#R29
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    store
        .write("alpha", |w| {
            w.append(&edit(
                "shelf",
                "k1",
                label_obs("r1", Change::Initial, None, "a"),
            ))?;
            w.append(&edit(
                "shelf",
                "k1",
                label_obs("r2", Change::Update, Some("r1"), "b"),
            ))?;
            let mut row = applied("act-1");
            row.edits = Vec::new();
            assert_eq!(w.log_action(&row)?, 1);
            let read: &dyn DomainRead = w;
            assert_eq!(read.head("shelf", "k1")?.unwrap().revision, "r2");
            assert_eq!(w.action_count()?, 1);
            assert_eq!(w.find_action("act-1")?.map(|r| r.seq), Some(1));
            Ok(())
        })
        .unwrap();
    assert_eq!(store.history("alpha", "shelf", "k1").unwrap().len(), 2);
    assert_eq!(store.snapshot("alpha").unwrap().action_count().unwrap(), 1);
    let err = store
        .write("alpha", |w| {
            w.append(&edit(
                "shelf",
                "k2",
                label_obs("r1", Change::Initial, None, "a"),
            ))?;
            w.log_action(&applied("act-2"))?;
            Err::<(), _>(Refusal {
                code: "test_abort",
                violations: Vec::new(),
            })
        })
        .unwrap_err();
    assert_eq!(err.code, "test_abort");
    assert_eq!(store.head("alpha", "shelf", "k2").unwrap(), None);
    let snapshot = store.snapshot("alpha").unwrap();
    assert_eq!(snapshot.action_count().unwrap(), 1);
    assert_eq!(snapshot.find_action("act-2").unwrap(), None);
}

#[test]
fn ported_duplicate_action_id_outcome_check_and_install_source_are_recorded() {
    // spec: specs/ont/store-sql.md#R15
    // spec: specs/ont/store-sql.md#R17
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    store
        .install_schema(
            &alpha(),
            &Install {
                installed_at: 5,
                source_repository: Some("example/ontology".into()),
                source_commit: Some("abc123".into()),
                ..Install::default()
            },
        )
        .unwrap();
    let reader = store.reader("alpha").unwrap();
    let (repo, commit): (Option<String>, Option<String>) = reader
        .query_row(
            "SELECT source_repository, source_commit FROM schema_installs WHERE version=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(repo.as_deref(), Some("example/ontology"));
    assert_eq!(commit.as_deref(), Some("abc123"));
    assert_eq!(log(&mut store, &applied("act-1")).unwrap(), 1);
    assert_eq!(
        log(&mut store, &applied("act-1")).unwrap_err().code,
        "duplicate_action_id"
    );
    // Where ont-store answers store_failure, this core refuses the row's
    // shape (R15).
    let mut bad = applied("act-2");
    bad.outcome = "bogus".into();
    assert_eq!(
        log(&mut store, &bad).unwrap_err().code,
        "invalid_action_row"
    );
    assert_eq!(store.snapshot("alpha").unwrap().action_count().unwrap(), 1);
}

#[test]
fn ported_two_items_for_one_object_in_one_batch_see_each_other() {
    // spec: specs/ont/store-sql.md#R12
    // spec: specs/ont/store-sql.md#R14
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    store
        .write("alpha", |w| {
            w.append(&edit(
                "shelf",
                "k1",
                label_obs("r1", Change::Initial, None, "a"),
            ))?;
            w.append(&edit(
                "shelf",
                "k1",
                label_obs("r2", Change::Update, Some("r1"), "b"),
            ))
        })
        .unwrap();
    assert_eq!(
        store
            .head("alpha", "shelf", "k1")
            .unwrap()
            .unwrap()
            .revision,
        "r2"
    );
    assert_eq!(store.history("alpha", "shelf", "k1").unwrap().len(), 2);
}

#[test]
fn ported_busy_writer_holds_transaction_while_reader_reads_committed_row() {
    // spec: specs/ont/store-sql.md#R12
    let t = Temp::new();
    let mut first = store_with(&t.0, &["alpha.schema.json"]);
    append(
        &mut first,
        &edit(
            "shelf",
            "committed",
            label_obs("r1", Change::Initial, None, "a"),
        ),
    )
    .unwrap();
    first
        .write("alpha", |w| {
            w.append(&edit(
                "shelf",
                "held",
                label_obs("r1", Change::Initial, None, "a"),
            ))?;
            let mut other = Store::open(&t.0).unwrap();
            // The other store reads the committed row, not the held append.
            let snapshot = other.snapshot("alpha").unwrap();
            assert_eq!(
                snapshot
                    .head("shelf", "committed")
                    .unwrap()
                    .unwrap()
                    .revision,
                "r1"
            );
            assert_eq!(snapshot.head("shelf", "held").unwrap(), None);
            drop(snapshot);
            // A second writer waits out the busy timeout, then is refused.
            let err = append(
                &mut other,
                &edit(
                    "shelf",
                    "other",
                    label_obs("r1", Change::Initial, None, "a"),
                ),
            )
            .unwrap_err();
            assert_eq!(err.code, "store_busy");
            Ok(())
        })
        .unwrap();
    assert!(first.head("alpha", "shelf", "held").unwrap().is_some());
}

#[test]
fn ported_panic_inside_write_closure_leaves_nothing_written() {
    // spec: specs/ont/store-sql.md#R12
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<(), Refusal> = store.write("alpha", |w| {
            w.append(&edit(
                "shelf",
                "panic",
                label_obs("r1", Change::Initial, None, "a"),
            ))?;
            w.log_action(&applied("act-panic"))?;
            panic!("simulated closure panic");
        });
    }));
    assert!(result.is_err());
    assert_eq!(store.head("alpha", "shelf", "panic").unwrap(), None);
    assert_eq!(store.snapshot("alpha").unwrap().action_count().unwrap(), 0);
    // The store still works afterwards.
    append(
        &mut store,
        &edit(
            "shelf",
            "panic",
            label_obs("r1", Change::Initial, None, "a"),
        ),
    )
    .unwrap();
}

#[test]
fn ported_find_action_reads_one_row() {
    // spec: specs/ont/store-sql.md#R29
    // spec: specs/ont/store-sql.md#R30
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    for id in ["act-1", "act-2", "act-3"] {
        log(&mut store, &applied(id)).unwrap();
    }
    store
        .write("alpha", |w| {
            assert_eq!(w.find_action("act-2")?, Some(logged(2, "act-2")));
            assert_eq!(w.find_action("unknown")?, None);
            assert_eq!(w.action_count()?, 3);
            Ok(())
        })
        .unwrap();
}

#[test]
fn ported_action_count_and_log_from() {
    // spec: specs/ont/store-sql.md#R29
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    assert_eq!(store.snapshot("alpha").unwrap().action_count().unwrap(), 0);
    for id in ["act-1", "act-2", "act-3"] {
        log(&mut store, &applied(id)).unwrap();
    }
    let snapshot = store.snapshot("alpha").unwrap();
    assert_eq!(snapshot.action_count().unwrap(), 3);
    // ont-store's `action_log_from` has no counterpart here: each row is
    // read back by its id in `seq` order.
    let seqs: Vec<i64> = ["act-1", "act-2", "act-3"]
        .iter()
        .map(|id| snapshot.find_action(id).unwrap().unwrap().seq)
        .collect();
    assert_eq!(seqs, [1, 2, 3]);
}

#[test]
fn domain_read_answers_in_a_snapshot_and_inside_a_write() {
    // spec: specs/ont/store-sql.md#R28
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    append(
        &mut store,
        &edit("shelf", "k1", label_obs("r1", Change::Initial, None, "a")),
    )
    .unwrap();
    let snapshot = store.snapshot("alpha").unwrap();
    let read: &dyn DomainRead = &snapshot;
    let head = read.head("shelf", "k1").unwrap().unwrap();
    let history = read.history("shelf", "k1").unwrap();
    assert_eq!(read.head_row(&head).unwrap(), history[0]);
    assert_eq!(head, snapshot.head("shelf", "k1").unwrap().unwrap());
    let one: i64 = snapshot
        .connection()
        .query_row("SELECT COUNT(*) FROM heads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(one, 1);
    drop(snapshot);
    store
        .write("alpha", |w| {
            w.append(&edit(
                "shelf",
                "k1",
                label_obs("r2", Change::Update, Some("r1"), "b"),
            ))?;
            let read: &dyn DomainRead = w;
            let head = read.head("shelf", "k1")?.unwrap();
            assert_eq!(head.revision, "r2");
            let rows = read.history("shelf", "k1")?;
            assert_eq!(rows.len(), 2);
            assert_eq!(read.head_row(&head)?, rows[1]);
            // A head whose revision is not its row's is store_failure.
            let mut stale = head.clone();
            stale.revision = "r1".into();
            assert_eq!(read.head_row(&stale).unwrap_err().code, "store_failure");
            let n: i64 = w
                .connection()
                .query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 2);
            Ok(())
        })
        .unwrap();
}

/// The answer `heads_by_keys` must give for one pair: `head`, then
/// `head_row` of a head found.
fn one_by_one(read: &dyn DomainRead, object_type: &str, key: &str) -> HeadWithRow {
    match read.head(object_type, key)? {
        Some(head) => {
            let row = read.head_row(&head)?;
            Ok(Some((head, row)))
        }
        None => Ok(None),
    }
}

/// The answers of `heads_by_keys`, asserted equal to `one_by_one` of each pair.
fn check(read: &dyn DomainRead, keys: &[(&str, &str)]) -> Vec<HeadWithRow> {
    let want: Vec<HeadWithRow> = keys.iter().map(|(t, k)| one_by_one(read, t, k)).collect();
    assert_eq!(read.heads_by_keys(keys).unwrap(), want);
    want
}

#[test]
fn heads_by_keys_answers_as_head_and_head_row() {
    // spec: specs/ont/store-sql.md#R43
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    for e in [
        edit("shelf", "k1", label_obs("r1", Change::Initial, None, "a")),
        edit(
            "shelf",
            "k1",
            label_obs("r2", Change::Update, Some("r1"), "b"),
        ),
        edit("shelf", "k2", label_obs("r1", Change::Initial, None, "c")),
        edit(
            "shelf",
            "k2",
            obs("r2", Change::Retraction, Some("r1"), BTreeMap::new()),
        ),
        edit("shelf", "k3", label_obs("r1", Change::Initial, None, "d")),
        edit("shelf", "k4", label_obs("r1", Change::Initial, None, "e")),
    ] {
        append(&mut store, &e).unwrap();
    }
    let keys = [
        ("shelf", "k3"),
        ("shelf", "absent"),
        ("shelf", "k1"),
        ("shelf", "k2"),
        ("book", "k1"),
        ("shelf", "k1"),
        ("shelf", "k4"),
    ];
    let snapshot = store.snapshot("alpha").unwrap();
    let want = check(&snapshot, &keys);
    // The order of the keys; a retracted head with its row; an unknown
    // object none; duplicates alike.
    let revisions: Vec<Option<(String, bool)>> = want
        .iter()
        .map(|a| {
            a.as_ref()
                .unwrap()
                .as_ref()
                .map(|(h, r)| (r.revision.clone(), h.retracted))
        })
        .collect();
    assert_eq!(
        revisions,
        vec![
            Some(("r1".into(), false)),
            None,
            Some(("r2".into(), false)),
            Some(("r2".into(), true)),
            None,
            Some(("r2".into(), false)),
            Some(("r1".into(), false)),
        ]
    );
    assert_eq!(snapshot.heads_by_keys(&[]).unwrap(), Vec::new());
    // More than the bound is refused before any read.
    let many = vec![("shelf", "k1"); HEADS_BY_KEYS_MAX + 1];
    assert_eq!(
        snapshot.heads_by_keys(&many).unwrap_err().code,
        "limit_too_large"
    );
    let full = vec![("shelf", "k1"); HEADS_BY_KEYS_MAX];
    assert_eq!(
        snapshot.heads_by_keys(&full).unwrap().len(),
        HEADS_BY_KEYS_MAX
    );
    drop(snapshot);
    // Inside a write, its own appends read.
    store
        .write("alpha", |w| {
            w.append(&edit(
                "shelf",
                "k3",
                label_obs("r2", Change::Update, Some("r1"), "f"),
            ))?;
            let got = check(w, &keys);
            assert_eq!(got[0].as_ref().unwrap().as_ref().unwrap().1.revision, "r2");
            Ok(())
        })
        .unwrap();
    // A pair whose head does not decode is refused in its own slot only.
    let raw = Connection::open(t.0.join("alpha.sqlite")).unwrap();
    raw.execute("UPDATE heads SET scope='{}' WHERE key='k4'", [])
        .unwrap();
    drop(raw);
    let snapshot = store.snapshot("alpha").unwrap();
    let got = check(&snapshot, &keys);
    assert_eq!(got[6].as_ref().unwrap_err().code, "store_failure");
    assert!(got[2].as_ref().unwrap().is_some());
}

#[test]
fn action_count_counts_applied_rows_only() {
    // spec: specs/ont/store-sql.md#R29
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    log(&mut store, &applied("act-1")).unwrap();
    let refused = ActionRow {
        action_id: None,
        code: Some("submission_criteria".into()),
        outcome: "refused".into(),
        ..applied("x")
    };
    log(&mut store, &refused).unwrap();
    log(&mut store, &refused).unwrap();
    assert_eq!(store.snapshot("alpha").unwrap().action_count().unwrap(), 1);
    store
        .write("alpha", |w| {
            assert_eq!(w.action_count()?, 1);
            w.log_action(&applied("act-2"))?;
            assert_eq!(w.action_count()?, 2);
            Ok(())
        })
        .unwrap();
}

#[test]
fn find_action_answers_the_row_and_refuses_one_that_does_not_decode() {
    // spec: specs/ont/store-sql.md#R30
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let s1 = shelf(&mut store, "s1");
    let mut row = applied("act-1");
    row.edits = vec![s1];
    row.request_id = Some("rq-1".into());
    row.basis = json!([{"id": shelf_ref("s1"), "revision": "r1"}]);
    log(&mut store, &row).unwrap();
    let mut want = logged(1, "act-1");
    want.edits = json!([{"id": shelf_ref("s1"), "revision": "r1", "change": "initial"}]);
    want.request_id = Some("rq-1".into());
    want.basis = json!([{"id": shelf_ref("s1"), "revision": "r1"}]);
    assert_eq!(
        store
            .snapshot("alpha")
            .unwrap()
            .find_action("act-1")
            .unwrap(),
        Some(want)
    );
    // A refused row has no action id.
    let refused = ActionRow {
        action_id: None,
        edits: Vec::new(),
        code: Some("submission_criteria".into()),
        outcome: "refused".into(),
        ..applied("x")
    };
    log(&mut store, &refused).unwrap();
    assert_eq!(
        store.snapshot("alpha").unwrap().find_action("").unwrap(),
        None
    );
    // A time that does not fit u64 does not decode (R21).
    let raw = Connection::open(t.0.join("alpha.sqlite")).unwrap();
    raw.execute("UPDATE action_log SET submitted_at=-1 WHERE seq=1", [])
        .unwrap();
    drop(raw);
    assert_eq!(
        store
            .snapshot("alpha")
            .unwrap()
            .find_action("act-1")
            .unwrap_err()
            .code,
        "store_failure"
    );
    let err = store
        .write("alpha", |w| w.find_action("act-1").map(|_| ()))
        .unwrap_err();
    assert_eq!(err.code, "store_failure");
}

#[test]
fn snapshot_of_reads_another_domain_at_the_write_pin() {
    // spec: specs/ont/store-sql.md#R31
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json", "beta.schema.json"]);
    let note = Edit {
        object_type: "note".into(),
        key: "n1".into(),
        scope: Scope::Domain {
            namespace: namespace("beta"),
            domain: "beta".into(),
            keys: BTreeMap::from([("desk".to_string(), "d1".to_string())]),
        },
        observation: obs(
            "r1",
            Change::Initial,
            None,
            fields(&[("text", value(json!("hello")))]),
        ),
        ingested_at: 30,
    };
    store.write("beta", |w| w.append(&note)).unwrap();
    store
        .write("alpha", |w| {
            let beta = w.snapshot_of("beta")?;
            assert_eq!(beta.head("note", "n1")?.unwrap().revision, "r1");
            assert_eq!(
                w.snapshot_of("alpha").err().map(|e| e.code),
                Some("unknown_domain")
            );
            assert_eq!(
                w.snapshot_of("gamma").err().map(|e| e.code),
                Some("unknown_domain")
            );
            Ok(())
        })
        .unwrap();
    // Another install of beta since this store read it is store_busy.
    let mut v2: Value = serde_json::from_slice(&fixture("beta.schema.json")).unwrap();
    v2["version"] = json!(2);
    Store::open(&t.0)
        .unwrap()
        .install_schema(&serde_json::to_vec(&v2).unwrap(), &install())
        .unwrap();
    let err = store
        .write("alpha", |w| w.snapshot_of("beta").map(|_| ()))
        .unwrap_err();
    assert_eq!(err.code, "store_busy");
}

#[test]
fn install_creates_expression_indexes_used_by_query_plan_and_cleans_stale() {
    let t = Temp::new();
    let v1 = json!({
        "format": "ontology-schema/v1",
        "domain": "ops",
        "version": 1,
        "namespace": {"instance": "test://ops", "account": "root"},
        "scope_keys": [],
        "value_types": {
            "ticket_status": {"base": "string", "enum": ["open", "closed"]},
            "utc_time": {"base": "string", "pattern": "^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$"}
        },
        "sources": {},
        "object_types": {
            "owner": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "title": "name",
                "properties": {
                    "name": {"type": "string", "required": true}
                }
            },
            "ticket": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "title": "summary",
                "properties": {
                    "summary": {"type": "string", "required": true},
                    "status": {"type": {"value_type": "ticket_status"}, "required": true},
                    "detector": {"type": "string", "required": false},
                    "urgent": {"type": "boolean", "required": false},
                    "created_at": {"type": {"value_type": "utc_time"}, "required": false},
                    "assignee": {"type": {"ref": "owner"}, "required": false},
                    "tags": {"type": {"array": "string"}, "required": false}
                }
            }
        },
        "link_types": {},
        "action_types": {},
        "grants": []
    });

    let mut store = Store::open(&t.0).unwrap();
    store
        .install_schema(&serde_json::to_vec(&v1).unwrap(), &install())
        .unwrap();

    // Populate heads rows and verify EXPLAIN QUERY PLAN uses idx_ont_ticket_status.
    let scope = Scope::Domain {
        namespace: Namespace {
            instance: "test://ops".into(),
            account: "root".into(),
        },
        domain: "ops".into(),
        keys: BTreeMap::new(),
    };
    for i in 0..25 {
        let status = if i == 0 { "open" } else { "closed" };
        let detector = if i % 5 == 0 { "ci" } else { "manual" };
        let edit = Edit {
            object_type: "ticket".into(),
            key: format!("t-{i}"),
            scope: scope.clone(),
            observation: obs(
                "r1",
                Change::Initial,
                None,
                fields(&[
                    ("summary", value(json!(format!("ticket {i}")))),
                    ("status", value(json!(status))),
                    ("detector", value(json!(detector))),
                    ("urgent", value(json!(i == 0))),
                    ("created_at", value(json!("2026-12-08T00:00:00Z"))),
                ]),
            ),
            ingested_at: 100 + i as u64,
        };
        store.write("ops", |w| w.append(&edit)).unwrap();
    }

    let reader = store.reader("ops").unwrap();
    let indexes = strings(
        &reader,
        "SELECT name FROM sqlite_schema WHERE type='index' AND substr(name,1,8)='idx_ont_' ORDER BY name",
    );
    assert_eq!(
        indexes,
        vec![
            "idx_ont_ticket_assignee",
            "idx_ont_ticket_created_at",
            "idx_ont_ticket_detector",
            "idx_ont_ticket_status",
            "idx_ont_ticket_urgent",
        ]
    );

    let plan_details = |sql: &str| -> Vec<String> {
        let mut stmt = reader
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };

    let status_plan = plan_details("SELECT _key FROM object_ticket WHERE status = 'open'");
    assert!(
        status_plan
            .iter()
            .any(|line| line.contains("USING INDEX idx_ont_ticket_status")),
        "expected USING INDEX idx_ont_ticket_status, got: {status_plan:?}"
    );
    assert_eq!(
        strings(
            &reader,
            "SELECT _key FROM object_ticket WHERE status = 'open'"
        ),
        vec!["t-0"]
    );

    let detector_plan = plan_details("SELECT _key FROM object_ticket WHERE detector = 'ci'");
    assert!(
        detector_plan
            .iter()
            .any(|line| line.contains("USING INDEX idx_ont_ticket_detector")),
        "expected USING INDEX idx_ont_ticket_detector, got: {detector_plan:?}"
    );

    // Upgrade to v2 removing `detector` and verify stale idx_ont_ticket_detector is cleaned up.
    let mut v2 = v1.clone();
    v2["version"] = json!(2);
    v2["object_types"]["ticket"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("detector");
    store
        .install_schema(&serde_json::to_vec(&v2).unwrap(), &install())
        .unwrap();

    let indexes_v2 = strings(
        &reader,
        "SELECT name FROM sqlite_schema WHERE type='index' AND substr(name,1,8)='idx_ont_' ORDER BY name",
    );
    assert_eq!(
        indexes_v2,
        vec![
            "idx_ont_ticket_assignee",
            "idx_ont_ticket_created_at",
            "idx_ont_ticket_status",
            "idx_ont_ticket_urgent",
        ]
    );
}

#[test]
fn open_read_only_and_write_domain_hold_contract() {
    // spec: specs/ont/store-sql.md#R41
    let src = Temp::new();
    let mut rw = store_with(&src.0, &["alpha.schema.json"]);
    let edit = Edit {
        object_type: "item".into(),
        key: "k1".into(),
        scope: scope(),
        observation: Observation {
            revision: "r1".into(),
            source_revision: "s1".into(),
            observed_at: 10,
            fresh_until: 2000,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: fields(&[("name", value(json!("alpha-item")))]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 10,
    };
    rw.write("alpha", |w| w.append(&edit)).unwrap();
    drop(rw);

    // Writable directory: open_read_only succeeds without immutable=1, refuses writes,
    // and write_domain opens only the named domain read-write.
    let mut ro_writable = Store::open_read_only(&src.0).unwrap();
    assert!(ro_writable.immutable_domains().is_empty());
    let snap = ro_writable.snapshot("alpha").unwrap();
    assert!(!snap.is_immutable());
    assert_eq!(snap.head("item", "k1").unwrap().unwrap().revision, "r1");
    drop(snap);
    assert_eq!(
        ro_writable.write("alpha", |_| Ok(())).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        ro_writable.trial("alpha", |_| Ok(())).unwrap_err().code,
        "store_failure"
    );
    let backup = src.0.join("copy.sqlite");
    assert_eq!(
        ro_writable.backup_to("alpha", &backup).unwrap_err().code,
        "store_failure"
    );
    let edit2 = Edit {
        object_type: "item".into(),
        key: "k2".into(),
        scope: scope(),
        observation: Observation {
            revision: "r1".into(),
            source_revision: "s2".into(),
            observed_at: 11,
            fresh_until: 2000,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: fields(&[("name", value(json!("second")))]),
            lineage: Lineage {
                artifact_sha256: "b".repeat(64),
                pointer: "/1".into(),
            },
        },
        ingested_at: 11,
    };
    ro_writable
        .write_domain("alpha", |w| w.append(&edit2))
        .unwrap();
    assert_eq!(
        ro_writable
            .head("alpha", "item", "k2")
            .unwrap()
            .unwrap()
            .revision,
        "r1"
    );
    drop(ro_writable);

    // Copy alpha.sqlite alone (no -wal, no -shm) into a read-only directory.
    let ro_dir = Temp::new();
    let dst = ro_dir.0.join("alpha.sqlite");
    std::fs::copy(src.0.join("alpha.sqlite"), &dst).unwrap();
    assert!(!ro_dir.0.join("alpha.sqlite-wal").exists());
    assert!(!ro_dir.0.join("alpha.sqlite-shm").exists());
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&ro_dir.0, std::fs::Permissions::from_mode(0o555)).unwrap();
    let probe = ro_dir.0.join(".probe");
    let dir_enforced_ro = match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(_) => true,
    };
    if dir_enforced_ro {
        let store = Store::open_read_only(&ro_dir.0).unwrap();
        assert_eq!(
            store
                .immutable_domains()
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
            vec!["alpha".to_string()]
        );
        let snap = store.snapshot("alpha").unwrap();
        assert!(snap.is_immutable());
        assert_eq!(snap.head("item", "k1").unwrap().unwrap().revision, "r1");
        assert_eq!(
            store.write_domain("alpha", |_| Ok(())).unwrap_err().code,
            "store_failure"
        );
        assert!(!ro_dir.0.join("alpha.sqlite-wal").exists());
        assert!(!ro_dir.0.join("alpha.sqlite-shm").exists());
    }
    // Restore permissions before Temp drops.
    let _ = std::fs::set_permissions(&ro_dir.0, std::fs::Permissions::from_mode(0o755));
    let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o644));

    // Non-WAL database is refused by open_read_only.
    let non_wal = Temp::new();
    let plain_db = non_wal.0.join("alpha.sqlite");
    let conn = Connection::open(&plain_db).unwrap();
    conn.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA application_id=1330533459; PRAGMA user_version=2; CREATE TABLE t (x INT);")
        .unwrap();
    drop(conn);
    assert_eq!(
        Store::open_read_only(&non_wal.0).err().unwrap().code,
        "store_failure"
    );
}

/// One answered call of `echo` by `principal` with the parameters' digest
/// `parameters` and the answer `answer`.
fn echo_call(principal: &str, parameters: &str, answer: Value) -> FnCall {
    FnCall {
        function: "echo".into(),
        kind: "program".into(),
        text_sha256: "a".repeat(64),
        actor: json!({ "principal": principal }),
        called_at: 50,
        parameters_sha256: parameters.repeat(64),
        answer: Ok(answer),
        elapsed_ms: 1,
        action_seq: None,
    }
}
fn sha256_text(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
/// `(answer, answer_sha256)` of the `fn_calls` row `seq`.
fn fn_row(c: &Connection, seq: i64) -> (Option<String>, Option<String>) {
    c.query_row(
        "SELECT answer,answer_sha256 FROM fn_calls WHERE seq=?1",
        [seq],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}
/// The text of a row's answer: its own, else that of the newest earlier row
/// with its digest whose `answer` is not NULL (`fn.md` R43).
fn answer_text(c: &Connection, seq: i64) -> Option<String> {
    c.query_row(
        "SELECT a.answer FROM fn_calls a, fn_calls r WHERE r.seq=?1 AND a.seq<=r.seq AND a.answer_sha256=r.answer_sha256 AND a.answer IS NOT NULL ORDER BY a.seq DESC LIMIT 1",
        [seq],
        |r| r.get(0),
    )
    .ok()
}

#[test]
fn a_repeated_answer_keeps_its_digest_not_its_text() {
    // spec: specs/ont/fn.md#R43
    // spec: specs/ont/store-sql.md#R16
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let reader = Connection::open(t.0.join("alpha.sqlite")).unwrap();
    let text = "{\"word\":\"hi\"}";
    let digest = sha256_text(text);
    let first = store
        .write("alpha", |w| {
            w.log_fn_call(&echo_call("one", "b", json!({"word": "hi"})))
        })
        .unwrap();
    assert_eq!(
        fn_row(&reader, first),
        (Some(text.into()), Some(digest.clone()))
    );
    // Another actor, the same function, parameters and answer: digest only.
    let second = store
        .write("alpha", |w| {
            w.log_fn_call(&echo_call("two", "b", json!({"word": "hi"})))
        })
        .unwrap();
    assert_eq!(fn_row(&reader, second), (None, Some(digest.clone())));
    // A refusal between two answers is not the previous answer.
    let refused = FnCall {
        answer: Err("function_timeout".into()),
        ..echo_call("one", "b", json!(null))
    };
    let r = store.write("alpha", |w| w.log_fn_call(&refused)).unwrap();
    let third = store
        .write("alpha", |w| {
            w.log_fn_call(&echo_call("one", "b", json!({"word": "hi"})))
        })
        .unwrap();
    assert_eq!(fn_row(&reader, third), (None, Some(digest.clone())));
    assert_eq!(
        reader
            .query_row(
                "SELECT outcome,code,answer,answer_sha256 FROM fn_calls WHERE seq=?1",
                [r],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?
                ))
            )
            .unwrap(),
        (
            "refused".into(),
            Some("function_timeout".into()),
            None,
            None
        )
    );
    // Other parameters with the same answer: a first answer, kept whole.
    let other = store
        .write("alpha", |w| {
            w.log_fn_call(&echo_call("one", "c", json!({"word": "hi"})))
        })
        .unwrap();
    assert_eq!(
        fn_row(&reader, other),
        (Some(text.into()), Some(digest.clone()))
    );
    // The text of every deduplicated row is found through its digest.
    for seq in [second, third] {
        assert_eq!(answer_text(&reader, seq).as_deref(), Some(text));
    }
    // An answer over 8,192 bytes keeps its digest only, first or repeated.
    let big = json!({"word": "x".repeat(9000)});
    let big_digest = sha256_text(&serde_json::to_string(&big).unwrap());
    for _ in 0..2 {
        let seq = store
            .write("alpha", |w| {
                w.log_fn_call(&echo_call("one", "d", big.clone()))
            })
            .unwrap();
        assert_eq!(fn_row(&reader, seq), (None, Some(big_digest.clone())));
    }
    // No text is lost: every answered NULL row of at most 8,192 bytes has an
    // earlier row with its digest that holds the text.
    assert_eq!(
        count(
            &reader,
            &format!(
                "SELECT count(*) FROM fn_calls r WHERE r.outcome='answered' AND r.answer IS NULL AND r.answer_sha256<>'{big_digest}' AND NOT EXISTS (SELECT 1 FROM fn_calls a WHERE a.seq<r.seq AND a.answer_sha256=r.answer_sha256 AND a.answer IS NOT NULL)"
            )
        ),
        0
    );
}

#[test]
fn a_changed_answer_is_kept_whole() {
    // spec: specs/ont/fn.md#R43
    // spec: specs/ont/store-sql.md#R16
    let t = Temp::new();
    let mut store = store_with(&t.0, &["alpha.schema.json"]);
    let reader = Connection::open(t.0.join("alpha.sqlite")).unwrap();
    let mut rows = Vec::new();
    for word in ["hi", "ho", "hi", "hi"] {
        let seq = store
            .write("alpha", |w| {
                w.log_fn_call(&echo_call("one", "b", json!({"word": word})))
            })
            .unwrap();
        rows.push(fn_row(&reader, seq));
    }
    let hi = "{\"word\":\"hi\"}".to_string();
    let ho = "{\"word\":\"ho\"}".to_string();
    assert_eq!(
        rows,
        [
            (Some(hi.clone()), Some(sha256_text(&hi))),
            (Some(ho.clone()), Some(sha256_text(&ho))),
            // Back to an earlier answer: changed against the newest row, kept whole.
            (Some(hi.clone()), Some(sha256_text(&hi))),
            (None, Some(sha256_text(&hi))),
        ]
    );
}

#[test]
fn the_append_open_creates_the_fn_calls_index() {
    // spec: specs/ont/store-sql.md#R8
    // spec: specs/ont/fn.md#R43
    // A file of the base's format (no index) and a table of the live store's
    // order of size: 150,000 calls of about 300 answer bytes over 200
    // parameter sets.
    const ROWS: i64 = 150_000;
    let t = Temp::new();
    drop(store_with(&t.0, &["alpha.schema.json"]));
    let path = t.0.join("alpha.sqlite");
    let index = "SELECT count(*) FROM sqlite_schema WHERE type='index' AND name='fn_calls_by_call'";
    {
        let mut raw = Connection::open(&path).unwrap();
        assert_eq!(count(&raw, index), 1);
        raw.execute_batch("DROP INDEX fn_calls_by_call").unwrap();
        let tx = raw.transaction().unwrap();
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO fn_calls(function,kind,schema_version,schema_sha256,text_sha256,actor,called_at,parameters_sha256,outcome,code,answer,answer_sha256,elapsed_ms,action_seq) VALUES ('echo','program',1,?1,?1,'{}',?2,?3,'answered',NULL,?4,?5,1,NULL)",
                )
                .unwrap();
            for i in 0..ROWS {
                let answer = format!("{{\"word\":\"{:0>280}\"}}", i % 997);
                insert
                    .execute(params![
                        "a".repeat(64),
                        i,
                        sha256_text(&(i % 200).to_string()),
                        answer,
                        sha256_text(&answer),
                    ])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let rows_before = |c: &Connection| {
        count(c, "SELECT count(*) FROM fn_calls")
            + count(c, "SELECT coalesce(sum(length(answer)),0) FROM fn_calls")
    };
    let raw = Connection::open(&path).unwrap();
    let before = rows_before(&raw);
    // Opening for reads and writes creates nothing.
    let store = Store::open(&t.0).unwrap();
    assert_eq!(count(&raw, index), 0);
    // The append's open creates it, with no version change and no row rewritten.
    let last = FnCall {
        parameters_sha256: sha256_text(&((ROWS - 1) % 200).to_string()),
        ..echo_call(
            "one",
            "b",
            json!({"word": format!("{:0>280}", (ROWS - 1) % 997)}),
        )
    };
    let started = std::time::Instant::now();
    let first = store
        .write_domain("alpha", |w| w.log_fn_call(&last))
        .unwrap();
    let with_index = started.elapsed();
    assert_eq!(count(&raw, index), 1);
    assert_eq!(count(&raw, "PRAGMA user_version"), 2);
    let plan: String = raw
        .query_row(
            "EXPLAIN QUERY PLAN SELECT answer_sha256 FROM fn_calls WHERE function='echo' AND parameters_sha256='' AND outcome='answered' ORDER BY seq DESC LIMIT 1",
            [],
            |r| r.get(3),
        )
        .unwrap();
    assert!(plan.contains("fn_calls_by_call"), "{plan}");
    // The answer repeats the last row of its parameters: digest only.
    assert_eq!(fn_row(&raw, first).0, None);
    let started = std::time::Instant::now();
    let second = store
        .write_domain("alpha", |w| w.log_fn_call(&last))
        .unwrap();
    let deduplicated = started.elapsed();
    assert_eq!(fn_row(&raw, second).0, None);
    assert_eq!(rows_before(&raw), before + 2);
    assert!(answer_text(&raw, second).is_some());
    eprintln!(
        "fn_calls of {ROWS} rows: append with the index's creation {with_index:?}, deduplicated append {deduplicated:?}"
    );
}

#[test]
fn wave18_sqlite_engine_indexes_parity_backfill_and_query_plans() {
    // spec: specs/ont/store-sql.md#R8
    // 1. Single-source ENGINE_SQLITE_INDEXES matches schema.sql verbatim.
    for (name, stmt) in ont_sql::ENGINE_SQLITE_INDEXES {
        assert!(
            ont_sql::SCHEMA.contains(stmt),
            "ENGINE_SQLITE_INDEXES entry {name} missing verbatim from schema.sql: {stmt}"
        );
    }

    let t = Temp::new();
    drop(store_with(&t.0, &["alpha.schema.json"]));
    let path = t.0.join("alpha.sqlite");
    let idx_count = "SELECT count(*) FROM sqlite_master WHERE type='index' AND tbl_name='action_log' AND name='action_log_by_outcome_seq'";

    // 2. Simulate legacy v2 file lacking action_log_by_outcome_seq.
    {
        let raw = Connection::open(&path).unwrap();
        assert_eq!(count(&raw, idx_count), 1);
        raw.execute_batch("DROP INDEX action_log_by_outcome_seq")
            .unwrap();
        assert_eq!(count(&raw, idx_count), 0);
        // Seed both applied and refused rows so planner exercises the index.
        raw.execute_batch(
            "INSERT INTO action_log (action_id, action_type, domain, schema_domain, schema_version, actor, submitted_at, parameters, basis, edits, outcome, code, failed, request_id, elapsed_ms) VALUES \
             ('a1', 't', 'alpha', 'alpha', 1, '{}', 1, '{}', '{}', '[]', 'applied', NULL, NULL, NULL, 1), \
             (NULL, 't', 'alpha', 'alpha', 1, '{}', 2, '{}', '{}', '[]', 'refused', 'err', '{}', 'r1', 1);",
        )
        .unwrap();
    }

    // 3. Store::open and Store::open_read_only MUST NOT create the missing index.
    let raw = Connection::open(&path).unwrap();
    let _ro = Store::open_read_only(&t.0).unwrap();
    assert_eq!(count(&raw, idx_count), 0);
    let store = Store::open(&t.0).unwrap();
    assert_eq!(count(&raw, idx_count), 0);

    // 4. Store::write_domain creates the index with user_version = 2 unchanged.
    let _ = store
        .write_domain("alpha", |w| w.last_applied_seq())
        .unwrap();
    assert_eq!(count(&raw, idx_count), 1);
    assert_eq!(count(&raw, "PRAGMA user_version"), 2);

    // 5. EXPLAIN QUERY PLAN uses action_log_by_outcome_seq on all 4 engine queries.
    let explain = |sql: &str| -> String {
        let mut stmt = raw.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let details: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        details.join(" | ")
    };
    for sql in [
        "SELECT seq FROM action_log WHERE outcome='applied' ORDER BY seq DESC LIMIT 50",
        "SELECT seq FROM action_log WHERE outcome='refused' AND request_id IS NOT NULL ORDER BY seq DESC LIMIT 50",
        "SELECT COUNT(*) FROM action_log WHERE outcome='applied'",
        "SELECT MAX(seq) FROM action_log WHERE outcome='applied'",
    ] {
        let plan = explain(sql);
        assert!(
            plan.contains("action_log_by_outcome_seq"),
            "expected action_log_by_outcome_seq in plan for {sql}: {plan}"
        );
    }
}

/// Exercise `StoreBackend`, `DomainRead`, and `DomainWrite` generically over
/// any backend `S: StoreBackend` (no SQLite types).
fn exercise_store_backend<S: StoreBackend>(store: &mut S, backup_target: &Path) {
    let alpha_sql_v1 = serde_json::to_vec(&json!({
        "format": "ontology-schema/v1",
        "domain": "alpha",
        "version": 1,
        "namespace": {"instance": "test", "account": "alpha"},
        "scope_keys": ["team"],
        "object_types": {
            "shelf": {
                "owner": "ontology",
                "primary_key": {"from": "/native_key"},
                "properties": {
                    "label": {"type": "string", "required": true}
                }
            }
        },
        "functions": {
            "echo": {
                "description": "Answers its parameters.",
                "parameters": {
                    "word": {"type": "string", "required": true}
                },
                "program": "/bin/cat",
                "answer_bytes": 4096,
                "timeout_ms": 10000
            },
            "list_shelves": {
                "kind": "sql",
                "description": "Lists shelves in key order.",
                "parameters": {
                    "prefix": {"type": "string", "required": false}
                },
                "returns": {"array": {"struct": {"key": "string", "label": "string"}}},
                "sql": "SELECT _key AS key, label FROM object_shelf WHERE (:prefix IS NULL OR substr(_key, 1, length(:prefix)) = :prefix) ORDER BY _key",
                "answer_bytes": 4096
            }
        }
    }))
    .unwrap();
    let alpha_sql_v2 = serde_json::to_vec(&json!({
        "format": "ontology-schema/v1",
        "domain": "alpha",
        "version": 2,
        "namespace": {"instance": "test", "account": "alpha"},
        "scope_keys": ["team"],
        "object_types": {
            "shelf": {
                "owner": "ontology",
                "primary_key": {"from": "/native_key"},
                "properties": {
                    "label": {"type": "string", "required": true},
                    "note": {"type": "string", "required": false}
                }
            }
        },
        "functions": {
            "echo": {
                "description": "Answers its parameters.",
                "parameters": {
                    "word": {"type": "string", "required": true}
                },
                "program": "/bin/cat",
                "answer_bytes": 4096,
                "timeout_ms": 10000
            },
            "list_shelves": {
                "kind": "sql",
                "description": "Lists shelves in key order.",
                "parameters": {
                    "prefix": {"type": "string", "required": false}
                },
                "returns": {"array": {"struct": {"key": "string", "label": "string"}}},
                "sql": "SELECT _key AS key, label FROM object_shelf WHERE (:prefix IS NULL OR substr(_key, 1, length(:prefix)) = :prefix) ORDER BY _key",
                "answer_bytes": 4096
            }
        }
    }))
    .unwrap();

    let who_v1 = Install {
        installed_at: 10,
        source_repository: Some("example/alpha".into()),
        source_commit: Some("commit-1".into()),
        source_path: Some("alpha.json".into()),
        ..Install::default()
    };
    let pin1 = store.install_schema(&alpha_sql_v1, &who_v1).unwrap();
    assert_eq!(pin1.domain, "alpha");
    assert_eq!(pin1.version, 1);
    store
        .install_schema(&fixture("beta.schema.json"), &install())
        .unwrap();
    assert_eq!(store.domains(), vec!["alpha", "beta"]);
    assert!(store.immutable_domains().is_empty());
    assert_eq!(store.schema_set().pin("alpha"), Some(&pin1));

    // Plan and install v2 through StoreBackend::plan_schema + install_planned.
    let plan = store.plan_schema(&alpha_sql_v2).unwrap();
    assert!(!plan.breaking);
    let who_v2 = Install {
        installed_at: 20,
        source_repository: Some("example/alpha".into()),
        source_commit: Some("commit-2".into()),
        source_path: Some("alpha.v2.json".into()),
        plan_sha256: Some(plan.sha256()),
        ..Install::default()
    };
    let planned = store.install_planned(&alpha_sql_v2, &who_v2, None).unwrap();
    assert!(planned.changed);
    assert_eq!(planned.pin.version, 2);

    // Exercise DomainWrite + DomainRead inside a write transaction, including
    // steps, renew, log_action (applied and refused), log_fn_call, snapshot_of,
    // and SQL function execution seeing uncommitted writes.
    let schema = store.schema_set().schema("alpha").unwrap().clone();
    let fn_def = schema.functions.get("list_shelves").unwrap().clone();
    store
        .write("alpha", |w| {
            assert_eq!(w.schema_set().pin("alpha"), Some(&planned.pin));
            let s1 = w.append(&edit(
                "shelf",
                "a1",
                label_obs("r1", Change::Initial, None, "alpha-1"),
            ))?;
            let s2 = w.append(&edit(
                "shelf",
                "a2",
                label_obs("r1", Change::Initial, None, "alpha-2"),
            ))?;
            // Rolled-back step leaves no trace.
            w.begin_step()?;
            w.append(&edit(
                "shelf",
                "a_rolled_back",
                label_obs("r1", Change::Initial, None, "gone"),
            ))?;
            assert!(w.head("shelf", "a_rolled_back")?.is_some());
            w.end_step(false)?;
            assert!(w.head("shelf", "a_rolled_back")?.is_none());

            // Kept step persists inside transaction.
            w.begin_step()?;
            let s3 = w.append(&edit(
                "shelf",
                "a3",
                label_obs("r1", Change::Initial, None, "alpha-3"),
            ))?;
            w.end_step(true)?;

            // Retract a2 so live_keys vs scan_heads/object_view_page differ.
            let s4 = w.append(&edit(
                "shelf",
                "a2",
                obs("r2", Change::Retraction, Some("r1"), BTreeMap::new()),
            ))?;

            // Renew a1 in place.
            w.renew("shelf", "a1", 15, 25)?;
            let a1_head = w.head("shelf", "a1")?.unwrap();
            let a1_row = w.head_row(&a1_head)?;
            assert_eq!(a1_row.observed_at, 15);
            assert_eq!(a1_row.fresh_until, 25);

            // Log applied and refused actions.
            let mut app1 = applied("act-gen-1");
            app1.edits = vec![s1, s2];
            let seq1 = w.log_action(&app1)?;
            let mut app2 = applied("act-gen-2");
            app2.edits = vec![s3, s4];
            let seq2 = w.log_action(&app2)?;
            let mut ref1 = ActionRow {
                action_id: None,
                outcome: "refused".into(),
                code: Some("submission_criteria".into()),
                request_id: Some("req-ref-1".into()),
                basis: json!({"field": "/label"}),
                ..applied("unused")
            };
            ref1.edits = Vec::new();
            let _ref_seq1 = w.log_action(&ref1)?;
            let mut ref2 = ActionRow {
                action_id: None,
                outcome: "refused".into(),
                code: Some("not_granted".into()),
                request_id: None,
                ..applied("unused")
            };
            ref2.edits = Vec::new();
            let _ref_seq2 = w.log_action(&ref2)?;

            assert_eq!(w.action_count()?, 2);
            assert_eq!(w.last_applied_seq()?, Some(seq2 as u64));
            assert_eq!(w.find_action("act-gen-1")?.map(|r| r.seq), Some(seq1));

            // Cross-domain snapshot_of inside DomainWrite.
            let beta_snap = w.snapshot_of("beta")?;
            assert!(beta_snap.head("note", "n1")?.is_none());
            assert_eq!(w.snapshot_of("alpha").err().unwrap().code, "unknown_domain");

            // Dynamic dispatch &dyn DomainRead inside write sees uncommitted state.
            let dyn_read: &dyn DomainRead = w;
            assert_eq!(dyn_read.live_keys("shelf", 10)?, vec!["a1", "a3"]);
            assert_eq!(
                dyn_read.types_read(&schema, &fn_def).unwrap(),
                std::collections::BTreeSet::from(["shelf".to_string()])
            );
            let sel = dyn_read
                .run_select(&schema, &fn_def, &BTreeMap::new(), 100)
                .unwrap();
            assert_eq!(sel.columns, vec!["key", "label"]);
            assert_eq!(
                sel.rows,
                vec![
                    vec![SqlCell::Text("a1".into()), SqlCell::Text("alpha-1".into())],
                    vec![SqlCell::Text("a3".into()), SqlCell::Text("alpha-3".into())],
                ]
            );
            Ok(())
        })
        .unwrap();

    // Exercise StoreBackend::write_domain (log_fn_call through shared ref).
    let fn_seq = store
        .write_domain("alpha", |w| {
            w.log_fn_call(&echo_call("gen", "b", json!({"word": "ok"})))
        })
        .unwrap();
    assert_eq!(fn_seq, 1);

    // Exercise StoreBackend::log_fn_calls (empty, single, batched in steps, unknown, refused before).
    assert_eq!(
        store
            .log_fn_calls("missing", &[], false, || Ok(()))
            .unwrap_err()
            .code,
        "unknown_domain"
    );
    store.log_fn_calls("alpha", &[], false, || Ok(())).unwrap();
    store
        .log_fn_calls(
            "alpha",
            &[echo_call("gen", "c", json!({"word": "one"}))],
            false,
            || Ok(()),
        )
        .unwrap();
    store
        .log_fn_calls(
            "alpha",
            &[
                echo_call("missing_fn", "d", json!({})),
                echo_call("gen", "e", json!({"word": "two"})),
            ],
            true,
            || Ok(()),
        )
        .unwrap();
    assert_eq!(
        store
            .log_fn_calls(
                "alpha",
                &[echo_call("gen", "f", json!({"word": "blocked"}))],
                false,
                || {
                    Err(Refusal {
                        code: "store_frozen",
                        violations: Vec::new(),
                    })
                },
            )
            .unwrap_err()
            .code,
        "store_frozen"
    );

    // Exercise StoreBackend::trial (rolls back appends).
    let trial_seen = store
        .trial("alpha", |w| {
            w.append(&edit(
                "shelf",
                "a_trial",
                label_obs("r1", Change::Initial, None, "ephemeral"),
            ))?;
            w.live_keys("shelf", 10)
        })
        .unwrap();
    assert_eq!(trial_seen, vec!["a1", "a3", "a_trial"]);

    // Exercise every DomainRead method on S::Snapshot and &dyn DomainRead.
    let snap = store.snapshot("alpha").unwrap();
    let read: &dyn DomainRead = &snap;
    assert_eq!(
        read.latest_install_provenance().unwrap(),
        InstallProvenance {
            source_repository: Some("example/alpha".into()),
            source_commit: Some("commit-2".into()),
            source_path: Some("alpha.v2.json".into()),
        }
    );
    assert_eq!(
        read.head_access("shelf", "a1").unwrap(),
        Some(HeadAccess {
            key: "a1".into(),
            scope: scope(),
            retracted: false,
        })
    );
    assert_eq!(
        read.head_access("shelf", "a2").unwrap(),
        Some(HeadAccess {
            key: "a2".into(),
            scope: scope(),
            retracted: true,
        })
    );
    assert_eq!(read.head_access("shelf", "a_trial").unwrap(), None);

    // scan_heads pagination (includes retracted).
    let scan1 = read.scan_heads("shelf", None, 2).unwrap();
    assert_eq!(
        scan1
            .iter()
            .map(|h| (h.key.as_str(), h.retracted))
            .collect::<Vec<_>>(),
        vec![("a1", false), ("a2", true)]
    );
    let scan2 = read.scan_heads("shelf", Some("a2"), 2).unwrap();
    assert_eq!(
        scan2
            .iter()
            .map(|h| (h.key.as_str(), h.retracted))
            .collect::<Vec<_>>(),
        vec![("a3", false)]
    );

    // live_keys respects limit and skips retracted.
    assert_eq!(read.live_keys("shelf", 1).unwrap(), vec!["a1"]);
    assert_eq!(read.live_keys("shelf", 10).unwrap(), vec!["a1", "a3"]);

    // object_view_page pagination (non-retracted only) and invalid type refusal.
    let page1 = read.object_view_page("shelf", None, 1).unwrap();
    assert_eq!(page1.len(), 1);
    assert_eq!(page1[0].key, "a1");
    assert_eq!(page1[0].fresh_until, 25);
    assert_eq!(page1[0].schema, planned.pin);
    let page2 = read.object_view_page("shelf", Some("a1"), 10).unwrap();
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].key, "a3");
    assert_eq!(
        read.object_view_page("Bad-Name", None, 10)
            .unwrap_err()
            .code,
        "store_failure"
    );

    // history_page descending pagination.
    let hp1 = read.history_page(None, 2).unwrap();
    assert_eq!(hp1.len(), 2);
    assert!(hp1[0].sequence > hp1[1].sequence);
    let hp2 = read.history_page(Some(hp1[1].sequence), 10).unwrap();
    assert_eq!(hp2.len(), 2);
    assert!(hp2[0].sequence < hp1[1].sequence);
    assert!(hp2[0].sequence > hp2[1].sequence);

    // action_log_page filtering by seq bound, action_id, and object.
    let all_applied = read
        .action_log_page(&ActionLogQuery::default(), 10)
        .unwrap();
    assert_eq!(
        all_applied
            .iter()
            .map(|r| r.action_id.as_str())
            .collect::<Vec<_>>(),
        vec!["act-gen-2", "act-gen-1"]
    );
    let by_id = read
        .action_log_page(
            &ActionLogQuery {
                action_id: Some("act-gen-1".into()),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id[0].action_id, "act-gen-1");
    let by_obj = read
        .action_log_page(
            &ActionLogQuery {
                object: Some(("shelf".into(), "a3".into())),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(by_obj.len(), 1);
    assert_eq!(by_obj[0].action_id, "act-gen-2");
    let before_excl = read
        .action_log_page(
            &ActionLogQuery {
                before_seq: Some(all_applied[0].seq),
                inclusive: false,
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(before_excl.len(), 1);
    assert_eq!(before_excl[0].action_id, "act-gen-1");
    let before_incl = read
        .action_log_page(
            &ActionLogQuery {
                before_seq: Some(all_applied[0].seq),
                inclusive: true,
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(before_incl.len(), 2);

    // refused_actions_page filtering by require_request_id and seq bound.
    let all_refused = read
        .refused_actions_page(&RefusedActionsQuery::default(), 10)
        .unwrap();
    assert_eq!(all_refused.len(), 2);
    assert!(all_refused[0].seq > all_refused[1].seq);
    let with_req_id = read
        .refused_actions_page(
            &RefusedActionsQuery {
                require_request_id: true,
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(with_req_id.len(), 1);
    assert_eq!(with_req_id[0].request_id.as_deref(), Some("req-ref-1"));
    let ref_before = read
        .refused_actions_page(
            &RefusedActionsQuery {
                before_seq: Some(all_refused[0].seq),
                inclusive: false,
                require_request_id: false,
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(ref_before.len(), 1);
    assert_eq!(ref_before[0].seq, all_refused[1].seq);

    // since (inclusive), until (exclusive), and u64::MAX bounds on both queries.
    let t = all_applied[0].submitted_at;
    assert_eq!(
        read.action_log_page(
            &ActionLogQuery {
                since: Some(t),
                until: Some(t + 1),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap()
        .len(),
        2
    );
    assert!(
        read.action_log_page(
            &ActionLogQuery {
                since: Some(t + 1),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        read.action_log_page(
            &ActionLogQuery {
                until: Some(t),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        read.action_log_page(
            &ActionLogQuery {
                since: Some(u64::MAX),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        read.action_log_page(
            &ActionLogQuery {
                until: Some(u64::MAX),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap()
        .len(),
        2
    );
    let rt = all_refused[0].submitted_at;
    assert_eq!(
        read.refused_actions_page(
            &RefusedActionsQuery {
                since: Some(rt),
                until: Some(rt + 1),
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap()
        .len(),
        2
    );
    assert!(
        read.refused_actions_page(
            &RefusedActionsQuery {
                since: Some(rt + 1),
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        read.refused_actions_page(
            &RefusedActionsQuery {
                until: Some(rt),
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        read.refused_actions_page(
            &RefusedActionsQuery {
                since: Some(u64::MAX),
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        read.refused_actions_page(
            &RefusedActionsQuery {
                until: Some(u64::MAX),
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap()
        .len(),
        2
    );

    // types_read and run_select with bound parameter on Snapshot.
    assert_eq!(
        read.types_read(&schema, &fn_def).unwrap(),
        std::collections::BTreeSet::from(["shelf".to_string()])
    );
    let filtered_sel = read
        .run_select(
            &schema,
            &fn_def,
            &BTreeMap::from([("prefix".to_string(), json!("a3"))]),
            100,
        )
        .unwrap();
    assert_eq!(
        filtered_sel.rows,
        vec![vec![
            SqlCell::Text("a3".into()),
            SqlCell::Text("alpha-3".into()),
        ]]
    );

    // action_count, find_action, last_applied_seq via DomainRead.
    assert_eq!(read.action_count().unwrap(), 2);
    assert_eq!(
        read.find_action("act-gen-2").unwrap().map(|r| r.action_id),
        Some("act-gen-2".into())
    );
    assert_eq!(
        read.last_applied_seq().unwrap(),
        Some(all_applied[0].seq as u64)
    );
    drop(snap);

    // action_type, outcome, and param_intent_key pushdown on applied and refused rows
    // (including strict JSON-string parity rejecting numeric/bool/array/non-object shapes).
    store
        .write("alpha", |w| {
            let applied_match = ActionRow {
                action_id: Some("act-crit-1".into()),
                action_type: "add_criterion".into(),
                actor: json!({"principal": "agent"}),
                submitted_at: 10,
                parameters: json!({"intent": {"object_type": "intent", "native_key": "int-a"}}),
                basis: json!({}),
                edits: Vec::new(),
                outcome: "applied".into(),
                code: None,
                failed: None,
                request_id: None,
                elapsed_ms: Some(1),
                functions: Vec::new(),
            };
            w.log_action(&applied_match)?;
            let applied_other = ActionRow {
                action_id: Some("act-crit-2".into()),
                parameters: json!({"intent": {"object_type": "intent", "native_key": "int-b"}}),
                ..applied_match.clone()
            };
            w.log_action(&applied_other)?;
            for (action_type, params) in [
                ("add_criterion", json!({"intent": {"native_key": "int-a"}})),
                ("add_criterion", json!({"intent": {"native_key": 123}})),
                ("add_criterion", json!({"intent": {"native_key": true}})),
                (
                    "add_criterion",
                    json!({"intent": {"native_key": ["int-a"]}}),
                ),
                ("add_criterion", json!({"intent": "int-a"})),
                ("add_criterion", json!(["not-an-object"])),
                ("other_action", json!({"intent": {"native_key": "int-a"}})),
            ] {
                w.log_action(&ActionRow {
                    action_id: None,
                    action_type: action_type.into(),
                    actor: json!({"principal": "agent"}),
                    submitted_at: 11,
                    parameters: params,
                    basis: json!({}),
                    edits: Vec::new(),
                    outcome: "refused".into(),
                    code: Some("invalid_parameter".into()),
                    failed: None,
                    request_id: None,
                    elapsed_ms: Some(1),
                    functions: Vec::new(),
                })?;
            }
            Ok(())
        })
        .unwrap();
    let snap2 = store.snapshot("alpha").unwrap();
    let crit_a = snap2
        .action_log_page(
            &ActionLogQuery {
                action_type: Some("add_criterion".into()),
                outcome: Some("applied".into()),
                param_intent_key: Some("int-a".into()),
                ..ActionLogQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(crit_a.len(), 1);
    assert_eq!(crit_a[0].action_id, "act-crit-1");
    let ref_a = snap2
        .refused_actions_page(
            &RefusedActionsQuery {
                action_type: Some("add_criterion".into()),
                param_intent_key: Some("int-a".into()),
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(ref_a.len(), 1);
    assert_eq!(ref_a[0].parameters["intent"]["native_key"], "int-a");
    for non_string_key in ["123", "true"] {
        let none = snap2
            .refused_actions_page(
                &RefusedActionsQuery {
                    param_intent_key: Some(non_string_key.into()),
                    ..RefusedActionsQuery::default()
                },
                10,
            )
            .unwrap();
        assert!(none.is_empty(), "non-string key {non_string_key} matched");
    }
    let ref_all_a = snap2
        .refused_actions_page(
            &RefusedActionsQuery {
                param_intent_key: Some("int-a".into()),
                ..RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap();
    assert_eq!(ref_all_a.len(), 2);
    assert_eq!(ref_all_a[0].action_type, "other_action");
    assert_eq!(ref_all_a[1].action_type, "add_criterion");
    drop(snap2);

    // StoreBackend::backup_to creates a copy at backup_target.
    store.backup_to("alpha", backup_target).unwrap();
    assert!(backup_target.is_file());
}

#[test]
fn store_backend_and_domain_traits_work_generically() {
    // spec: specs/ont/store-sql.md#R28
    // spec: specs/ont/store-sql.md#R42
    let t = Temp::new();
    let mut store = Store::open(&t.0).unwrap();
    let backup = t.0.join("alpha.backup.sqlite");
    exercise_store_backend(&mut store, &backup);
    let pin = store.schema_set().pin("alpha").unwrap().clone();
    ont_sql::verify_copy(&backup, &pin).unwrap();
    let conn = ont_sql::rusqlite::Connection::open_with_flags(
        t.0.join("alpha.sqlite"),
        ont_sql::rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let logged: i64 = conn
        .query_row("SELECT count(*) FROM fn_calls", [], |r| r.get(0))
        .unwrap();
    assert_eq!(logged, 4);
}

#[test]
fn verify_copy_readonly_checks_integrity_rejects_hardlinks_and_makes_zero_writes() {
    // spec: specs/ont/store-sql.md#R26
    // spec: specs/ont/store-sql.md#R27
    use std::os::unix::fs::PermissionsExt;
    let t = Temp::new();
    let dir = t.0.join("store");
    let ro_dir = t.0.join("readonly");
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&ro_dir).unwrap();
    let mut store = store_with(&dir, &["alpha.schema.json", "beta.schema.json"]);
    shelf(&mut store, "s1");
    let alpha = store.schema_set().pin("alpha").unwrap().clone();
    let beta = store.schema_set().pin("beta").unwrap().clone();

    let copy = ro_dir.join("alpha.sqlite");
    store.backup_to("alpha", &copy).unwrap();
    let before_bytes = std::fs::read(&copy).unwrap();
    let before_mtime = std::fs::metadata(&copy).unwrap().modified().unwrap();

    // Lock down file and directory read-only: verify_copy_readonly must make zero writes
    // and create zero -wal/-shm sidecar files.
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o400)).unwrap();
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o500)).unwrap();

    ont_sql::verify_copy_readonly(&copy, &alpha).unwrap();
    assert_eq!(
        ont_sql::verify_copy_readonly(&copy, &beta)
            .unwrap_err()
            .code,
        "backup_pin_mismatch"
    );

    // Restore permissions so assertions/cleanup work cleanly.
    std::fs::set_permissions(&ro_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600)).unwrap();

    assert_eq!(std::fs::read(&copy).unwrap(), before_bytes);
    assert_eq!(
        std::fs::metadata(&copy).unwrap().modified().unwrap(),
        before_mtime
    );
    let mut entries: Vec<String> = std::fs::read_dir(&ro_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, ["alpha.sqlite"]);

    // Hard link (st_nlink > 1) must be refused with store_path_is_hardlinked
    // by verify_copy_readonly, verify_copy, and backup_to.
    let hard = ro_dir.join("alpha-hard.sqlite");
    std::fs::hard_link(&copy, &hard).unwrap();
    assert_eq!(
        ont_sql::verify_copy_readonly(&copy, &alpha)
            .unwrap_err()
            .code,
        "store_path_is_hardlinked"
    );
    assert_eq!(
        ont_sql::verify_copy(&copy, &alpha).unwrap_err().code,
        "store_path_is_hardlinked"
    );
    assert_eq!(
        store.backup_to("alpha", &copy).unwrap_err().code,
        "store_path_is_hardlinked"
    );
    std::fs::remove_file(&hard).unwrap();

    // Hard-linked sidecar is also rejected with store_path_is_hardlinked.
    let foreign = t.0.join("foreign.bin");
    std::fs::write(&foreign, b"foreign").unwrap();
    let wal_hard = ro_dir.join("alpha.sqlite-wal");
    std::fs::hard_link(&foreign, &wal_hard).unwrap();
    assert_eq!(
        ont_sql::verify_copy_readonly(&copy, &alpha)
            .unwrap_err()
            .code,
        "store_path_is_hardlinked"
    );
    std::fs::remove_file(&wal_hard).unwrap();

    // Symlink rejected with store_path_is_symlink.
    let sym = ro_dir.join("alpha-sym.sqlite");
    std::os::unix::fs::symlink(&copy, &sym).unwrap();
    assert_eq!(
        ont_sql::verify_copy_readonly(&sym, &alpha)
            .unwrap_err()
            .code,
        "store_path_is_symlink"
    );
    std::fs::remove_file(&sym).unwrap();

    // Corrupt SQLite database B-tree page (after 100-byte file header) fails PRAGMA integrity_check -> store_failure.
    let corrupt = ro_dir.join("corrupt.sqlite");
    std::fs::copy(&copy, &corrupt).unwrap();
    let mut raw = std::fs::read(&corrupt).unwrap();
    for b in &mut raw[100..256] {
        *b ^= 0xFF;
    }
    std::fs::write(&corrupt, &raw).unwrap();
    assert_eq!(
        ont_sql::verify_copy_readonly(&corrupt, &alpha)
            .unwrap_err()
            .code,
        "store_failure"
    );
}
