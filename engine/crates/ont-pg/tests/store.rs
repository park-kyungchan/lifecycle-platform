//! The store backend of the configured domains, the copy and the command
//! `ont-pg-corpus` (`specs/ont/store-pg.md` R21 to R34, R41, R42) against a mock
//! PostgreSQL server on a loopback socket that answers each statement by a
//! rule of the test and notes what it received; offline.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::{JsonType, Schema};
use ont_core::{Change, Coverage, Knowledge, Lineage, Observation, Scope};
use ont_pg::store::{DOMAIN, cell, sha256_hex};
use ont_pg::sync::{Kind, TABLES, copy_domain, export_domain, reconcile_pg, reconcile_sqlite};
use ont_pg::wire::{OID_BOOL, OID_FLOAT8, OID_INT4, OID_INT8, OID_JSONB, OID_NUMERIC, OID_TEXT};
use ont_pg::{
    Password, PgConfig, PgConn, PgConnectionScope, PgDomain, PgStore, PgStoreConfig, install_ddl,
};
use ont_sql::{
    ActionRow, DomainRead, DomainWrite, Edit, FnCall, HEADS_BY_KEYS_MAX, Install, PushdownForm,
    SelectRefusal, SqlCell, StoreBackend,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "s3cret-Synthetic-PW";

/// The answer of the mock to one statement.
#[derive(Clone)]
enum Reply {
    Rows(Vec<(&'static str, u32)>, Vec<Vec<Option<String>>>),
    Error(&'static str),
    Done(&'static str),
}
fn rows(columns: &[(&'static str, u32)], rows: &[&[Option<&str>]]) -> Reply {
    Reply::Rows(
        columns.to_vec(),
        rows.iter()
            .map(|r| r.iter().map(|c| c.map(str::to_string)).collect())
            .collect(),
    )
}
fn one(name: &'static str, oid: u32, value: &str) -> Reply {
    rows(&[(name, oid)], &[&[Some(value)]])
}

/// One statement the mock received: its text, its parameters, the Execute
/// row limit (0 for a simple query).
#[derive(Debug, Clone)]
struct Seen {
    sql: String,
    params: Vec<Option<String>>,
    max_rows: i32,
    parsed: bool,
    closed: Vec<String>,
}

type Rule = Arc<dyn Fn(&str, &[Option<String>]) -> Reply + Send + Sync>;

struct Mock {
    port: u16,
    seen: Arc<Mutex<Vec<Seen>>>,
}
impl Mock {
    fn new(rule: impl Fn(&str, &[Option<String>]) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let rule: Rule = Arc::new(rule);
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let (rule, log) = (Arc::clone(&rule), Arc::clone(&log));
                std::thread::spawn(move || serve(stream, &rule, &log));
            }
        });
        Self { port, seen }
    }
    fn wire(&self) -> PgConfig {
        let mut c = PgConfig::new("127.0.0.1", self.port, "postgres", "corpus");
        c.password = Some(Password::new(PASSWORD));
        c
    }
    fn config(&self) -> PgStoreConfig {
        PgStoreConfig::new(self.wire())
    }
    fn all_sqls(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.sql.clone())
            .collect()
    }
    fn sqls(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.sql != "SET search_path = ''" && s.sql != "SELECT current_database()")
            .map(|s| s.sql.clone())
            .collect()
    }
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
    fn clear(&self) {
        self.seen.lock().unwrap().clear();
    }
    fn find(&self, part: &str) -> Seen {
        self.seen()
            .into_iter()
            .find(|s| s.sql.contains(part))
            .unwrap_or_else(|| panic!("no statement with {part}: {:#?}", self.sqls()))
    }
}

fn read_msg(s: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    s.read_exact(&mut head).ok()?;
    let len = i32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize - 4;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    Some((head[0], body))
}
fn send(s: &mut TcpStream, tag: u8, body: &[u8]) {
    let mut out = vec![tag];
    out.extend_from_slice(&(body.len() as i32 + 4).to_be_bytes());
    out.extend_from_slice(body);
    let _ = s.write_all(&out);
}
fn cstr(b: &[u8], at: &mut usize) -> String {
    let end = *at + b[*at..].iter().position(|x| *x == 0).unwrap();
    let text = String::from_utf8(b[*at..end].to_vec()).unwrap();
    *at = end + 1;
    text
}
fn i16_at(b: &[u8], at: &mut usize) -> i16 {
    let v = i16::from_be_bytes([b[*at], b[*at + 1]]);
    *at += 2;
    v
}
fn i32_at(b: &[u8], at: &mut usize) -> i32 {
    let v = i32::from_be_bytes([b[*at], b[*at + 1], b[*at + 2], b[*at + 3]]);
    *at += 4;
    v
}

fn answer(s: &mut TcpStream, reply: &Reply, max_rows: i32) {
    match reply {
        Reply::Rows(columns, data) => {
            let mut desc = (columns.len() as i16).to_be_bytes().to_vec();
            for (name, oid) in columns {
                desc.extend_from_slice(name.as_bytes());
                desc.push(0);
                desc.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
                desc.extend_from_slice(&oid.to_be_bytes());
                desc.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            }
            send(s, b'T', &desc);
            let limit = if max_rows > 0 {
                max_rows as usize
            } else {
                usize::MAX
            };
            for row in data.iter().take(limit) {
                let mut body = (row.len() as i16).to_be_bytes().to_vec();
                for c in row {
                    match c {
                        None => body.extend_from_slice(&(-1i32).to_be_bytes()),
                        Some(v) => {
                            body.extend_from_slice(&(v.len() as i32).to_be_bytes());
                            body.extend_from_slice(v.as_bytes());
                        }
                    }
                }
                send(s, b'D', &body);
            }
            if data.len() > limit {
                send(s, b's', &[]);
            } else {
                send(s, b'C', format!("SELECT {}\0", data.len()).as_bytes());
            }
        }
        Reply::Error(code) => send(
            s,
            b'E',
            format!("SERROR\0C{code}\0Msynthetic failure {code}\0\0").as_bytes(),
        ),
        Reply::Done(tag) => send(s, b'C', format!("{tag}\0").as_bytes()),
    }
}

/// Trust authentication, then each simple query and each extended query
/// (at its Sync) answered by the rule and noted.
fn serve(mut s: TcpStream, rule: &Rule, log: &Mutex<Vec<Seen>>) {
    let mut len = [0u8; 4];
    if s.read_exact(&mut len).is_err() {
        return;
    }
    let mut startup = vec![0u8; i32::from_be_bytes(len) as usize - 4];
    if s.read_exact(&mut startup).is_err() {
        return;
    }
    let mut database = "corpus".to_string();
    let mut sat = 4;
    while sat < startup.len() && startup[sat] != 0 {
        let k = cstr(&startup, &mut sat);
        let v = cstr(&startup, &mut sat);
        if k == "database" {
            database = v;
        }
    }
    send(&mut s, b'R', &0i32.to_be_bytes());
    send(&mut s, b'S', b"server_version\x0017.2\x00");
    send(&mut s, b'Z', b"I");
    let (mut sql, mut params, mut max_rows) = (String::new(), Vec::new(), 0);
    let mut stmts: HashMap<String, String> = HashMap::new();
    let (mut parsed, mut closed) = (false, Vec::new());
    while let Some((tag, body)) = read_msg(&mut s) {
        let mut at = 0;
        match tag {
            b'Q' => {
                let text = cstr(&body, &mut at);
                log.lock().unwrap().push(Seen {
                    sql: text.clone(),
                    params: Vec::new(),
                    max_rows: 0,
                    parsed: false,
                    closed: Vec::new(),
                });
                let reply = if text == "SET search_path = ''" {
                    Reply::Done("SET")
                } else {
                    match rule(&text, &[]) {
                        Reply::Done("OK") if text == "COMMIT" => Reply::Done("COMMIT"),
                        other => other,
                    }
                };
                answer(&mut s, &reply, 0);
                send(&mut s, b'Z', b"I");
            }
            b'P' => {
                let name = cstr(&body, &mut at);
                sql = cstr(&body, &mut at);
                if !name.is_empty() {
                    stmts.insert(name, sql.clone());
                }
                parsed = true;
            }
            b'B' => {
                cstr(&body, &mut at);
                let name = cstr(&body, &mut at);
                if !name.is_empty()
                    && let Some(cached) = stmts.get(&name)
                {
                    sql = cached.clone();
                }
                let formats = i16_at(&body, &mut at);
                at += 2 * formats as usize;
                let n = i16_at(&body, &mut at);
                params = (0..n)
                    .map(|_| {
                        let l = i32_at(&body, &mut at);
                        (l >= 0).then(|| {
                            let v = String::from_utf8(body[at..at + l as usize].to_vec()).unwrap();
                            at += l as usize;
                            v
                        })
                    })
                    .collect();
            }
            b'C' => {
                let kind = body[0];
                at = 1;
                let name = cstr(&body, &mut at);
                if kind == b'S' {
                    stmts.remove(&name);
                    closed.push(name);
                }
                send(&mut s, b'3', &[]);
            }
            b'E' => {
                cstr(&body, &mut at);
                max_rows = i32_at(&body, &mut at);
            }
            b'S' => {
                log.lock().unwrap().push(Seen {
                    sql: sql.clone(),
                    params: params.clone(),
                    max_rows,
                    parsed,
                    closed: std::mem::take(&mut closed),
                });
                parsed = false;
                send(&mut s, b'1', &[]);
                send(&mut s, b'2', &[]);
                let reply = if sql == "SELECT current_database()" {
                    one("current_database", OID_TEXT, &database)
                } else {
                    rule(&sql, &params)
                };
                answer(&mut s, &reply, max_rows);
                send(&mut s, b'Z', b"I");
            }
            b'X' => return,
            _ => {}
        }
    }
}

fn repo_bytes(name: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../ontology")
            .join(name),
    )
    .unwrap()
}
fn corpus_bytes() -> Vec<u8> {
    repo_bytes("corpus.schema.json")
}
fn corpus() -> Schema {
    Schema::parse(&corpus_bytes()).unwrap()
}
fn hex(bytes: &[u8]) -> String {
    let digits: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("\\x{digits}")
}
fn version_of(bytes: &[u8]) -> String {
    Schema::parse(bytes).unwrap().version.to_string()
}

/// The answer of the latest install row: the bytes query (open) and the
/// pin query (snapshot, write, install) from the same row.
fn install_row(sql: &str, bytes: &[u8], sha: &str) -> Option<Reply> {
    if sql.contains("pg_try_advisory_xact_lock") {
        return Some(rows(&[("ok", 16)], &[&[Some("t")]]));
    }
    if sql.contains("to_regclass") {
        return Some(rows(&[("exists", 16)], &[&[Some("f")]]));
    }
    if sql.contains("obj_description")
        || sql.contains("aclexplode")
        || sql.contains("pg_get_userbyid")
    {
        return Some(rows(&[("v", OID_TEXT)], &[]));
    }
    let cols = [("version", OID_INT8), ("sha256", OID_TEXT), ("bytes", 17)];
    if sql.contains("SELECT version, sha256, bytes FROM") {
        let h = hex(bytes);
        return Some(rows(
            &cols,
            &[&[Some(&version_of(bytes)), Some(sha), Some(&h)]],
        ));
    }
    if sql.contains("SELECT version, sha256, NULL FROM") {
        return Some(rows(&cols, &[&[Some(&version_of(bytes)), Some(sha), None]]));
    }
    None
}

/// A mock whose store holds the corpus schema as its latest install.
fn corpus_mock(rest: impl Fn(&str, &[Option<String>]) -> Reply + Send + Sync + 'static) -> Mock {
    let bytes = corpus_bytes();
    let sha = sha256_hex(&bytes);
    Mock::new(move |sql, params| {
        install_row(sql, &bytes, &sha).unwrap_or_else(|| rest(sql, params))
    })
}

fn namespace() -> ont_core::Namespace {
    corpus().namespace
}
fn scope() -> Scope {
    Scope::Domain {
        namespace: namespace(),
        domain: DOMAIN.into(),
        keys: BTreeMap::new(),
    }
}
fn publication(change: Change) -> Edit {
    let v = |x: Value| Knowledge::Value(x);
    Edit {
        object_type: "publication".into(),
        key: "item-1".into(),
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

// spec: specs/ont/store-pg.md#R21
#[test]
fn config_defaults_and_no_password_in_sight() {
    let mock = corpus_mock(|_, _| Reply::Done("OK"));
    let config = mock.config();
    assert_eq!(
        config.domains,
        [PgDomain {
            name: "corpus".into(),
            pg_schema: "corpus".into(),
            reader_role: Some("corpus_reader".into()),
        }]
    );
    assert_eq!(config.select_timeout_ms, 5000);
    let store = PgStore::open(config.clone()).unwrap();
    for text in [format!("{config:?}"), format!("{store:?}")] {
        assert!(!text.contains(PASSWORD), "{text}");
    }
    let snapshot = store.snapshot(DOMAIN).unwrap();
    assert!(!format!("{snapshot:?}").contains(PASSWORD));
    let mut bad = mock.config();
    bad.domains[0].pg_schema = "Corpus; DROP".into();
    assert_eq!(PgStore::open(bad).unwrap_err().code, "store_failure");
}

// spec: specs/ont/store-pg.md#R22
#[test]
fn opens_without_an_install_or_on_the_latest_one() {
    let empty = Mock::new(|sql, _| {
        if sql.contains("schema_installs") {
            Reply::Error("42P01")
        } else {
            Reply::Done("OK")
        }
    });
    let store = PgStore::open(empty.config()).unwrap();
    assert!(store.domains().is_empty());
    assert_eq!(store.snapshot(DOMAIN).unwrap_err().code, "unknown_domain");
    assert_eq!(
        empty.sqls(),
        [
            "SELECT version, sha256, bytes FROM \"corpus\".schema_installs ORDER BY version DESC LIMIT 1"
        ]
    );

    let mock = corpus_mock(|_, _| Reply::Done("OK"));
    let store = PgStore::open(mock.config()).unwrap();
    assert_eq!(store.domains(), ["corpus"]);
    let pin = store.schema_set().pin(DOMAIN).unwrap();
    assert_eq!(pin.sha256, sha256_hex(&corpus_bytes()));
    assert_eq!(pin.version.to_string(), version_of(&corpus_bytes()));

    // Another domain's install, or a row whose sha256 is not its bytes'.
    let work = repo_bytes("work.schema.json");
    let work_sha = sha256_hex(&work);
    let other =
        Mock::new(move |sql, _| install_row(sql, &work, &work_sha).unwrap_or(Reply::Done("OK")));
    assert_eq!(
        PgStore::open(other.config()).unwrap_err().code,
        "store_failure"
    );
    let bytes = corpus_bytes();
    let wrong = Mock::new(move |sql, _| {
        install_row(sql, &bytes, &"0".repeat(64)).unwrap_or(Reply::Done("OK"))
    });
    assert_eq!(
        PgStore::open(wrong.config()).unwrap_err().code,
        "schema_pin_mismatch"
    );
    let down = Mock::new(|_, _| Reply::Error("57P01"));
    assert_eq!(
        PgStore::open(down.config()).unwrap_err().code,
        "store_failure"
    );
}

// spec: specs/ont/store-pg.md#R23
#[test]
fn serves_corpus_only_and_snapshots_its_pin() {
    let sha = Arc::new(Mutex::new(sha256_hex(&corpus_bytes())));
    let answer_sha = Arc::clone(&sha);
    let bytes = corpus_bytes();
    let mock = Mock::new(move |sql, _| {
        let sha = answer_sha.lock().unwrap().clone();
        install_row(sql, &bytes, &sha).unwrap_or(Reply::Done("OK"))
    });
    let mut store = PgStore::open(mock.config()).unwrap();
    mock.clear();
    for domain in ["work", "academy", "public"] {
        assert_eq!(store.snapshot(domain).unwrap_err().code, "unknown_domain");
        assert_eq!(
            store.write(domain, |_| Ok(())).unwrap_err().code,
            "unknown_domain"
        );
        assert_eq!(
            store.write_domain(domain, |_| Ok(())).unwrap_err().code,
            "unknown_domain"
        );
        assert_eq!(
            store
                .log_fn_calls(domain, &[], false, || Ok(()))
                .unwrap_err()
                .code,
            "unknown_domain"
        );
        assert_eq!(
            store.trial(domain, |_| Ok(())).unwrap_err().code,
            "unknown_domain"
        );
    }
    let work = repo_bytes("work.schema.json");
    let install = Install::default();
    assert_eq!(
        store.install_schema(&work, &install).unwrap_err().code,
        "unknown_domain"
    );
    assert!(mock.sqls().is_empty(), "{:?}", mock.sqls());

    let snapshot = store.snapshot(DOMAIN).unwrap();
    assert_eq!(
        mock.sqls(),
        [
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "SELECT version, sha256, NULL FROM \"corpus\".schema_installs ORDER BY version DESC LIMIT 1"
        ]
    );
    drop(snapshot);
    assert_eq!(mock.sqls().last().unwrap(), "ROLLBACK");
    *sha.lock().unwrap() = "f".repeat(64);
    assert_eq!(store.snapshot(DOMAIN).unwrap_err().code, "store_busy");
}

// spec: specs/ont/store-pg.md#R24
#[test]
fn installs_the_ddl_then_the_row_under_the_lock() {
    let state: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    let latest = Arc::clone(&state);
    let mock = Mock::new(move |sql, _| {
        if sql.contains("pg_try_advisory_xact_lock") {
            return rows(&[("ok", 16)], &[&[Some("t")]]);
        }
        if sql.contains("to_regclass") {
            return rows(&[("exists", 16)], &[&[Some("f")]]);
        }
        if sql.contains("obj_description")
            || sql.contains("aclexplode")
            || sql.contains("pg_get_userbyid")
        {
            return rows(&[("v", OID_TEXT)], &[]);
        }
        if sql.contains("SELECT version, sha256, bytes FROM") {
            return Reply::Error("3F000");
        }
        if sql.contains("SELECT version, sha256, NULL FROM") {
            return match latest.lock().unwrap().clone() {
                None => rows(
                    &[("version", OID_INT8), ("sha256", OID_TEXT), ("bytes", 17)],
                    &[],
                ),
                Some((v, s)) => rows(
                    &[("version", OID_INT8), ("sha256", OID_TEXT), ("bytes", 17)],
                    &[&[Some(&v), Some(&s), None]],
                ),
            };
        }
        Reply::Done("OK")
    });
    let mut store = PgStore::open(mock.config()).unwrap();
    assert!(store.domains().is_empty());
    mock.clear();
    let bytes = corpus_bytes();
    let install = Install {
        installed_at: 42,
        source_commit: Some("abc".into()),
        ..Install::default()
    };
    let pin = store.install_schema(&bytes, &install).unwrap();
    assert_eq!(pin.sha256, sha256_hex(&bytes));
    assert_eq!(store.domains(), ["corpus"]);
    let ddl = install_ddl(&corpus(), "corpus", "corpus", Some("corpus_reader")).unwrap();
    let sqls = mock.sqls();
    assert_eq!(sqls[0], "BEGIN ISOLATION LEVEL READ COMMITTED");
    assert_eq!(sqls[1], "SET LOCAL lock_timeout = 10000");
    let ddl_start = sqls
        .iter()
        .position(|s| s == &ddl[0])
        .expect("ddl[0] must be executed");
    assert!(
        sqls[2..ddl_start]
            .iter()
            .any(|s| s.contains("pg_try_advisory_xact_lock")),
        "MF3-2 advisory lock must run before DDL: {sqls:?}"
    );
    assert_eq!(&sqls[ddl_start..ddl_start + ddl.len()], &ddl[..]);
    let rest = &sqls[ddl_start + ddl.len()..];
    assert_eq!(
        rest[0],
        "LOCK TABLE \"corpus\".schema_installs IN EXCLUSIVE MODE"
    );
    assert!(
        rest[2].starts_with(
            "INSERT INTO \"corpus\".schema_installs(version,sha256,bytes,installed_at,"
        )
    );
    assert_eq!(rest[3], "COMMIT");
    let insert = mock.find("INSERT INTO \"corpus\".schema_installs");
    assert_eq!(
        insert.params[0].as_deref(),
        Some(version_of(&bytes).as_str())
    );
    assert_eq!(insert.params[1].as_deref(), Some(pin.sha256.as_str()));
    assert_eq!(insert.params[2], Some(hex(&bytes)));
    assert_eq!(insert.params[3].as_deref(), Some("42"));
    assert_eq!(insert.params[5].as_deref(), Some("abc"));
    assert_eq!(insert.params[4], None);

    // The same bytes again: nothing is kept.
    *state.lock().unwrap() = Some((version_of(&bytes), pin.sha256.clone()));
    mock.clear();
    store.install_schema(&bytes, &install).unwrap();
    assert!(!mock.sqls().iter().any(|s| s.starts_with("INSERT")));
    assert_eq!(mock.sqls().last().unwrap(), "ROLLBACK");
    // A higher version installed meanwhile: a conflict, rolled back.
    *state.lock().unwrap() = Some(("99".into(), "e".repeat(64)));
    mock.clear();
    assert_eq!(
        store.install_schema(&bytes, &install).unwrap_err().code,
        "schema_version_conflict"
    );
    assert_eq!(mock.sqls().last().unwrap(), "ROLLBACK");
}

// spec: specs/ont/store-pg.md#R25
// spec: specs/ont/store-pg.md#R26
#[test]
fn runs_sql_functions_under_the_time_and_row_bounds() {
    let mode = Arc::new(Mutex::new("ok"));
    let m = Arc::clone(&mode);
    let mock = corpus_mock(move |sql, _| {
        if !sql.contains("object_search_release") {
            return Reply::Done("OK");
        }
        let many = |n: usize| {
            Reply::Rows(
                vec![("count", OID_INT8)],
                (0..n).map(|i| vec![Some(i.to_string())]).collect(),
            )
        };
        match *m.lock().unwrap() {
            "timeout" => Reply::Error("57014"),
            "undefined" => Reply::Error("42883"),
            "other" => Reply::Error("22012"),
            "rows" => many(10_001),
            "more" => many(20_000),
            "limit" => many(10_000),
            _ => one("count", OID_INT8, "3"),
        }
    });
    let store = PgStore::open(mock.config()).unwrap();
    let schema = corpus();
    let snapshot = store.snapshot(DOMAIN).unwrap();
    mock.clear();
    let served = &schema.functions["served_releases"];
    let rows = snapshot
        .run_select(&schema, served, &BTreeMap::new(), 1_700_000_000)
        .unwrap();
    assert_eq!(rows.columns, ["count"]);
    assert_eq!(rows.rows, [[SqlCell::Integer(3)]]);
    let sqls = mock.sqls();
    assert_eq!(sqls[0], "SAVEPOINT ont_select");
    assert_eq!(
        sqls[1],
        "SET LOCAL statement_timeout = 5000; SET LOCAL jit = off"
    );
    assert!(sqls[2].starts_with(
        "WITH \"_ont_cte_0\" AS MATERIALIZED (SELECT \"replaces\", \"status\" FROM \"corpus\".\"object_search_release\" WHERE \"status\" = 'published') SELECT count(*) AS count FROM \"corpus\".\"object_search_release\""
    ));
    assert_eq!(
        sqls[3..],
        [
            "ROLLBACK TO SAVEPOINT ont_select",
            "RELEASE SAVEPOINT ont_select"
        ]
    );
    let select = mock.find("object_search_release");
    assert_eq!(select.max_rows, 10_001);
    assert_eq!(select.params, [None]);

    mock.clear();
    let gate = &schema.functions["release_gate"];
    let candidate =
        json!({"object_type": "search_release", "namespace": namespace(), "native_key": "rel-1"});
    let args = BTreeMap::from([("candidate".to_string(), candidate.clone())]);
    snapshot.run_select(&schema, gate, &args, 1).unwrap();
    let select = mock.find("object_search_release");
    assert_eq!(select.params, [Some(candidate.to_string())]);

    for (m, want) in [
        ("timeout", SelectRefusal::StepBound),
        ("rows", SelectRefusal::RowBound),
        ("more", SelectRefusal::RowBound),
    ] {
        *mode.lock().unwrap() = m;
        mock.clear();
        assert_eq!(
            snapshot.run_select(&schema, served, &BTreeMap::new(), 1),
            Err(want),
            "{m}"
        );
        assert_eq!(
            mock.sqls()[mock.sqls().len() - 2..],
            [
                "ROLLBACK TO SAVEPOINT ont_select",
                "RELEASE SAVEPOINT ont_select"
            ]
        );
    }
    *mode.lock().unwrap() = "limit";
    assert_eq!(
        snapshot
            .run_select(&schema, served, &BTreeMap::new(), 1)
            .unwrap()
            .rows
            .len(),
        10_000
    );
    *mode.lock().unwrap() = "undefined";
    assert!(matches!(
        snapshot.run_select(&schema, served, &BTreeMap::new(), 1),
        Err(SelectRefusal::Prepare(_))
    ));
    *mode.lock().unwrap() = "other";
    assert!(matches!(
        snapshot.run_select(&schema, served, &BTreeMap::new(), 1),
        Err(SelectRefusal::Step(_))
    ));

    // A text the rewrite refuses sends nothing.
    mock.clear();
    let mut bad = served.clone();
    bad.sql = "SELECT key FROM heads".into();
    assert_eq!(
        snapshot.run_select(&schema, &bad, &BTreeMap::new(), 1),
        Err(SelectRefusal::Denied {
            action: "read",
            name: Some("heads".into())
        })
    );
    assert!(mock.sqls().is_empty());

    // The types read are those of the views the rewrite names.
    let types = |name: &str| {
        snapshot
            .types_read(&schema, &schema.functions[name])
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>()
    };
    assert_eq!(types("release_gate"), ["search_release"]);
    assert_eq!(
        types("withdrawn_items"),
        ["publication", "publication_ruling"]
    );
    assert_eq!(types("served_releases"), ["search_release"]);
}

// spec: specs/ont/store-pg.md#R25
#[test]
fn answers_cells_as_sqlite_does() {
    assert_eq!(cell(OID_INT8, None), SqlCell::Null);
    assert_eq!(cell(OID_INT8, Some("-7")), SqlCell::Integer(-7));
    assert_eq!(cell(OID_INT4, Some("1")), SqlCell::Integer(1));
    assert_eq!(cell(OID_BOOL, Some("t")), SqlCell::Integer(1));
    assert_eq!(cell(OID_BOOL, Some("f")), SqlCell::Integer(0));
    assert_eq!(cell(OID_FLOAT8, Some("2.5")), SqlCell::Real(2.5));
    assert_eq!(cell(OID_NUMERIC, Some("12")), SqlCell::Integer(12));
    assert_eq!(cell(OID_NUMERIC, Some("1.50")), SqlCell::Real(1.5));
    assert_eq!(cell(17, Some("\\x00")), SqlCell::Blob);
    assert_eq!(
        cell(OID_JSONB, Some("{\"b\": 1, \"a\": [true, null]}")),
        SqlCell::Text("{\"a\":[true,null],\"b\":1}".into())
    );
    assert_eq!(cell(OID_TEXT, Some("x")), SqlCell::Text("x".into()));
}

/// The answers of a write in the PostgreSQL schema `s` whose one edit is
/// `object_type` `key`.
fn write_rule(s: &str, object_type: &str, key: &str, sql: &str) -> Reply {
    if sql.starts_with("SELECT EXISTS(") {
        return one("exists", OID_BOOL, "f");
    }
    if sql.starts_with("SELECT fields::text,revision") || sql.starts_with("SELECT answer_sha256") {
        return rows(&[("fields", OID_TEXT)], &[]);
    }
    if sql.starts_with(&format!("INSERT INTO \"{s}\".history")) {
        return one("sequence", OID_INT8, "7");
    }
    if sql.starts_with("SELECT type,key,revision,change FROM") {
        return rows(
            &[
                ("type", OID_TEXT),
                ("key", OID_TEXT),
                ("revision", OID_TEXT),
                ("change", OID_TEXT),
            ],
            &[&[Some(object_type), Some(key), Some("r1"), Some("initial")]],
        );
    }
    if sql.starts_with(&format!("INSERT INTO \"{s}\".action_log")) {
        return one("seq", OID_INT8, "3");
    }
    if sql.starts_with(&format!("INSERT INTO \"{s}\".fn_calls")) {
        return one("seq", OID_INT8, "5");
    }
    Reply::Done("OK")
}

fn write_mock() -> Mock {
    corpus_mock(|sql, _| write_rule("corpus", "publication", "item-1", sql))
}

// spec: specs/ont/store-pg.md#R27
#[test]
fn writes_appends_and_logs_in_one_transaction() {
    let mock = write_mock();
    let mut store = PgStore::open(mock.config()).unwrap();
    mock.clear();
    let edit = publication(Change::Initial);
    let (seq, action) = store
        .write(DOMAIN, |w| {
            w.begin_step()?;
            assert_eq!(w.begin_step().unwrap_err().code, "store_failure");
            w.end_step(false)?;
            assert_eq!(w.end_step(true).unwrap_err().code, "store_failure");
            assert_eq!(w.snapshot_of(DOMAIN).unwrap_err().code, "unknown_domain");
            let seq = w.append(&edit)?;
            let action = w.log_action(&ActionRow {
                action_id: Some("act-1".into()),
                action_type: "index_publication".into(),
                actor: json!({"principal": "test"}),
                submitted_at: 40,
                parameters: json!({}),
                basis: json!({}),
                edits: vec![seq],
                outcome: "applied".into(),
                code: None,
                failed: None,
                request_id: None,
                elapsed_ms: Some(2),
                functions: vec![],
            })?;
            let call = w.log_fn_call(&FnCall {
                function: "served_releases".into(),
                kind: "sql".into(),
                text_sha256: "1".repeat(64),
                actor: json!({"principal": "test"}),
                called_at: 41,
                parameters_sha256: "2".repeat(64),
                answer: Ok(json!(1)),
                elapsed_ms: 1,
                action_seq: None,
            })?;
            assert_eq!(call, 5);
            Ok((seq, action))
        })
        .unwrap();
    assert_eq!((seq, action), (7, 3));
    let sqls = mock.sqls();
    assert_eq!(
        sqls[..4],
        [
            "BEGIN ISOLATION LEVEL READ COMMITTED",
            "SET LOCAL lock_timeout = 10000",
            "LOCK TABLE \"corpus\".schema_installs IN SHARE ROW EXCLUSIVE MODE",
            "SELECT version, sha256, NULL FROM \"corpus\".schema_installs ORDER BY version DESC LIMIT 1",
        ]
    );
    assert_eq!(
        sqls[4..7],
        [
            "SAVEPOINT ont_step",
            "ROLLBACK TO SAVEPOINT ont_step",
            "RELEASE SAVEPOINT ont_step"
        ]
    );
    assert_eq!(sqls.last().unwrap(), "COMMIT");
    let history = mock.find("INSERT INTO \"corpus\".history");
    let delta: Value = serde_json::from_str(history.params[9].as_deref().unwrap()).unwrap();
    assert_eq!(
        delta["path"],
        json!({"kind": "value", "value": "palantir/docs/a.md"})
    );
    assert_eq!(history.params[6].as_deref(), Some("initial"));
    let head = mock.find("INSERT INTO \"corpus\".heads");
    assert!(head.sql.contains("ON CONFLICT (type,key) DO UPDATE"));
    assert_eq!(head.params[6].as_deref(), Some("f"));
    let log = mock.find("INSERT INTO \"corpus\".action_log");
    let edits: Value = serde_json::from_str(log.params[8].as_deref().unwrap()).unwrap();
    assert_eq!(edits[0]["revision"], json!("r1"));
    assert_eq!(edits[0]["id"]["native_key"], json!("item-1"));
    let link = mock.find("INSERT INTO \"corpus\".action_edits");
    assert_eq!(
        link.params,
        [Some("3".into()), Some("0".into()), Some("7".into())]
    );
    let call = mock.find("INSERT INTO \"corpus\".fn_calls");
    assert_eq!(call.params[10].as_deref(), Some("1"));
    assert_eq!(call.params[11], Some(sha256_hex(b"1")));

    // A refused append rolls the transaction back.
    mock.clear();
    let refused = store.write(DOMAIN, |w| w.append(&publication(Change::Backfill)));
    assert_eq!(refused.unwrap_err().code, "invalid_evidence");
    assert_eq!(mock.sqls().last().unwrap(), "ROLLBACK");
    assert!(!mock.sqls().iter().any(|s| s.starts_with("INSERT")));
    // A trial rolls back what it answers.
    mock.clear();
    assert_eq!(store.trial(DOMAIN, |w| w.append(&edit)).unwrap(), 7);
    assert_eq!(mock.sqls().last().unwrap(), "ROLLBACK");
    assert!(!mock.sqls().iter().any(|s| s == "COMMIT"));
    // A shared reference writes too.
    mock.clear();
    store.write_domain(DOMAIN, |w| w.append(&edit)).unwrap();
    assert_eq!(mock.sqls().last().unwrap(), "COMMIT");
}

// spec: specs/ont/store-pg.md#R28
#[test]
fn reads_decode_the_rows_of_the_schema() {
    let scope_text = serde_json::to_string(&scope()).unwrap();
    let st = scope_text.clone();
    let mock = corpus_mock(move |sql, _| {
        let st = st.as_str();
        if sql.starts_with("SELECT fields::text,revision,sequence,scope,retracted") {
            return rows(
                &[
                    ("fields", OID_TEXT),
                    ("revision", OID_TEXT),
                    ("sequence", OID_INT8),
                    ("scope", OID_TEXT),
                    ("retracted", OID_BOOL),
                ],
                &[&[
                    Some("{\"path\": {\"kind\": \"value\", \"value\": \"a.md\"}}"),
                    Some("r1"),
                    Some("7"),
                    Some(st),
                    Some("f"),
                ]],
            );
        }
        if sql.starts_with("SELECT scope,retracted") {
            return rows(
                &[("scope", OID_TEXT), ("retracted", OID_BOOL)],
                &[&[Some(st), Some("t")]],
            );
        }
        if sql.starts_with("SELECT key,scope,retracted") {
            return rows(
                &[
                    ("key", OID_TEXT),
                    ("scope", OID_TEXT),
                    ("retracted", OID_BOOL),
                ],
                &[
                    &[Some("a"), Some(st), Some("f")],
                    &[Some("b"), Some(st), Some("t")],
                ],
            );
        }
        if sql.starts_with("SELECT key FROM") {
            return rows(&[("key", OID_TEXT)], &[&[Some("a")]]);
        }
        if sql.starts_with("SELECT hd.key, hd.scope, hd.fields::text") {
            return rows(
                &[
                    ("_key", OID_TEXT),
                    ("_scope", OID_TEXT),
                    ("fields", OID_TEXT),
                    ("coverage", OID_TEXT),
                    ("fresh_until", OID_INT8),
                    ("schema_version", OID_INT8),
                    ("sha256", OID_TEXT),
                ],
                &[&[
                    Some("a"),
                    Some(st),
                    Some("{}"),
                    Some("complete"),
                    Some("20"),
                    Some("2"),
                    Some("abc"),
                ]],
            );
        }
        if sql.starts_with("SELECT COUNT(*)") {
            return one("count", OID_INT8, "4");
        }
        if sql.starts_with("SELECT MAX(seq)") {
            return rows(&[("max", OID_INT8)], &[&[None]]);
        }
        if sql.starts_with("SELECT seq,domain,action_id") {
            return rows(&[("seq", OID_INT8)], &[]);
        }
        if sql.starts_with("SELECT source_repository") {
            return rows(
                &[("r", OID_TEXT), ("c", OID_TEXT), ("p", OID_TEXT)],
                &[&[Some("repo"), None, Some("ontology/corpus.schema.json")]],
            );
        }
        Reply::Done("OK")
    });
    let store = PgStore::open(mock.config()).unwrap();
    let snap = store.snapshot(DOMAIN).unwrap();
    let head = snap.head("publication", "a").unwrap().unwrap();
    assert_eq!(head.sequence, 7);
    assert_eq!(head.scope, scope());
    assert_eq!(head.fields["path"], Knowledge::Value(json!("a.md")));
    let head_sql = mock.find("SELECT fields::text,revision");
    assert_eq!(
        head_sql.params,
        [Some("publication".into()), Some("a".into())]
    );
    assert!(
        snap.head_access("publication", "a")
            .unwrap()
            .unwrap()
            .retracted
    );
    let scanned = snap.scan_heads("publication", Some("0"), 10).unwrap();
    assert_eq!(
        scanned
            .iter()
            .map(|h| (h.key.as_str(), h.retracted))
            .collect::<Vec<_>>(),
        [("a", false), ("b", true)]
    );
    assert!(
        mock.find("SELECT key,scope,retracted")
            .sql
            .ends_with("WHERE type=$1 AND key>$2 ORDER BY key LIMIT $3")
    );
    assert_eq!(snap.live_keys("publication", 10).unwrap(), ["a"]);
    let page = snap.object_view_page("publication", None, 5).unwrap();
    assert_eq!(page[0].fresh_until, 20);
    assert_eq!(page[0].schema.version, 2);
    assert!(
        mock.find("SELECT hd.key, hd.scope, hd.fields::text")
            .sql
            .contains("FROM \"corpus\".\"heads_t_publication\" hd JOIN \"corpus\".history hi ON hi.sequence=hd.sequence JOIN \"corpus\".schema_installs si ON si.version=hi.schema_version WHERE hd.type=$1 AND NOT hd.retracted")
    );
    assert_eq!(
        snap.object_view_page("Bad name", None, 5).unwrap_err().code,
        "store_failure"
    );
    mock.clear();
    assert_eq!(
        snap.object_view_page("unknown_type", None, 5)
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert!(mock.seen().is_empty(), "{:#?}", mock.sqls());
    assert_eq!(snap.action_count().unwrap(), 4);
    assert_eq!(snap.last_applied_seq().unwrap(), None);
    assert_eq!(snap.find_action("nope").unwrap(), None);
    let provenance = snap.latest_install_provenance().unwrap();
    assert_eq!(provenance.source_repository.as_deref(), Some("repo"));
    assert_eq!(provenance.source_commit, None);
}

/// The history row of the head `a` of the tests of `heads_by_keys`, in
/// `ROW_SQL`'s columns from `h.sequence` on.
fn row_a() -> Vec<Option<&'static str>> {
    vec![
        Some("7"),
        Some("publication"),
        Some("a"),
        Some("r1"),
        Some("src-r1"),
        Some("10"),
        Some("20"),
        Some("initial"),
        None,
        Some("complete"),
        Some("{\"path\": {\"kind\": \"value\", \"value\": \"a.md\"}}"),
        Some("{\"artifact_sha256\": \"0000\", \"pointer\": \"/r1\"}"),
        Some("30"),
        Some("2"),
        Some("abc"),
    ]
}
const HISTORY_COLUMNS: [(&str, u32); 15] = [
    ("sequence", OID_INT8),
    ("type", OID_TEXT),
    ("key", OID_TEXT),
    ("revision", OID_TEXT),
    ("source_revision", OID_TEXT),
    ("observed_at", OID_INT8),
    ("fresh_until", OID_INT8),
    ("change", OID_TEXT),
    ("supersedes", OID_TEXT),
    ("coverage", OID_TEXT),
    ("fields", OID_TEXT),
    ("lineage", OID_TEXT),
    ("ingested_at", OID_INT8),
    ("schema_version", OID_INT8),
    ("sha256", OID_TEXT),
];

#[test]
fn heads_by_keys_one_round_trip() {
    // spec: specs/ont/store-pg.md#R31
    let scope_text = serde_json::to_string(&scope()).unwrap();
    let st = scope_text.clone();
    let mock = corpus_mock(move |sql, params| {
        let st = st.as_str();
        let fields = "{\"path\": {\"kind\": \"value\", \"value\": \"a.md\"}}";
        let head = [Some(fields), Some("r1"), Some("7"), Some(st), Some("f")];
        if sql.starts_with("SELECT fields::text,revision,sequence,scope,retracted") {
            let found = params.get(1).and_then(|p| p.as_deref()) == Some("a");
            let cells: &[&[Option<&str>]] = if found { &[&head] } else { &[] };
            return rows(
                &[
                    ("fields", OID_TEXT),
                    ("revision", OID_TEXT),
                    ("sequence", OID_INT8),
                    ("scope", OID_TEXT),
                    ("retracted", OID_BOOL),
                ],
                cells,
            );
        }
        if sql.starts_with("SELECT h.sequence") {
            return rows(&HISTORY_COLUMNS, &[&row_a()]);
        }
        if sql.starts_with("SELECT k.i,") {
            let mut columns = vec![
                ("i", OID_INT8),
                ("fields", OID_TEXT),
                ("revision", OID_TEXT),
                ("sequence", OID_INT8),
                ("scope", OID_TEXT),
                ("retracted", OID_BOOL),
            ];
            columns.extend(HISTORY_COLUMNS);
            let at = |i: &'static str, scope: &str| -> Vec<Option<String>> {
                let mut r = vec![
                    Some(i),
                    Some(fields),
                    Some("r1"),
                    Some("7"),
                    Some(scope),
                    Some("f"),
                ];
                r.extend(row_a());
                r.into_iter().map(|c| c.map(str::to_string)).collect()
            };
            // The rows come in no order of the keys; the pair 4's scope
            // does not decode.
            return Reply::Rows(columns, vec![at("3", st), at("1", st), at("4", "{}")]);
        }
        Reply::Done("OK")
    });
    let store = PgStore::open(mock.config()).unwrap();
    let snap = store.snapshot(DOMAIN).unwrap();
    let keys = [
        ("publication", "a"),
        ("publication", "absent"),
        ("publication", "a"),
        ("publication", "q\"o\\te"),
    ];
    mock.clear();
    let got = snap.heads_by_keys(&keys).unwrap();
    // Homogeneous single-type batch hits the type's partition directly.
    let seen = mock.seen();
    assert_eq!(seen.len(), 1, "{:#?}", mock.sqls());
    assert!(seen[0].sql.contains(
        "FROM unnest($2::text[]) WITH ORDINALITY AS k(ky,i) JOIN \"corpus\".\"heads_t_publication\" hd ON hd.type=$1 AND hd.key=k.ky"
    ));
    assert_eq!(
        seen[0].params,
        [
            Some("publication".into()),
            Some("{\"a\",\"absent\",\"a\",\"q\\\"o\\\\te\"}".into()),
        ]
    );
    // Mixed-type batch falls back to the parent `heads` table with two text[] arrays.
    mock.clear();
    let mixed = [
        ("publication", "a"),
        ("other", "absent"),
        ("publication", "a"),
        ("publication", "q\"o\\te"),
    ];
    let _ = snap.heads_by_keys(&mixed).unwrap();
    let mixed_seen = mock.seen();
    assert_eq!(mixed_seen.len(), 1, "{:#?}", mock.sqls());
    assert!(mixed_seen[0].sql.contains(
        "FROM unnest($1::text[],$2::text[]) WITH ORDINALITY AS k(t,ky,i) JOIN \"corpus\".heads hd"
    ));
    assert_eq!(
        mixed_seen[0].params,
        [
            Some("{\"publication\",\"other\",\"publication\",\"publication\"}".into()),
            Some("{\"a\",\"absent\",\"a\",\"q\\\"o\\\\te\"}".into()),
        ]
    );
    assert_eq!(got.len(), 4);
    // Each slot answers as head then head_row of its pair.
    let head = snap.head("publication", "a").unwrap().unwrap();
    let row = snap.head_row(&head).unwrap();
    assert_eq!(got[0], Ok(Some((head, row))));
    assert_eq!(got[1], Ok(None));
    assert_eq!(got[2], got[0]);
    assert_eq!(got[3].as_ref().unwrap_err().code, "store_failure");
    // More pairs than the bound are refused before any statement.
    mock.clear();
    let many = vec![("publication", "a"); HEADS_BY_KEYS_MAX + 1];
    assert_eq!(
        snap.heads_by_keys(&many).unwrap_err().code,
        "limit_too_large"
    );
    assert_eq!(snap.heads_by_keys(&[]).unwrap(), Vec::new());
    assert!(mock.seen().is_empty(), "{:#?}", mock.sqls());
}

/// The text cells of a SQLite row as the mock sends them.
fn text_cells(r: &ont_sql::rusqlite::Row<'_>, n: usize) -> Vec<Option<String>> {
    (0..n)
        .map(
            |i| match r.get::<_, ont_sql::rusqlite::types::Value>(i).unwrap() {
                ont_sql::rusqlite::types::Value::Integer(n) => Some(n.to_string()),
                ont_sql::rusqlite::types::Value::Text(t) => Some(t),
                _ => None,
            },
        )
        .collect()
}

// spec: specs/ont/store-pg.md#R32
#[test]
fn bench_reads_compares_both_stores_and_writes_nothing() {
    let bin = env!("CARGO_BIN_EXE_ont-pg-corpus");
    let usage = std::process::Command::new(bin).output().unwrap();
    assert!(String::from_utf8_lossy(&usage.stderr).contains("bench-reads --sqlite-dir"));

    let temp = Temp::new();
    let store_dir = temp.0.join("store");
    std::fs::create_dir(&store_dir).unwrap();
    // The PostgreSQL side answers the head and history row the SQLite file
    // holds.
    let (head, history) = {
        let store = scratch_store(&store_dir);
        let snapshot = store.snapshot(DOMAIN).unwrap();
        let lite = snapshot.connection();
        let mut head = lite
            .query_row(
                "SELECT fields,revision,sequence,scope,retracted FROM heads WHERE type='publication' AND key='item-1'",
                [],
                |r| Ok(text_cells(r, 5)),
            )
            .unwrap();
        head[4] = Some(
            if head[4].as_deref() == Some("1") {
                "t"
            } else {
                "f"
            }
            .to_string(),
        );
        let history = lite
            .query_row(
                "SELECT h.sequence,h.type,h.key,h.revision,h.source_revision,h.observed_at,h.fresh_until,h.change,h.supersedes,h.coverage,h.fields,h.lineage,h.ingested_at,h.schema_version,s.sha256 FROM history h LEFT JOIN schema_installs s ON s.version=h.schema_version ORDER BY h.sequence DESC LIMIT 1",
                [],
                |r| Ok(text_cells(r, 15)),
            )
            .unwrap();
        (head, history)
    };
    let secrets = temp.0.join("secrets.json");
    // The postgres password alone suffices.
    std::fs::write(&secrets, json!({"postgres": PASSWORD}).to_string()).unwrap();
    let mock_of = |found: bool| {
        let (head, history) = (head.clone(), history.clone());
        corpus_mock(move |sql, params| {
            let head_columns = [
                ("fields", OID_TEXT),
                ("revision", OID_TEXT),
                ("sequence", OID_INT8),
                ("scope", OID_TEXT),
                ("retracted", OID_BOOL),
            ];
            if sql.starts_with("SELECT fields::text,revision,sequence,scope,retracted") {
                let cells = if found { vec![head.clone()] } else { vec![] };
                return Reply::Rows(head_columns.to_vec(), cells);
            }
            if sql.starts_with("SELECT h.sequence") {
                return Reply::Rows(HISTORY_COLUMNS.to_vec(), vec![history.clone()]);
            }
            if sql.starts_with("SELECT k.i,") {
                let mut columns = vec![("i", OID_INT8)];
                columns.extend(head_columns);
                columns.extend(HISTORY_COLUMNS);
                let n = params[1].as_deref().unwrap_or("{}").split(',').count();
                let cells = (1..=n)
                    .filter(|_| found)
                    .map(|i| {
                        let mut row = vec![Some(i.to_string())];
                        row.extend(head.clone());
                        row.extend(history.clone());
                        row
                    })
                    .collect();
                return Reply::Rows(columns, cells);
            }
            Reply::Done("OK")
        })
    };
    let run = |port: u16| {
        std::process::Command::new(bin)
            .args(["bench-reads", "--sqlite-dir"])
            .arg(&store_dir)
            .arg("--secrets-json")
            .arg(&secrets)
            .args(["--port", &port.to_string(), "--runs", "3"])
            .output()
            .unwrap()
    };
    for found in [true, false] {
        let mock = mock_of(found);
        let out = run(mock.port);
        let (stdout, stderr) = (
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        );
        assert_eq!(
            out.status.code(),
            Some(if found { 0 } else { 1 }),
            "{stderr}"
        );
        let summary: Value = serde_json::from_str(stdout.trim()).unwrap();
        assert_eq!(summary["domain"], "corpus");
        assert_eq!(summary["keys"], 1);
        assert_eq!(summary["equal"], found);
        for side in ["sqlite", "pg"] {
            for time in ["loop_ms", "batch_ms"] {
                assert!(summary[side][time].is_number(), "{summary}");
            }
        }
        assert!(summary.get("load_1m").is_some());
        if !found {
            assert!(stderr.contains("publication item-1 differ"), "{stderr}");
        }
        // Each run is one head and one head_row a key in the loop and one
        // batched query; nothing is written.
        let sqls = mock.sqls();
        let count = |prefix: &str| sqls.iter().filter(|s| s.starts_with(prefix)).count();
        assert_eq!(count("SELECT k.i,"), 3, "{sqls:#?}");
        assert_eq!(count("SELECT fields::text,revision"), 3, "{sqls:#?}");
        assert_eq!(count("SELECT h.sequence"), if found { 3 } else { 0 });
        for word in [
            "CREATE",
            "TRUNCATE",
            "INSERT",
            "COPY",
            "ALTER",
            "DROP",
            "GRANT",
            "ANALYZE",
            "SELECT setval",
        ] {
            assert!(sqls.iter().all(|s| !s.contains(word)), "{word}: {sqls:#?}");
        }
        assert!(sqls.iter().any(|s| s.contains("READ ONLY")), "{sqls:#?}");
        for text in [stdout, stderr] {
            assert!(!text.contains(PASSWORD));
        }
    }
    // A secrets file without the postgres password is a usage failure.
    std::fs::write(&secrets, json!({"corpus_reader": PASSWORD}).to_string()).unwrap();
    let out = run(1);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2));
    assert!(err.contains("no password of postgres"), "{err}");
    assert!(!err.contains(PASSWORD));
}

// spec: specs/ont/store-pg.md#R29
#[test]
fn refuses_backup_and_plans() {
    let mock = corpus_mock(|_, _| Reply::Done("OK"));
    let mut store = PgStore::open(mock.config()).unwrap();
    assert!(store.immutable_domains().is_empty());
    let target = Path::new("/nonexistent/backup.sqlite");
    assert_eq!(
        store.backup_to(DOMAIN, target).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        store.backup_to("work", target).unwrap_err().code,
        "unknown_domain"
    );
    assert_eq!(
        store.plan_schema(&work_bytes()).unwrap_err().code,
        "unknown_domain"
    );
    assert_eq!(
        store
            .install_planned(&work_bytes(), &Install::default())
            .unwrap_err()
            .code,
        "unknown_domain"
    );
}

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ont-pg-store-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A scratch SQLite store of the corpus schema with one publication and
/// its applied action.
fn scratch_store(dir: &Path) -> ont_sql::Store {
    let mut store = ont_sql::Store::open(dir).unwrap();
    store
        .install_schema(
            &corpus_bytes(),
            &Install {
                installed_at: 1,
                ..Install::default()
            },
        )
        .unwrap();
    store
        .write(DOMAIN, |w| {
            let seq = w.append(&publication(Change::Initial))?;
            w.log_action(&ActionRow {
                action_id: Some("act-1".into()),
                action_type: "index_publication".into(),
                actor: json!({"principal": "test"}),
                submitted_at: 40,
                parameters: json!({}),
                basis: json!({}),
                edits: vec![seq],
                outcome: "applied".into(),
                code: None,
                failed: None,
                request_id: None,
                elapsed_ms: None,
                functions: vec![],
            })
        })
        .unwrap();
    store
}

// spec: specs/ont/store-pg.md#R30
#[test]
fn copies_the_six_tables_and_reconciles_both_sides() {
    let temp = Temp::new();
    let store = scratch_store(&temp.0);
    let snapshot = store.snapshot(DOMAIN).unwrap();
    let lite = snapshot.connection();
    // The PostgreSQL side answers what the SQLite file holds, its JSON
    // spaced as jsonb prints it.
    let spaced = |t: String| {
        serde_json::to_string_pretty(&serde_json::from_str::<Value>(&t).unwrap()).unwrap()
    };
    let heads: Vec<Vec<Option<String>>> = {
        let mut stmt = lite
            .prepare("SELECT type,key,fields,revision,sequence,scope,retracted FROM heads ORDER BY type,key")
            .unwrap();
        stmt.query_map([], |r| {
            Ok(vec![
                Some(r.get::<_, String>(0)?),
                Some(r.get::<_, String>(1)?),
                Some(spaced(r.get::<_, String>(2)?)),
                Some(r.get::<_, String>(3)?),
                Some(r.get::<_, i64>(4)?.to_string()),
                Some(r.get::<_, String>(5)?),
                Some(if r.get::<_, i64>(6)? == 1 { "t" } else { "f" }.to_string()),
            ])
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    let history: Vec<Vec<Option<String>>> = {
        let mut stmt = lite
            .prepare("SELECT sequence,type,key,revision,source_revision,observed_at,fresh_until,change,supersedes,coverage,fields,lineage,ingested_at,schema_version FROM history ORDER BY sequence")
            .unwrap();
        stmt.query_map([], |r| {
            (0..14)
                .map(|i| {
                    let v: Option<ont_sql::rusqlite::types::Value> = r.get(i).ok();
                    Ok(match v {
                        Some(ont_sql::rusqlite::types::Value::Integer(n)) => Some(n.to_string()),
                        Some(ont_sql::rusqlite::types::Value::Text(t)) if i == 10 => {
                            Some(spaced(t))
                        }
                        Some(ont_sql::rusqlite::types::Value::Text(t)) => Some(t),
                        _ => None,
                    })
                })
                .collect()
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    };
    let counts = BTreeMap::from([
        ("schema_installs", "1"),
        ("history", "1"),
        ("heads", "1"),
        ("action_log", "1"),
        ("action_edits", "1"),
        ("fn_calls", "0"),
    ]);
    let maxima: BTreeMap<String, String> = [
        ("history", "sequence"),
        ("action_log", "seq"),
        ("fn_calls", "seq"),
    ]
    .iter()
    .map(|(t, c)| {
        let n: i64 = lite
            .query_row(&format!("SELECT coalesce(max({c}), 0) FROM {t}"), [], |r| {
                r.get(0)
            })
            .unwrap();
        (
            format!("SELECT coalesce(max({c}), 0) FROM \"corpus\".{t}"),
            n.to_string(),
        )
    })
    .collect();
    let mock = Mock::new(move |sql, _| {
        if let Some(t) = sql.strip_prefix("SELECT count(*) FROM \"corpus\".") {
            return one("count", OID_INT8, counts[t]);
        }
        if let Some(n) = maxima.get(sql) {
            return one("max", OID_INT8, n);
        }
        if sql.starts_with("SELECT type,key,fields::text") {
            return Reply::Rows(vec![("c", OID_TEXT); 7], heads.clone());
        }
        if sql.starts_with("SELECT sequence,type,key") {
            return Reply::Rows(vec![("c", OID_TEXT); 14], history.clone());
        }
        Reply::Done("OK")
    });
    let schema = corpus();
    let mut conn = PgConn::connect_checked(
        &mock.wire(),
        PgConnectionScope::Domain {
            domain: "corpus",
            pg_schema: "corpus",
            schema: Some(&schema),
        },
    )
    .unwrap();
    assert_eq!(
        mock.all_sqls(),
        ["SET search_path = ''", "SELECT current_database()"]
    );
    let copied = copy_domain(&mut conn, lite, &schema, "corpus", Some("corpus_reader")).unwrap();
    assert_eq!(
        copied,
        BTreeMap::from([
            ("action_edits".to_string(), 1),
            ("action_log".to_string(), 1),
            ("fn_calls".to_string(), 0),
            ("heads".to_string(), 1),
            ("history".to_string(), 1),
            ("schema_installs".to_string(), 1),
        ])
    );
    let sqls = mock.sqls();
    let ddl = install_ddl(&schema, "corpus", "corpus", Some("corpus_reader")).unwrap();
    assert_eq!(sqls[0], "BEGIN ISOLATION LEVEL READ COMMITTED");
    assert_eq!(&sqls[2..2 + ddl.len()], &ddl[..]);
    assert_eq!(
        sqls[2 + ddl.len()],
        "TRUNCATE \"corpus\".schema_installs, \"corpus\".history, \"corpus\".heads, \"corpus\".action_log, \"corpus\".action_edits, \"corpus\".fn_calls"
    );
    assert!(
        sqls.iter()
            .all(|s| !s.contains("public.") && !s.contains("\"public\""))
    );
    let inserts: Vec<&String> = sqls.iter().filter(|s| s.starts_with("INSERT")).collect();
    assert_eq!(inserts.len(), 5, "{inserts:?}");
    assert!(inserts[0].starts_with("INSERT INTO \"corpus\".schema_installs(version,sha256,bytes,"));
    assert!(inserts[1].starts_with("INSERT INTO \"corpus\".history(sequence,type,"));
    assert!(inserts[2].starts_with("INSERT INTO \"corpus\".heads(type,key,fields,revision,sequence,scope,retracted) VALUES ($1,$2,$3,$4,$5,$6,$7)"));
    let installs = mock.find("INSERT INTO \"corpus\".schema_installs");
    assert_eq!(installs.params[2], Some(hex(&corpus_bytes())));
    let head = mock.find("INSERT INTO \"corpus\".heads");
    assert_eq!(head.params[6].as_deref(), Some("f"));
    assert_eq!(head.params[1].as_deref(), Some("item-1"));
    assert_eq!(
        sqls.iter()
            .filter(|s| s.starts_with("SELECT setval(pg_get_serial_sequence($1, $2)"))
            .count(),
        3
    );
    let commit = sqls.iter().position(|s| s == "COMMIT").unwrap();
    assert!(sqls[commit + 1].starts_with("ANALYZE \"corpus\".schema_installs, "));

    let lite_sums = reconcile_sqlite(lite).unwrap();
    assert_eq!(lite_sums.tables["heads"], 1);
    assert_eq!(lite_sums.sequences["history.sequence"], 1);
    assert_eq!(lite_sums.sequences["fn_calls.seq"], 0);
    assert_eq!(lite_sums.heads["publication"].0, 1);
    let pg_sums = reconcile_pg(&mut conn, "corpus").unwrap();
    assert_eq!(pg_sums, lite_sums);
}

// spec: specs/ont/store-pg.md#R30
#[test]
fn the_command_keeps_passwords_out_of_its_output() {
    let bin = env!("CARGO_BIN_EXE_ont-pg-corpus");
    let usage = std::process::Command::new(bin).output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&usage.stderr).contains("sync-and-bench --sqlite-dir"));

    let temp = Temp::new();
    let store_dir = temp.0.join("store");
    std::fs::create_dir(&store_dir).unwrap();
    drop(scratch_store(&store_dir));
    let secrets = temp.0.join("secrets.json");
    std::fs::write(&secrets, json!({"postgres": PASSWORD}).to_string()).unwrap();
    let run = |port: &str| {
        std::process::Command::new(bin)
            .args(["sync-and-bench", "--sqlite-dir"])
            .arg(&store_dir)
            .arg("--secrets-json")
            .arg(&secrets)
            .args(["--port", port, "--runs", "1"])
            .output()
            .unwrap()
    };
    let out = run("1");
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2));
    assert!(err.contains("no password of corpus_reader"), "{err}");
    std::fs::write(
        &secrets,
        json!({"postgres": PASSWORD, "corpus_reader": PASSWORD}).to_string(),
    )
    .unwrap();
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port().to_string();
    drop(closed);
    let out = run(&port);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2));
    assert!(err.contains("cannot connect to PostgreSQL"), "{err}");
    for text in [err, String::from_utf8_lossy(&out.stdout).to_string()] {
        assert!(!text.contains(PASSWORD));
    }
}

fn work_bytes() -> Vec<u8> {
    repo_bytes("work.schema.json")
}
fn work_scope() -> Scope {
    Scope::Domain {
        namespace: Schema::parse(&work_bytes()).unwrap().namespace,
        domain: "work".into(),
        keys: BTreeMap::new(),
    }
}
/// One `host` of the domain work.
fn host() -> Edit {
    let v = |x: Value| Knowledge::Value(x);
    Edit {
        object_type: "host".into(),
        key: "n1".into(),
        scope: work_scope(),
        observation: Observation {
            revision: "r1".into(),
            source_revision: "src-r1".into(),
            observed_at: 10,
            fresh_until: 20,
            change: Change::Initial,
            supersedes: None,
            coverage: Coverage::Complete,
            fields: BTreeMap::from([
                ("node".to_string(), v(json!("n1"))),
                ("machine".to_string(), v(json!("m1"))),
                ("declared_at".to_string(), v(json!("2026-01-01T00:00:00Z"))),
            ]),
            lineage: Lineage {
                artifact_sha256: "a".repeat(64),
                pointer: "/0".into(),
            },
        },
        ingested_at: 30,
    }
}
fn action(edits: Vec<i64>) -> ActionRow {
    ActionRow {
        action_id: Some("act-1".into()),
        action_type: "declare_host".into(),
        actor: json!({"principal": "test"}),
        submitted_at: 40,
        parameters: json!({}),
        basis: json!({}),
        edits,
        outcome: "applied".into(),
        code: None,
        failed: None,
        request_id: None,
        elapsed_ms: None,
        functions: vec![],
    }
}
fn domain(name: &str, reader_role: Option<&str>) -> PgDomain {
    PgDomain {
        name: name.into(),
        pg_schema: name.into(),
        reader_role: reader_role.map(str::to_string),
    }
}
/// corpus in `"corpus"` with its reader, work in `"work"` with none.
fn two_domains(wire: PgConfig) -> PgStoreConfig {
    PgStoreConfig::with_domains(
        wire,
        vec![domain("work", None), domain(DOMAIN, Some("corpus_reader"))],
    )
    .unwrap()
}
/// A server whose `"corpus"` holds the corpus schema and `"work"` the work
/// schema as their latest installs; a write in either answers as
/// `write_rule`, and a head read answers one row of the scope in `head`,
/// if any.
fn two_domain_mock(head: Arc<Mutex<Option<String>>>) -> Mock {
    let (corpus, work) = (corpus_bytes(), work_bytes());
    let (corpus_sha, work_sha) = (sha256_hex(&corpus), sha256_hex(&work));
    Mock::new(move |sql, _| {
        let (s, bytes, sha, object_type, key) = if sql.contains("\"work\".") {
            ("work", &work, &work_sha, "host", "n1")
        } else {
            ("corpus", &corpus, &corpus_sha, "publication", "item-1")
        };
        if let Some(reply) = install_row(sql, bytes, sha) {
            return reply;
        }
        if sql.starts_with("SELECT fields::text,revision,sequence,scope,retracted")
            && let Some(scope) = head.lock().unwrap().clone()
        {
            return rows(
                &[
                    ("fields", OID_TEXT),
                    ("revision", OID_TEXT),
                    ("sequence", OID_INT8),
                    ("scope", OID_TEXT),
                    ("retracted", OID_BOOL),
                ],
                &[&[Some("{}"), Some("r1"), Some("7"), Some(&scope), Some("f")]],
            );
        }
        write_rule(s, object_type, key, sql)
    })
}

// spec: specs/ont/store-pg.md#R21
// spec: specs/ont/store-pg.md#R33
#[test]
fn with_domains_refuses_names_that_are_not_schema_names_or_repeat() {
    let mock = corpus_mock(|_, _| Reply::Done("OK"));
    let config = two_domains(mock.wire());
    assert_eq!(
        config
            .domains
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["work", "corpus"]
    );
    assert_eq!(config.select_timeout_ms, 5000);
    assert_eq!(config.domain("work"), Some(&domain("work", None)));
    assert_eq!(config.domain("academy"), None);
    let corpus_reader = Some("corpus_reader");
    let refused = [
        vec![domain("Work", None)],
        vec![domain("work; DROP", None)],
        vec![domain("", None)],
        vec![PgDomain {
            pg_schema: "Work".into(),
            ..domain("work", None)
        }],
        vec![domain("work", Some("bad-role"))],
        vec![domain("work", Some("Reader"))],
        vec![domain("work", None), domain("work", None)],
        vec![
            domain(DOMAIN, corpus_reader),
            PgDomain {
                pg_schema: DOMAIN.into(),
                ..domain("work", None)
            },
        ],
    ];
    for domains in refused {
        let text = format!("{domains:?}");
        let err = PgStoreConfig::with_domains(mock.wire(), domains).unwrap_err();
        assert_eq!(err.code, "store_failure", "{text}");
    }
    // A configuration built field by field is checked again at open, before
    // any statement.
    let mut bad = mock.config();
    bad.domains.push(domain(DOMAIN, None));
    mock.clear();
    assert_eq!(PgStore::open(bad).unwrap_err().code, "store_failure");
    assert!(mock.sqls().is_empty(), "{:?}", mock.sqls());
    // Empty domain list is refused pre-socket (StoreDomains requires >= 1 domain).
    assert_eq!(
        PgStoreConfig::with_domains(mock.wire(), vec![])
            .unwrap_err()
            .code,
        "store_failure"
    );
    let empty_cfg = PgStoreConfig {
        wire: mock.wire(),
        domains: vec![],
        select_timeout_ms: 5000,
    };
    mock.clear();
    assert_eq!(PgStore::open(empty_cfg).unwrap_err().code, "store_failure");
    assert!(mock.all_sqls().is_empty(), "{:?}", mock.all_sqls());
}

// spec: specs/ont/store-pg.md#R22
// spec: specs/ont/store-pg.md#R23
// spec: specs/ont/store-pg.md#R27
// spec: specs/ont/store-pg.md#R28
// spec: specs/ont/store-pg.md#R33
#[test]
fn second_domain_writes_and_reads() {
    let head = Arc::new(Mutex::new(None));
    let mock = two_domain_mock(Arc::clone(&head));
    let mut store = PgStore::open(two_domains(mock.wire())).unwrap();
    assert_eq!(store.domains(), [DOMAIN, "work"]);
    assert_eq!(
        mock.sqls(),
        [
            "SELECT version, sha256, bytes FROM \"corpus\".schema_installs ORDER BY version DESC LIMIT 1",
            "SELECT version, sha256, bytes FROM \"work\".schema_installs ORDER BY version DESC LIMIT 1",
        ]
    );
    let pin = store.schema_set().pin("work").unwrap();
    assert_eq!(pin.sha256, sha256_hex(&work_bytes()));
    assert_eq!(pin.version.to_string(), version_of(&work_bytes()));

    // A write of work locks and re-reads work only and writes its tables.
    mock.clear();
    let (seq, logged) = store
        .write("work", |w| {
            let seq = w.append(&host())?;
            Ok((seq, w.log_action(&action(vec![seq]))?))
        })
        .unwrap();
    assert_eq!((seq, logged), (7, 3));
    let sqls = mock.sqls();
    assert_eq!(
        sqls[..4],
        [
            "BEGIN ISOLATION LEVEL READ COMMITTED",
            "SET LOCAL lock_timeout = 10000",
            "LOCK TABLE \"work\".schema_installs IN SHARE ROW EXCLUSIVE MODE",
            "SELECT version, sha256, NULL FROM \"work\".schema_installs ORDER BY version DESC LIMIT 1",
        ]
    );
    assert_eq!(sqls.last().unwrap(), "COMMIT");
    assert!(sqls.iter().all(|s| !s.contains("\"corpus\"")), "{sqls:#?}");
    let history = mock.find("INSERT INTO \"work\".history");
    assert_eq!(history.params[0].as_deref(), Some("host"));
    assert_eq!(history.params[1].as_deref(), Some("n1"));
    let written = mock.find("INSERT INTO \"work\".heads");
    let written_scope: Scope = serde_json::from_str(written.params[5].as_deref().unwrap()).unwrap();
    assert_eq!(written_scope, work_scope());
    let log = mock.find("INSERT INTO \"work\".action_log");
    assert_eq!(log.params[2].as_deref(), Some("work"));
    assert_eq!(
        log.params[3].as_deref(),
        Some(version_of(&work_bytes()).as_str())
    );
    // An edit of corpus is not an edit of work.
    mock.clear();
    let refused = store.write("work", |w| w.append(&publication(Change::Initial)));
    assert!(refused.is_err());
    assert_eq!(mock.sqls().last().unwrap(), "ROLLBACK");
    // trial and write_domain take work too; corpus still answers as before.
    mock.clear();
    assert_eq!(store.trial("work", |w| w.append(&host())).unwrap(), 7);
    assert!(
        mock.sqls()
            .iter()
            .any(|s| s == "SET LOCAL lock_timeout = 10000"),
        "{:?}",
        mock.sqls()
    );
    assert!(
        mock.sqls()
            .iter()
            .any(|s| s == "LOCK TABLE \"work\".schema_installs IN SHARE ROW EXCLUSIVE MODE"),
        "{:?}",
        mock.sqls()
    );
    assert!(mock.sqls().iter().any(|s| s.contains("\"work\".history")));
    mock.clear();
    store.write_domain("work", |w| w.append(&host())).unwrap();
    assert!(
        mock.sqls()
            .iter()
            .any(|s| s == "SET LOCAL lock_timeout = 250"),
        "{:?}",
        mock.sqls()
    );
    assert!(
        mock.sqls()
            .iter()
            .any(|s| s == "LOCK TABLE \"work\".schema_installs IN SHARE ROW EXCLUSIVE MODE"),
        "{:?}",
        mock.sqls()
    );
    assert!(mock.sqls().iter().any(|s| s.contains("\"work\".history")));
    mock.clear();
    store
        .write(DOMAIN, |w| w.append(&publication(Change::Initial)))
        .unwrap();
    assert!(
        mock.sqls()
            .iter()
            .any(|s| s == "SET LOCAL lock_timeout = 10000"),
        "{:?}",
        mock.sqls()
    );
    assert!(mock.sqls().iter().any(|s| s.contains("\"corpus\".history")));

    // A snapshot of work reads work's tables and decodes work's scopes.
    *head.lock().unwrap() = Some(serde_json::to_string(&work_scope()).unwrap());
    mock.clear();
    let snapshot = store.snapshot("work").unwrap();
    assert_eq!(
        mock.sqls(),
        [
            "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
            "SELECT version, sha256, NULL FROM \"work\".schema_installs ORDER BY version DESC LIMIT 1"
        ]
    );
    let got = snapshot.head("host", "n1").unwrap().unwrap();
    assert_eq!(got.scope, work_scope());
    assert_eq!(got.sequence, 7);
    assert!(
        mock.find("SELECT fields::text,revision,sequence,scope,retracted")
            .sql
            .contains("FROM \"work\".heads")
    );
    // A row whose scope names another domain is not work's.
    *head.lock().unwrap() = Some(serde_json::to_string(&scope()).unwrap());
    assert_eq!(
        snapshot.head("host", "n1").unwrap_err().code,
        "store_failure"
    );
    drop(snapshot);
    assert_eq!(mock.sqls().last().unwrap(), "ROLLBACK");
}

// spec: specs/ont/store-pg.md#R34
#[test]
fn snapshot_of_other_domain() {
    let head = Arc::new(Mutex::new(Some(
        serde_json::to_string(&work_scope()).unwrap(),
    )));
    let mock = two_domain_mock(head);
    let mut store = PgStore::open(two_domains(mock.wire())).unwrap();
    mock.clear();
    store
        .write(DOMAIN, |w| {
            assert_eq!(w.snapshot_of(DOMAIN).unwrap_err().code, "unknown_domain");
            assert_eq!(w.snapshot_of("academy").unwrap_err().code, "unknown_domain");
            let other = w.snapshot_of("work")?;
            let got = other.head("host", "n1")?.unwrap();
            assert_eq!(got.scope, work_scope());
            Ok(())
        })
        .unwrap();
    let sqls = mock.sqls();
    let at = |s: &str| {
        sqls.iter()
            .position(|x| x == s)
            .unwrap_or_else(|| panic!("{s}: {sqls:#?}"))
    };
    let begin = at("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY");
    assert_eq!(
        sqls[begin + 1],
        "SELECT version, sha256, NULL FROM \"work\".schema_installs ORDER BY version DESC LIMIT 1"
    );
    assert!(sqls[begin + 2].contains("FROM \"work\".heads"), "{sqls:#?}");
    assert!(at("ROLLBACK") > begin);
    assert_eq!(sqls.last().unwrap(), "COMMIT");
    // The write's own domain stays locked and re-read alone.
    assert!(sqls.iter().all(|s| !s.starts_with("LOCK TABLE \"work\"")));

    // From a write of work, corpus is the other domain.
    mock.clear();
    store
        .write("work", |w| {
            assert_eq!(w.snapshot_of("work").unwrap_err().code, "unknown_domain");
            let corpus = w.snapshot_of(DOMAIN)?;
            // Scopes decode against the domain read: a row of corpus's heads
            // whose scope is work's is not corpus's.
            assert_eq!(
                corpus.head("publication", "item-1").unwrap_err().code,
                "store_failure"
            );
            Ok(())
        })
        .unwrap();
    let sqls = mock.sqls();
    assert!(sqls.iter().any(|s| s
        == "SELECT version, sha256, NULL FROM \"corpus\".schema_installs ORDER BY version DESC LIMIT 1"));
    assert!(
        sqls.iter().any(|s| s.contains("FROM \"corpus\".heads")),
        "{sqls:#?}"
    );
}

// spec: specs/ont/store-pg.md#R23
// spec: specs/ont/store-pg.md#R24
// spec: specs/ont/store-pg.md#R29
// spec: specs/ont/store-pg.md#R34
#[test]
fn unconfigured_domain_is_unknown_domain() {
    // Only corpus configured: work is unknown before any statement, though
    // the server holds it.
    let mock = two_domain_mock(Arc::new(Mutex::new(None)));
    let mut store = PgStore::open(mock.config()).unwrap();
    assert_eq!(store.domains(), [DOMAIN]);
    assert!(mock.sqls().iter().all(|s| !s.contains("\"work\"")));
    mock.clear();
    let install = Install {
        installed_at: 42,
        ..Install::default()
    };
    assert_eq!(store.snapshot("work").unwrap_err().code, "unknown_domain");
    assert_eq!(
        store.write("work", |_| Ok(())).unwrap_err().code,
        "unknown_domain"
    );
    assert_eq!(
        store.write_domain("work", |_| Ok(())).unwrap_err().code,
        "unknown_domain"
    );
    assert_eq!(
        store.trial("work", |_| Ok(())).unwrap_err().code,
        "unknown_domain"
    );
    assert_eq!(
        store
            .backup_to("work", Path::new("/nonexistent"))
            .unwrap_err()
            .code,
        "unknown_domain"
    );
    assert_eq!(
        store
            .install_schema(&work_bytes(), &install)
            .unwrap_err()
            .code,
        "unknown_domain"
    );
    assert!(mock.sqls().is_empty(), "{:?}", mock.sqls());
    store
        .write(DOMAIN, |w| {
            assert_eq!(w.snapshot_of("work").unwrap_err().code, "unknown_domain");
            Ok(())
        })
        .unwrap();
    assert!(mock.sqls().iter().all(|s| !s.contains("\"work\"")));

    // work configured but not installed: open passes it over; it is
    // unknown until installed, and its install grants no reader anything.
    let installed: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    let latest = Arc::clone(&installed);
    let (bytes, sha) = (corpus_bytes(), sha256_hex(&corpus_bytes()));
    let half = Mock::new(move |sql, _| {
        if sql.contains("\"work\".schema_installs") {
            let cols = [("version", OID_INT8), ("sha256", OID_TEXT), ("bytes", 17)];
            if sql.starts_with("SELECT version, sha256, bytes") {
                return Reply::Error("42P01");
            }
            if sql.starts_with("SELECT version, sha256, NULL") {
                return match latest.lock().unwrap().clone() {
                    None => rows(&cols, &[]),
                    Some((v, s)) => rows(&cols, &[&[Some(&v), Some(&s), None]]),
                };
            }
        }
        install_row(sql, &bytes, &sha).unwrap_or(Reply::Done("OK"))
    });
    let mut store = PgStore::open(two_domains(half.wire())).unwrap();
    assert_eq!(store.domains(), [DOMAIN]);
    half.clear();
    assert_eq!(store.snapshot("work").unwrap_err().code, "unknown_domain");
    assert_eq!(
        store.write("work", |_| Ok(())).unwrap_err().code,
        "unknown_domain"
    );
    assert!(half.sqls().is_empty(), "{:?}", half.sqls());
    store
        .write(DOMAIN, |w| {
            assert_eq!(w.snapshot_of("work").unwrap_err().code, "unknown_domain");
            Ok(())
        })
        .unwrap();
    half.clear();
    let work = work_bytes();
    let pin = store.install_schema(&work, &install).unwrap();
    assert_eq!(pin.sha256, sha256_hex(&work));
    assert_eq!(store.domains(), [DOMAIN, "work"]);
    let ddl = install_ddl(&Schema::parse(&work).unwrap(), "corpus", "work", None).unwrap();
    let sqls = half.sqls();
    let ddl_start = sqls
        .iter()
        .position(|s| s == &ddl[0])
        .expect("ddl[0] must be executed");
    assert!(
        sqls[2..ddl_start]
            .iter()
            .any(|s| s.contains("pg_try_advisory_xact_lock")),
        "MF3-2 advisory lock must run before DDL: {sqls:?}"
    );
    assert_eq!(&sqls[ddl_start..ddl_start + ddl.len()], &ddl[..]);
    assert!(sqls.iter().all(|s| !s.starts_with("GRANT")), "{sqls:#?}");
    assert!(sqls.iter().all(|s| !s.contains("corpus_reader")));
    assert!(
        sqls.iter()
            .all(|s| !s.contains("public.") && !s.contains("\"public\""))
    );
    assert_eq!(
        sqls[ddl_start + ddl.len()],
        "LOCK TABLE \"work\".schema_installs IN EXCLUSIVE MODE"
    );
    half.find("INSERT INTO \"work\".schema_installs");
    assert_eq!(sqls.last().unwrap(), "COMMIT");
    *installed.lock().unwrap() = Some((pin.version.to_string(), pin.sha256.clone()));
    half.clear();
    drop(store.snapshot("work").unwrap());
    assert_eq!(
        half.sqls()[1],
        "SELECT version, sha256, NULL FROM \"work\".schema_installs ORDER BY version DESC LIMIT 1"
    );
}

// spec: specs/ont/store-pg.md#R30
// spec: specs/ont/store-pg.md#R32
#[test]
fn the_command_takes_a_domain() {
    let bin = env!("CARGO_BIN_EXE_ont-pg-corpus");
    let usage = std::process::Command::new(bin).output().unwrap();
    let text = String::from_utf8_lossy(&usage.stderr).to_string();
    assert_eq!(
        text.matches("[--domain corpus] [--schema <domain>]")
            .count(),
        2,
        "{text}"
    );

    let temp = Temp::new();
    let store_dir = temp.0.join("store");
    std::fs::create_dir(&store_dir).unwrap();
    drop(scratch_store(&store_dir));
    // Only the password of postgres: a domain without a reader asks for no
    // other.
    let secrets = temp.0.join("secrets.json");
    std::fs::write(&secrets, json!({"postgres": PASSWORD}).to_string()).unwrap();
    let run = |verb: &str, domain: &[&str]| {
        std::process::Command::new(bin)
            .args([verb, "--sqlite-dir"])
            .arg(&store_dir)
            .arg("--secrets-json")
            .arg(&secrets)
            .args(domain)
            .args(["--port", "1", "--runs", "1"])
            .output()
            .unwrap()
    };
    for verb in ["sync-and-bench", "bench-reads"] {
        for bad in ["Work", "work;", ""] {
            let out = run(verb, &["--domain", bad]);
            let err = String::from_utf8_lossy(&out.stderr).to_string();
            assert_eq!(out.status.code(), Some(2), "{err}");
            assert!(err.contains("--domain is not a domain name"), "{err}");
        }
        // The SQLite side of work is <sqlite-dir>/work.sqlite, absent here.
        let out = run(verb, &["--domain", "work"]);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(err.contains("the SQLite store has no domain work"), "{err}");
        assert!(!err.contains("corpus_reader"), "{err}");
        let out = run(verb, &["--domain", "work", "--schema", "Bad"]);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(err.contains("--schema is not a schema name"), "{err}");
        for text in [err, String::from_utf8_lossy(&out.stdout).to_string()] {
            assert!(!text.contains(PASSWORD));
        }
    }
    assert!(!store_dir.join("work.sqlite").exists());
}

/// The rows of each of the six tables of a SQLite file as the PostgreSQL
/// side prints them: integers in decimal, `bool` as `t` or `f`, `bytea` in
/// hex, `jsonb` spaced, text as itself.
fn pg_tables(lite: &ont_sql::rusqlite::Connection) -> BTreeMap<String, Vec<Vec<Option<String>>>> {
    use ont_sql::rusqlite::types::Value as V;
    let spaced =
        |t: &str| serde_json::to_string_pretty(&serde_json::from_str::<Value>(t).unwrap()).unwrap();
    TABLES
        .iter()
        .map(|table| {
            let names: Vec<&str> = table.columns.iter().map(|(n, _)| *n).collect();
            let mut stmt = lite
                .prepare(&format!(
                    "SELECT {} FROM {} ORDER BY {}",
                    names.join(","),
                    table.name,
                    table.order
                ))
                .unwrap();
            let data = stmt
                .query_map([], |r| {
                    Ok(table
                        .columns
                        .iter()
                        .enumerate()
                        .map(|(i, (_, kind))| match (kind, r.get::<_, V>(i).unwrap()) {
                            (_, V::Null) => None,
                            (Kind::Bool, V::Integer(n)) => {
                                Some(if n == 1 { "t" } else { "f" }.to_string())
                            }
                            (_, V::Integer(n)) => Some(n.to_string()),
                            (Kind::Json, V::Text(t)) => Some(spaced(&t)),
                            (Kind::Bytes, V::Text(t)) => Some(hex(t.as_bytes())),
                            (_, V::Text(t)) => Some(t),
                            (_, V::Blob(b)) => Some(hex(&b)),
                            (_, V::Real(_)) => panic!("no real column"),
                        })
                        .collect::<Vec<_>>())
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (table.name.to_string(), data)
        })
        .collect()
}

/// A mock of the PostgreSQL schema `corpus` holding `data`: the cursor of
/// the export answers the rows of the table it was declared on, the
/// reconciliation the counts, highest keys, heads and history of `data`;
/// a `FETCH` is `fetch_error` when one is given.
fn export_mock(
    data: BTreeMap<String, Vec<Vec<Option<String>>>>,
    fetch_error: Option<&'static str>,
) -> Mock {
    let cursor: Mutex<Option<String>> = Mutex::new(None);
    Mock::new(move |sql, _| {
        let column = |table: &str, name: &str| {
            let t = TABLES.iter().find(|t| t.name == table).unwrap();
            t.columns.iter().position(|(n, _)| *n == name).unwrap()
        };
        if let Some(rest) = sql.strip_prefix("DECLARE ont_export NO SCROLL CURSOR FOR SELECT ") {
            let table = rest
                .split(" FROM \"corpus\".")
                .nth(1)
                .and_then(|r| r.split(' ').next())
                .unwrap()
                .to_string();
            *cursor.lock().unwrap() = Some(table);
            return Reply::Done("DECLARE CURSOR");
        }
        if sql == "FETCH 5000 FROM ont_export" {
            if let Some(code) = fetch_error {
                return Reply::Error(code);
            }
            let table = cursor.lock().unwrap().clone().unwrap();
            let width = TABLES
                .iter()
                .find(|t| t.name == table)
                .unwrap()
                .columns
                .len();
            return Reply::Rows(vec![("c", OID_TEXT); width], data[&table].clone());
        }
        if let Some(t) = sql.strip_prefix("SELECT count(*) FROM \"corpus\".") {
            return one("count", OID_INT8, &data[t].len().to_string());
        }
        if let Some(rest) = sql.strip_prefix("SELECT coalesce(max(") {
            let (c, t) = rest.split_once("), 0) FROM \"corpus\".").unwrap();
            let i = column(t, c);
            let n = data[t]
                .iter()
                .map(|r| r[i].as_deref().unwrap().parse::<i64>().unwrap())
                .max()
                .unwrap_or(0);
            return one("max", OID_INT8, &n.to_string());
        }
        if sql.starts_with("SELECT type,key,fields::text") {
            return Reply::Rows(vec![("c", OID_TEXT); 7], data["heads"].clone());
        }
        if sql.starts_with("SELECT sequence,type,key") {
            return Reply::Rows(vec![("c", OID_TEXT); 14], data["history"].clone());
        }
        Reply::Done("OK")
    })
}

/// A new SQLite file as `ont-pg-corpus export` opens it.
fn new_lite(path: &Path) -> ont_sql::rusqlite::Connection {
    std::fs::File::create_new(path).unwrap();
    let conn = ont_sql::rusqlite::Connection::open(path).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    conn
}

// spec: specs/ont/store-pg.md#R41
#[test]
fn export_is_one_repeatable_read_snapshot() {
    let temp = Temp::new();
    let source_dir = temp.0.join("store");
    std::fs::create_dir(&source_dir).unwrap();
    let store = scratch_store(&source_dir);
    let pin = store.schema_set().pin(DOMAIN).unwrap().clone();
    let snapshot = store.snapshot(DOMAIN).unwrap();
    let source = reconcile_sqlite(snapshot.connection()).unwrap();
    let data = pg_tables(snapshot.connection());
    drop(snapshot);
    drop(store);
    let mock = export_mock(data.clone(), None);

    // The library: one transaction, reads only, the reconciliation inside it.
    let out_dir = temp.0.join("export");
    std::fs::create_dir(&out_dir).unwrap();
    let path = out_dir.join("corpus.sqlite");
    let mut lite = new_lite(&path);
    let mut conn = PgConn::connect_checked(
        &mock.wire(),
        PgConnectionScope::Domain {
            domain: "corpus",
            pg_schema: "corpus",
            schema: None,
        },
    )
    .unwrap();
    let (written, pg_sums) = export_domain(&mut conn, "corpus", &mut lite).unwrap();
    drop(lite);
    assert_eq!(
        written,
        data.iter()
            .map(|(t, r)| (t.clone(), r.len() as u64))
            .collect::<BTreeMap<_, _>>()
    );
    let sqls = mock.sqls();
    assert_eq!(sqls[0], "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY");
    assert_eq!(sqls.last().map(String::as_str), Some("COMMIT"));
    assert_eq!(sqls.iter().filter(|s| *s == "COMMIT").count(), 1);
    assert!(
        sqls[1..sqls.len() - 1].iter().all(|s| s
            .starts_with("DECLARE ont_export NO SCROLL CURSOR FOR SELECT ")
            || s == "FETCH 5000 FROM ont_export"
            || s == "CLOSE ont_export"
            || s.starts_with("SELECT ")),
        "{sqls:#?}"
    );
    for word in [
        "INSERT", "TRUNCATE", "CREATE", "COPY", "ANALYZE", "DELETE", "UPDATE",
    ] {
        assert!(sqls.iter().all(|s| !s.contains(word)), "{word}: {sqls:#?}");
    }
    let declared: Vec<&String> = sqls.iter().filter(|s| s.starts_with("DECLARE")).collect();
    assert_eq!(declared.len(), 6);
    assert!(declared[1].contains("fields::text"), "{}", declared[1]);
    assert!(declared[1].ends_with("FROM \"corpus\".history ORDER BY sequence"));
    // The counts and digests are read before the COMMIT, in the snapshot.
    let last_count = sqls
        .iter()
        .rposition(|s| s.starts_with("SELECT sequence,type,key"))
        .unwrap();
    assert!(last_count < sqls.len() - 1);
    assert_eq!(pg_sums, source);

    // The file is a domain file ont_sql opens, holding what the source holds.
    ont_sql::verify_copy(&path, &pin).unwrap();
    let opened = ont_sql::Store::open_read_only(&out_dir).unwrap();
    assert_eq!(opened.schema_set().pin(DOMAIN), Some(&pin));
    let copy = opened.snapshot(DOMAIN).unwrap();
    assert_eq!(reconcile_sqlite(copy.connection()).unwrap(), source);
    // And it answers the functions of kind sql: the views and expression indexes of the installed
    // schema are there, statement by statement as an install makes them.
    let made = |c: &ont_sql::rusqlite::Connection| {
        c.prepare("SELECT name, sql FROM sqlite_schema WHERE type='view' OR name LIKE 'idx_ont_%' ORDER BY name")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<(String, String)>, _>>()
            .unwrap()
    };
    let store = ont_sql::Store::open_read_only(&source_dir).unwrap();
    let installed = made(store.snapshot(DOMAIN).unwrap().connection());
    assert!(installed.iter().any(|(n, _)| n.starts_with("object_")));
    assert_eq!(made(copy.connection()), installed);
    drop(store);
    drop(copy);
    drop(opened);

    // The command: a new file reconciled against both sides; an existing
    // --to is refused before any connection and left as it was.
    let bin = env!("CARGO_BIN_EXE_ont-pg-corpus");
    let secrets = temp.0.join("secrets.json");
    std::fs::write(&secrets, json!({"postgres": PASSWORD}).to_string()).unwrap();
    let to = temp.0.join("bin.sqlite");
    let run = |port: u16| {
        std::process::Command::new(bin)
            .args(["export", "--to"])
            .arg(&to)
            .arg("--sqlite-dir")
            .arg(&source_dir)
            .arg("--secrets-json")
            .arg(&secrets)
            .args(["--port", &port.to_string(), "--io-timeout-ms", "600000"])
            .output()
            .unwrap()
    };
    mock.clear();
    let out = run(mock.port);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(0), "{err}");
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["ok"], json!(true), "{summary}");
    assert_eq!(summary["pin"]["equal"], json!(true));
    assert_eq!(summary["rows"]["history"], json!(1));
    assert_eq!(summary["reconcile"]["history_sha256"]["equal"], json!(true));
    assert_eq!(summary["source"]["history_sha256"]["equal"], json!(true));
    assert_eq!(
        summary["source"]["sequences"]["history.sequence"]["equal"],
        json!(true)
    );
    assert_eq!(
        mock.sqls()[0],
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"
    );
    let meta = std::fs::metadata(&to).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o777,
        0o600
    );
    let before = std::fs::read(&to).unwrap();
    mock.clear();
    let out = run(mock.port);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("exists"), "{err}");
    assert!(mock.seen().is_empty());
    assert_eq!(std::fs::read(&to).unwrap(), before);
    for text in [err, String::from_utf8_lossy(&out.stdout).to_string()] {
        assert!(!text.contains(PASSWORD));
    }

    // A failure inside the snapshot removes the new file.
    std::fs::remove_file(&to).unwrap();
    let failing = export_mock(data, Some("57014"));
    let out = run(failing.port);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("export:"), "{err}");
    assert!(!to.exists());
    assert!(
        failing.sqls().contains(&"ROLLBACK".to_string()),
        "{:#?}",
        failing.sqls()
    );
}

// spec: specs/ont/store-pg.md#R42
#[test]
fn install_ddl_times_the_ddl_into_a_schema_that_does_not_exist() {
    let temp = Temp::new();
    let store_dir = temp.0.join("store");
    std::fs::create_dir(&store_dir).unwrap();
    drop(scratch_store(&store_dir));
    let secrets = temp.0.join("secrets.json");
    std::fs::write(&secrets, json!({"postgres": PASSWORD}).to_string()).unwrap();
    let bin = env!("CARGO_BIN_EXE_ont-pg-corpus");
    let ddl = install_ddl(&corpus(), "corpus", "probe", Some("corpus_reader")).unwrap();
    for (present, code) in [("0", 0), ("1", 2)] {
        let mock = Mock::new(move |sql, _| {
            if sql.starts_with("SELECT count(*) FROM pg_catalog.pg_namespace") {
                return one("count", OID_INT8, present);
            }
            Reply::Done("OK")
        });
        let out = std::process::Command::new(bin)
            .args(["install-ddl", "--sqlite-dir"])
            .arg(&store_dir)
            .arg("--secrets-json")
            .arg(&secrets)
            .args(["--schema", "probe", "--port", &mock.port.to_string()])
            .args(["--io-timeout-ms", "600000"])
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(out.status.code(), Some(code), "{err}");
        let sqls = mock.sqls();
        assert_eq!(sqls[0], "BEGIN ISOLATION LEVEL READ COMMITTED");
        assert!(sqls[1].starts_with("SET LOCAL lock_timeout = "));
        assert_eq!(
            mock.find("pg_namespace").params,
            vec![Some("probe".to_string())]
        );
        if code == 0 {
            assert_eq!(&sqls[3..3 + ddl.len()], &ddl[..]);
            assert_eq!(sqls[3 + ddl.len()], "COMMIT");
            let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(summary["ok"], json!(true));
            assert_eq!(summary["schema"], json!("probe"));
            assert_eq!(summary["statements"], json!(ddl.len()));
            assert!(summary["ms"].is_number());
        } else {
            assert!(err.contains("the schema probe exists"), "{err}");
            assert!(sqls.iter().all(|s| !s.starts_with("CREATE")), "{sqls:#?}");
            assert_eq!(sqls.last().map(String::as_str), Some("ROLLBACK"));
        }
    }
}

// spec: specs/ont/store-pg.md#R4
// spec: specs/ont/store-pg.md#R28
#[test]
fn hot_reads_reuse_prepared_statements_and_install_clears_cache() {
    let mock = write_mock();
    let mut store = PgStore::open(mock.config()).unwrap();
    let schema = corpus();
    let snap = store.snapshot(DOMAIN).unwrap();
    mock.clear();
    let _ = snap.head("publication", "k1").unwrap();
    let _ = snap.head("publication", "k2").unwrap();
    let _ = snap.object_view_page("publication", None, 5).unwrap();
    let _ = snap.object_view_page("publication", None, 5).unwrap();
    let seen = mock.seen();
    let heads: Vec<&Seen> = seen
        .iter()
        .filter(|s| {
            s.sql
                .contains("FROM \"corpus\".heads WHERE type=$1 AND key=$2")
        })
        .collect();
    assert_eq!(heads.len(), 2);
    assert!(heads[0].parsed && !heads[1].parsed);
    let pages: Vec<&Seen> = seen
        .iter()
        .filter(|s| {
            s.sql
                .contains("FROM \"corpus\".\"heads_t_publication\" hd JOIN \"corpus\".history")
        })
        .collect();
    assert_eq!(pages.len(), 2);
    assert!(pages[0].parsed && !pages[1].parsed);
    drop(snap);

    // On the store's writer connection, a prepared statement is cached by
    // write(), then cleared by install_schema(), so the next write closes
    // and re-parses it.
    let edit = publication(Change::Initial);
    store.write(DOMAIN, |w| w.append(&edit)).unwrap();
    mock.clear();
    store
        .install_schema(&corpus_bytes(), &Install::default())
        .unwrap();
    mock.clear();
    store.write(DOMAIN, |w| w.append(&edit)).unwrap();
    let after = mock.seen();
    assert!(
        after.iter().any(|s| !s.closed.is_empty()),
        "install_schema must clear cached prepared statements: {after:#?}"
    );
    let dup_check = after
        .iter()
        .find(|s| {
            s.sql
                .contains("FROM \"corpus\".history WHERE type=$1 AND key=$2 AND revision=$3")
        })
        .unwrap();
    assert!(dup_check.parsed);
    let _ = schema;
}

// spec: specs/ont/store-pg.md#R28
#[test]
fn object_view_projected_page_projects_only_requested_props_and_guards_type() {
    let scope_text = serde_json::to_string(&scope()).unwrap();
    let mock = corpus_mock(move |sql, params| {
        if sql.contains("(hd.fields -> $2)::text") {
            return Reply::Rows(
                vec![
                    ("key", OID_TEXT),
                    ("scope", OID_TEXT),
                    ("coverage", OID_TEXT),
                    ("fresh_until", OID_INT8),
                    ("schema_version", OID_INT8),
                    ("sha256", OID_TEXT),
                    ("p1", OID_TEXT),
                    ("p2", OID_TEXT),
                ],
                vec![vec![
                    Some("k1".into()),
                    Some(scope_text.clone()),
                    Some("complete".into()),
                    Some("100".into()),
                    Some("1".into()),
                    Some("a".repeat(64)),
                    Some(r#"{"kind":"value","value":"active"}"#.into()),
                    None,
                ]],
            );
        }
        let _ = params;
        Reply::Done("OK")
    });
    let store = PgStore::open(mock.config()).unwrap();
    let snap = store.snapshot(DOMAIN).unwrap();
    mock.clear();
    let rows = snap
        .object_view_projected_page("publication", None, 10, &["path", "missing_prop"], None)
        .unwrap()
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "k1");
    assert_eq!(rows[0].fields.len(), 1);
    assert!(rows[0].fields.contains_key("path"));
    assert!(!rows[0].fields.contains_key("missing_prop"));
    let sqls = mock.sqls();
    assert_eq!(sqls.len(), 1);
    assert!(sqls[0].contains("(hd.fields -> $2)::text, (hd.fields -> $3)::text"));
    assert!(!sqls[0].contains("hd.fields::text"));
    assert!(
        snap.object_view_projected_page("publication", None, 10, &[], None)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        snap.object_view_projected_page("unknown_type", None, 10, &["path"], None)
            .unwrap_err()
            .code,
        "store_failure"
    );
    assert_eq!(
        snap.object_view_projected_page("Bad name", None, 10, &["path"], None)
            .unwrap_err()
            .code,
        "store_failure"
    );

    // Truncated row must fail closed instead of treating missing columns as absent.
    let trunc = corpus_mock(|sql, _| {
        if sql.contains("(hd.fields -> $2)::text") {
            return Reply::Rows(
                vec![
                    ("key", OID_TEXT),
                    ("scope", OID_TEXT),
                    ("coverage", OID_TEXT),
                    ("fresh_until", OID_INT8),
                    ("schema_version", OID_INT8),
                    ("sha256", OID_TEXT),
                    ("p1", OID_TEXT),
                ],
                vec![vec![
                    Some("k1".into()),
                    Some("{}".into()),
                    Some("complete".into()),
                    Some("100".into()),
                    Some("1".into()),
                    Some("a".repeat(64)),
                ]],
            );
        }
        Reply::Done("OK")
    });
    let trunc_store = PgStore::open(trunc.config()).unwrap();
    let trunc_snap = trunc_store.snapshot(DOMAIN).unwrap();
    assert_eq!(
        trunc_snap
            .object_view_projected_page("publication", None, 10, &["path"], None)
            .unwrap_err()
            .code,
        "store_failure"
    );
}

// spec: specs/ont/read-sql.md#R46
#[test]
fn object_view_projected_page_pushdown_sql_matches_ddl_hot_and_legacy() {
    let work_bytes = repo_bytes("work.schema.json");
    let work_schema = Schema::parse(&work_bytes).unwrap();
    let work_sha = sha256_hex(&work_bytes);
    let hot_comment = ont_pg::ddl::DdlState {
        format: ont_pg::ddl::DDL_STATE_FORMAT.into(),
        ddl_digest: Some("b".repeat(64)),
        hot_pack_version: ont_pg::ddl::HOT_PACK_VERSION,
        schema_version: work_schema.version,
        schema_sha256: work_sha.clone(),
        reader_role: None,
        phase: "active".into(),
        backfill_mode: None,
        backfill_cursor: None,
        needs_full_recompute: false,
        hold_auto_reactivate: false,
        rollback_reason: None,
        target_pack_version: None,
        updated_at: 100,
    }
    .to_json()
    .to_string();

    for is_hot in [false, true] {
        let bytes = work_bytes.clone();
        let sha = work_sha.clone();
        let comment = hot_comment.clone();
        let mock = Mock::new(move |sql, _| {
            if sql.contains("obj_description") {
                return if is_hot {
                    one("v", OID_TEXT, &comment)
                } else {
                    rows(&[("v", OID_TEXT)], &[])
                };
            }
            if let Some(r) = install_row(sql, &bytes, &sha) {
                return r;
            }
            if sql.contains("(hd.fields -> $2)::text") {
                return rows(
                    &[
                        ("key", OID_TEXT),
                        ("scope", OID_TEXT),
                        ("coverage", OID_TEXT),
                        ("fresh_until", OID_INT8),
                        ("schema_version", OID_INT8),
                        ("sha256", OID_TEXT),
                        ("p1", OID_TEXT),
                        ("p2", OID_TEXT),
                    ],
                    &[],
                );
            }
            Reply::Done("OK")
        });
        let cfg = PgStoreConfig::with_domains(
            mock.wire(),
            vec![PgDomain {
                name: "work".into(),
                pg_schema: "work".into(),
                reader_role: None,
            }],
        )
        .unwrap();
        let store = PgStore::open(cfg).unwrap();
        let snap = store.snapshot("work").unwrap();
        mock.clear();
        let pd = ont_sql::CandidatePushdown {
            now_unix: 1000,
            terms: vec![
                ont_sql::PushdownTerm {
                    property: "intent".into(),
                    json_type: JsonType::Object,
                    form: PushdownForm::Ref,
                    values: vec!["int-1".into(), "int-2".into()],
                },
                ont_sql::PushdownTerm {
                    property: "status".into(),
                    json_type: JsonType::String,
                    form: PushdownForm::Text,
                    values: vec!["current".into()],
                },
            ],
        };
        let out = snap
            .object_view_projected_page("request", None, 50, &["intent", "status"], Some(&pd))
            .unwrap()
            .unwrap();
        assert!(out.is_empty());
        // Second call reuses cached hot_fields_active without re-querying obj_description.
        let _ = snap
            .object_view_projected_page(
                "request",
                Some("req-1"),
                50,
                &["intent", "status"],
                Some(&pd),
            )
            .unwrap()
            .unwrap();
        let sqls = mock.sqls();
        assert_eq!(
            sqls.iter()
                .filter(|s| s.contains("obj_description"))
                .count(),
            1,
            "hot_fields_active must be cached per snapshot: {sqls:#?}"
        );
        let q = mock.find("(hd.fields -> $2)::text");
        let specs = ont_pg::ddl::leaf_index_specs(&work_schema, "work", is_hot).unwrap();
        let indexed_expr = |index: &str| {
            specs
                .iter()
                .find(|s| s.canonical_name == index)
                .unwrap()
                .expr
                .replace("hot_fields", "hd.hot_fields")
                .replace("(fields", "(hd.fields")
        };
        let expected_nk = indexed_expr("idx_ont_request_intent_nk");
        let expected_status = indexed_expr("idx_ont_request_status");
        let type_expr = |property: &str| {
            if is_hot {
                format!(
                    "pg_catalog.jsonb_typeof((CASE WHEN (hd.hot_fields IS NULL OR pg_catalog.jsonb_exists(hd.hot_fields, 'a') OR pg_catalog.jsonb_exists(hd.hot_fields OPERATOR(pg_catalog.->) 'x', '{property}')) THEN (hd.fields OPERATOR(pg_catalog.#>) ARRAY['{property}', 'value']) ELSE (hd.hot_fields OPERATOR(pg_catalog.#>) ARRAY['v', '{property}']) END))"
                )
            } else {
                format!("pg_catalog.jsonb_typeof((hd.fields #> '{{{property},value}}'))")
            }
        };
        assert!(
            q.sql.contains(&format!(
                "= 'object' THEN ({expected_nk}) = ANY($5::text[]) END)"
            )),
            "expected exact DDL _nk expr ({is_hot}):\n  want: {expected_nk}\n  got:  {}",
            q.sql
        );
        let status_ty = type_expr("status");
        assert!(
            q.sql.contains(&format!(
                " AND ({status_ty} IS DISTINCT FROM 'string' OR CASE WHEN {status_ty} = 'string' THEN ({expected_status}) = ANY($6::text[]) END)))"
            )),
            "expected second conjunction term ({is_hot}): {}",
            q.sql
        );
        assert!(
            !q.sql.contains("ARRAY[$"),
            "must never parameterize property: {}",
            q.sql
        );
        assert!(
            q.sql
                .contains("AND (hi.coverage <> 'complete' OR hi.fresh_until <= $4 OR (")
        );
        // The schema version a head was written under admits nothing.
        assert!(!q.sql.contains("hi.schema_version <>"), "{}", q.sql);
        assert_eq!(q.params[3].as_deref(), Some("1000"));
        assert_eq!(q.params[4].as_deref(), Some(r#"{"int-1","int-2"}"#));
        assert_eq!(q.params[5].as_deref(), Some(r#"{"current"}"#));

        // A scalar condition compares the expression of the property's own index.
        for (property, form, json_type, values, cast) in [
            (
                "status",
                PushdownForm::Text,
                JsonType::String,
                vec!["current".to_string()],
                "",
            ),
            (
                "words_verified",
                PushdownForm::Boolean,
                JsonType::Boolean,
                vec!["1".to_string()],
                "::integer[]",
            ),
        ] {
            mock.clear();
            let scalar = ont_sql::CandidatePushdown {
                now_unix: 1000,
                terms: vec![ont_sql::PushdownTerm {
                    property: property.into(),
                    json_type,
                    form,
                    values,
                }],
            };
            snap.object_view_projected_page("request", None, 50, &[property], Some(&scalar))
                .unwrap()
                .unwrap();
            let q = mock.find("(hd.fields -> $2)::text");
            let expr = indexed_expr(&format!("idx_ont_request_{property}"));
            // The comparison casts only a value of the declared JSON type.
            let prop_ty = type_expr(property);
            assert!(
                q.sql.contains(&format!(
                    "OR (({prop_ty} IS DISTINCT FROM '{}' OR CASE WHEN {prop_ty} = '{}' THEN ({expr}) = ANY($4::text[]{cast}) END)))",
                    json_type.as_str(),
                    json_type.as_str(),
                )),
                "expected the index expression ({is_hot}): {expr}\n  got: {}",
                q.sql
            );
        }

        // An invalid property name, empty terms, or more than 4 terms fail closed.
        let term = |name: &str| ont_sql::PushdownTerm {
            property: name.into(),
            json_type: JsonType::String,
            form: PushdownForm::Text,
            values: vec!["x".into()],
        };
        for refused in [
            ont_sql::CandidatePushdown {
                now_unix: 1000,
                terms: vec![term("bad;prop")],
            },
            ont_sql::CandidatePushdown {
                now_unix: 1000,
                terms: vec![term("intent"), term("bad;prop")],
            },
            ont_sql::CandidatePushdown {
                now_unix: 1000,
                terms: vec![term("a"), term("b"), term("c"), term("d"), term("e")],
            },
            ont_sql::CandidatePushdown {
                now_unix: 1000,
                terms: vec![],
            },
        ] {
            assert_eq!(
                snap.object_view_projected_page("request", None, 10, &["intent"], Some(&refused))
                    .unwrap_err()
                    .code,
                "store_failure"
            );
        }
        // Two leaves on the same property are allowed in CandidatePushdown.
        mock.clear();
        let dup_prop = ont_sql::CandidatePushdown {
            now_unix: 1000,
            terms: vec![
                ont_sql::PushdownTerm {
                    property: "status".into(),
                    json_type: JsonType::String,
                    form: PushdownForm::Text,
                    values: vec!["open".into()],
                },
                ont_sql::PushdownTerm {
                    property: "status".into(),
                    json_type: JsonType::String,
                    form: PushdownForm::Text,
                    values: vec!["closed".into()],
                },
            ],
        };
        snap.object_view_projected_page("request", None, 50, &["status"], Some(&dup_prop))
            .unwrap()
            .unwrap();
        let q = mock.find("(hd.fields -> $2)::text");
        assert!(
            q.sql
                .contains(&format!("({expected_status}) = ANY($4::text[])"))
                && q.sql
                    .contains(&format!("({expected_status}) = ANY($5::text[])")),
            "expected two status terms ({is_hot}): {}",
            q.sql
        );
    }
}

// spec: specs/ont/read-sql.md#R18
// spec: specs/ont/read-sql.md#R20
#[test]
fn action_log_and_refused_queries_push_action_type_outcome_and_param_intent_key() {
    let mock = corpus_mock(|sql, _| {
        if sql.contains("FROM \"corpus\".action_log") {
            return rows(
                &[
                    ("seq", OID_INT8),
                    ("action_id", OID_TEXT),
                    ("action_type", OID_TEXT),
                    ("domain", OID_TEXT),
                    ("schema_domain", OID_TEXT),
                    ("schema_version", OID_INT8),
                    ("actor", OID_TEXT),
                    ("submitted_at", OID_INT8),
                    ("parameters", OID_TEXT),
                    ("basis", OID_TEXT),
                    ("edits", OID_TEXT),
                    ("outcome", OID_TEXT),
                    ("functions", OID_TEXT),
                ],
                &[],
            );
        }
        Reply::Done("OK")
    });
    let store = PgStore::open(mock.config()).unwrap();
    let snap = store.snapshot(DOMAIN).unwrap();
    mock.clear();

    let applied_q = ont_sql::ActionLogQuery {
        action_type: Some("add_criterion".into()),
        outcome: Some("applied".into()),
        param_intent_key: Some("int-1".into()),
        ..ont_sql::ActionLogQuery::default()
    };
    let out = snap.action_log_page(&applied_q, 50).unwrap();
    assert!(out.is_empty());
    let seen = mock.find("FROM \"corpus\".action_log");
    assert!(seen.sql.contains("WHERE outcome='applied'"), "{}", seen.sql);
    assert!(seen.sql.contains("AND action_type = $1"), "{}", seen.sql);
    assert!(
        seen.sql
            .contains("AND ((parameters::jsonb -> 'intent') ->> 'native_key') = $2"),
        "{}",
        seen.sql
    );
    assert!(
        seen.sql.contains(
            "AND jsonb_typeof((parameters::jsonb -> 'intent') -> 'native_key') = 'string'"
        ),
        "{}",
        seen.sql
    );
    assert!(
        seen.sql.contains("ORDER BY seq DESC LIMIT $3"),
        "{}",
        seen.sql
    );
    assert_eq!(seen.params[0].as_deref(), Some("add_criterion"));
    assert_eq!(seen.params[1].as_deref(), Some("int-1"));
    assert_eq!(seen.params[2].as_deref(), Some("50"));

    mock.clear();
    let custom_outcome = ont_sql::ActionLogQuery {
        outcome: Some("refused".into()),
        action_type: Some("add_criterion".into()),
        param_intent_key: Some("int-2".into()),
        ..ont_sql::ActionLogQuery::default()
    };
    let _ = snap.action_log_page(&custom_outcome, 10).unwrap();
    let seen_custom = mock.find("FROM \"corpus\".action_log");
    assert!(
        seen_custom.sql.contains("WHERE outcome = $1"),
        "{}",
        seen_custom.sql
    );
    assert_eq!(seen_custom.params[0].as_deref(), Some("refused"));
    assert_eq!(seen_custom.params[1].as_deref(), Some("add_criterion"));
    assert_eq!(seen_custom.params[2].as_deref(), Some("int-2"));

    mock.clear();
    let refused_q = ont_sql::RefusedActionsQuery {
        action_type: Some("add_criterion".into()),
        param_intent_key: Some("int-3".into()),
        ..ont_sql::RefusedActionsQuery::default()
    };
    let out = snap.refused_actions_page(&refused_q, 25).unwrap();
    assert!(out.is_empty());
    let seen_ref = mock.find("FROM \"corpus\".action_log WHERE outcome='refused'");
    assert!(
        seen_ref.sql.contains("AND action_type = $1"),
        "{}",
        seen_ref.sql
    );
    assert!(
        seen_ref
            .sql
            .contains("AND ((parameters::jsonb -> 'intent') ->> 'native_key') = $2"),
        "{}",
        seen_ref.sql
    );
    assert!(
        seen_ref.sql.contains(
            "AND jsonb_typeof((parameters::jsonb -> 'intent') -> 'native_key') = 'string'"
        ),
        "{}",
        seen_ref.sql
    );
    assert!(
        seen_ref.sql.contains("ORDER BY seq DESC LIMIT $3"),
        "{}",
        seen_ref.sql
    );
    assert_eq!(seen_ref.params[0].as_deref(), Some("add_criterion"));
    assert_eq!(seen_ref.params[1].as_deref(), Some("int-3"));
    assert_eq!(seen_ref.params[2].as_deref(), Some("25"));

    // since (inclusive), until (exclusive), and u64::MAX bounds.
    mock.clear();
    let bounded_app = ont_sql::ActionLogQuery {
        since: Some(100),
        until: Some(200),
        ..ont_sql::ActionLogQuery::default()
    };
    assert!(snap.action_log_page(&bounded_app, 10).unwrap().is_empty());
    let seen_app_t = mock.find("FROM \"corpus\".action_log");
    assert!(
        seen_app_t.sql.contains("AND submitted_at >= $1"),
        "{}",
        seen_app_t.sql
    );
    assert!(
        seen_app_t.sql.contains("AND submitted_at < $2"),
        "{}",
        seen_app_t.sql
    );
    assert_eq!(seen_app_t.params[0].as_deref(), Some("100"));
    assert_eq!(seen_app_t.params[1].as_deref(), Some("200"));
    assert_eq!(seen_app_t.params[2].as_deref(), Some("10"));

    mock.clear();
    let bounded_ref = ont_sql::RefusedActionsQuery {
        since: Some(100),
        until: Some(200),
        ..ont_sql::RefusedActionsQuery::default()
    };
    assert!(
        snap.refused_actions_page(&bounded_ref, 10)
            .unwrap()
            .is_empty()
    );
    let seen_ref_t = mock.find("FROM \"corpus\".action_log WHERE outcome='refused'");
    assert!(
        seen_ref_t.sql.contains("AND submitted_at >= $1"),
        "{}",
        seen_ref_t.sql
    );
    assert!(
        seen_ref_t.sql.contains("AND submitted_at < $2"),
        "{}",
        seen_ref_t.sql
    );
    assert_eq!(seen_ref_t.params[0].as_deref(), Some("100"));
    assert_eq!(seen_ref_t.params[1].as_deref(), Some("200"));
    assert_eq!(seen_ref_t.params[2].as_deref(), Some("10"));

    // since > i64::MAX short-circuits without sending SQL; until > i64::MAX omits clause.
    mock.clear();
    assert!(
        snap.action_log_page(
            &ont_sql::ActionLogQuery {
                since: Some(u64::MAX),
                ..ont_sql::ActionLogQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert!(
        snap.refused_actions_page(
            &ont_sql::RefusedActionsQuery {
                since: Some(u64::MAX),
                ..ont_sql::RefusedActionsQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    assert!(mock.sqls().is_empty(), "{:?}", mock.sqls());
    assert!(
        snap.action_log_page(
            &ont_sql::ActionLogQuery {
                until: Some(u64::MAX),
                ..ont_sql::ActionLogQuery::default()
            },
            10,
        )
        .unwrap()
        .is_empty()
    );
    let seen_until_max = mock.find("FROM \"corpus\".action_log");
    assert!(
        !seen_until_max.sql.contains("submitted_at <"),
        "{}",
        seen_until_max.sql
    );
}

// spec: specs/ont/store-pg.md#R23
// spec: specs/ont/store-pg.md#R27
#[test]
fn log_fn_calls_takes_row_share_and_checks_before_insert() {
    let mock = write_mock();
    let store = PgStore::open(mock.config()).unwrap();
    let call = FnCall {
        function: "served_releases".into(),
        kind: "sql".into(),
        text_sha256: "1".repeat(64),
        actor: json!({"principal": "agent"}),
        called_at: 2,
        parameters_sha256: "2".repeat(64),
        answer: Ok(json!(1)),
        elapsed_ms: 1,
        action_seq: None,
    };

    mock.clear();
    store.log_fn_calls(DOMAIN, &[], false, || Ok(())).unwrap();
    assert!(mock.sqls().is_empty(), "{:?}", mock.sqls());

    mock.clear();
    store
        .log_fn_calls(DOMAIN, std::slice::from_ref(&call), false, || Ok(()))
        .unwrap();
    let sqls = mock.sqls();
    assert_eq!(sqls[0], "BEGIN ISOLATION LEVEL READ COMMITTED");
    assert_eq!(sqls[1], "SET LOCAL lock_timeout = 10000");
    assert_eq!(
        sqls[2],
        "LOCK TABLE \"corpus\".schema_installs IN ROW SHARE MODE"
    );
    assert_eq!(
        sqls.iter().filter(|s| s.contains("LOCK TABLE")).count(),
        1,
        "{sqls:?}"
    );
    assert!(
        sqls.iter()
            .any(|s| s.contains("INSERT INTO \"corpus\".fn_calls"))
    );
    assert_eq!(sqls.last().unwrap(), "COMMIT");

    mock.clear();
    let err = store
        .log_fn_calls(DOMAIN, std::slice::from_ref(&call), false, || {
            Err(ont_sql::Refusal {
                code: "store_frozen",
                violations: Vec::new(),
            })
        })
        .unwrap_err();
    assert_eq!(err.code, "store_frozen");
    let refused = mock.sqls();
    assert!(
        refused.iter().all(|s| !s.contains("INSERT INTO")),
        "{refused:?}"
    );
    assert_eq!(refused.last().unwrap(), "ROLLBACK");

    mock.clear();
    store
        .log_fn_calls(DOMAIN, &[call.clone(), call], true, || Ok(()))
        .unwrap();
    let batched = mock.sqls();
    assert_eq!(
        batched.iter().filter(|s| s.contains("LOCK TABLE")).count(),
        1,
        "{batched:?}"
    );
    assert_eq!(
        batched
            .iter()
            .filter(|s| s.as_str() == "SAVEPOINT ont_step")
            .count(),
        2,
        "{batched:?}"
    );
    assert_eq!(batched.last().unwrap(), "COMMIT");
}
