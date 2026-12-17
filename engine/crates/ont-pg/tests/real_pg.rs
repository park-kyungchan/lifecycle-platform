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
use ont_core::schema::Schema;
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_pg::store::{DOMAIN, sha256_hex};
use ont_pg::{Password, PgConfig, PgConn, PgDomain, PgStore, PgStoreConfig};
use ont_sql::{DomainRead, DomainWrite, Edit, Install, StoreBackend};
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
        let mut admin = PgConn::connect(&db.env.wire(&db.env.database)).unwrap();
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
        PgConn::connect(&self.wire()).unwrap()
    }
}
impl Drop for TestDb {
    fn drop(&mut self) {
        let dropped = PgConn::connect(&self.env.wire(&self.env.database)).and_then(|mut admin| {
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
    assert!(PgConn::connect(&wrong).is_err());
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
