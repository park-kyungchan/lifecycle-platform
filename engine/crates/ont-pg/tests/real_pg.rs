//! The store backend against a REAL PostgreSQL (`specs/ont/store-pg.md` R3, R22,
//! R24, R27, R28), the counterpart of the mock-server tests of `store.rs` and
//! `wire.rs`. It runs only when ONT_PG_TEST_HOST, ONT_PG_TEST_PORT,
//! ONT_PG_TEST_USER, ONT_PG_TEST_PASSWORD and ONT_PG_TEST_DB are all set (the
//! connection is read from the environment, never from a file); with any of
//! them unset each test prints one line and passes, so a host without
//! PostgreSQL stays green. Every test creates a database of its own with a
//! unique name through the configured one, works only in it, and drops it
//! at the end (also when the test fails), so the tests run in parallel and
//! leave nothing. The configured user must be allowed to `CREATE DATABASE`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::{JsonType, PropertyType, Schema};
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_pg::ddl::{derived_names, install_ddl, pg_ident};
use ont_pg::store::{DOMAIN, sha256_hex};
use ont_pg::sync::{copy_domain, reconcile_pg, reconcile_sqlite};
use ont_pg::{
    Password, PgConfig, PgConn, PgConnectionScope, PgDomain, PgParam, PgStore, PgStoreConfig,
    translate_select,
};
use ont_sql::{DomainRead, DomainWrite, Edit, FnCall, Install, PushdownForm, StoreBackend};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The skip line is printed once per run, not once per test.
static SKIPPED: AtomicBool = AtomicBool::new(false);

/// The connection of the environment: host, port, user, password, database.
struct Env {
    host: String,
    port: u16,
    user: String,
    password: String,
    database: String,
}
impl Env {
    /// `None` (after one line) when any of the five variables is unset.
    fn read() -> Option<Self> {
        let get = |name: &str| std::env::var(name).ok();
        let (Some(host), Some(port), Some(user), Some(password), Some(database)) = (
            get("ONT_PG_TEST_HOST"),
            get("ONT_PG_TEST_PORT"),
            get("ONT_PG_TEST_USER"),
            get("ONT_PG_TEST_PASSWORD"),
            get("ONT_PG_TEST_DB"),
        ) else {
            if !SKIPPED.swap(true, Ordering::Relaxed) {
                println!("skipped: no ONT_PG_TEST_*");
            }
            return None;
        };
        let port = port.parse().expect("ONT_PG_TEST_PORT is a port number");
        Some(Self {
            host,
            port,
            user,
            password,
            database,
        })
    }
    fn wire(&self, database: &str) -> PgConfig {
        let mut c = PgConfig::new(&self.host, self.port, &self.user, database);
        c.password = Some(Password::new(self.password.clone()));
        c
    }
}

/// A database of its own, dropped when the guard is.
struct TestDb {
    env: Env,
    name: String,
}
static COUNTER: AtomicU64 = AtomicU64::new(0);
impl TestDb {
    fn create(env: Env) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = format!(
            "ont_pg_real_{}_{}_{nanos}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let db = Self { env, name };
        let mut admin = PgConn::connect_for_test(&db.env.wire(&db.env.database)).unwrap();
        admin
            .batch_execute(&format!("CREATE DATABASE \"{}\"", db.name))
            .unwrap();
        db
    }
    fn wire(&self) -> PgConfig {
        self.env.wire(&self.name)
    }
    /// The one domain `corpus` in the schema `corpus` of this database, with no reader
    /// role (a role belongs to the cluster, not to the database).
    fn config(&self) -> PgStoreConfig {
        let domain = PgDomain {
            name: DOMAIN.to_string(),
            pg_schema: "corpus".to_string(),
            reader_role: None,
        };
        PgStoreConfig::with_domains(self.wire(), vec![domain]).unwrap()
    }
    fn conn(&self) -> PgConn {
        PgConn::connect_for_test(&self.wire()).unwrap()
    }
    fn conn_for(&self, domain: &str, pg_schema: &str) -> PgConn {
        PgConn::connect_checked(
            &self.wire(),
            PgConnectionScope::Domain {
                domain,
                pg_schema,
                schema: None,
            },
        )
        .unwrap()
    }
}
impl Drop for TestDb {
    fn drop(&mut self) {
        let dropped =
            PgConn::connect_for_test(&self.env.wire(&self.env.database)).and_then(|mut admin| {
                admin.batch_execute(&format!(
                    "DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)",
                    self.name
                ))
            });
        if let Err(e) = dropped {
            eprintln!("could not drop {}: {e}", self.name);
        }
    }
}

/// A database of its own, or `None` without the environment.
fn database() -> Option<TestDb> {
    Env::read().map(TestDb::create)
}

fn corpus_bytes() -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ontology")
            .join("corpus.schema.json"),
    )
    .unwrap()
}
fn namespace() -> Namespace {
    Schema::parse(&corpus_bytes()).unwrap().namespace
}
fn scope() -> Scope {
    Scope::Domain {
        namespace: namespace(),
        domain: DOMAIN.into(),
        keys: BTreeMap::new(),
    }
}
fn install() -> Install {
    Install {
        installed_at: 1,
        source_repository: Some("repo".into()),
        ..Install::default()
    }
}
fn publication(key: &str, change: Change) -> Edit {
    let v = |x: Value| Knowledge::Value(x);
    Edit {
        object_type: "publication".into(),
        key: key.into(),
        scope: scope(),
        observation: Observation {
            revision: "r1".into(),
            source_revision: "src-r1".into(),
            observed_at: 10,
            fresh_until: 20,
            change,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([
                ("area".to_string(), v(json!("palantir"))),
                ("class".to_string(), v(json!("documentation"))),
                ("path".to_string(), v(json!("palantir/docs/a.md"))),
                ("sha256".to_string(), v(json!("0".repeat(64)))),
                ("aliases".to_string(), v(json!(["https://example.test/a"]))),
            ]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    }
}
fn count(conn: &mut PgConn, table: &str) -> String {
    let rows = conn
        .query(&format!("SELECT count(*)::text FROM corpus.{table}"), &[])
        .unwrap();
    rows.rows[0].get(0).unwrap().to_string()
}

// spec: specs/ont/store-pg.md#R3
#[test]
fn scram_password_connect() {
    let Some(db) = database() else { return };
    let mut conn = db.conn();
    assert_eq!(conn.transaction_status(), b'I');
    let rows = conn.query("SELECT current_user::text", &[]).unwrap();
    assert_eq!(rows.rows[0].get(0), Some(db.env.user.as_str()));
    // The server's stored verifier of the role is SCRAM, when readable.
    if let Ok(rows) = conn.query(
        "SELECT rolpassword LIKE 'SCRAM-SHA-256$%' FROM pg_authid WHERE rolname = current_user",
        &[],
    ) {
        assert_eq!(rows.rows[0].get(0), Some("t"));
    }
    // Another password is refused by the server.
    let mut wrong = db.wire();
    wrong.password = Some(Password::new(format!("{}-wrong", db.env.password)));
    assert!(PgConn::connect_for_test(&wrong).is_err());
}

// spec: specs/ont/store-pg.md#R24
#[test]
fn installs_the_schema_and_reopens_on_it() {
    let Some(db) = database() else { return };
    let bytes = corpus_bytes();
    let mut store = PgStore::open(db.config()).unwrap();
    assert!(store.domains().is_empty());
    assert_eq!(store.snapshot(DOMAIN).unwrap_err().code, "unknown_domain");
    let pin = store.install_schema(&bytes, &install()).unwrap();
    assert_eq!(pin.sha256, sha256_hex(&bytes));
    assert_eq!(store.domains(), [DOMAIN]);
    let mut conn = db.conn();
    assert_eq!(count(&mut conn, "schema_installs"), "1");
    let rows = conn
        .query("SELECT sha256 FROM corpus.schema_installs", &[])
        .unwrap();
    assert_eq!(
        rows.rows[0].get(0),
        Some(pin.sha256.to_ascii_lowercase().as_str())
    );
    // The tables of the schema exist and are empty.
    for table in ["heads", "history", "action_log"] {
        assert_eq!(count(&mut conn, table), "0", "{table}");
    }
    // A store opened later finds the install.
    let reopened = PgStore::open(db.config()).unwrap();
    assert_eq!(reopened.domains(), [DOMAIN]);
    let snap = reopened.snapshot(DOMAIN).unwrap();
    let provenance = snap.latest_install_provenance().unwrap();
    assert_eq!(provenance.source_repository.as_deref(), Some("repo"));
}

// spec: specs/ont/store-pg.md#R24
#[test]
fn a_second_install_of_the_same_schema_is_idempotent() {
    let Some(db) = database() else { return };
    let bytes = corpus_bytes();
    let mut store = PgStore::open(db.config()).unwrap();
    let first = store.install_schema(&bytes, &install()).unwrap();
    let again = store
        .install_schema(
            &bytes,
            &Install {
                installed_at: 99,
                ..Install::default()
            },
        )
        .unwrap();
    assert_eq!(first, again);
    let mut conn = db.conn();
    assert_eq!(count(&mut conn, "schema_installs"), "1");
    let rows = conn
        .query("SELECT installed_at::text FROM corpus.schema_installs", &[])
        .unwrap();
    assert_eq!(rows.rows[0].get(0), Some("1"));
    // A second store (another connection) installs it again too.
    let mut other = PgStore::open(db.config()).unwrap();
    assert_eq!(other.install_schema(&bytes, &install()).unwrap(), first);
    assert_eq!(count(&mut conn, "schema_installs"), "1");
}

// spec: specs/ont/store-pg.md#R27
#[test]
fn one_write_reads_back() {
    let Some(db) = database() else { return };
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&corpus_bytes(), &install()).unwrap();
    let edit = publication("item-1", Change::Initial);
    let seq = store.write(DOMAIN, |w| w.append(&edit)).unwrap();
    let snap = store.snapshot(DOMAIN).unwrap();
    let head = snap.head("publication", "item-1").unwrap().unwrap();
    assert_eq!(head.sequence, seq);
    assert_eq!(head.revision, "r1");
    assert_eq!(head.scope, scope());
    assert!(!head.retracted);
    assert_eq!(
        head.fields["path"],
        Knowledge::Value(json!("palantir/docs/a.md"))
    );
    let history = snap.history("publication", "item-1").unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].sequence, seq);
    assert_eq!(history[0].change, Change::Initial);
    assert_eq!(snap.live_keys("publication", 10).unwrap(), ["item-1"]);
    // Another connection, a store opened later, reads the same row.
    let later = PgStore::open(db.config()).unwrap();
    let head = later
        .snapshot(DOMAIN)
        .unwrap()
        .head("publication", "item-1")
        .unwrap()
        .unwrap();
    assert_eq!(head.sequence, seq);
}

// spec: specs/ont/store-pg.md#R27
#[test]
fn a_refused_write_leaves_no_row() {
    let Some(db) = database() else { return };
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&corpus_bytes(), &install()).unwrap();
    // A backfill of an object that does not exist is refused ...
    let refused = store.write(DOMAIN, |w| {
        w.append(&publication("item-2", Change::Backfill))
    });
    assert_eq!(refused.unwrap_err().code, "invalid_evidence");
    // ... and so is a write that fails after one append succeeded.
    let failed = store.write(DOMAIN, |w| {
        w.append(&publication("item-3", Change::Initial))?;
        w.append(&publication("item-4", Change::Backfill))
    });
    assert_eq!(failed.unwrap_err().code, "invalid_evidence");
    let mut conn = db.conn();
    for table in ["heads", "history", "action_log"] {
        assert_eq!(count(&mut conn, table), "0", "{table}");
    }
    let snap = store.snapshot(DOMAIN).unwrap();
    for key in ["item-2", "item-3", "item-4"] {
        assert!(snap.head("publication", key).unwrap().is_none(), "{key}");
        assert!(
            snap.history("publication", key).unwrap().is_empty(),
            "{key}"
        );
    }
    assert!(snap.live_keys("publication", 10).unwrap().is_empty());
    // The store still writes after the refusals.
    let ok = store
        .write(DOMAIN, |w| {
            w.append(&publication("item-1", Change::Initial))
        })
        .unwrap();
    assert!(ok > 0);
}

fn two_type_schema(version: u64, keep_second: bool) -> Vec<u8> {
    let mut object_types = serde_json::Map::new();
    object_types.insert(
        "alpha".into(),
        json!({
            "owner": "ontology",
            "primary_key": {"from": "$action_id"},
            "properties": {"status": {"type": "string", "required": true}}
        }),
    );
    if keep_second {
        object_types.insert(
            "beta".into(),
            json!({
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {"status": {"type": "string", "required": true}}
            }),
        );
    }
    json!({
        "format": "ontology-schema/v1",
        "domain": DOMAIN,
        "version": version,
        "namespace": {"instance": "test", "account": "root"},
        "object_types": object_types
    })
    .to_string()
    .into_bytes()
}

fn alpha_beta_edit(object_type: &str, key: &str, ns: Namespace) -> Edit {
    Edit {
        object_type: object_type.into(),
        key: key.into(),
        scope: Scope::Domain {
            namespace: ns,
            domain: DOMAIN.into(),
            keys: BTreeMap::new(),
        },
        observation: Observation {
            revision: "r1".into(),
            source_revision: "src-r1".into(),
            observed_at: 10,
            fresh_until: 20,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([("status".to_string(), Knowledge::Value(json!("open")))]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    }
}

// spec: specs/ont/store-pg.md#R10
// spec: specs/ont/store-pg.md#R11
// spec: specs/ont/store-pg.md#R12
#[test]
fn heads_is_list_partitioned_with_per_type_indexes() {
    let Some(db) = database() else { return };
    let bytes = corpus_bytes();
    let schema = Schema::parse(&bytes).unwrap();
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&bytes, &install()).unwrap();
    let mut conn = db.conn();

    // Parent heads is LIST-partitioned ('p').
    let rk = conn
        .query(
            "SELECT c.relkind::text FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'corpus' AND c.relname = 'heads'",
            &[],
        )
        .unwrap();
    assert_eq!(rk.rows[0].get(0), Some("p"));

    // heads_default and every heads_t_<type> exist as partitions.
    let parts = conn
        .query(
            "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'corpus' AND c.relispartition ORDER BY c.relname",
            &[],
        )
        .unwrap();
    let part_names: Vec<&str> = parts.rows.iter().filter_map(|r| r.get(0)).collect();
    assert!(part_names.contains(&"heads_default"));
    for t in schema.object_types.keys() {
        let want = pg_ident(&format!("heads_t_{t}"));
        assert!(part_names.contains(&want.as_str()), "missing {want}");
    }

    // All idx_ont_ indexes and stat_ont_ stats live on leaf partitions, not parent heads.
    let (want_idx, want_stat) = derived_names(&schema).unwrap();
    let parent_idx = conn
        .query(
            "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace JOIN pg_catalog.pg_index ix ON ix.indexrelid = c.oid JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid WHERE n.nspname = 'corpus' AND c.relname LIKE 'idx\\_ont\\_%' AND t.relname = 'heads'",
            &[],
        )
        .unwrap();
    assert!(parent_idx.rows.is_empty());
    let leaf_idx = conn
        .query(
            "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace JOIN pg_catalog.pg_index ix ON ix.indexrelid = c.oid JOIN pg_catalog.pg_class t ON t.oid = ix.indrelid WHERE n.nspname = 'corpus' AND c.relkind = 'i' AND c.relname LIKE 'idx\\_ont\\_%' AND t.relispartition",
            &[],
        )
        .unwrap();
    assert_eq!(leaf_idx.rows.len(), want_idx.len());
    let leaf_stat = conn
        .query(
            "SELECT x.stxname FROM pg_catalog.pg_statistic_ext x JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace JOIN pg_catalog.pg_class t ON t.oid = x.stxrelid WHERE n.nspname = 'corpus' AND x.stxname LIKE 'stat\\_ont\\_%' AND t.relispartition",
            &[],
        )
        .unwrap();
    assert_eq!(leaf_stat.rows.len(), want_stat.len());

    // EXPLAIN of object_publication reads only heads_t_publication (no Append).
    let plan_rows = conn
        .query("EXPLAIN SELECT * FROM corpus.object_publication", &[])
        .unwrap();
    let plan: String = plan_rows
        .rows
        .iter()
        .filter_map(|r| r.get(0))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(plan.contains("heads_t_publication"), "{plan}");
    assert!(!plan.contains("Append"), "{plan}");
}

// spec: specs/ont/store-pg.md#R13
#[test]
fn removed_type_keeps_heads_and_drops_view_index() {
    let Some(db) = database() else { return };
    let v1 = two_type_schema(1, true);
    let v2 = two_type_schema(2, false);
    let ns = Schema::parse(&v1).unwrap().namespace;
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&v1, &install()).unwrap();
    let alpha = alpha_beta_edit("alpha", "a1", ns.clone());
    let beta = alpha_beta_edit("beta", "b1", ns);
    store
        .write(DOMAIN, |w| {
            w.append(&alpha)?;
            w.append(&beta)
        })
        .unwrap();
    store.install_schema(&v2, &install()).unwrap();

    // beta's head row and partition remain; its view, index, and stats are gone.
    let snap = store.snapshot(DOMAIN).unwrap();
    assert!(snap.head("beta", "b1").unwrap().is_some());
    // Removed and unknown types are refused before any statement, leaving the snapshot unpoisoned.
    assert_eq!(
        snap.object_view_page("beta", None, 10).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        snap.object_view_page("no_such_type", None, 10)
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert_eq!(snap.object_view_page("alpha", None, 10).unwrap().len(), 1);
    drop(snap);
    let mut conn = db.conn();
    let objs = conn
        .query(
            "SELECT c.relname FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'corpus' AND c.relname IN ('heads_t_beta', 'object_beta', 'idx_ont_beta_status')",
            &[],
        )
        .unwrap();
    let names: Vec<&str> = objs.rows.iter().filter_map(|r| r.get(0)).collect();
    assert_eq!(names, ["heads_t_beta"]);
    let beta_stat = conn
        .query(
            "SELECT x.stxname FROM pg_catalog.pg_statistic_ext x JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace WHERE n.nspname = 'corpus' AND x.stxname = 'stat_ont_beta'",
            &[],
        )
        .unwrap();
    assert!(beta_stat.rows.is_empty());
}

// spec: specs/ont/store-pg.md#R10
#[test]
fn unpartitioned_heads_guard_refuses_cleanly() {
    let Some(db) = database() else { return };
    let mut conn = db.conn();
    conn.batch_execute(
        "CREATE SCHEMA corpus; CREATE TABLE corpus.heads (type TEXT NOT NULL, key TEXT NOT NULL)",
    )
    .unwrap();
    let schema = Schema::parse(&corpus_bytes()).unwrap();
    let ddl = install_ddl(&schema, &db.name, "corpus", None).unwrap();
    let mut saw_42809 = false;
    for stmt in ddl {
        if let Err(e) = conn.batch_execute(&stmt) {
            assert_eq!(e.sqlstate.as_deref(), Some("42809"), "{e}");
            saw_42809 = true;
            break;
        }
    }
    assert!(saw_42809, "expected SQLSTATE 42809 on unpartitioned heads");
}

// spec: specs/ont/store-pg.md#R30
#[test]
fn sync_truncate_insert_analyze_on_partitioned_heads() {
    let Some(db) = database() else { return };
    let dir = std::env::temp_dir().join(format!(
        "ont_pg_sync_part_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bytes = corpus_bytes();
    let schema = Schema::parse(&bytes).unwrap();
    let mut lite_store = ont_sql::Store::open(&dir).unwrap();
    lite_store.install_schema(&bytes, &install()).unwrap();
    let edit = publication("item-sync-1", Change::Initial);
    lite_store.write(DOMAIN, |w| w.append(&edit)).unwrap();
    let lite_snap = lite_store.snapshot(DOMAIN).unwrap();
    let mut conn = db.conn_for(DOMAIN, "corpus");

    // Run copy_domain twice to verify idempotent TRUNCATE + INSERT + ANALYZE.
    copy_domain(&mut conn, lite_snap.connection(), &schema, "corpus", None).unwrap();
    copy_domain(&mut conn, lite_snap.connection(), &schema, "corpus", None).unwrap();
    let lite_sum = reconcile_sqlite(lite_snap.connection()).unwrap();
    let pg_sum = reconcile_pg(&mut conn, "corpus").unwrap();
    assert_eq!(pg_sum, lite_sum);
    let analyzed = conn
        .query(
            "SELECT last_analyze IS NOT NULL FROM pg_catalog.pg_stat_user_tables WHERE schemaname = 'corpus' AND relname = 'heads_t_publication'",
            &[],
        )
        .unwrap();
    assert_eq!(analyzed.rows[0].get(0), Some("t"));
    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ont/store-pg.md#R4
// spec: specs/ont/store-pg.md#R28
#[test]
fn prepared_statement_cache_hits_and_recovers() {
    let Some(db) = database() else { return };
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&corpus_bytes(), &install()).unwrap();
    let edit = publication("prep-1", Change::Initial);
    store.write(DOMAIN, |w| w.append(&edit)).unwrap();

    // Call head() > 6 times on a snapshot to cross PG17's generic-plan threshold.
    let snap = store.snapshot(DOMAIN).unwrap();
    for _ in 0..8 {
        let h = snap.head("publication", "prep-1").unwrap().unwrap();
        assert_eq!(h.revision, "r1");
    }
    drop(snap);

    // Raw PgConn: verify pg_prepared_statements holds ont_s*, then DEALLOCATE ALL
    // and verify query_prepared recovers via single 26000 retry.
    let mut conn = db.conn();
    let r = conn
        .query_prepared("SELECT $1::text", &[PgParam::text("hi")])
        .unwrap();
    assert_eq!(r.rows[0].get(0), Some("hi"));
    let stmts = conn
        .query(
            "SELECT name FROM pg_catalog.pg_prepared_statements WHERE name LIKE 'ont_s%'",
            &[],
        )
        .unwrap();
    assert!(!stmts.rows.is_empty());
    conn.batch_execute("DEALLOCATE ALL").unwrap();
    let r2 = conn
        .query_prepared("SELECT $1::text", &[PgParam::text("recovered")])
        .unwrap();
    assert_eq!(r2.rows[0].get(0), Some("recovered"));
}

// spec: specs/ont/store-pg.md#R10
#[test]
fn default_partition_and_cross_type_sequence_unique_smoke() {
    let Some(db) = database() else { return };
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&corpus_bytes(), &install()).unwrap();
    let edit = publication("seq-1", Change::Initial);
    let seq = store.write(DOMAIN, |w| w.append(&edit)).unwrap();
    let mut conn = db.conn();
    let def_count = conn
        .query("SELECT count(*)::text FROM corpus.heads_default", &[])
        .unwrap();
    assert_eq!(def_count.rows[0].get(0), Some("0"));
    // Duplicate (type, sequence) must be rejected with 23505.
    let dup = conn.query(
        "INSERT INTO corpus.heads(type, key, fields, revision, sequence, scope, retracted) \
         VALUES ('publication', 'seq-dup', '{}'::jsonb, 'r1', $1, '{}', false)",
        &[PgParam::int8(seq)],
    );
    assert_eq!(dup.unwrap_err().sqlstate.as_deref(), Some("23505"));
}

// spec: specs/ont/store-pg.md#R11
#[test]
fn zero_indexed_property_type_installs_without_stat_error() {
    let Some(db) = database() else { return };
    let bytes = json!({
        "format": "ontology-schema/v1",
        "domain": DOMAIN,
        "version": 1,
        "namespace": {"instance": "test", "account": "root"},
        "object_types": {
            "artifact": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {"label": {"type": "string", "required": true}}
            }
        }
    })
    .to_string()
    .into_bytes();
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&bytes, &install()).unwrap();
    let mut conn = db.conn();
    let stats = conn
        .query(
            "SELECT x.stxname FROM pg_catalog.pg_statistic_ext x JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace WHERE n.nspname = 'corpus' AND x.stxname = 'stat_ont_artifact'",
            &[],
        )
        .unwrap();
    assert!(stats.rows.is_empty());
}

// spec: specs/ont/store-pg.md#R11
// spec: specs/ont/store-pg.md#R13
#[test]
fn stat_ont_priority_converges_on_reinstall() {
    let Some(db) = database() else { return };
    // Eight indexed properties: alphabetical order (`a1`..`a6`) starves `status`.
    let bytes = json!({
        "format": "ontology-schema/v1",
        "domain": DOMAIN,
        "version": 1,
        "namespace": {"instance": "test", "account": "root"},
        "object_types": {
            "item": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "a1": {"type": "timestamp", "required": false},
                    "a2": {"type": "timestamp", "required": false},
                    "a3": {"type": "timestamp", "required": false},
                    "a4": {"type": "timestamp", "required": false},
                    "a5": {"type": "timestamp", "required": false},
                    "a6": {"type": "timestamp", "required": false},
                    "a7": {"type": "timestamp", "required": false},
                    "status": {"type": "string", "required": false}
                }
            }
        }
    })
    .to_string()
    .into_bytes();
    let schema = Schema::parse(&bytes).unwrap();
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&bytes, &install()).unwrap();
    let mut conn = db.conn();

    // Simulate a legacy stat created before priority ordering (no ont-stat: tag).
    conn.batch_execute("DROP STATISTICS corpus.stat_ont_item")
        .unwrap();
    conn.batch_execute(
        "CREATE STATISTICS corpus.stat_ont_item (mcv) ON retracted, \
(CAST((fields #>> '{a1,value}') AS bigint)), \
(CAST((fields #>> '{a2,value}') AS bigint)), \
(CAST((fields #>> '{a3,value}') AS bigint)), \
(CAST((fields #>> '{a4,value}') AS bigint)), \
(CAST((fields #>> '{a5,value}') AS bigint)), \
(CAST((fields #>> '{a6,value}') AS bigint)) \
FROM corpus.heads_t_item",
    )
    .unwrap();
    let read_stat = |conn: &mut PgConn| {
        let rows = conn
            .query(
                "SELECT x.oid::text, pg_catalog.pg_get_expr(x.stxexprs, x.stxrelid), \
coalesce(pg_catalog.obj_description(x.oid, 'pg_statistic_ext'), '') \
FROM pg_catalog.pg_statistic_ext x \
JOIN pg_catalog.pg_namespace n ON n.oid = x.stxnamespace \
WHERE n.nspname = 'corpus' AND x.stxname = 'stat_ont_item'",
                &[],
            )
            .unwrap();
        let r = &rows.rows[0];
        (
            r.get(0).unwrap().to_string(),
            r.get(1).unwrap().to_string(),
            r.get(2).unwrap().to_string(),
        )
    };
    let (_, old_exprs, old_tag) = read_stat(&mut conn);
    assert!(!old_exprs.contains("{status,value}"), "{old_exprs}");
    assert!(old_tag.is_empty(), "{old_tag}");

    // Re-running install_ddl replaces the stale stat with the prioritized one.
    let ddl = install_ddl(&schema, &db.name, DOMAIN, None).unwrap();
    for stmt in &ddl {
        conn.batch_execute(stmt).unwrap();
    }
    let (oid_after_upgrade, new_exprs, new_tag) = read_stat(&mut conn);
    assert!(new_exprs.contains("{status,value}"), "{new_exprs}");
    assert!(new_tag.starts_with("ont-stat:"), "{new_tag}");

    // A second re-install keeps the exact same statistics object (no churn).
    for stmt in &ddl {
        conn.batch_execute(stmt).unwrap();
    }
    let (oid_after_reinstall, _, tag_after_reinstall) = read_stat(&mut conn);
    assert_eq!(oid_after_reinstall, oid_after_upgrade);
    assert_eq!(tag_after_reinstall, new_tag);

    // lz4 compression is applied on heads and heads_t_item when supported.
    let comp = conn
        .query(
            "SELECT c.relname, a.attcompression::text \
FROM pg_catalog.pg_attribute a \
JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
WHERE n.nspname = 'corpus' AND c.relname IN ('heads', 'heads_t_item') AND a.attname = 'fields' \
ORDER BY c.relname",
            &[],
        )
        .unwrap();
    assert_eq!(comp.rows.len(), 2);
}

// spec: specs/ont/store-pg.md#R19
#[test]
fn glob_regex_matches_identically_including_newlines() {
    let Some(db) = database() else { return };
    let mut conn = db.conn();
    let rows = conn
        .query(
            "SELECT \
               ('abc-1.2_x:y' !~ '(?s)^(?:.*[^A-Za-z0-9._:-].*)$')::text, \
               ('abc\ndef' ~ '(?s)^(?:.*[^A-Za-z0-9._:-].*)$')::text, \
               ('a\nb' ~ '(?s)^(?:a.b)$')::text",
            &[],
        )
        .unwrap();
    assert_eq!(rows.rows[0].get(0), Some("true"));
    assert_eq!(rows.rows[0].get(1), Some("true"));
    assert_eq!(rows.rows[0].get(2), Some("true"));
}

// spec: specs/ont/store-pg.md#R18
// spec: specs/ont/store-pg.md#R19
#[test]
fn length_cast_blob_and_first_units_valid_on_real_pg() {
    let Some(db) = database() else { return };
    let mut conn = db.conn();
    let lengths = conn
        .query(
            "SELECT \
               octet_length(convert_to(CAST('abc' AS text), 'UTF8'))::text, \
               octet_length(convert_to(CAST('한글' AS text), 'UTF8'))::text, \
               octet_length(convert_to(CAST(NULL AS text), 'UTF8'))::text",
            &[],
        )
        .unwrap();
    assert_eq!(lengths.rows[0].get(0), Some("3"));
    assert_eq!(lengths.rows[0].get(1), Some("6"));
    assert_eq!(lengths.rows[0].get(2), None);

    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
    let schema = Schema::parse(&std::fs::read(path).unwrap()).unwrap();
    let def = &schema.functions["sql_first_units_valid"];
    let order: Vec<String> = def.parameters.keys().cloned().collect();
    let translated = translate_select(&schema, "work", &def.sql, &order).unwrap();
    for (list, want) in [
        (r#"["abc"]"#, "1"),
        (r#"["한글"]"#, "0"),
        (r#"["a b"]"#, "0"),
        (r#"[]"#, "1"),
    ] {
        let rows = conn.query(&translated.sql, &[PgParam::text(list)]).unwrap();
        assert_eq!(
            rows.rows[0].get(0),
            Some(want),
            "{list}: {}",
            translated.sql
        );
    }
}

fn search_release(key: &str, status: &str, replaces: Option<&str>) -> Edit {
    let mut fields = BTreeMap::from([
        (
            "manifest_digest".to_string(),
            Knowledge::Value(json!(format!("sha256-{key}"))),
        ),
        (
            "corpus_commit".to_string(),
            Knowledge::Value(json!("0".repeat(40))),
        ),
        ("recipe".to_string(), Knowledge::Value(json!("test-recipe"))),
        ("status".to_string(), Knowledge::Value(json!(status))),
        (
            "proposed_at".to_string(),
            Knowledge::Value(json!("2026-12-18T00:00:00Z")),
        ),
    ]);
    if let Some(prev) = replaces {
        fields.insert(
            "replaces".to_string(),
            Knowledge::Value(json!({
                "object_type": "search_release",
                "namespace": namespace(),
                "native_key": prev,
            })),
        );
    }
    Edit {
        object_type: "search_release".into(),
        key: key.into(),
        scope: scope(),
        observation: Observation {
            revision: "r1".into(),
            source_revision: "src-r1".into(),
            observed_at: 10,
            fresh_until: 20,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields,
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    }
}

// spec: specs/ont/store-pg.md#R15
// spec: specs/ont/store-pg.md#R17
#[test]
fn materialized_cte_matches_sqlite_and_cuts_subplan_loops() {
    let Some(db) = database() else { return };
    let bytes = corpus_bytes();
    let schema = Schema::parse(&bytes).unwrap();
    let dir = std::env::temp_dir().join(format!(
        "ont_pg_cte_match_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut lite_store = ont_sql::Store::open(&dir).unwrap();
    lite_store.install_schema(&bytes, &install()).unwrap();
    let mut pg_store = PgStore::open(db.config()).unwrap();
    pg_store.install_schema(&bytes, &install()).unwrap();

    let edits = [
        search_release("rel-1", "published", None),
        search_release("rel-2", "published", Some("rel-1")),
        search_release("rel-3", "candidate", Some("rel-2")),
    ];
    lite_store
        .write(DOMAIN, |w| {
            for e in &edits {
                w.append(e)?;
            }
            Ok(())
        })
        .unwrap();
    pg_store
        .write(DOMAIN, |w| {
            for e in &edits {
                w.append(e)?;
            }
            Ok(())
        })
        .unwrap();

    let lite_snap = lite_store.snapshot(DOMAIN).unwrap();
    let pg_snap = pg_store.snapshot(DOMAIN).unwrap();
    let def = &schema.functions["served_releases"];
    for args in [
        BTreeMap::new(),
        BTreeMap::from([(
            "except".to_string(),
            json!({
                "object_type": "search_release",
                "namespace": namespace(),
                "native_key": "rel-2"
            }),
        )]),
    ] {
        let a = lite_snap.run_select(&schema, def, &args, 100).unwrap();
        let b = pg_snap.run_select(&schema, def, &args, 100).unwrap();
        assert_eq!(a, b, "served_releases mismatch for {args:?}");
    }

    // Verify NULL, empty, ORDER BY, and LIMIT 1 subquery semantics match SQLite.
    let lim_sql = "SELECT r._key, coalesce((SELECT newer._key FROM object_search_release AS newer WHERE json_extract(newer.replaces, '$.native_key') = r._key ORDER BY newer._key ASC LIMIT 1), '') AS next_rel FROM object_search_release AS r ORDER BY r._key ASC";
    let mut lim_def = def.clone();
    lim_def.sql = lim_sql.into();
    lim_def.parameters.clear();
    assert_eq!(
        lite_snap
            .run_select(&schema, &lim_def, &BTreeMap::new(), 100)
            .unwrap(),
        pg_snap
            .run_select(&schema, &lim_def, &BTreeMap::new(), 100)
            .unwrap()
    );

    let mut conn = db.conn();
    let order: Vec<String> = def.parameters.keys().cloned().collect();
    let translated = translate_select(&schema, "corpus", &def.sql, &order).unwrap();
    assert!(
        translated
            .sql
            .starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED "),
        "{}",
        translated.sql
    );
    let plan_rows = conn
        .query(&format!("EXPLAIN {}", translated.sql), &[PgParam::null(25)])
        .unwrap();
    let plan: String = plan_rows
        .rows
        .iter()
        .filter_map(|r| r.get(0))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(plan.contains("CTE _ont_cte_0"), "{plan}");
    assert!(plan.contains("CTE Scan on _ont_cte_0"), "{plan}");
    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ont/store-pg.md#R17
#[test]
fn pk_pinned_subquery_uses_partition_pkey() {
    let Some(db) = database() else { return };
    let bytes = corpus_bytes();
    let schema = Schema::parse(&bytes).unwrap();
    let mut store = PgStore::open(db.config()).unwrap();
    store.install_schema(&bytes, &install()).unwrap();
    store
        .write(DOMAIN, |w| {
            w.append(&search_release("rel-pk", "published", None))
        })
        .unwrap();
    let mut conn = db.conn();
    conn.batch_execute("SET enable_seqscan = off").unwrap();
    let sql = "SELECT (SELECT r.status FROM object_search_release AS r WHERE r._key = :k LIMIT 1), (SELECT r2.status FROM object_search_release AS r2 WHERE r2._key = :k LIMIT 1)";
    let translated = translate_select(&schema, "corpus", sql, &["k".to_string()]).unwrap();
    assert!(!translated.sql.starts_with("WITH "), "{}", translated.sql);
    let plan_rows = conn
        .query(
            &format!("EXPLAIN {}", translated.sql),
            &[PgParam::text("rel-pk")],
        )
        .unwrap();
    let plan: String = plan_rows
        .rows
        .iter()
        .filter_map(|r| r.get(0))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!plan.contains("_ont_cte_"), "{plan}");
    assert!(
        plan.contains("heads_t_search_release_pkey") || plan.contains("Index Scan"),
        "{plan}"
    );
}

// spec: specs/ont/store-pg.md#R14
// spec: specs/ont/store-pg.md#R17
#[test]
fn reader_role_reads_materialized_cte_view_only() {
    let Some(env) = Env::read() else { return };
    let reader = format!(
        "ont_pg_rdr_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    struct DropRole {
        env: Env,
        role: String,
    }
    impl Drop for DropRole {
        fn drop(&mut self) {
            if let Ok(mut c) = PgConn::connect_for_test(&self.env.wire(&self.env.database)) {
                let _ = c.batch_execute(&format!("DROP ROLE IF EXISTS \"{}\"", self.role));
            }
        }
    }
    let _guard = DropRole {
        env: Env {
            host: env.host.clone(),
            port: env.port,
            user: env.user.clone(),
            password: env.password.clone(),
            database: env.database.clone(),
        },
        role: reader.clone(),
    };
    let db = TestDb::create(env);
    let mut admin = db.conn();
    admin
        .batch_execute(&format!("CREATE ROLE \"{reader}\" NOLOGIN"))
        .unwrap();

    let bytes = corpus_bytes();
    let schema = Schema::parse(&bytes).unwrap();
    let domain = PgDomain {
        name: DOMAIN.to_string(),
        pg_schema: "corpus".to_string(),
        reader_role: Some(reader.clone()),
    };
    let mut store =
        PgStore::open(PgStoreConfig::with_domains(db.wire(), vec![domain]).unwrap()).unwrap();
    store.install_schema(&bytes, &install()).unwrap();
    store
        .write(DOMAIN, |w| {
            w.append(&search_release("rel-1", "published", None))?;
            w.append(&search_release("rel-2", "published", Some("rel-1")))
        })
        .unwrap();

    let def = &schema.functions["served_releases"];
    let order: Vec<String> = def.parameters.keys().cloned().collect();
    let translated = translate_select(&schema, "corpus", &def.sql, &order).unwrap();
    assert!(
        translated
            .sql
            .starts_with("WITH \"_ont_cte_0\" AS MATERIALIZED "),
        "{}",
        translated.sql
    );

    let mut conn = db.conn();
    conn.batch_execute(&format!("SET ROLE \"{reader}\""))
        .unwrap();
    let rows = conn.query(&translated.sql, &[PgParam::null(25)]).unwrap();
    assert_eq!(rows.rows[0].get(0), Some("1"));
    let denied = conn.query("SELECT 1 FROM corpus.heads LIMIT 1", &[]);
    assert_eq!(denied.unwrap_err().sqlstate.as_deref(), Some("42501"));
    conn.batch_execute("RESET ROLE").unwrap();
    drop(conn);
    drop(store);
    drop(admin);
    drop(db);
}

// spec: specs/ont/store-pg.md#R29
// spec: specs/ont/store-pg.md#R40
#[test]
fn work55_plan_install_and_sql_functions() {
    let Some(db) = database() else { return };
    let v55_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
    let v55_bytes = std::fs::read(&v55_path).unwrap();
    let v55_schema = Schema::parse(&v55_bytes).unwrap();
    let base_v = v55_schema.version;
    let next_v = base_v + 1;
    let next2_v = base_v + 2;
    let base_v_s = base_v.to_string();
    let next_v_s = next_v.to_string();
    let mut v56: serde_json::Value = serde_json::from_slice(&v55_bytes).unwrap();
    v56["version"] = serde_json::json!(next_v);
    v56["object_types"]["request"]["properties"]["pg_plan_probe"] = serde_json::json!({
        "type": "string",
        "required": false,
        "description": "Additive test property for PG17 plan_schema and install_planned."
    });
    let v56_bytes = serde_json::to_vec(&v56).unwrap();
    let mut v57 = v56.clone();
    v57["version"] = serde_json::json!(next2_v);
    v57["object_types"]["request"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("pg_plan_probe");
    let v57_bytes = serde_json::to_vec(&v57).unwrap();

    let domain = PgDomain {
        name: "work".to_string(),
        pg_schema: "work".to_string(),
        reader_role: None,
    };
    let mk_store = || {
        PgStore::open(PgStoreConfig::with_domains(db.wire(), vec![domain.clone()]).unwrap())
            .unwrap()
    };
    let mut store = mk_store();
    // Open three stale handles before first install (`has_table == false` on each, exercising F1).
    let mut stale_noop = mk_store();
    let mut stale_conflict = mk_store();
    let mut stale_break = mk_store();
    // First install through install_planned (exercises the !has_table locked re-read path).
    let first = store.install_planned(&v55_bytes, &install()).unwrap();
    assert!(first.changed && !first.backed_up && first.pin.version == base_v);
    // 1. Stale handle same-bytes install is a no-op under the lock.
    let noop_res = stale_noop.install_planned(&v55_bytes, &install()).unwrap();
    assert!(!noop_res.changed && noop_res.pin.version == base_v);
    // 2. Stale handle version-conflict (base_v with different bytes) refuses and rolls back DDL.
    let mut v55_diff = v56.clone();
    v55_diff["version"] = serde_json::json!(base_v);
    let v55_diff_bytes = serde_json::to_vec(&v55_diff).unwrap();
    assert_eq!(
        stale_conflict
            .install_planned(&v55_diff_bytes, &install())
            .unwrap_err()
            .code,
        "schema_version_conflict"
    );
    // 3. Stale handle breaking next_v (removes request.lane cleanly, adds pg_plan_probe) refuses and rolls back DDL.
    let mut v56_break = v56.clone();
    v56_break["object_types"]["request"]["properties"]
        .as_object_mut()
        .unwrap()
        .remove("lane");
    for act in ["record_request", "route_request"] {
        v56_break["action_types"][act]["parameters"]
            .as_object_mut()
            .unwrap()
            .remove("lane");
        v56_break["action_types"][act]["rules"][0]["set"]
            .as_object_mut()
            .unwrap()
            .remove("lane");
    }
    let v56_break_bytes = serde_json::to_vec(&v56_break).unwrap();
    assert!(
        Schema::check_bytes(&v56_break_bytes, &std::collections::BTreeSet::new()).is_ok(),
        "breaking candidate must pass check_bytes to reach install_planned lock+gate"
    );
    assert_eq!(
        stale_break
            .install_planned(&v56_break_bytes, &install())
            .unwrap_err()
            .code,
        "plan_not_accepted"
    );
    // Confirm max(version) stayed base_v, pg_plan_probe was rolled back, and lane stayed on object_request.
    let mut check_conn = db.conn();
    let ver55 = check_conn
        .query("SELECT max(version) FROM work.schema_installs", &[])
        .unwrap();
    assert_eq!(ver55.rows[0].get(0), Some(base_v_s.as_str()));
    let col_absent = check_conn
        .query(
            "SELECT count(*) FROM information_schema.columns WHERE table_schema='work' AND table_name='object_request' AND column_name='pg_plan_probe'",
            &[],
        )
        .unwrap();
    assert_eq!(col_absent.rows[0].get(0), Some("0"));
    let lane_kept = check_conn
        .query(
            "SELECT count(*) FROM information_schema.columns WHERE table_schema='work' AND table_name='object_request' AND column_name='lane'",
            &[],
        )
        .unwrap();
    assert_eq!(lane_kept.rows[0].get(0), Some("1"));
    drop(check_conn);
    drop(stale_noop);
    drop(stale_conflict);
    drop(stale_break);
    // Execute both SQL functions directly on real PG17.
    let mut conn = db.conn();
    for fn_name in ["sql_forest_brief", "sql_orchestrator_queue"] {
        let def = &v55_schema.functions[fn_name];
        let translated = translate_select(&v55_schema, "work", &def.sql, &[]).unwrap();
        let rows = conn.query(&translated.sql, &[]).unwrap();
        if fn_name == "sql_forest_brief" {
            assert_eq!(rows.rows.len(), 1, "{fn_name}: {}", translated.sql);
        }
    }
    drop(conn);
    // Additive base_v -> next_v plans and installs atomically without SQLite backup.
    let plan = store.plan_schema(&v56_bytes).unwrap();
    assert!(!plan.breaking && plan.uncovered.is_empty());
    assert_eq!(plan.from.as_ref().map(|f| f.version), Some(base_v));
    assert_eq!(plan.to.version, next_v);
    let planned = store.install_planned(&v56_bytes, &install()).unwrap();
    assert!(planned.changed && !planned.backed_up && planned.pin.version == next_v);
    // Re-installing the exact same bytes is a no-op.
    let noop = store.install_planned(&v56_bytes, &install()).unwrap();
    assert!(!noop.changed && noop.pin.version == next_v);
    // Breaking next_v -> next2_v is planned, and refused without a request that accepted it.
    let plan = store.plan_schema(&v57_bytes).unwrap();
    assert!(plan.breaking && plan.uncovered.is_empty());
    assert_eq!(
        store
            .install_planned(&v57_bytes, &install())
            .unwrap_err()
            .code,
        "plan_not_accepted"
    );
    // Confirm latest install stayed at next_v after breaking next2_v refusal.
    assert_eq!(
        store.schema_set().pin("work").map(|p| p.version),
        Some(next_v)
    );
    let mut check_conn = db.conn();
    let ver = check_conn
        .query("SELECT max(version) FROM work.schema_installs", &[])
        .unwrap();
    assert_eq!(ver.rows[0].get(0), Some(next_v_s.as_str()));
    drop(check_conn);
    drop(store);
    drop(db);
}

/// The provenance of an install whose plan a request accepted.
fn accepted() -> Install {
    Install {
        request: Some("req-rollback".into()),
        ..install()
    }
}

/// An observation of one object, `change` over the revision `supersedes`.
fn observed(
    object_type: &str,
    key: &str,
    scope: Scope,
    revision: &str,
    change: Change,
    supersedes: Option<&str>,
    fields: BTreeMap<String, Knowledge>,
) -> Edit {
    Edit {
        object_type: object_type.into(),
        key: key.into(),
        scope,
        observation: Observation {
            revision: revision.into(),
            source_revision: format!("src-{revision}"),
            observed_at: 10,
            fresh_until: 20,
            change,
            supersedes: supersedes.map(str::to_string),
            coverage: Coverage::Complete,
            fields,
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    }
}

/// A value that `schema` admits for `ty`.
fn sample(schema: &Schema, ty: &PropertyType) -> Value {
    match ty {
        PropertyType::Ref(r) => {
            let target = schema
                .object_types
                .keys()
                .find(|t| schema.reference_admits(&r.target, t))
                .unwrap();
            json!({"object_type": target, "namespace": schema.namespace, "native_key": "k1"})
        }
        PropertyType::Array(a) => json!([sample(schema, &a.array)]),
        PropertyType::Struct(s) => s
            .struct_
            .iter()
            .map(|(name, ty)| (name.clone(), sample(schema, ty)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        _ => {
            let listed = match ty {
                PropertyType::ValueType(v) => schema.value_types[&v.value_type].enum_values.clone(),
                _ => None,
            };
            let plain = [
                json!("x"),
                json!(1),
                json!(true),
                json!("2026-01-01"),
                json!("2026-01-01T00:00:00Z"),
                json!("/x"),
                json!("x.service"),
                json!("a".repeat(32)),
                json!("a".repeat(64)),
                json!("A".repeat(16)),
            ];
            listed
                .unwrap_or_default()
                .into_iter()
                .chain(plain)
                .find(|v| schema.validate_value(ty, v).is_ok())
                .unwrap_or_else(|| panic!("no sample of {ty:?}"))
        }
    }
}

/// Every object of the PostgreSQL schema `work` as one line a relation,
/// column, index, view, statistics object, constraint, trigger and function,
/// with its definition, partition bound, comment and grants.
fn catalogue(conn: &mut PgConn) -> Vec<String> {
    let rows = conn
        .query(
            "WITH rel AS (SELECT c.* FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'work') \
SELECT o.line FROM ( \
SELECT concat_ws(' ', 'relation', relname, relkind::text, pg_catalog.pg_get_expr(relpartbound, oid), reloptions::text, relacl::text, pg_catalog.obj_description(oid, 'pg_class')) FROM rel \
UNION ALL SELECT concat_ws(' ', 'column', rel.relname, a.attnum, a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull) FROM rel JOIN pg_catalog.pg_attribute a ON a.attrelid = rel.oid AND a.attnum > 0 AND NOT a.attisdropped \
UNION ALL SELECT concat_ws(' ', 'index', pg_catalog.pg_get_indexdef(oid)) FROM rel WHERE relkind IN ('i', 'I') \
UNION ALL SELECT concat_ws(' ', 'view', relname, pg_catalog.pg_get_viewdef(oid)) FROM rel WHERE relkind = 'v' \
UNION ALL SELECT concat_ws(' ', 'statistics', pg_catalog.pg_get_statisticsobjdef(x.oid), pg_catalog.obj_description(x.oid, 'pg_statistic_ext')) FROM rel JOIN pg_catalog.pg_statistic_ext x ON x.stxrelid = rel.oid \
UNION ALL SELECT concat_ws(' ', 'constraint', rel.relname, k.conname, pg_catalog.pg_get_constraintdef(k.oid)) FROM rel JOIN pg_catalog.pg_constraint k ON k.conrelid = rel.oid \
UNION ALL SELECT concat_ws(' ', 'trigger', pg_catalog.pg_get_triggerdef(t.oid)) FROM rel JOIN pg_catalog.pg_trigger t ON t.tgrelid = rel.oid WHERE NOT t.tgisinternal \
UNION ALL SELECT concat_ws(' ', 'function', p.proname, p.prosrc, p.proacl::text) FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'work' \
) AS o(line) ORDER BY o.line COLLATE \"C\"",
            &[],
        )
        .unwrap();
    rows.rows
        .iter()
        .map(|r| r.get(0).unwrap().to_string())
        .collect()
}

/// What `schema` answers over one snapshot of the store: each function of
/// kind sql with its required parameters sampled, and each type's objects.
fn answers(store: &PgStore, schema: &Schema) -> Vec<String> {
    let snap = store.snapshot("work").unwrap();
    let mut out = Vec::new();
    for (name, def) in &schema.functions {
        if def.sql.is_empty() {
            continue;
        }
        let args = def
            .parameters
            .iter()
            .filter(|(_, p)| p.required)
            .map(|(name, p)| (name.clone(), sample(schema, &p.ty)))
            .collect();
        let rows = snap
            .run_select(schema, def, &args, 1_800_000_000)
            .unwrap_or_else(|e| panic!("{name}: {e:?}"));
        out.push(format!("{name}: {rows:?}"));
    }
    for name in schema.object_types.keys() {
        let page = snap.object_view_page(name, None, 10).unwrap();
        assert_eq!(page.len(), 1, "{name}");
        out.push(format!("{name}: {page:?}"));
    }
    out
}

// spec: specs/ont/store-pg.md#R13
// spec: specs/ont/store-pg.md#R29
// spec: specs/ont/schema-language.md#R37
#[test]
fn a_work_schema_version_is_undone_by_its_earlier_content() {
    let Some(db) = database() else { return };
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../ontology/work.schema.json");
    let base: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let n = base["version"].as_u64().unwrap();
    let earlier = |version: u64| {
        let mut s = base.clone();
        s["version"] = json!(version);
        serde_json::to_vec(&s).unwrap()
    };
    // The next version adds one member of every kind, a property with an index
    // on a type that holds objects, and a word of a value type in use.
    let later = |version: u64| {
        let mut s = base.clone();
        s["version"] = json!(version);
        s["value_types"]["hold_status"]["enum"]
            .as_array_mut()
            .unwrap()
            .push(json!("undone"));
        s["object_types"]["request"]["properties"]["undo_at"] =
            json!({"type": "timestamp", "required": false});
        s["object_types"]["undo_probe"] = json!({
            "owner": "ontology",
            "primary_key": {"from": "$action_id"},
            "properties": {
                "label": {"type": "string", "required": true},
                "seen_at": {"type": "timestamp", "required": false},
                "status": {"type": {"value_type": "hold_status"}, "required": true},
                "request": {"type": {"ref": "request"}, "required": false}
            }
        });
        s["link_types"]["undo_probe_request"] = json!({
            "from": "undo_probe", "via": "request", "to": "request", "cardinality": "many_to_one",
            "names": {"forward": "undo_request", "reverse": "undo_probes"}
        });
        s["action_types"]["record_undo_probe"] = json!({
            "description": "Record a probe.",
            "parameters": {"label": {"type": "string", "required": true}},
            "rules": [{"create_object": "undo_probe", "set": {"label": "$label", "status": "active"}}]
        });
        s["functions"]["sql_undo_probes"] = json!({
            "kind": "sql", "description": "The number of probes.", "parameters": {},
            "returns": "integer", "answer_bytes": 64, "sql": "SELECT count(*) FROM object_undo_probe"
        });
        s["views"]["undo_probes"] = json!({
            "object_type": "undo_probe", "args": [],
            "filter": {"all": [{"eq": ["status", "active"]}]},
            "order": [{"property": "label", "direction": "asc"}],
            "columns": [{"header": "Label", "property": "label"}]
        });
        serde_json::to_vec(&s).unwrap()
    };
    let domain = PgDomain {
        name: "work".to_string(),
        pg_schema: "work".to_string(),
        reader_role: None,
    };
    let config = PgStoreConfig::with_domains(db.wire(), vec![domain]).unwrap();
    let mut store = PgStore::open(config).unwrap();
    let schema = Schema::parse(&earlier(n)).unwrap();
    store.install_planned(&earlier(n), &install()).unwrap();
    // One object of every type, with every property.
    let scope = Scope::domain(schema.namespace.clone(), "work", BTreeMap::new()).unwrap();
    store
        .write("work", |w| {
            for (name, ty) in &schema.object_types {
                let fields = ty
                    .properties
                    .iter()
                    .map(|(p, def)| (p.clone(), Knowledge::Value(sample(&schema, &def.ty))))
                    .collect();
                w.append(&observed(
                    name,
                    "k1",
                    scope.clone(),
                    "r1",
                    Change::Initial,
                    None,
                    fields,
                ))?;
            }
            Ok(())
        })
        .unwrap();
    let mut conn = db.conn();
    let (catalogue_n, answers_n) = (catalogue(&mut conn), answers(&store, &schema));

    let added = store.install_planned(&later(n + 1), &install()).unwrap();
    assert!(added.changed && !added.plan.breaking);
    let catalogue_later = catalogue(&mut conn);
    for made in [
        "relation heads_t_undo_probe r",
        "relation object_undo_probe v",
        "relation link_undo_probe_request v",
        "relation idx_ont_undo_probe_status i",
        "relation idx_ont_request_undo_at i",
        "statistics CREATE STATISTICS work.stat_ont_undo_probe",
    ] {
        assert!(
            catalogue_later.iter().any(|line| line.starts_with(made)),
            "{made}"
        );
    }

    // The earlier content under the next number removes and narrows, and touches no head.
    let plan = store.plan_schema(&earlier(n + 2)).unwrap();
    let breaking: Vec<(&str, &str, u64)> = plan
        .changes
        .iter()
        .filter(|c| c.breaking)
        .map(|c| (c.kind, c.pointer.as_str(), c.heads))
        .collect();
    assert_eq!(
        breaking,
        [
            ("removed", "/action_types/record_undo_probe", 0),
            ("removed", "/functions/sql_undo_probes", 0),
            ("removed", "/link_types/undo_probe_request", 0),
            ("narrowed", "/object_types/hold/properties/status", 0),
            ("removed", "/object_types/request/properties/undo_at", 0),
            ("removed", "/object_types/undo_probe", 0),
            ("removed", "/views/undo_probes", 0),
        ]
    );
    assert!(plan.breaking && plan.uncovered.is_empty());
    assert_eq!(
        store
            .install_planned(&earlier(n + 2), &install())
            .unwrap_err()
            .code,
        "plan_not_accepted"
    );
    assert_eq!(catalogue(&mut conn), catalogue_later);
    let undone = store.install_planned(&earlier(n + 2), &accepted()).unwrap();
    assert!(undone.changed && undone.migrated == 0);
    assert_eq!(
        (undone.pin.version, undone.plan.sha256()),
        (n + 2, plan.sha256())
    );
    assert_eq!(catalogue(&mut conn), catalogue_n);
    assert_eq!(answers(&store, &schema), answers_n);

    // An object of the added type keeps its version: the refusal changes nothing.
    store.install_planned(&later(n + 3), &install()).unwrap();
    assert_eq!(catalogue(&mut conn), catalogue_later);
    let fields = [("label", "x"), ("status", "undone")]
        .map(|(p, v)| (p.to_string(), Knowledge::Value(json!(v))));
    store
        .write("work", |w| {
            w.append(&observed(
                "undo_probe",
                "k1",
                scope.clone(),
                "r1",
                Change::Initial,
                None,
                BTreeMap::from(fields),
            ))
        })
        .unwrap();
    let plan = store.plan_schema(&earlier(n + 4)).unwrap();
    assert_eq!(plan.uncovered, ["/object_types/undo_probe"]);
    let removed = plan
        .changes
        .iter()
        .find(|c| c.pointer == "/object_types/undo_probe")
        .unwrap();
    assert_eq!((removed.heads, &removed.keys), (1, &vec!["k1".to_string()]));
    assert_eq!(
        store
            .install_planned(&earlier(n + 4), &accepted())
            .unwrap_err()
            .code,
        "breaking_change_has_heads"
    );
    assert_eq!(catalogue(&mut conn), catalogue_later);
    assert_eq!(store.schema_set().pin("work").unwrap().version, n + 3);
}

// spec: specs/ont/store-pg.md#R13
// spec: specs/ont/store-pg.md#R29
#[test]
fn a_retyped_indexed_property_waits_for_its_old_values() {
    let Some(db) = database() else { return };
    // `note.due` has an index of its type; `other` stays when `note` is removed.
    let schema = |version: u64, due: Option<Value>, more: Value| {
        let mut s = json!({
            "format": "ontology-schema/v1",
            "domain": DOMAIN,
            "version": version,
            "namespace": {"instance": "test", "account": "root"},
            "value_types": {"weekday": {"base": "string", "enum": ["mon", "tue"]}},
            "object_types": {"other": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {"label": {"type": "string", "required": false}}
            }}
        });
        if let Some(due) = due {
            s["object_types"]["note"] = json!({
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {"due": {"type": due, "required": false}}
            });
        }
        for (member, value) in more.as_object().unwrap() {
            s[member] = value.clone();
        }
        s.to_string().into_bytes()
    };
    let (time, day) = (json!("timestamp"), json!({"value_type": "weekday"}));
    let none = json!({});
    let mut store = PgStore::open(db.config()).unwrap();
    store
        .install_planned(&schema(1, Some(time.clone()), none.clone()), &install())
        .unwrap();
    let scope = Scope::Domain {
        namespace: Namespace {
            instance: "test".into(),
            account: "root".into(),
        },
        domain: DOMAIN.into(),
        keys: BTreeMap::new(),
    };
    let put = |store: &mut PgStore, key: &str, due: Value| {
        let fields = BTreeMap::from([("due".to_string(), Knowledge::Value(due))]);
        let edit = observed(
            "note",
            key,
            scope.clone(),
            "r1",
            Change::Initial,
            None,
            fields,
        );
        store.write(DOMAIN, |w| w.append(&edit)).unwrap();
    };
    let retract = |store: &mut PgStore, key: &str| {
        let gone = Change::Retraction;
        let fields = BTreeMap::new();
        let edit = observed("note", key, scope.clone(), "r2", gone, Some("r1"), fields);
        store.write(DOMAIN, |w| w.append(&edit)).unwrap();
    };
    let mut conn = db.conn();
    let relations = |conn: &mut PgConn| -> Vec<(String, String)> {
        let rows = conn
            .query(
                "SELECT c.relname, coalesce(pg_catalog.format_type(a.atttypid, NULL), '') FROM pg_catalog.pg_class c \
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum = 1 AND c.relkind = 'i' \
WHERE n.nspname = 'corpus' AND c.relname IN ('heads_t_note', 'object_note', 'idx_ont_note_due') ORDER BY c.relname COLLATE \"C\"",
                &[],
            )
            .unwrap();
        rows.rows
            .iter()
            .map(|r| (r.get(0).unwrap().into(), r.get(1).unwrap().into()))
            .collect()
    };
    let with_index = |ty: &str| {
        [
            ("heads_t_note", ""),
            ("idx_ont_note_due", ty),
            ("object_note", ""),
        ]
        .map(|(name, ty)| (name.to_string(), ty.to_string()))
        .to_vec()
    };
    let code = |store: &mut PgStore, bytes: &[u8], install: &Install| {
        store.install_planned(bytes, install).unwrap_err().code
    };

    // A stored time is no weekday: refused by name, with or without a migration.
    put(&mut store, "n1", json!(5));
    let narrow = json!({"migrations": [
        {"narrow": {"object_type": "note", "property": "due", "value": "mon"}}
    ]});
    for more in [none.clone(), narrow] {
        let v2 = schema(2, Some(day.clone()), more);
        let plan = store.plan_schema(&v2).unwrap();
        assert_eq!(plan.uncovered, ["/object_types/note/properties/due"]);
        assert_eq!(
            plan.to_value()["changes"],
            json!([{
                "kind": "narrowed", "pointer": "/object_types/note/properties/due",
                "breaking": true, "heads": 1, "keys": ["n1"], "migration": null
            }])
        );
        assert_eq!(
            code(&mut store, &v2, &accepted()),
            "breaking_change_has_heads"
        );
    }
    assert_eq!(relations(&mut conn), with_index("bigint"));

    // Without a stored time the index follows the type, writes and ANALYZE work.
    retract(&mut store, "n1");
    let v2 = schema(2, Some(day.clone()), none.clone());
    assert_eq!(code(&mut store, &v2, &install()), "plan_not_accepted");
    store.install_planned(&v2, &accepted()).unwrap();
    assert_eq!(relations(&mut conn), with_index("text"));
    put(&mut store, "n2", json!("mon"));
    conn.batch_execute("ANALYZE corpus.heads").unwrap();
    let v3 = schema(3, Some(time), none.clone());
    assert_eq!(
        code(&mut store, &v3, &accepted()),
        "breaking_change_has_heads"
    );

    // A removed type keeps the partition that holds its retracted heads.
    let v3 = schema(3, None, none.clone());
    assert_eq!(
        code(&mut store, &v3, &accepted()),
        "breaking_change_has_heads"
    );
    retract(&mut store, "n2");
    store.install_planned(&v3, &accepted()).unwrap();
    assert_eq!(
        relations(&mut conn),
        [("heads_t_note".to_string(), String::new())]
    );
    store
        .install_planned(&schema(4, Some(day), none), &install())
        .unwrap();
    assert_eq!(relations(&mut conn), with_index("text"));
}

#[test]
fn wave18_online_engine_index_reconciler_and_usability() {
    let Some(env) = Env::read() else { return };
    let db = TestDb::create(env);
    let mut conn = PgConn::connect_checked(
        &db.wire(),
        PgConnectionScope::StoreDomains {
            domains: &[
                PgDomain {
                    name: "missing_schema".into(),
                    pg_schema: "missing_schema".into(),
                    reader_role: None,
                },
                PgDomain {
                    name: "empty_s".into(),
                    pg_schema: "empty_s".into(),
                    reader_role: None,
                },
                PgDomain {
                    name: "work".into(),
                    pg_schema: "work".into(),
                    reader_role: None,
                },
                PgDomain {
                    name: "order".into(),
                    pg_schema: "order".into(),
                    reader_role: None,
                },
            ],
        },
    )
    .unwrap();

    // 1. skip_env short-circuits cleanly without issuing DDL.
    let skipped = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "missing_schema",
        ont_pg::ReconcileOptions {
            skip_env: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(skipped["result"], "skipped_by_env");

    // 2. Missing schema -> engine_index_table_missing (0-row branch).
    let err = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "missing_schema",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "engine_index_table_missing", "{err:?}");

    // 3. Schema exists without action_log table -> engine_index_table_missing.
    conn.batch_execute("CREATE SCHEMA empty_s").unwrap();
    let err = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "empty_s",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "engine_index_table_missing", "{err:?}");

    // 4. Connection in a transaction -> concurrent_ddl_in_transaction.
    conn.begin().unwrap();
    let err = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "empty_s",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "concurrent_ddl_in_transaction", "{err:?}");
    conn.rollback().unwrap();

    // 5. Fresh schema (install_ddl leaves action_log_by_outcome_seq absent).
    let schema_json = serde_json::to_vec(&json!({
        "format": "ontology-schema/v1",
        "domain": "work",
        "version": 1,
        "namespace": {"instance": "test", "account": "root"},
        "object_types": {
            "task": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "title": {"type": "string", "required": true}
                }
            }
        }
    }))
    .unwrap();
    let schema = Schema::parse(&schema_json).unwrap();
    for stmt in install_ddl(&schema, &db.name, "work", None).unwrap() {
        conn.batch_execute(&stmt).unwrap();
    }
    conn.query(
        "INSERT INTO work.schema_installs (version, sha256, bytes, installed_at) VALUES (1, $1, $2, 1)",
        &[
            PgParam::text(sha256_hex(&schema_json)),
            PgParam::bytea(&schema_json),
        ],
    )
    .unwrap();
    let (ok_before, probed_before) = ont_pg::probe_engine_indexes(&mut conn, "work").unwrap();
    assert!(!ok_before);
    assert_eq!(probed_before[0]["present"], false);
    assert_eq!(probed_before[0]["table_missing"], false);

    // 6. Parent idle-in-transaction holding a REPEATABLE READ snapshot -> busy.
    let mut blocker = db.conn();
    blocker
        .batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .unwrap();
    blocker
        .query("SELECT count(*) FROM work.action_log", &[])
        .unwrap();
    let err = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions {
            skip_env: false,
            min_xact_age_secs: 0,
            total_budget_secs: 240,
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "engine_index_reconcile_busy", "{err:?}");
    blocker.rollback().unwrap();

    // 7. Advisory lock contention -> busy (explicit unlock avoids drop race).
    let mut lock_holder = db.conn();
    let locked = lock_holder
        .query(
            &format!(
                "SELECT pg_try_advisory_lock({}, hashtext('work'))",
                ont_pg::ENGINE_INDEX_LOCK_NS
            ),
            &[],
        )
        .unwrap();
    assert_eq!(locked.rows[0].get(0), Some("t"));
    let err = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "engine_index_reconcile_busy", "{err:?}");
    let unlocked = lock_holder
        .query(
            &format!(
                "SELECT pg_advisory_unlock({}, hashtext('work'))",
                ont_pg::ENGINE_INDEX_LOCK_NS
            ),
            &[],
        )
        .unwrap();
    assert_eq!(unlocked.rows[0].get(0), Some("t"));
    drop(lock_holder);

    // 8. Normal create -> created, then idempotent -> already_valid.
    let created = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap();
    assert_eq!(created["result"], "created", "{created}");
    let (ok_after, probed_after) = ont_pg::probe_engine_indexes(&mut conn, "work").unwrap();
    assert!(ok_after, "{probed_after:?}");
    assert_eq!(probed_after.len(), 2, "{probed_after:?}");
    for idx in &probed_after {
        assert_eq!(idx["present"], true, "{idx}");
        assert_eq!(idx["valid"], true, "{idx}");
        assert_eq!(idx["ready"], true, "{idx}");
        assert_eq!(idx["live"], true, "{idx}");
        assert_eq!(idx["canonical_match"], true, "{idx}");
    }

    let again = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap();
    assert_eq!(again["result"], "already_valid", "{again}");

    // 9. Duplicate equivalent index under another name -> warning (S-8),
    // including partial index duplicate detection and non-partial non-collision.
    conn.batch_execute("CREATE INDEX action_log_dup_tmp ON work.action_log (outcome, seq DESC)")
        .unwrap();
    conn.batch_execute(
        "CREATE INDEX action_log_partial_dup_tmp ON work.action_log \
         (((parameters::jsonb -> 'intent') ->> 'native_key'), seq DESC) \
         WHERE outcome = 'applied' AND action_type = 'add_criterion'",
    )
    .unwrap();
    // Different predicate must NOT trigger duplicate warning.
    conn.batch_execute(
        "CREATE INDEX action_log_other_pred_tmp ON work.action_log \
         (((parameters::jsonb -> 'intent') ->> 'native_key'), seq DESC) \
         WHERE outcome = 'refused'",
    )
    .unwrap();
    let with_dup = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap();
    assert_eq!(with_dup["result"], "already_valid");
    let warn_strs: Vec<&str> = with_dup["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        warn_strs.iter().any(|s| s.contains("action_log_dup_tmp")),
        "{with_dup}"
    );
    assert!(
        warn_strs
            .iter()
            .any(|s| s.contains("action_log_partial_dup_tmp")),
        "{with_dup}"
    );
    assert!(
        !warn_strs
            .iter()
            .any(|s| s.contains("action_log_other_pred_tmp")),
        "{with_dup}"
    );
    conn.batch_execute(
        "DROP INDEX work.action_log_dup_tmp; \
         DROP INDEX work.action_log_partial_dup_tmp; \
         DROP INDEX work.action_log_other_pred_tmp",
    )
    .unwrap();

    // 10. INVALID remnant recovery -> recovered_and_created.
    conn.batch_execute(
        "UPDATE pg_catalog.pg_index SET indisvalid = false \
         WHERE indexrelid = 'work.action_log_by_outcome_seq'::regclass",
    )
    .unwrap();
    let (ok_inv, probed_inv) = ont_pg::probe_engine_indexes(&mut conn, "work").unwrap();
    assert!(!ok_inv);
    assert_eq!(probed_inv[0]["valid"], false, "{probed_inv:?}");
    let rec = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap();
    assert_eq!(rec["result"], "recovered_and_created", "{rec}");
    let (ok_fixed, _) = ont_pg::probe_engine_indexes(&mut conn, "work").unwrap();
    assert!(ok_fixed);

    // 11. Definition mismatch under same name -> engine_index_definition_mismatch.
    conn.batch_execute("DROP INDEX work.action_log_by_outcome_seq")
        .unwrap();
    conn.batch_execute(
        "CREATE INDEX action_log_by_outcome_seq ON work.action_log (action_type, seq DESC)",
    )
    .unwrap();
    let err = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, "engine_index_definition_mismatch", "{err:?}");
    conn.batch_execute("DROP INDEX work.action_log_by_outcome_seq")
        .unwrap();
    let _ = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        "work",
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap();

    // 12. Usability test (enable_seqscan = off) across engine queries and partial add_criterion index.
    conn.batch_execute(
        "INSERT INTO work.action_log (action_id, action_type, domain, schema_domain, schema_version, actor, submitted_at, parameters, basis, edits, outcome, code, failed, request_id, elapsed_ms) \
         SELECT \
           CASE WHEN g % 10 = 0 THEN NULL ELSE 'act-' || g END, \
           CASE WHEN g % 5 = 0 THEN 'add_criterion' ELSE 't' END, \
           'work', 'work', 1, '{}', g, \
           CASE WHEN g % 5 = 0 THEN jsonb_build_object('intent', jsonb_build_object('native_key', 'int-' || (g % 20)))::text ELSE '{}' END, \
           '{}', '[]', \
           CASE WHEN g % 10 = 0 THEN 'refused' ELSE 'applied' END, \
           CASE WHEN g % 10 = 0 THEN 'err' ELSE NULL END, \
           CASE WHEN g % 10 = 0 THEN '{}' ELSE NULL END, \
           CASE WHEN g % 10 = 0 THEN 'req-' || g ELSE NULL END, \
           1 \
         FROM generate_series(1, 500) AS g",
    )
    .unwrap();
    conn.batch_execute("VACUUM (ANALYZE) work.action_log")
        .unwrap();
    conn.batch_execute("SET enable_seqscan = off").unwrap();
    for sql in [
        "SELECT seq FROM work.action_log WHERE outcome = 'applied' ORDER BY seq DESC LIMIT 50",
        "SELECT seq FROM work.action_log WHERE outcome = 'refused' AND request_id IS NOT NULL ORDER BY seq DESC LIMIT 50",
        "SELECT COUNT(*) FROM work.action_log WHERE outcome = 'applied'",
        "SELECT MAX(seq) FROM work.action_log WHERE outcome = 'applied'",
    ] {
        let rows = conn
            .query(&format!("EXPLAIN (FORMAT JSON) {sql}"), &[])
            .unwrap();
        let plan_text = rows.rows[0].get(0).unwrap();
        assert!(
            plan_text.contains("action_log_by_outcome_seq"),
            "expected action_log_by_outcome_seq in plan for {sql}: {plan_text}"
        );
    }
    let partial_plan = conn
        .query(
            "EXPLAIN (FORMAT JSON) SELECT seq FROM work.action_log \
             WHERE outcome = 'applied' AND action_type = 'add_criterion' \
               AND ((parameters::jsonb -> 'intent') ->> 'native_key') = 'int-5' \
               AND jsonb_typeof((parameters::jsonb -> 'intent') -> 'native_key') = 'string' \
             ORDER BY seq DESC LIMIT 50",
            &[],
        )
        .unwrap();
    let partial_plan_text = partial_plan.rows[0].get(0).unwrap();
    assert!(
        partial_plan_text.contains("action_log_add_criterion_intent_seq"),
        "expected action_log_add_criterion_intent_seq in plan: {partial_plan_text}"
    );
    conn.batch_execute("RESET enable_seqscan").unwrap();

    // 12b. Real PG17 ActionLogQuery & RefusedActionsQuery MF-7 JSON-string parity.
    conn.batch_execute(
        "INSERT INTO work.action_log (action_id, action_type, domain, schema_domain, schema_version, actor, submitted_at, parameters, basis, edits, outcome, code, failed, request_id, elapsed_ms) VALUES \
         (NULL, 'add_criterion', 'work', 'work', 1, '{}', 600, '{\"intent\":{\"native_key\":\"int-ref\"}}', '{}', '[]', 'refused', 'err', '{}', 'req-ref-str', 1), \
         (NULL, 'add_criterion', 'work', 'work', 1, '{}', 601, '{\"intent\":{\"native_key\":123}}', '{}', '[]', 'refused', 'err', '{}', 'req-ref-num', 1), \
         (NULL, 'add_criterion', 'work', 'work', 1, '{}', 602, '{\"intent\":{\"native_key\":true}}', '{}', '[]', 'refused', 'err', '{}', 'req-ref-bool', 1), \
         (NULL, 'add_criterion', 'work', 'work', 1, '{}', 603, '{\"intent\":\"int-ref\"}', '{}', '[]', 'refused', 'err', '{}', 'req-ref-flat', 1), \
         (NULL, 'add_criterion', 'work', 'work', 1, '{}', 604, '[\"not-an-object\"]', '{}', '[]', 'refused', 'err', '{}', 'req-ref-arr', 1)",
    )
    .unwrap();
    let work_cfg = PgStoreConfig::with_domains(
        db.wire(),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let work_store = PgStore::open(work_cfg).unwrap();
    let work_snap = work_store.snapshot("work").unwrap();
    let applied_int5 = work_snap
        .action_log_page(
            &ont_sql::ActionLogQuery {
                action_type: Some("add_criterion".into()),
                outcome: Some("applied".into()),
                param_intent_key: Some("int-5".into()),
                ..ont_sql::ActionLogQuery::default()
            },
            100,
        )
        .unwrap();
    assert!(!applied_int5.is_empty());
    assert!(applied_int5.iter().all(|r| {
        r.action_type == "add_criterion"
            && r.parameters["intent"]["native_key"].as_str() == Some("int-5")
    }));
    let refused_str = work_snap
        .refused_actions_page(
            &ont_sql::RefusedActionsQuery {
                action_type: Some("add_criterion".into()),
                param_intent_key: Some("int-ref".into()),
                ..ont_sql::RefusedActionsQuery::default()
            },
            100,
        )
        .unwrap();
    assert_eq!(refused_str.len(), 1);
    assert_eq!(refused_str[0].request_id.as_deref(), Some("req-ref-str"));
    for non_str in ["123", "true"] {
        let none = work_snap
            .refused_actions_page(
                &ont_sql::RefusedActionsQuery {
                    action_type: Some("add_criterion".into()),
                    param_intent_key: Some(non_str.into()),
                    ..ont_sql::RefusedActionsQuery::default()
                },
                100,
            )
            .unwrap();
        assert!(none.is_empty(), "PG17 non-string key {non_str} matched");
    }
    let refused_window = work_snap
        .refused_actions_page(
            &ont_sql::RefusedActionsQuery {
                action_type: Some("add_criterion".into()),
                since: Some(601),
                until: Some(604),
                ..ont_sql::RefusedActionsQuery::default()
            },
            100,
        )
        .unwrap();
    assert_eq!(refused_window.len(), 3, "{refused_window:?}");
    assert!(
        refused_window
            .iter()
            .all(|r| r.submitted_at >= 601 && r.submitted_at < 604)
    );
    assert!(
        work_snap
            .refused_actions_page(
                &ont_sql::RefusedActionsQuery {
                    since: Some(u64::MAX),
                    ..ont_sql::RefusedActionsQuery::default()
                },
                100,
            )
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        work_snap
            .refused_actions_page(
                &ont_sql::RefusedActionsQuery {
                    action_type: Some("add_criterion".into()),
                    until: Some(u64::MAX),
                    ..ont_sql::RefusedActionsQuery::default()
                },
                100,
            )
            .unwrap()
            .len(),
        55
    );
    drop(work_snap);
    drop(work_store);

    // 13. Reserved-keyword/quoted schema identifier round-trip via format('%I', $1).
    let quoted_schema = "order";
    for stmt in install_ddl(&schema, &db.name, quoted_schema, None).unwrap() {
        conn.batch_execute(&stmt).unwrap();
    }
    let qres = ont_pg::reconcile_engine_indexes_on_conn(
        &mut conn,
        quoted_schema,
        ont_pg::ReconcileOptions::default(),
    )
    .unwrap();
    assert_eq!(qres["result"], "created", "{qres}");
    let (qok, qprobe) = ont_pg::probe_engine_indexes(&mut conn, quoted_schema).unwrap();
    assert!(qok, "{qprobe:?}");
    assert_eq!(qprobe[0]["canonical_match"], true);
    assert_eq!(qprobe[1]["canonical_match"], true);
    drop(conn);
    drop(db);
}

// spec: specs/ont/read-sql.md#R6
// spec: specs/ont/read-sql.md#R46
#[test]
fn ref_pushdown_differential_r6_parity_and_nk_index_match() {
    let Some(db) = database() else { return };
    let schema_v1 = json!({
        "format": "ontology-schema/v1",
        "domain": "work",
        "version": 1,
        "namespace": {"instance": "test", "account": "root"},
        "scope_keys": [],
        "object_types": {
            "intent": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {"title": {"type": "string", "required": true}}
            },
            "request": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "properties": {
                    "intent": {"type": {"ref": "intent"}, "required": false},
                    "status": {"type": "string", "required": false},
                    "rank": {"type": "string", "required": false}
                }
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": ["intent", "request"],
            "derive": [],
            "actions": []
        }]
    });
    let mut schema_v2 = schema_v1.clone();
    schema_v2["version"] = json!(2);
    let properties = &mut schema_v2["object_types"]["request"]["properties"];
    properties["rank"]["type"] = json!("integer");
    properties["flag"] = json!({"type": "boolean", "required": false});
    properties["due"] = json!({"type": "timestamp", "required": false});
    let v1_bytes = serde_json::to_vec(&schema_v1).unwrap();
    let v2_bytes = serde_json::to_vec(&schema_v2).unwrap();
    let cfg = PgStoreConfig::with_domains(
        db.wire(),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let mut store = PgStore::open(cfg.clone()).unwrap();
    store.install_schema(&v1_bytes, &install()).unwrap();
    let ns = Namespace {
        instance: "test".into(),
        account: "root".into(),
    };
    let sc = Scope::Domain {
        namespace: ns.clone(),
        domain: "work".into(),
        keys: BTreeMap::new(),
    };
    let ref_val = |nk: &str| {
        Knowledge::Value(json!({
            "object_type": "intent",
            "namespace": ns,
            "native_key": nk
        }))
    };
    let mk_edit = |key: &str,
                   coverage: Coverage,
                   fresh_until: u64,
                   fields: BTreeMap<String, Knowledge>| Edit {
        object_type: "request".into(),
        key: key.into(),
        scope: sc.clone(),
        observation: Observation {
            revision: format!("r-{key}"),
            source_revision: format!("s-{key}"),
            observed_at: 10,
            fresh_until,
            change: Change::Initial,
            supersedes: None,
            coverage,
            fields,
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    };
    // Three heads of v1 before the upgrade to v2: one whose values still have
    // their declared types, and two whose `rank` is a string v2 declares an
    // integer (one with another `intent`, one with the target `intent`).
    store
        .write("work", |w| {
            w.append(&mk_edit(
                "r05_old_ver",
                Coverage::Complete,
                5000,
                BTreeMap::from([
                    ("intent".into(), ref_val("int-other")),
                    ("status".into(), Knowledge::Value(json!("open"))),
                ]),
            ))?;
            w.append(&mk_edit(
                "r11_old_type",
                Coverage::Complete,
                5000,
                BTreeMap::from([
                    ("intent".into(), ref_val("int-other")),
                    ("status".into(), Knowledge::Value(json!("open"))),
                    ("rank".into(), Knowledge::Value(json!("high"))),
                ]),
            ))?;
            w.append(&mk_edit(
                "r14_target_old_rank",
                Coverage::Complete,
                5000,
                BTreeMap::from([
                    ("intent".into(), ref_val("int-target")),
                    ("status".into(), Knowledge::Value(json!("open"))),
                    ("rank".into(), Knowledge::Value(json!("high"))),
                ]),
            ))
        })
        .unwrap();
    store.install_schema(&v2_bytes, &install()).unwrap();

    // Populate diverse R6 edge cases + 200 non-matching complete/fresh/current filler rows.
    store
        .write("work", |w| {
            let cases = vec![
                mk_edit(
                    "r01_match",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-target")),
                        ("status".into(), Knowledge::Value(json!("closed"))),
                        ("rank".into(), Knowledge::Value(json!(1))),
                        ("flag".into(), Knowledge::Value(json!(true))),
                        ("due".into(), Knowledge::Value(json!(42))),
                    ]),
                ),
                mk_edit(
                    "r02_other",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-other")),
                        ("status".into(), Knowledge::Value(json!("open"))),
                    ]),
                ),
                mk_edit(
                    "r03_partial",
                    Coverage::Partial,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-other")),
                        ("status".into(), Knowledge::Value(json!("open"))),
                    ]),
                ),
                mk_edit(
                    "r04_stale",
                    Coverage::Complete,
                    900,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-other")),
                        ("status".into(), Knowledge::Value(json!("open"))),
                    ]),
                ),
                mk_edit(
                    "r06_missing_ref",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), Knowledge::Missing),
                        ("status".into(), Knowledge::Value(json!("open"))),
                    ]),
                ),
                mk_edit(
                    "r07_unknown_ref",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), Knowledge::Unknown),
                        ("status".into(), Knowledge::Value(json!("open"))),
                    ]),
                ),
                mk_edit(
                    "r08_absent_ref",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([("status".into(), Knowledge::Value(json!("open")))]),
                ),
                mk_edit(
                    "r09_missing_status",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-other")),
                        ("status".into(), Knowledge::Missing),
                    ]),
                ),
                mk_edit(
                    "r10_absent_status",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([("intent".into(), ref_val("int-other"))]),
                ),
                mk_edit(
                    "r12_target_missing_status",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-target")),
                        ("status".into(), Knowledge::Missing),
                    ]),
                ),
                mk_edit(
                    "r13_target_open_status",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-target")),
                        ("status".into(), Knowledge::Value(json!("open"))),
                        ("rank".into(), Knowledge::Value(json!(2))),
                    ]),
                ),
                mk_edit(
                    "r15_target_absent_status",
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([("intent".into(), ref_val("int-target"))]),
                ),
            ];
            for e in cases {
                w.append(&e)?;
            }
            for i in 0..200 {
                w.append(&mk_edit(
                    &format!("z_filler_{i:03}"),
                    Coverage::Complete,
                    5000,
                    BTreeMap::from([
                        ("intent".into(), ref_val("int-other")),
                        ("status".into(), Knowledge::Value(json!("open"))),
                        ("rank".into(), Knowledge::Value(json!(1))),
                        ("flag".into(), Knowledge::Value(json!(false))),
                        ("due".into(), Knowledge::Value(json!(7))),
                    ]),
                ))?;
            }
            Ok(())
        })
        .unwrap();

    let mut conn = db.conn();
    conn.batch_execute("VACUUM (ANALYZE) work.heads_t_request")
        .unwrap();

    let target_id = json!({
        "object_type": "intent",
        "namespace": ns,
        "native_key": "int-target"
    });
    let now = 1000u64;
    let verify_mode = |conn: &mut PgConn, is_hot: bool| {
        let parsed = Schema::parse(&v2_bytes).unwrap();
        let specs = ont_pg::ddl::leaf_index_specs(&parsed, "work", is_hot).unwrap();
        let nk_spec = specs
            .iter()
            .find(|s| s.canonical_name == "idx_ont_request_intent_nk")
            .unwrap();
        let nk_hd = nk_spec
            .expr
            .replace("hot_fields", "hd.hot_fields")
            .replace("(fields", "(hd.fields");
        conn.batch_execute("SET enable_seqscan = off").unwrap();
        let plan = conn
            .query(
                &format!(
                    "EXPLAIN (FORMAT JSON) SELECT hd.key FROM work.heads_t_request hd \
                     WHERE hd.type = 'request' AND NOT hd.retracted \
                     AND (({nk_hd}) = ANY($1::text[]))"
                ),
                &[PgParam::text_array(&["int-target"])],
            )
            .unwrap();
        conn.batch_execute("RESET enable_seqscan").unwrap();
        let plan_text = plan.rows[0].get(0).unwrap();
        assert!(
            plan_text.contains("idx_ont_request_intent_nk"),
            "is_hot={is_hot}: expected idx_ont_request_intent_nk in plan: {plan_text}"
        );

        let reopened = PgStore::open(cfg.clone()).unwrap();
        let snap = reopened.snapshot("work").unwrap();
        let full = snap.object_view_page("request", None, 500).unwrap();
        assert_eq!(full.len(), 215);
        // Pushes a list of necessary equality leaves down and asserts that the
        // superset PostgreSQL answers holds every R6 candidate (R11 nulls
        // excepted: every property is optional on the Ontology-owned request)
        // and not the 200 fillers.
        struct Leaf<'a> {
            property: &'a str,
            form: PushdownForm,
            pushed: &'a str,
            value: &'a Value,
            json_type: JsonType,
        }
        let check = |leaves: &[Leaf<'_>], expected: &[&str]| {
            let label = leaves
                .iter()
                .map(|l| format!("{}={}", l.property, l.pushed))
                .collect::<Vec<_>>()
                .join("&");
            let pd = ont_sql::CandidatePushdown {
                now_unix: now,
                terms: leaves
                    .iter()
                    .map(|l| ont_sql::PushdownTerm {
                        property: l.property.into(),
                        json_type: l.json_type,
                        form: l.form,
                        values: vec![l.pushed.into()],
                    })
                    .collect(),
            };
            let mut props: Vec<&str> = Vec::new();
            for l in leaves {
                if !props.contains(&l.property) {
                    props.push(l.property);
                }
            }
            let pushed = snap
                .object_view_projected_page("request", None, 500, &props, Some(&pd))
                .unwrap()
                .unwrap();
            assert!(
                pushed.len() < 20,
                "is_hot={is_hot} {label}: pushdown must filter 200 filler rows server-side, got {}",
                pushed.len()
            );
            // New R6/R46 rule for search: a head is admitted when it is stale
            // at `now`, or not of complete coverage, or when every pushed leaf
            // is not definitely false on it. A leaf is definitely false when
            // the property holds a value of its declared JSON type that is not
            // among the leaf's values, or is absent on this Ontology-owned type
            // (null by R11). Explicit missing/unknown and values of another
            // JSON type stay unknown and are not definitely false.
            let definitely_false = |row: &ont_sql::ObjectViewRow, l: &Leaf<'_>| -> bool {
                match row.fields.get(l.property) {
                    Some(Knowledge::Value(v)) => JsonType::of(v) == l.json_type && v != l.value,
                    Some(_) => false,
                    None => true,
                }
            };
            let r6_admit = |row: &ont_sql::ObjectViewRow| -> bool {
                row.fresh_until < now
                    || row.coverage != Coverage::Complete
                    || !leaves.iter().any(|l| definitely_false(row, l))
            };
            let admitted = |rows: &[ont_sql::ObjectViewRow]| -> Vec<String> {
                rows.iter()
                    .filter(|r| r6_admit(r))
                    .map(|r| r.key.clone())
                    .collect()
            };
            assert_eq!(
                admitted(&pushed),
                admitted(&full),
                "is_hot={is_hot} {label}: R6 candidate set mismatch"
            );
            assert_eq!(admitted(&pushed), expected, "is_hot={is_hot} {label}");
        };
        let closed = json!("closed");
        let open = json!("open");
        let flag_true = json!(true);
        let due_42 = json!(42);
        let rank_1 = json!(1);
        check(
            &[Leaf {
                property: "intent",
                form: PushdownForm::Ref,
                pushed: "int-target",
                value: &target_id,
                json_type: JsonType::Object,
            }],
            &[
                "r01_match",
                "r03_partial",
                "r04_stale",
                "r06_missing_ref",
                "r07_unknown_ref",
                "r12_target_missing_status",
                "r13_target_open_status",
                "r14_target_old_rank",
                "r15_target_absent_status",
            ],
        );
        check(
            &[Leaf {
                property: "status",
                form: PushdownForm::Text,
                pushed: "closed",
                value: &closed,
                json_type: JsonType::String,
            }],
            &[
                "r01_match",
                "r03_partial",
                "r04_stale",
                "r09_missing_status",
                "r12_target_missing_status",
            ],
        );
        check(
            &[Leaf {
                property: "flag",
                form: PushdownForm::Boolean,
                pushed: "1",
                value: &flag_true,
                json_type: JsonType::Boolean,
            }],
            &["r01_match", "r03_partial", "r04_stale"],
        );
        check(
            &[Leaf {
                property: "due",
                form: PushdownForm::Integer,
                pushed: "42",
                value: &due_42,
                json_type: JsonType::Number,
            }],
            &["r01_match", "r03_partial", "r04_stale"],
        );
        // Both `intent` and `status` pushed: matching `intent` with missing
        // `status` (r12) stays admitted; matching `intent` with `"open"` (r13)
        // or absent `status` (r15, null by R11) and non-matching `intent` with
        // missing `status` (r09) are dropped.
        check(
            &[
                Leaf {
                    property: "intent",
                    form: PushdownForm::Ref,
                    pushed: "int-target",
                    value: &target_id,
                    json_type: JsonType::Object,
                },
                Leaf {
                    property: "status",
                    form: PushdownForm::Text,
                    pushed: "closed",
                    value: &closed,
                    json_type: JsonType::String,
                },
            ],
            &[
                "r01_match",
                "r03_partial",
                "r04_stale",
                "r12_target_missing_status",
            ],
        );
        // `intent` together with `rank`, whose type changed from string (v1) to
        // integer (v2): r11 (old string `rank`, other `intent`) must be gone
        // with no cast error, while r14 (old string `rank`, target `intent`)
        // stays admitted with no cast error.
        check(
            &[
                Leaf {
                    property: "intent",
                    form: PushdownForm::Ref,
                    pushed: "int-target",
                    value: &target_id,
                    json_type: JsonType::Object,
                },
                Leaf {
                    property: "rank",
                    form: PushdownForm::Integer,
                    pushed: "1",
                    value: &rank_1,
                    json_type: JsonType::Number,
                },
            ],
            &[
                "r01_match",
                "r03_partial",
                "r04_stale",
                "r14_target_old_rank",
            ],
        );
        // Two leaves on `status` with different values: every complete, fresh
        // head holding a string `status` is false on one of them; absent
        // `status` is null by R11; explicit missing `status` stays admitted.
        check(
            &[
                Leaf {
                    property: "status",
                    form: PushdownForm::Text,
                    pushed: "open",
                    value: &open,
                    json_type: JsonType::String,
                },
                Leaf {
                    property: "status",
                    form: PushdownForm::Text,
                    pushed: "closed",
                    value: &closed,
                    json_type: JsonType::String,
                },
            ],
            &[
                "r03_partial",
                "r04_stale",
                "r09_missing_status",
                "r12_target_missing_status",
            ],
        );
    };

    // 1. Legacy mode verification.
    verify_mode(&mut conn, false);

    // 2. Activate hot_fields DDL mode and re-verify exact _nk index match and R6 parity.
    conn.batch_execute("ALTER TABLE work.heads ADD COLUMN IF NOT EXISTS hot_fields jsonb")
        .unwrap();
    let parsed_v2 = Schema::parse(&v2_bytes).unwrap();
    for stmt in ont_pg::ddl::install_ddl_with_mode(
        &parsed_v2,
        &db.name,
        "work",
        None,
        ont_pg::ddl::DdlMode::HotFields {
            preserve_packer: false,
        },
    )
    .unwrap()
    {
        conn.batch_execute(&stmt).unwrap();
    }
    conn.batch_execute("UPDATE work.heads SET hot_fields = work.ont_pack_hot_fields(fields)")
        .unwrap();
    let hot_state = ont_pg::ddl::DdlState {
        format: ont_pg::ddl::DDL_STATE_FORMAT.into(),
        ddl_digest: Some(
            ont_pg::ddl::ddl_digest(
                &parsed_v2,
                &sha256_hex(&v2_bytes),
                "work",
                None,
                ont_pg::ddl::HOT_PACK_VERSION,
            )
            .unwrap(),
        ),
        hot_pack_version: ont_pg::ddl::HOT_PACK_VERSION,
        schema_version: 2,
        schema_sha256: sha256_hex(&v2_bytes),
        reader_role: None,
        phase: "active".into(),
        backfill_mode: None,
        backfill_cursor: None,
        needs_full_recompute: false,
        hold_auto_reactivate: false,
        rollback_reason: None,
        target_pack_version: None,
        updated_at: 100,
    };
    conn.batch_execute(&hot_state.to_comment_sql("work").unwrap())
        .unwrap();
    conn.batch_execute("VACUUM (ANALYZE) work.heads_t_request")
        .unwrap();
    verify_mode(&mut conn, true);

    drop(conn);
    drop(db);
}

#[test]
fn eq_pushdown_on_an_indexed_property_whose_type_changed_keeps_the_old_head() {
    // spec: specs/ont/read-sql.md#R46
    let Some(db) = database() else { return };
    let schema = |version: u64, state: &str| {
        serde_json::to_vec(&json!({
            "format": "ontology-schema/v1",
            "domain": "work",
            "version": version,
            "namespace": {"instance": "test", "account": "root"},
            "scope_keys": [],
            "object_types": {
                "request": {
                    "owner": "ontology",
                    "primary_key": {"from": "$action_id"},
                    "properties": {"state": {"type": state, "required": false}}
                }
            },
            "grants": [{
                "principal": "agent",
                "scope": {},
                "read": ["request"],
                "derive": [],
                "actions": []
            }]
        }))
        .unwrap()
    };
    let cfg = PgStoreConfig::with_domains(
        db.wire(),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let edit = |key: &str, state: Value| Edit {
        object_type: "request".into(),
        key: key.into(),
        scope: Scope::Domain {
            namespace: Namespace {
                instance: "test".into(),
                account: "root".into(),
            },
            domain: "work".into(),
            keys: BTreeMap::new(),
        },
        observation: Observation {
            revision: format!("r-{key}"),
            source_revision: format!("s-{key}"),
            observed_at: 10,
            fresh_until: 5000,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([("state".into(), Knowledge::Value(state))]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    };

    let mut store = PgStore::open(cfg.clone()).unwrap();
    store
        .install_schema(&schema(1, "string"), &install())
        .unwrap();
    store
        .write("work", |w| {
            w.append(&edit("k1_old_text", json!("high")))?;
            Ok(())
        })
        .unwrap();
    store
        .install_schema(&schema(2, "integer"), &install())
        .unwrap();
    store
        .write("work", |w| {
            w.append(&edit("k2_match", json!(7)))?;
            w.append(&edit("k3_other", json!(3)))?;
            Ok(())
        })
        .unwrap();

    let reopened = PgStore::open(cfg).unwrap();
    let snap = reopened.snapshot("work").unwrap();
    let pd = ont_sql::CandidatePushdown {
        now_unix: 1000,
        terms: vec![ont_sql::PushdownTerm {
            property: "state".into(),
            json_type: JsonType::Number,
            form: PushdownForm::Integer,
            values: vec!["7".into()],
        }],
    };
    let keys: Vec<String> = snap
        .object_view_projected_page("request", None, 500, &["state"], Some(&pd))
        .unwrap()
        .unwrap()
        .into_iter()
        .map(|row| row.key)
        .collect();
    assert_eq!(keys, ["k1_old_text", "k2_match"]);
}

/// Forward a local Unix socket directory to a TCP PostgreSQL server,
/// performing SCRAM-SHA-256 authentication on the upstream side so `ont` can
/// connect through `backend.json` over its Unix socket against the test PG17.
struct PgUnixProxy {
    dir: std::path::PathBuf,
    sock_path: std::path::PathBuf,
    stop: std::sync::Arc<AtomicBool>,
    accept: Option<std::thread::JoinHandle<()>>,
}

impl PgUnixProxy {
    fn start(env: &Env, port: u16) -> Self {
        use std::os::unix::net::UnixListener;
        use std::sync::Arc;
        let dir = std::env::temp_dir().join(format!(
            "opg-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let sock_path = dir.join(format!(".s.PGSQL.{port}"));
        let listener = UnixListener::bind(&sock_path).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = Arc::clone(&stop);
        let host = env.host.clone();
        let tcp_port = env.port;
        let password = env.password.clone();
        let accept = std::thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_loop.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(unix) = incoming else { break };
                let host = host.clone();
                let password = password.clone();
                std::thread::spawn(move || {
                    let _ = proxy_one(unix, &host, tcp_port, &password);
                });
            }
        });
        Self {
            dir,
            sock_path,
            stop,
            accept: Some(accept),
        }
    }

    fn socket_dir(&self) -> String {
        self.dir.display().to_string()
    }
}

impl Drop for PgUnixProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::os::unix::net::UnixStream::connect(&self.sock_path);
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn proxy_one(
    mut unix: std::os::unix::net::UnixStream,
    host: &str,
    port: u16,
    password: &str,
) -> std::io::Result<()> {
    use ont_pg::scram::{ScramClient, base64_encode};
    use std::io::{Read, Write};
    use std::net::{Shutdown, TcpStream};

    // Read StartupMessage from `ont` and forward it verbatim to PG17.
    let mut len_buf = [0u8; 4];
    unix.read_exact(&mut len_buf)?;
    let startup_len = usize::try_from(i32::from_be_bytes(len_buf)).unwrap_or(0);
    if !(8..=65_536).contains(&startup_len) {
        return Ok(());
    }
    let mut startup_body = vec![0u8; startup_len - 4];
    unix.read_exact(&mut startup_body)?;

    let mut tcp = TcpStream::connect((host, port))?;
    tcp.set_nodelay(true)?;
    tcp.write_all(&len_buf)?;
    tcp.write_all(&startup_body)?;

    // Complete SCRAM-SHA-256 against PG17, then send AuthenticationOk to `ont`.
    let mut scram: Option<ScramClient> = None;
    loop {
        let mut head = [0u8; 5];
        tcp.read_exact(&mut head)?;
        let tag = head[0];
        let msg_len =
            usize::try_from(i32::from_be_bytes([head[1], head[2], head[3], head[4]])).unwrap_or(4);
        let mut body = vec![0u8; msg_len.saturating_sub(4)];
        tcp.read_exact(&mut body)?;
        if tag == b'R' && body.len() >= 4 {
            let code = i32::from_be_bytes([body[0], body[1], body[2], body[3]]);
            match code {
                0 => {
                    unix.write_all(&head)?;
                    unix.write_all(&body)?;
                    break;
                }
                10 => {
                    let mut raw_nonce = [0u8; 18];
                    std::fs::File::open("/dev/urandom")?.read_exact(&mut raw_nonce)?;
                    let client =
                        ScramClient::new("", password.as_bytes(), &base64_encode(&raw_nonce));
                    let first = client.client_first();
                    let mut payload = Vec::new();
                    payload.extend_from_slice(b"SCRAM-SHA-256\0");
                    payload.extend_from_slice(&(first.len() as i32).to_be_bytes());
                    payload.extend_from_slice(first.as_bytes());
                    let mut frame = vec![b'p'];
                    frame.extend_from_slice(&((payload.len() + 4) as i32).to_be_bytes());
                    frame.extend_from_slice(&payload);
                    tcp.write_all(&frame)?;
                    scram = Some(client);
                }
                11 => {
                    let server_first = std::str::from_utf8(&body[4..]).unwrap_or_default();
                    let final_msg = scram.as_mut().unwrap().client_final(server_first).unwrap();
                    let mut frame = vec![b'p'];
                    frame.extend_from_slice(&((final_msg.len() + 4) as i32).to_be_bytes());
                    frame.extend_from_slice(final_msg.as_bytes());
                    tcp.write_all(&frame)?;
                }
                12 => {
                    let server_final = std::str::from_utf8(&body[4..]).unwrap_or_default();
                    scram
                        .as_ref()
                        .unwrap()
                        .verify_server_final(server_final)
                        .unwrap();
                }
                _ => return Ok(()),
            }
        } else {
            unix.write_all(&head)?;
            unix.write_all(&body)?;
            if tag == b'E' {
                return Ok(());
            }
        }
    }

    let mut u_read = unix.try_clone()?;
    let mut t_write = tcp.try_clone()?;
    let up = std::thread::spawn(move || {
        let _ = std::io::copy(&mut u_read, &mut t_write);
        let _ = t_write.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut tcp, &mut unix);
    let _ = unix.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

fn build_ont_binary() -> std::path::PathBuf {
    use std::process::Command;
    let engine_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .current_dir(&engine_dir)
        .args([
            "build",
            "--locked",
            "-p",
            "ont",
            "--bin",
            "ont",
            "--message-format=json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "building ont binary failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|msg| {
            msg.get("reason").and_then(Value::as_str) == Some("compiler-artifact")
                && msg
                    .get("target")
                    .and_then(|t| t.get("name"))
                    .and_then(Value::as_str)
                    == Some("ont")
                && msg.get("executable").and_then(Value::as_str).is_some()
        })
        .and_then(|msg| msg["executable"].as_str().map(std::path::PathBuf::from))
        .expect("ont binary executable path in cargo build output")
}

fn run_ont_scenario(ont_bin: &Path, store_dir: &Path, body: &Value) -> std::process::Output {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::process::{Command, Stdio};

    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    let mut cmd = if uid == 0 {
        let mut c = Command::new(ont_bin);
        c.env_remove("ONT_ROLE")
            .env_remove("ONT_AGENT")
            .env_remove("ONT_FN_READ_ONLY");
        c
    } else {
        let mut c = Command::new("sudo");
        c.arg("-n").arg(ont_bin);
        c
    };
    let mut child = cmd
        .args([
            "--sql-store",
            &store_dir.display().to_string(),
            "--now",
            "1000",
            "scenario",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

// spec: specs/ont/store-pg.md#R27
// spec: specs/ont/store-pg.md#R37
// spec: specs/ont/store-pg.md#R40
#[test]
fn scenario_runs_on_scratch_pg_and_refuses_unmarked() {
    let Some(db) = database() else { return };
    let schema_bytes = serde_json::to_vec(&json!({
        "format": "ontology-schema/v1",
        "domain": "work",
        "version": 1,
        "namespace": {"instance": "test", "account": "root"},
        "scope_keys": [],
        "object_types": {
            "tag": {
                "description": "A tag.",
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "title": "label",
                "properties": {
                    "label": {"type": "string", "required": true}
                }
            }
        },
        "action_types": {
            "create_tag": {
                "description": "Create a tag.",
                "parameters": {
                    "label": {"type": "string", "required": true}
                },
                "submission_criteria": [],
                "rules": [
                    {"create_object": "tag", "set": {"label": "$label"}}
                ]
            }
        },
        "functions": {
            "tag_count": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT count(*) FROM object_tag",
                "answer_bytes": 64
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": ["tag"],
            "derive": ["tag"],
            "actions": ["create_tag"],
            "functions": ["tag_count"]
        }]
    }))
    .unwrap();

    let cfg = PgStoreConfig::with_domains(
        db.wire(),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let mut store = PgStore::open(cfg).unwrap();
    store.install_schema(&schema_bytes, &install()).unwrap();
    let seed = Edit {
        object_type: "tag".into(),
        key: "seed-tag".into(),
        scope: Scope::Domain {
            namespace: Namespace {
                instance: "test".into(),
                account: "root".into(),
            },
            domain: "work".into(),
            keys: BTreeMap::new(),
        },
        observation: Observation {
            revision: "r1".into(),
            source_revision: "s1".into(),
            observed_at: 10,
            fresh_until: 5000,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([("label".into(), Knowledge::Value(json!("seed")))]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    };
    store.write("work", |w| w.append(&seed)).unwrap();

    let tables = [
        "schema_installs",
        "heads",
        "history",
        "action_log",
        "action_edits",
        "fn_calls",
    ];
    let row_counts = |conn: &mut PgConn| -> Vec<(String, String)> {
        tables
            .iter()
            .map(|t| {
                let rows = conn
                    .query(&format!("SELECT count(*)::text FROM work.{t}"), &[])
                    .unwrap();
                (t.to_string(), rows.rows[0].get(0).unwrap().to_string())
            })
            .collect()
    };
    let mut conn = db.conn();
    let before_counts = row_counts(&mut conn);
    assert_eq!(
        before_counts,
        vec![
            ("schema_installs".into(), "1".into()),
            ("heads".into(), "1".into()),
            ("history".into(), "1".into()),
            ("action_log".into(), "0".into()),
            ("action_edits".into(), "0".into()),
            ("fn_calls".into(), "0".into()),
        ]
    );

    let ont_bin = build_ont_binary();
    let proxy = PgUnixProxy::start(&db.env, 5432);
    let store_dir = proxy.dir.join("store");
    std::fs::create_dir(&store_dir).unwrap();
    let write_marker = |scratch: Option<bool>| {
        let mut marker = json!({
            "backend": "postgresql",
            "socket_dir": proxy.socket_dir(),
            "port": 5432,
            "database": db.name,
            "user": db.env.user,
            "domains": [{"name": "work", "pg_schema": "work"}],
        });
        if let Some(flag) = scratch {
            marker["scratch"] = json!(flag);
        }
        std::fs::write(
            store_dir.join("backend.json"),
            serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
    };
    let body = json!({
        "domain": "work",
        "steps": [
            {"action_type": "create_tag", "parameters": {"label": "from-scenario"}},
            {"fn": "tag_count"}
        ]
    });

    // 1. Marked scratch store: both steps answer, the second sees the first, and all row counts stay unchanged.
    write_marker(Some(true));
    let out = run_ont_scenario(&ont_bin, &store_dir, &body);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let ans: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(ans["status"], "ok", "{ans}");
    assert_eq!(ans["domain"], "work", "{ans}");
    assert_eq!(ans["candidate"], false, "{ans}");
    assert_eq!(ans["rolled_back"], true, "{ans}");
    let steps = ans["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "{ans}");
    assert_eq!(steps[0]["action_type"], "create_tag", "{ans}");
    assert_eq!(steps[0]["outcome"], "applied", "{ans}");
    assert_eq!(steps[0]["edits"][0]["id"]["object_type"], "tag", "{ans}");
    assert_eq!(steps[1]["fn"], "tag_count", "{ans}");
    assert_eq!(steps[1]["outcome"], "answered", "{ans}");
    assert_eq!(steps[1]["answer"], 2, "{ans}");
    assert_eq!(row_counts(&mut conn), before_counts);

    // 2. Hold the domain's write lock on another connection: unmarked stores and candidate schemas
    // must be refused with `store_failure` immediately, before requesting the write lock.
    let mut lock_conn = db.conn();
    lock_conn
        .batch_execute("BEGIN; LOCK TABLE work.schema_installs IN EXCLUSIVE MODE")
        .unwrap();

    for scratch in [None, Some(false)] {
        write_marker(scratch);
        let refused = run_ont_scenario(&ont_bin, &store_dir, &body);
        let r_stdout = String::from_utf8_lossy(&refused.stdout);
        let r_stderr = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(
            refused.status.code(),
            Some(1),
            "scratch={scratch:?} stdout={r_stdout} stderr={r_stderr}"
        );
        assert!(
            r_stderr.starts_with("store_failure@"),
            "scratch={scratch:?} stderr={r_stderr}"
        );
    }

    // Even on a marked scratch store, passing a candidate schema refuses before the write lock.
    write_marker(Some(true));
    let candidate_path = proxy.dir.join("candidate.json");
    std::fs::write(&candidate_path, &schema_bytes).unwrap();
    let with_schema = json!({
        "domain": "work",
        "schema": candidate_path.display().to_string(),
        "steps": [{"fn": "tag_count"}]
    });
    let refused = run_ont_scenario(&ont_bin, &store_dir, &with_schema);
    let r_stdout = String::from_utf8_lossy(&refused.stdout);
    let r_stderr = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        refused.status.code(),
        Some(1),
        "stdout={r_stdout} stderr={r_stderr}"
    );
    assert!(r_stderr.starts_with("store_failure@"), "stderr={r_stderr}");

    lock_conn.batch_execute("ROLLBACK").unwrap();
    drop(lock_conn);
    assert_eq!(row_counts(&mut conn), before_counts);
    drop(proxy);
    drop(conn);
    drop(store);
    drop(db);
}

// spec: specs/ont/store-pg.md#R23
#[test]
fn fn_answers_under_one_second_while_write_lock_held() {
    let Some(db) = database() else { return };
    let schema_bytes = serde_json::to_vec(&json!({
        "format": "ontology-schema/v1",
        "domain": "work",
        "version": 1,
        "namespace": {"instance": "test", "account": "root"},
        "scope_keys": [],
        "object_types": {
            "tag": {
                "description": "A tag.",
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "title": "label",
                "properties": {
                    "label": {"type": "string", "required": true}
                }
            }
        },
        "action_types": {},
        "functions": {
            "tag_count": {
                "kind": "sql",
                "parameters": {},
                "returns": "integer",
                "sql": "SELECT count(*) FROM object_tag",
                "answer_bytes": 64
            }
        },
        "grants": [{
            "principal": "agent",
            "scope": {},
            "read": ["tag"],
            "derive": [],
            "actions": [],
            "functions": ["tag_count"]
        }]
    }))
    .unwrap();
    let cfg = PgStoreConfig::with_domains(
        db.wire(),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let mut store = PgStore::open(cfg).unwrap();
    store.install_schema(&schema_bytes, &install()).unwrap();
    let seed = Edit {
        object_type: "tag".into(),
        key: "seed-tag".into(),
        scope: Scope::Domain {
            namespace: Namespace {
                instance: "test".into(),
                account: "root".into(),
            },
            domain: "work".into(),
            keys: BTreeMap::new(),
        },
        observation: Observation {
            revision: "r1".into(),
            source_revision: "s1".into(),
            observed_at: 10,
            fresh_until: 5000,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([("label".into(), Knowledge::Value(json!("seed")))]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    };
    store.write("work", |w| w.append(&seed)).unwrap();

    let ont_bin = build_ont_binary();
    let proxy = PgUnixProxy::start(&db.env, 5432);
    let store_dir = proxy.dir.join("store");
    std::fs::create_dir(&store_dir).unwrap();
    let marker = json!({
        "backend": "postgresql",
        "socket_dir": proxy.socket_dir(),
        "port": 5432,
        "database": db.name,
        "user": db.env.user,
        "domains": [{"name": "work", "pg_schema": "work"}],
    });
    std::fs::write(
        store_dir.join("backend.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();

    let mut lock_conn = db.conn();
    lock_conn
        .batch_execute("BEGIN; LOCK TABLE work.schema_installs IN SHARE ROW EXCLUSIVE MODE")
        .unwrap();

    // Two writers holding SHARE ROW EXCLUSIVE exclude each other.
    let start_wd = std::time::Instant::now();
    let wd_err = store
        .write_domain("work", |w| w.last_applied_seq())
        .unwrap_err();
    let wd_elapsed = start_wd.elapsed();
    assert_eq!(wd_err.code, "store_busy");
    assert!(
        wd_elapsed < std::time::Duration::from_secs(1),
        "write_domain waited {wd_elapsed:?}"
    );

    // SHARE ROW EXCLUSIVE excludes EXCLUSIVE (as an older engine takes it).
    let mut probe_conn = db.conn();
    probe_conn
        .batch_execute("BEGIN; SET LOCAL lock_timeout = 250")
        .unwrap();
    let ex_err = probe_conn
        .batch_execute("LOCK TABLE work.schema_installs IN EXCLUSIVE MODE")
        .unwrap_err();
    assert_eq!(ex_err.sqlstate.as_deref(), Some("55P03"), "{ex_err:?}");
    probe_conn.batch_execute("ROLLBACK").unwrap();

    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    use std::process::{Command, Stdio};
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    let ont_cmd = || {
        if uid == 0 {
            let mut c = Command::new(&ont_bin);
            c.env_remove("ONT_ROLE")
                .env_remove("ONT_AGENT")
                .env_remove("ONT_FN_READ_ONLY");
            c
        } else {
            let mut c = Command::new("sudo");
            c.arg("-n").arg(&ont_bin);
            c
        }
    };
    let count_fn_calls = |conn: &mut ont_pg::PgConn| -> i64 {
        conn.query("SELECT count(*) FROM work.fn_calls", &[])
            .unwrap()
            .rows[0]
            .get(0)
            .unwrap()
            .parse()
            .unwrap()
    };

    let start_fn = std::time::Instant::now();
    let mut child = ont_cmd()
        .args([
            "--sql-store",
            &store_dir.display().to_string(),
            "--now",
            "1000",
            "fn",
            "tag_count",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    let out = child.wait_with_output().unwrap();
    let fn_elapsed = start_fn.elapsed();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout={stdout} stderr={stderr}"
    );
    let ans: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(ans["answer"], 1, "{ans}");
    assert!(
        fn_elapsed < std::time::Duration::from_secs(1),
        "ont fn waited {fn_elapsed:?}"
    );
    assert_eq!(
        count_fn_calls(&mut probe_conn),
        1,
        "ont fn row must commit before writer ends"
    );

    // `ont read` with several fn rows also answers under 1 s and commits before writer ends.
    let read_body = json!({
        "domain": "work",
        "reads": [
            {"op": "fn", "name": "tag_count", "request": {}},
            {"op": "fn", "name": "tag_count", "request": {}},
            {"op": "fn", "name": "tag_count", "request": {}}
        ]
    });
    let start_read = std::time::Instant::now();
    let mut rchild = ont_cmd()
        .args([
            "--sql-store",
            &store_dir.display().to_string(),
            "--now",
            "1001",
            "read",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    rchild
        .stdin
        .take()
        .unwrap()
        .write_all(read_body.to_string().as_bytes())
        .unwrap();
    let rout = rchild.wait_with_output().unwrap();
    let read_elapsed = start_read.elapsed();
    let rstdout = String::from_utf8_lossy(&rout.stdout);
    let rstderr = String::from_utf8_lossy(&rout.stderr);
    assert_eq!(
        rout.status.code(),
        Some(0),
        "stdout={rstdout} stderr={rstderr}"
    );
    let rans: Value = serde_json::from_str(rstdout.trim()).unwrap();
    assert_eq!(rans["answers"].as_array().unwrap().len(), 3, "{rans}");
    assert!(
        read_elapsed < std::time::Duration::from_secs(1),
        "ont read waited {read_elapsed:?}"
    );
    assert_eq!(
        count_fn_calls(&mut probe_conn),
        4,
        "ont read rows must commit before writer ends"
    );

    lock_conn.batch_execute("ROLLBACK").unwrap();

    // Reverse order: EXCLUSIVE (older engine) excludes SHARE ROW EXCLUSIVE (new engine).
    lock_conn
        .batch_execute("BEGIN; LOCK TABLE work.schema_installs IN EXCLUSIVE MODE")
        .unwrap();
    let start_rev = std::time::Instant::now();
    let rev_err = store
        .write_domain("work", |w| w.last_applied_seq())
        .unwrap_err();
    assert_eq!(rev_err.code, "store_busy");
    assert!(
        start_rev.elapsed() < std::time::Duration::from_secs(1),
        "write_domain waited {:?} behind EXCLUSIVE",
        start_rev.elapsed()
    );

    // Paused install holding EXCLUSIVE + CREATE INDEX IF NOT EXISTS must not deadlock log_fn_calls.
    let cfg2 = PgStoreConfig::with_domains(
        db.wire(),
        vec![PgDomain {
            name: "work".into(),
            pg_schema: "work".into(),
            reader_role: None,
        }],
    )
    .unwrap();
    let call = FnCall {
        function: "tag_count".into(),
        kind: "sql".into(),
        text_sha256: "1".repeat(64),
        actor: json!({"principal": "agent"}),
        called_at: 1002,
        parameters_sha256: "2".repeat(64),
        answer: Ok(json!(1)),
        elapsed_ms: 1,
        action_seq: None,
    };
    let appender = std::thread::spawn(move || {
        PgStore::open(cfg2).unwrap().log_fn_calls(
            "work",
            std::slice::from_ref(&call),
            false,
            || Ok(()),
        )
    });
    let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let waiting: i64 = probe_conn
            .query(
                "SELECT count(*) FROM pg_locks WHERE relation = 'work.schema_installs'::regclass AND NOT granted",
                &[],
            )
            .unwrap()
            .rows[0]
            .get(0)
            .unwrap()
            .parse()
            .unwrap();
        if waiting >= 1 {
            break;
        }
        assert!(
            std::time::Instant::now() < wait_deadline,
            "log_fn_calls never waited on work.schema_installs"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    lock_conn
        .batch_execute(
            "CREATE INDEX IF NOT EXISTS fn_calls_by_call ON work.fn_calls(function, parameters_sha256, seq)",
        )
        .unwrap();
    lock_conn.batch_execute("COMMIT").unwrap();
    appender.join().unwrap().unwrap();
    assert_eq!(count_fn_calls(&mut probe_conn), 5);

    drop(probe_conn);
    drop(lock_conn);
    drop(proxy);
    drop(store);
    drop(db);
}
