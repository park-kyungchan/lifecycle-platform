//! The store backend of the domain corpus, the copy and the command
//! `ont-pg-corpus` (`specs/ont/store-pg.md` R21 to R30) against a mock
//! PostgreSQL server on a loopback socket that answers each statement by a
//! rule of the test and notes what it received; offline.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::Schema;
use ont_core::{Change, Coverage, Knowledge, Lineage, Observation, Scope};
use ont_pg::store::{DOMAIN, cell, sha256_hex};
use ont_pg::sync::{copy_domain, reconcile_pg, reconcile_sqlite};
use ont_pg::wire::{OID_BOOL, OID_FLOAT8, OID_INT4, OID_INT8, OID_JSONB, OID_NUMERIC, OID_TEXT};
use ont_pg::{Password, PgConfig, PgConn, PgStore, PgStoreConfig, install_ddl};
use ont_sql::{
    ActionRow, DomainRead, DomainWrite, Edit, FnCall, HEADS_BY_KEYS_MAX, Install, SelectRefusal,
    SqlCell, StoreBackend,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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
    fn sqls(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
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
    send(&mut s, b'R', &0i32.to_be_bytes());
    send(&mut s, b'S', b"server_version\x0017.2\x00");
    send(&mut s, b'Z', b"I");
    let (mut sql, mut params, mut max_rows) = (String::new(), Vec::new(), 0);
    while let Some((tag, body)) = read_msg(&mut s) {
        let mut at = 0;
        match tag {
            b'Q' => {
                let text = cstr(&body, &mut at);
                log.lock().unwrap().push(Seen {
                    sql: text.clone(),
                    params: Vec::new(),
                    max_rows: 0,
                });
                answer(&mut s, &rule(&text, &[]), 0);
                send(&mut s, b'Z', b"I");
            }
            b'P' => {
                cstr(&body, &mut at);
                sql = cstr(&body, &mut at);
            }
            b'B' => {
                cstr(&body, &mut at);
                cstr(&body, &mut at);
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
            b'E' => {
                cstr(&body, &mut at);
                max_rows = i32_at(&body, &mut at);
            }
            b'S' => {
                log.lock().unwrap().push(Seen {
                    sql: sql.clone(),
                    params: params.clone(),
                    max_rows,
                });
                send(&mut s, b'1', &[]);
                send(&mut s, b'2', &[]);
                answer(&mut s, &rule(&sql, &params), max_rows);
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
    assert_eq!(config.pg_schema, "corpus");
    assert_eq!(config.reader_role, "corpus_reader");
    assert_eq!(config.select_timeout_ms, 5000);
    let store = PgStore::open(config.clone()).unwrap();
    for text in [format!("{config:?}"), format!("{store:?}")] {
        assert!(!text.contains(PASSWORD), "{text}");
    }
    let snapshot = store.snapshot(DOMAIN).unwrap();
    assert!(!format!("{snapshot:?}").contains(PASSWORD));
    let mut bad = mock.config();
    bad.pg_schema = "Corpus; DROP".into();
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
    let ddl = install_ddl(&corpus(), "corpus", "corpus_reader").unwrap();
    let sqls = mock.sqls();
    assert_eq!(sqls[0], "BEGIN ISOLATION LEVEL READ COMMITTED");
    assert_eq!(sqls[1], "SET LOCAL lock_timeout = 10000");
    assert_eq!(&sqls[2..2 + ddl.len()], &ddl[..]);
    let rest = &sqls[2 + ddl.len()..];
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
    assert_eq!(sqls[1], "SET LOCAL statement_timeout = 5000");
    assert!(
        sqls[2].starts_with("SELECT count(*) AS count FROM \"corpus\".\"object_search_release\"")
    );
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

fn write_mock() -> Mock {
    corpus_mock(|sql, _| {
        if sql.starts_with("SELECT EXISTS(") {
            return one("exists", OID_BOOL, "f");
        }
        if sql.starts_with("SELECT fields::text,revision")
            || sql.starts_with("SELECT answer_sha256")
        {
            return rows(&[("fields", OID_TEXT)], &[]);
        }
        if sql.starts_with("INSERT INTO \"corpus\".history") {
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
                &[&[
                    Some("publication"),
                    Some("item-1"),
                    Some("r1"),
                    Some("initial"),
                ]],
            );
        }
        if sql.starts_with("INSERT INTO \"corpus\".action_log") {
            return one("seq", OID_INT8, "3");
        }
        if sql.starts_with("INSERT INTO \"corpus\".fn_calls") {
            return one("seq", OID_INT8, "5");
        }
        Reply::Done("OK")
    })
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
            "LOCK TABLE \"corpus\".schema_installs IN EXCLUSIVE MODE",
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
        if sql.starts_with("SELECT o._key") {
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
        mock.find("SELECT o._key")
            .sql
            .contains("FROM \"corpus\".\"object_publication\" o JOIN \"corpus\".heads hd")
    );
    assert_eq!(
        snap.object_view_page("Bad name", None, 5).unwrap_err().code,
        "store_failure"
    );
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
    // One extended query for every pair, the pairs as two text[] parameters.
    let seen = mock.seen();
    assert_eq!(seen.len(), 1, "{:#?}", mock.sqls());
    assert!(seen[0].sql.contains(
        "FROM unnest($1::text[],$2::text[]) WITH ORDINALITY AS k(t,ky,i) JOIN \"corpus\".heads hd"
    ));
    assert_eq!(
        seen[0].params,
        [
            Some("{\"publication\",\"publication\",\"publication\",\"publication\"}".into()),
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
        store.plan_schema(&corpus_bytes()).unwrap_err().code,
        "store_failure"
    );
    assert_eq!(
        store
            .install_planned(&corpus_bytes(), &Install::default(), None)
            .unwrap_err()
            .code,
        "store_failure"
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
    let mock = Mock::new(move |sql, _| {
        if let Some(t) = sql.strip_prefix("SELECT count(*) FROM \"corpus\".") {
            return one("count", OID_INT8, counts[t]);
        }
        if sql.starts_with("SELECT type,key,fields::text") {
            return Reply::Rows(vec![("c", OID_TEXT); 7], heads.clone());
        }
        if sql.starts_with("SELECT sequence,type,key") {
            return Reply::Rows(vec![("c", OID_TEXT); 14], history.clone());
        }
        Reply::Done("OK")
    });
    let mut conn = PgConn::connect(&mock.wire()).unwrap();
    let schema = corpus();
    let copied = copy_domain(&mut conn, lite, &schema, "corpus", "corpus_reader").unwrap();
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
    let ddl = install_ddl(&schema, "corpus", "corpus_reader").unwrap();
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
