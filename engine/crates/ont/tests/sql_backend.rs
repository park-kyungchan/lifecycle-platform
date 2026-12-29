#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The backend marker `<dir>/backend.json` of a store directory
//! (`specs/ont/store-pg.md` R36 to R40): no marker or `"sqlite"` opens the
//! SQLite files; a marker naming PostgreSQL serves its domains from a
//! `PgStore` over a Unix socket. A mock server on a `UnixListener` in a
//! temporary directory stands in for PostgreSQL (no Docker); the command
//! runs in process.
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const FIXTURE: &[u8] = include_bytes!("fixtures/action-work.json");
const NOW: u64 = 1000;
const PORT: u16 = 5432;
/// A value no answer, error or file may show (R37).
const SECRET: &str = "s3cret-Synthetic-PW";

/// A scratch root: `s` the store directory, the root itself the socket
/// directory of the mock (kept short for the socket path's limit).
struct T {
    root: PathBuf,
}
impl Drop for T {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
impl T {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "osb{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("s")).unwrap();
        T { root }
    }
    fn dir(&self) -> PathBuf {
        self.root.join("s")
    }
    fn socket_dir(&self) -> String {
        self.root.display().to_string()
    }
    /// The marker naming PostgreSQL over the mock's socket, domain `work`
    /// in the schema `work_pg`.
    fn pg_marker(&self) -> Value {
        json!({"backend":"postgresql","socket_dir":self.socket_dir(),"port":PORT,
            "database":"scratch","user":"ont_engine",
            "domains":[{"name":"work","pg_schema":"work_pg"}]})
    }
    fn mark(&self, bytes: &[u8]) {
        std::fs::write(self.dir().join("backend.json"), bytes).unwrap();
    }
    fn run(&self, args: &[&str], body: &Value) -> ont::Outcome {
        let mut a: Vec<String> = vec![
            "--sql-store".into(),
            self.dir().display().to_string(),
            "--now".into(),
            NOW.to_string(),
        ];
        a.extend(args.iter().map(|s| s.to_string()));
        ont::run(&a, body.to_string().as_bytes(), 0, 0)
    }
    /// A schema file outside the store directory.
    fn schema_file(&self) -> String {
        let path = self.root.join("v2.json");
        let mut s: Value = serde_json::from_slice(FIXTURE).unwrap();
        s["version"] = json!(2);
        std::fs::write(&path, serde_json::to_vec_pretty(&s).unwrap()).unwrap();
        path.display().to_string()
    }
}

/// Every name under `dir`, recursively, with each file's bytes.
fn listing(dir: &Path) -> BTreeSet<(String, Vec<u8>)> {
    let mut out = BTreeSet::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.display().to_string();
        if path.is_dir() {
            out.insert((name, Vec::new()));
            out.extend(listing(&path));
        } else {
            out.insert((name, std::fs::read(&path).unwrap()));
        }
    }
    out
}

fn answer_of(out: &ont::Outcome) -> Value {
    serde_json::from_str(out.stdout.trim())
        .unwrap_or_else(|_| panic!("{} {}", out.stdout, out.stderr))
}

fn task_get() -> Value {
    json!({"id":{"object_type":"task","namespace":{"instance":"vps://palantirkc","account":"root"},
        "native_key":"task1"}})
}

// ---- The mock PostgreSQL server -------------------------------------------

#[derive(Clone)]
enum Reply {
    Rows(Vec<(&'static str, u32)>, Vec<Vec<Option<String>>>),
    Error(&'static str),
    Done(&'static str),
}

/// What the mock saw: each connection's startup parameters and every
/// statement in order.
#[derive(Default)]
struct Seen {
    startups: Vec<Vec<(String, String)>>,
    sqls: Vec<String>,
}

struct Mock {
    seen: Arc<Mutex<Seen>>,
}
impl Mock {
    /// A server on `<socket_dir>/.s.PGSQL.<PORT>` whose `work_pg` holds the
    /// fixture as its latest install (`installed`) or no install at all.
    fn new(t: &T, installed: bool) -> Self {
        Self::with_handler(t, move |sql, database| rule(sql, database, installed))
    }
    fn with_handler(t: &T, handler: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = UnixListener::bind(t.root.join(format!(".s.PGSQL.{PORT}"))).unwrap();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let log = Arc::clone(&seen);
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let log = Arc::clone(&log);
                let handler = Arc::clone(&handler);
                std::thread::spawn(move || serve(stream, &*handler, &log));
            }
        });
        Mock { seen }
    }
    fn connections(&self) -> usize {
        self.seen.lock().unwrap().startups.len()
    }
    fn startups(&self) -> Vec<Vec<(String, String)>> {
        self.seen.lock().unwrap().startups.clone()
    }
    fn sqls(&self) -> Vec<String> {
        self.seen.lock().unwrap().sqls.clone()
    }
}

fn hex(bytes: &[u8]) -> String {
    let digits: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("\\x{digits}")
}

/// The answer of the mock to one statement: the install row of the
/// fixture (or `42P01`, no table, when not installed), no row for any
/// other read and a command tag for the rest.
fn rule(sql: &str, database: &str, installed: bool) -> Reply {
    if sql == "SET search_path = ''" {
        return Reply::Done("SET");
    }
    if sql == "SELECT current_database()" {
        return Reply::Rows(
            vec![("current_database", 25)],
            vec![vec![Some(database.to_string())]],
        );
    }
    let cols = vec![("version", 20), ("sha256", 25), ("bytes", 17)];
    let version: Value = serde_json::from_slice::<Value>(FIXTURE).unwrap()["version"].clone();
    let sha = ont_pg::store::sha256_hex(FIXTURE);
    if sql.contains("schema_installs ORDER BY version DESC") {
        if !installed {
            return Reply::Error("42P01");
        }
        let bytes = if sql.contains("SELECT version, sha256, bytes") {
            Some(hex(FIXTURE))
        } else {
            None
        };
        return Reply::Rows(
            cols,
            vec![vec![Some(version.to_string()), Some(sha), bytes]],
        );
    }
    if sql.starts_with("SELECT pg_catalog.pg_try_advisory_xact_lock") {
        return Reply::Rows(vec![("x", 16)], vec![vec![Some("t".to_string())]]);
    }
    // The heads a plan counts: one of the type it asks for.
    if sql.starts_with("SELECT type, key, (fields -> $1)::text") {
        return Reply::Rows(
            vec![("type", 25), ("key", 25), ("held", 25)],
            vec![vec![Some("task".into()), Some("task1".into()), None]],
        );
    }
    if sql.trim_start().starts_with("SELECT") {
        return Reply::Rows(vec![("x", 25)], Vec::new());
    }
    Reply::Done("OK")
}

fn read_msg(s: &mut UnixStream) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    s.read_exact(&mut head).ok()?;
    let len = i32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize - 4;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    Some((head[0], body))
}
fn send(s: &mut UnixStream, tag: u8, body: &[u8]) {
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

fn answer(s: &mut UnixStream, reply: &Reply) {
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
            for row in data {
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
            send(s, b'C', format!("SELECT {}\0", data.len()).as_bytes());
        }
        Reply::Error(code) => send(
            s,
            b'E',
            format!("SERROR\0C{code}\0Msynthetic failure {code}\0\0").as_bytes(),
        ),
        Reply::Done(tag) => send(s, b'C', format!("{tag}\0").as_bytes()),
    }
}

/// Peer authentication (AuthenticationOk without SASL), then each simple
/// and each extended query (at its Sync) answered by `handler` and noted.
fn serve(
    mut s: UnixStream,
    handler: &(dyn Fn(&str, &str) -> Reply + Send + Sync),
    log: &Mutex<Seen>,
) {
    let mut len = [0u8; 4];
    if s.read_exact(&mut len).is_err() {
        return;
    }
    let mut startup = vec![0u8; i32::from_be_bytes(len) as usize - 4];
    if s.read_exact(&mut startup).is_err() {
        return;
    }
    let mut at = 4;
    let mut params = Vec::new();
    while at < startup.len() && startup[at] != 0 {
        let k = cstr(&startup, &mut at);
        let v = cstr(&startup, &mut at);
        params.push((k, v));
    }
    let database = params
        .iter()
        .find(|(k, _)| k == "database")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    log.lock().unwrap().startups.push(params);
    send(&mut s, b'R', &0i32.to_be_bytes());
    send(&mut s, b'S', b"server_version\x0017.2\x00");
    send(&mut s, b'Z', b"I");
    let mut prepared: BTreeMap<String, String> = BTreeMap::new();
    let mut bound = String::new();
    let mut parsed_this_sync = false;
    while let Some((tag, body)) = read_msg(&mut s) {
        let mut at = 0;
        match tag {
            b'Q' => {
                let text = cstr(&body, &mut at);
                log.lock().unwrap().sqls.push(text.clone());
                answer(&mut s, &handler(&text, &database));
                send(&mut s, b'Z', b"I");
            }
            b'P' => {
                let name = cstr(&body, &mut at);
                let text = cstr(&body, &mut at);
                prepared.insert(name, text.clone());
                bound = text;
                parsed_this_sync = true;
            }
            b'B' => {
                let _portal = cstr(&body, &mut at);
                let name = cstr(&body, &mut at);
                if let Some(text) = prepared.get(&name) {
                    bound = text.clone();
                }
            }
            b'S' => {
                log.lock().unwrap().sqls.push(bound.clone());
                if parsed_this_sync {
                    send(&mut s, b'1', &[]);
                }
                parsed_this_sync = false;
                send(&mut s, b'2', &[]);
                answer(&mut s, &handler(&bound, &database));
                send(&mut s, b'Z', b"I");
            }
            b'X' => return,
            _ => {}
        }
    }
}

// ---- Tests -------------------------------------------------------------------

/// A store directory with the fixture installed and one task, on SQLite.
fn sqlite_store(t: &T) {
    let mut store = ont_sql::Store::open(&t.dir()).unwrap();
    ont_sql::StoreBackend::install_schema(
        &mut store,
        FIXTURE,
        &ont_sql::Install {
            installed_at: 1,
            ..ont_sql::Install::default()
        },
    )
    .unwrap();
    let value = |v: &str| ont_core::Knowledge::Value(json!(v));
    let ns = ont_core::Namespace {
        instance: "vps://palantirkc".into(),
        account: "root".into(),
    };
    let edit = ont_sql::Edit {
        object_type: "task".into(),
        key: "task1".into(),
        scope: ont_core::Scope::domain(ns, "work", BTreeMap::new()).unwrap(),
        observation: ont_core::Observation {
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
        },
        ingested_at: 15,
    };
    ont_sql::StoreBackend::write(&mut store, "work", |w| {
        ont_sql::DomainWrite::append(w, &edit).map(|_| ())
    })
    .unwrap();
}

// spec: specs/ont/store-pg.md#R36
// spec: specs/ont/store-pg.md#R39
// spec: specs/ont/read-sql.md#R3
#[test]
fn marker_absent_opens_sqlite() {
    let t = T::new();
    sqlite_store(&t);
    let reads: [(&[&str], Value); 3] = [
        (&["get"], task_get()),
        (&["search"], json!({"object_type":"task"})),
        (&["describe"], json!({})),
    ];
    let before: Vec<ont::Outcome> = reads.iter().map(|(a, b)| t.run(a, b)).collect();
    for out in &before {
        assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    }
    // `{"backend":"sqlite"}` is the same as no marker: same bytes out.
    t.mark(br#"{"backend":"sqlite"}"#);
    for ((args, body), was) in reads.iter().zip(&before) {
        let out = t.run(args, body);
        assert_eq!(
            (out.code, &out.stdout, &out.stderr),
            (was.code, &was.stdout, &was.stderr)
        );
    }
    // A backup still copies the files with a sqlite marker.
    let out = t.run(&["backup"], &json!({}));
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    assert!(t.dir().join("backup").is_dir());
    // A sqlite marker with any other member is refused before the open.
    t.mark(br#"{"backend":"sqlite","domains":[]}"#);
    let answer = answer_of(&t.run(&["get"], &task_get()));
    assert_eq!(answer["code"], "backend_marker_invalid", "{answer}");
    assert_eq!(answer["detail"], "/domains", "{answer}");
}

// spec: specs/ont/store-pg.md#R37
#[test]
fn marker_with_password_member_is_refused() {
    let t = T::new();
    let mock = Mock::new(&t, true);
    let refused = |marker: &[u8], detail: &str| {
        t.mark(marker);
        let before = listing(&t.dir());
        let out = t.run(&["get"], &task_get());
        let answer = answer_of(&out);
        assert_eq!(answer["status"], "refused", "{answer}");
        assert_eq!(answer["code"], "backend_marker_invalid", "{answer}");
        assert_eq!(answer["field"], "--sql-store", "{answer}");
        assert_eq!(answer["detail"], detail, "{answer}");
        assert!(answer["hint"].as_str().is_some_and(|h| !h.is_empty()));
        assert!(!out.stdout.contains(SECRET) && !out.stderr.contains(SECRET));
        assert!(!out.stdout.contains("127.0.0.1"), "{answer}");
        assert_eq!(listing(&t.dir()), before);
    };
    let with = |member: &str, value: Value| {
        let mut m = t.pg_marker();
        m[member] = value;
        serde_json::to_vec(&m).unwrap()
    };
    let without = |member: &str| {
        let mut m = t.pg_marker();
        m.as_object_mut().unwrap().remove(member);
        serde_json::to_vec(&m).unwrap()
    };
    // Members that could carry a secret or a TCP host, and unknown ones.
    refused(&with("password", json!(SECRET)), "/password");
    refused(&with("passfile", json!("/etc/x")), "/passfile");
    refused(&with("host", json!("127.0.0.1")), "/host");
    refused(&with("sslmode", json!("disable")), "/sslmode");
    refused(&with("Secret-Name", json!(SECRET)), "/");
    // A TCP host where the socket directory belongs.
    refused(&with("socket_dir", json!("127.0.0.1")), "/socket_dir");
    refused(&with("socket_dir", json!("run/ap-pg")), "/socket_dir");
    refused(&with("socket_dir", json!(5432)), "/socket_dir");
    // Missing and ill-typed members.
    for member in [
        "backend",
        "socket_dir",
        "port",
        "database",
        "user",
        "domains",
    ] {
        refused(&without(member), &format!("/{member}"));
    }
    refused(&with("port", json!(0)), "/port");
    refused(&with("port", json!(65536)), "/port");
    refused(&with("port", json!("5432")), "/port");
    refused(&with("database", json!("Scratch")), "/database");
    refused(&with("user", json!("ont engine")), "/user");
    refused(&with("backend", json!("mysql")), "/backend");
    refused(&with("domains", json!([])), "/domains");
    refused(&with("domains", json!({})), "/domains");
    refused(
        &with("domains", json!([{"name":"work"}])),
        "/domains/0/pg_schema",
    );
    refused(
        &with(
            "domains",
            json!([{"name":"work","pg_schema":"work_pg","password":SECRET}]),
        ),
        "/domains/0/password",
    );
    refused(
        &with("domains", json!([{"name":"work","pg_schema":"public.x"}])),
        "/domains/0/pg_schema",
    );
    // A duplicate domain, schema or member.
    refused(
        &with(
            "domains",
            json!([{"name":"work","pg_schema":"a"},{"name":"work","pg_schema":"b"}]),
        ),
        "/domains/1/name",
    );
    refused(
        &with(
            "domains",
            json!([{"name":"work","pg_schema":"a"},{"name":"corpus","pg_schema":"a"}]),
        ),
        "/domains/1/pg_schema",
    );
    let marker = String::from_utf8(serde_json::to_vec(&t.pg_marker()).unwrap()).unwrap();
    let doubled = marker.replacen('{', r#"{"user":"postgres","#, 1);
    refused(doubled.as_bytes(), "/user");
    // Not one JSON object, or larger than 4096 bytes.
    refused(b"[]", "/");
    refused(b"{\"backend\":", "/");
    refused(&vec![b' '; 4097], "/");
    std::fs::remove_file(t.dir().join("backend.json")).unwrap();
    std::fs::create_dir(t.dir().join("backend.json")).unwrap();
    let answer = answer_of(&t.run(&["get"], &task_get()));
    assert_eq!(answer["code"], "backend_marker_invalid", "{answer}");
    std::fs::remove_dir(t.dir().join("backend.json")).unwrap();
    // Nothing connected for any of them.
    assert_eq!(mock.connections(), 0);
}

// spec: specs/ont/store-pg.md#R36
#[test]
fn marker_that_is_a_symlink_is_refused() {
    let t = T::new();
    let mock = Mock::new(&t, true);
    let real = t.root.join("real.json");
    std::fs::write(&real, serde_json::to_vec(&t.pg_marker()).unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, t.dir().join("backend.json")).unwrap();
    let answer = answer_of(&t.run(&["get"], &task_get()));
    assert_eq!(answer["code"], "store_path_is_symlink", "{answer}");
    assert_eq!(answer["field"], "--sql-store", "{answer}");
    // Dangling, too.
    std::fs::remove_file(&real).unwrap();
    let answer = answer_of(&t.run(&["get"], &task_get()));
    assert_eq!(answer["code"], "store_path_is_symlink", "{answer}");
    assert_eq!(mock.connections(), 0);
}

// spec: specs/ont/store-pg.md#R38
#[test]
fn marker_opens_pg_store_over_socket() {
    let t = T::new();
    let mock = Mock::new(&t, true);
    // A domain file that is no database: opening it would fail the call.
    std::fs::write(t.dir().join("work.sqlite"), b"not a database").unwrap();
    t.mark(&serde_json::to_vec(&t.pg_marker()).unwrap());
    let before = listing(&t.dir());
    let reads: [(&[&str], Value); 3] = [
        (&["describe"], json!({})),
        (&["get"], task_get()),
        (&["search"], json!({"object_type":"task"})),
    ];
    for (args, body) in &reads {
        let out = t.run(args, body);
        assert!(
            !out.stderr.starts_with("store_failure"),
            "{args:?}: {} {}",
            out.stdout,
            out.stderr
        );
        let answer = answer_of(&out);
        assert!(
            answer
                .get("basis")
                .and_then(|b| b.get("immutable"))
                .is_none(),
            "{answer}"
        );
    }
    // describe answers the schema of the PostgreSQL install.
    let described = t.run(&["describe"], &json!({}));
    assert!(described.stdout.contains("task"), "{}", described.stdout);
    // Every connection went over the socket as the marker's role, to its
    // database, without a password.
    let startups = mock.startups();
    assert!(startups.len() >= reads.len(), "{}", startups.len());
    for startup in &startups {
        assert!(startup.contains(&("user".into(), "ont_engine".into())));
        assert!(startup.contains(&("database".into(), "scratch".into())));
    }
    // The reads named the marker's schema, and only it.
    let sqls = mock.sqls();
    assert!(
        sqls.iter().any(|s| s.contains("\"work_pg\".heads")),
        "{sqls:#?}"
    );
    assert!(!sqls.iter().any(|s| s.contains("public.")), "{sqls:#?}");
    // The .sqlite file was not opened: no -wal, no -shm, bytes as they were.
    assert_eq!(listing(&t.dir()), before);
}

// spec: specs/ont/store-pg.md#R38
#[test]
fn marker_keeps_the_codes_of_ont_pg() {
    let t = T::new();
    // No server at the socket: cannot connect, store_failure.
    t.mark(&serde_json::to_vec(&t.pg_marker()).unwrap());
    let out = t.run(&["get"], &task_get());
    assert_eq!(out.code, 1, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.starts_with("store_failure@"), "{}", out.stderr);
    assert!(!out.stderr.contains(&t.socket_dir()), "{}", out.stderr);
    // A server without the domain's install: the domain is unknown.
    let mock = Mock::new(&t, false);
    let answer = answer_of(&t.run(&["get"], &task_get()));
    assert_ne!(answer["status"], "ok", "{answer}");
    assert_eq!(mock.connections(), 1);
}

// spec: specs/ont/store-pg.md#R40
// spec: specs/ont/store-pg.md#R29
#[test]
fn backup_and_scenario_on_pg_are_store_failure() {
    let t = T::new();
    let mock = Mock::new(&t, true);
    std::fs::write(t.dir().join("work.sqlite"), b"not a database").unwrap();
    t.mark(&serde_json::to_vec(&t.pg_marker()).unwrap());
    let file = t.schema_file();
    let before = listing(&t.dir());
    let step = json!({"action_type":"create_tag","parameters":{"label":"a"}});
    let scenario = json!({"domain":"work","steps":[step],"schema":file});
    let calls: [(&[&str], Value); 3] = [
        (&["backup"], json!({})),
        (&["scenario"], scenario),
        (&["scenario"], json!({"domain":"work","steps":[step]})),
    ];
    for (args, body) in &calls {
        let out = t.run(args, body);
        assert_eq!(out.code, 1, "{args:?}: {} {}", out.stdout, out.stderr);
        assert!(
            out.stderr.starts_with("store_failure@"),
            "{args:?}: {}",
            out.stderr
        );
        // No file of the directory was written: no backup, no copy.
        assert_eq!(listing(&t.dir()), before, "{args:?}");
    }
    // Only the statements of the open (connect hardening + latest install)
    // reached the server: no DDL, no INSERT, no lock.
    let sqls = mock.sqls();
    assert!(
        sqls.iter().any(|s| s == "SET search_path = ''"),
        "{sqls:#?}"
    );
    assert!(
        sqls.iter().any(|s| s == "SELECT current_database()"),
        "{sqls:#?}"
    );
    for sql in sqls {
        assert!(
            sql == "SET search_path = ''"
                || sql == "SELECT current_database()"
                || sql.contains("schema_installs ORDER BY version DESC"),
            "{sql}"
        );
    }
    assert_eq!(mock.connections(), calls.len());
}

// spec: specs/ont/schema-plan.md#R13
// spec: specs/ont/store-pg.md#R40
#[test]
fn a_breaking_install_over_heads_names_the_pointers_and_counts_on_pg() {
    let t = T::new();
    let mock = Mock::new(&t, true);
    t.mark(&serde_json::to_vec(&t.pg_marker()).unwrap());
    // Version 2 deprecates the type of the one stored head; the migration that
    // covers it on SQLite covers nothing here.
    let mut v2: Value = serde_json::from_slice(FIXTURE).unwrap();
    v2["version"] = json!(2);
    v2["object_types"]["task"]["status"] = json!("deprecated");
    v2["migrations"] = json!([{"retire": {"object_type": "task", "with": "deprecate"}}]);
    let file = t.root.join("deprecated.json");
    std::fs::write(&file, serde_json::to_vec(&v2).unwrap()).unwrap();
    let file = file.display().to_string();
    let plan = answer_of(&t.run(&["schema", "plan", &file], &json!({})));
    assert_eq!(plan["breaking"], true, "{plan}");
    assert_eq!(plan["uncovered"], json!(["/object_types/task"]));
    assert_eq!(
        plan["changes"],
        json!([{"kind": "deprecated", "pointer": "/object_types/task", "breaking": true,
            "heads": 1, "keys": ["task1"], "migration": null}])
    );
    let out = t.run(
        &["schema", "install", &file, "--accepted-by", "req-1"],
        &json!({}),
    );
    let refused = answer_of(&out);
    assert_eq!((out.code, refused["status"].as_str()), (2, Some("refused")));
    assert_eq!(refused["code"], "breaking_change_has_heads", "{refused}");
    assert_eq!(
        refused["breaking_changes"],
        json!([{"kind": "deprecated", "pointer": "/object_types/task", "heads": 1}])
    );
    assert_eq!(refused["uncovered"], plan["uncovered"]);
    assert_eq!(refused["plan_sha256"], plan["plan_sha256"]);
    // Refused before any DDL and any row.
    for sql in mock.sqls() {
        assert!(
            !["CREATE", "DROP", "ALTER", "INSERT", "DO ", "COMMIT"]
                .iter()
                .any(|word| sql.starts_with(word)),
            "{sql}"
        );
    }
}

// spec: specs/ont/store-pg.md#R37
// spec: specs/ont/store-pg.md#R48
// spec: specs/ont/store-pg.md#R49
#[test]
fn marker_refuses_academy_outside_its_database_and_others_inside_it_before_connecting() {
    let t = T::new();
    let mock = Mock::new(&t, true);
    let academy = [
        json!([{"name":"academy","pg_schema":"academy"}]),
        json!([{"name":"academy_memory","pg_schema":"academy_memory"}]),
        json!([{"name":"work","pg_schema":"academy_pg"}]),
        json!([{"name":"academy_work","pg_schema":"work"}]),
    ];
    let elsewhere = ["corpus", "rehearse_copy"]
        .into_iter()
        .flat_map(|db| academy.iter().map(move |d| (db, d.clone())));
    let inside = [
        ("academy", json!([{"name":"work","pg_schema":"work"}])),
        ("academy", json!([{"name":"work","pg_schema":"academy_pg"}])),
    ];
    for (database, domains) in elsewhere.chain(inside) {
        let marker = json!({
            "backend": "postgresql",
            "socket_dir": t.socket_dir(),
            "port": PORT,
            "database": database,
            "user": "ont_engine",
            "domains": domains,
        });
        t.mark(&serde_json::to_vec(&marker).unwrap());
        let out = t.run(&["describe"], &json!({}));
        let answer = answer_of(&out);
        assert_eq!(answer["status"], "refused", "{answer}");
        assert_eq!(answer["code"], "backend_marker_invalid", "{answer}");
        assert_eq!(answer["field"], "--sql-store", "{answer}");
        assert_eq!(answer["detail"], "/domains/0", "{answer}");
    }
    assert_eq!(mock.connections(), 0);
}

// spec: specs/ont/store-pg.md#R37
// spec: specs/ont/store-pg.md#R40
#[test]
fn scenario_on_pg_requires_scratch_marker() {
    let t = T::new();
    let mock = Mock::new(&t, true);
    let step = json!({"fn":"nope"});
    let file = t.schema_file();

    // Non-boolean scratch values and scratch on a sqlite marker are rejected before connecting.
    for bad in [
        br#"{"backend":"sqlite","scratch":true}"#.to_vec(),
        {
            let mut m = t.pg_marker();
            m["scratch"] = json!("true");
            serde_json::to_vec(&m).unwrap()
        },
        {
            let mut m = t.pg_marker();
            m["scratch"] = json!(1);
            serde_json::to_vec(&m).unwrap()
        },
        {
            let mut m = t.pg_marker();
            m["scratch"] = Value::Null;
            serde_json::to_vec(&m).unwrap()
        },
    ] {
        t.mark(&bad);
        let out = t.run(&["scenario"], &json!({"domain":"work","steps":[step]}));
        let answer = answer_of(&out);
        assert_eq!(answer["code"], "backend_marker_invalid", "{answer}");
        assert_eq!(answer["detail"], "/scratch", "{answer}");
    }
    assert_eq!(mock.connections(), 0);

    // Explicit `"scratch": false` stays valid for reads, but refuses scenario before any lock.
    let mut non_scratch = t.pg_marker();
    non_scratch["scratch"] = json!(false);
    t.mark(&serde_json::to_vec(&non_scratch).unwrap());
    let described = t.run(&["describe"], &json!({}));
    assert_eq!(
        described.code, 0,
        "{} {}",
        described.stdout, described.stderr
    );
    let after_describe = mock.sqls().len();
    let out = t.run(&["scenario"], &json!({"domain":"work","steps":[step]}));
    assert_eq!(out.code, 1, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.starts_with("store_failure@"), "{}", out.stderr);

    // `"scratch": true` with a candidate schema still refuses before any lock or file write.
    let mut scratch = t.pg_marker();
    scratch["scratch"] = json!(true);
    t.mark(&serde_json::to_vec(&scratch).unwrap());
    let before = listing(&t.dir());
    let out = t.run(
        &["scenario"],
        &json!({"domain":"work","schema":file,"steps":[step]}),
    );
    assert_eq!(out.code, 1, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.starts_with("store_failure@"), "{}", out.stderr);
    assert_eq!(listing(&t.dir()), before);
    for sql in &mock.sqls()[after_describe..] {
        assert!(
            sql == "SET search_path = ''"
                || sql == "SELECT current_database()"
                || sql.contains("schema_installs ORDER BY version DESC"),
            "unexpected statement on refused scenario: {sql}"
        );
    }

    // `"scratch": true` without a candidate schema runs through `store.trial` and rolls back.
    let out = t.run(&["scenario"], &json!({"domain":"work","steps":[step]}));
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answer = answer_of(&out);
    assert_eq!(answer["status"], "ok", "{answer}");
    assert_eq!(answer["domain"], "work", "{answer}");
    assert_eq!(answer["candidate"], false, "{answer}");
    assert_eq!(answer["rolled_back"], true, "{answer}");
    assert_eq!(answer["steps"][0]["outcome"], "refused", "{answer}");
    assert_eq!(
        answer["steps"][0]["refusal"]["code"], "unknown_function",
        "{answer}"
    );
    assert_eq!(listing(&t.dir()), before);
    let sqls = mock.sqls();
    assert!(
        sqls.iter()
            .any(|s| s == "BEGIN ISOLATION LEVEL READ COMMITTED"),
        "{sqls:#?}"
    );
    assert!(
        sqls.iter()
            .any(|s| s == "LOCK TABLE \"work_pg\".schema_installs IN SHARE ROW EXCLUSIVE MODE"),
        "{sqls:#?}"
    );
    assert!(sqls.iter().any(|s| s == "SAVEPOINT ont_step"), "{sqls:#?}");
    assert!(sqls.iter().any(|s| s == "ROLLBACK"), "{sqls:#?}");
}

// spec: specs/ont/read-sql.md#R7
// spec: specs/ont/store-sql.md#R10
#[test]
fn get_head_after_history_prune_on_pg() {
    let sha = ont_pg::store::sha256_hex(FIXTURE);
    let ns = ont_core::Namespace {
        instance: "vps://palantirkc".into(),
        account: "root".into(),
    };
    let scope =
        serde_json::to_string(&ont_core::Scope::domain(ns, "work", BTreeMap::new()).unwrap())
            .unwrap();
    let head_fields = json!({
        "directory": {"kind": "value", "value": "/tmp/task1"},
        "state_sha256": {"kind": "value", "value": "abc"},
        "checkpoint_line": {"kind": "value", "value": "v2"}
    });
    let lineage = json!({"artifact_sha256": "a".repeat(64), "pointer": "/0"}).to_string();
    let history_cols = vec![
        ("sequence", 20),
        ("type", 25),
        ("key", 25),
        ("revision", 25),
        ("source_revision", 25),
        ("observed_at", 20),
        ("fresh_until", 20),
        ("change", 25),
        ("supersedes", 25),
        ("coverage", 25),
        ("fields", 25),
        ("lineage", 25),
        ("ingested_at", 20),
        ("schema_version", 20),
        ("sha256", 25),
    ];
    let head_cols = vec![
        ("fields", 25),
        ("revision", 25),
        ("sequence", 20),
        ("scope", 25),
        ("retracted", 16),
    ];
    let make_row = |seq: &str, rev: &str, change: &str, sup: Option<&str>, delta: Value| {
        vec![
            Some(seq.to_string()),
            Some("task".into()),
            Some("task1".into()),
            Some(rev.to_string()),
            Some(format!("s-{rev}")),
            Some("10".into()),
            Some("2000".into()),
            Some(change.to_string()),
            sup.map(str::to_string),
            Some("complete".into()),
            Some(delta.to_string()),
            Some(lineage.clone()),
            Some("15".into()),
            Some("1".into()),
            Some(sha.clone()),
        ]
    };

    // Case 1: pruned history whose first remaining row is an update; get
    // returns only the head with all fields from heads and counts the other
    // remaining row in older_omitted.
    let t = T::new();
    let pruned_rows = vec![
        make_row(
            "2",
            "r2",
            "update",
            Some("r1"),
            json!({"checkpoint_line": {"kind": "value", "value": "v1"}}),
        ),
        make_row(
            "3",
            "r3",
            "update",
            Some("r2"),
            json!({"checkpoint_line": {"kind": "value", "value": "v2"}}),
        ),
    ];
    let head_row = vec![
        Some(head_fields.to_string()),
        Some("r3".into()),
        Some("3".into()),
        Some(scope.clone()),
        Some("f".into()),
    ];
    let (hc, hrow, hist_c, hrows) = (
        head_cols.clone(),
        head_row.clone(),
        history_cols.clone(),
        pruned_rows,
    );
    let _mock = Mock::with_handler(&t, move |sql, database| {
        if sql.starts_with(
            "SELECT fields::text,revision,sequence,scope,retracted FROM \"work_pg\".heads",
        ) {
            return Reply::Rows(hc.clone(), vec![hrow.clone()]);
        }
        if sql.contains("FROM \"work_pg\".history h") {
            return Reply::Rows(hist_c.clone(), hrows.clone());
        }
        rule(sql, database, true)
    });
    t.mark(&serde_json::to_vec(&t.pg_marker()).unwrap());
    let out = t.run(&["get"], &task_get());
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answer = answer_of(&out);
    let obs = answer["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap();
    assert_eq!(obs.len(), 1, "{answer}");
    assert_eq!(obs[0]["fields"], head_fields, "{answer}");
    assert_eq!(answer["result"]["basis"]["older_omitted"], 1, "{answer}");

    // Case 2: first row is initial, but its fold differs from heads.fields;
    // get refuses store_failure.
    let t2 = T::new();
    let bad_rows = vec![make_row(
        "3",
        "r3",
        "initial",
        None,
        json!({
            "directory": {"kind": "value", "value": "/tmp/task1"},
            "state_sha256": {"kind": "value", "value": "abc"},
            "checkpoint_line": {"kind": "value", "value": "stale"}
        }),
    )];
    let _mock2 = Mock::with_handler(&t2, move |sql, database| {
        if sql.starts_with(
            "SELECT fields::text,revision,sequence,scope,retracted FROM \"work_pg\".heads",
        ) {
            return Reply::Rows(head_cols.clone(), vec![head_row.clone()]);
        }
        if sql.contains("FROM \"work_pg\".history h") {
            return Reply::Rows(history_cols.clone(), bad_rows.clone());
        }
        rule(sql, database, true)
    });
    t2.mark(&serde_json::to_vec(&t2.pg_marker()).unwrap());
    let out = t2.run(&["get"], &task_get());
    assert_eq!(out.code, 1, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.starts_with("store_failure@"), "{}", out.stderr);
}
