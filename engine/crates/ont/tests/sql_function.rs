//! Functions of kind sql and `ont fn --sql-store` (`specs/ont/fn.md` R23 to
//! R34): the page's synthetic domain `desk`, temporary directories only.
//! The calls run in process (`ont::run` with uid 0 passed, or the library
//! functions). Every test takes one lock: a script written by one test
//! thread must not be open for writing while another thread forks
//! (`ETXTBSY`).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::{FunctionDef, check_sql_text, codes};
use ont_sql::rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

const NOW: u64 = 1_000_000;

static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// A temporary root with a present store `p/store.sqlite` and an SQL store
/// directory `s`.
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-sql-fn-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("p")).unwrap();
        std::fs::create_dir_all(dir.join("s")).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(dir)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn store(&self) -> String {
        self.path("p").join("store.sqlite").display().to_string()
    }
    fn dir(&self) -> PathBuf {
        self.path("s")
    }
    fn file(&self) -> PathBuf {
        self.dir().join("desk.sqlite")
    }
    /// A shell script `name` with mode 0755.
    fn program(&self, name: &str, body: &str) -> String {
        let path = self.path(name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        file.sync_all().unwrap();
        drop(file);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const OPEN_TASKS_SQL: &str = "SELECT _key AS key, upper(title) AS title, ont_minutes(due, :now) AS late_minutes, ont_day(due) AS day FROM object_desk_task WHERE due >= :since AND (:word IS NULL OR instr(title, :word) > 0) ORDER BY due, _key LIMIT 100";

fn open_tasks() -> Value {
    json!({"kind":"sql","description":"Tasks due at or after a time, oldest first.",
        "parameters":{"since":{"type":"timestamp","required":true},"word":{"type":"string","required":false}},
        "returns":{"array":{"struct":{"key":"string","title":"string","late_minutes":"integer","day":"date"}}},
        "sql":OPEN_TASKS_SQL,"answer_bytes":65536})
}
fn total_minutes() -> Value {
    json!({"kind":"sql","parameters":{},"returns":"integer",
        "sql":"SELECT coalesce(sum(minutes), 0) FROM object_desk_task","answer_bytes":64})
}
fn grant(functions: Option<Value>) -> Value {
    let mut g = json!({"principal":"agent","scope":{},"read":["desk_task"],"derive":[],"actions":["create_task"]});
    if let Some(f) = functions {
        g["functions"] = f;
    }
    json!([g])
}

/// The page's schema `desk` with its two functions and `extra`, and `grants`.
fn desk_with(extra: Value, grants: Value) -> Value {
    let mut functions = json!({"open_tasks":open_tasks(),"total_minutes":total_minutes()});
    for (name, entry) in extra.as_object().unwrap() {
        functions[name] = entry.clone();
    }
    json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{"desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
            "properties":{"title":{"type":"string","required":true},
                "minutes":{"type":"integer","required":true},
                "due":{"type":"timestamp","required":true}}}},
        "action_types":{"create_task":{"parameters":{"title":{"type":"string","required":true},
            "minutes":{"type":"integer","required":true},"due":{"type":"timestamp","required":true}},
            "rules":[{"create_object":"desk_task","set":{"title":"$title","minutes":"$minutes","due":"$due"}}]}},
        "functions":functions,
        "grants":grants})
}
fn desk() -> Value {
    desk_with(json!({}), grant(None))
}

/// `ont` in process with uid 0: `option` is `--store` or `--sql-store`.
fn sub(option: &str, at: &str, args: &[&str], stdin: &[u8]) -> (i32, Value) {
    let now = NOW.to_string();
    let mut a: Vec<String> = [option, at, "--now", &now]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.extend(args.iter().map(|s| s.to_string()));
    let out = ont::run(&a, stdin, 0, 0);
    let value = serde_json::from_str(&out.stdout)
        .unwrap_or_else(|_| panic!("stdout {:?} stderr {:?}", out.stdout, out.stderr));
    (out.code, value)
}
fn sql(t: &Temp, args: &[&str], stdin: &[u8]) -> (i32, Value) {
    sub("--sql-store", t.dir().to_str().unwrap(), args, stdin)
}
fn present(t: &Temp, args: &[&str], stdin: &[u8]) -> (i32, Value) {
    sub("--store", &t.store(), args, stdin)
}
fn call_sql(t: &Temp, name: &str, request: Value) -> (i32, Value) {
    sql(t, &["fn", name], request.to_string().as_bytes())
}
fn call_present(t: &Temp, name: &str, request: Value) -> (i32, Value) {
    present(t, &["fn", name], request.to_string().as_bytes())
}

/// `schema` installed in the SQL store, as `tests/sql_action.rs` does.
fn install_sql(t: &Temp, schema: &Value) {
    ont_sql::Store::open(&t.dir())
        .unwrap()
        .install_schema(
            schema.to_string().as_bytes(),
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
}
/// `schema` installed in the present store by `ont schema install`.
fn install_present(t: &Temp, schema: &Value) {
    let file = t.path("schema.json");
    std::fs::write(&file, schema.to_string()).unwrap();
    let (code, out) = present(t, &["schema", "install", file.to_str().unwrap()], b"");
    assert_eq!(code, 0, "{out}");
}
/// One task created by `ont --sql-store DIR action apply`.
fn create_task(t: &Temp, title: &str, minutes: i64, due: i64) {
    let request = json!({"action_type":"create_task",
        "parameters":{"title":title,"minutes":minutes,"due":due},"request_id":format!("r-{title}").replace(' ', "-")});
    let (code, out) = sql(t, &["action", "apply"], request.to_string().as_bytes());
    assert_eq!(code, 0, "{out}");
    assert_eq!(out["result"]["outcome"], "applied", "{out}");
}
/// The three tasks of the answers below.
fn three_tasks(t: &Temp) {
    create_task(t, "Write report", 30, 1_000_600);
    create_task(t, "Read mail", 15, 900_000);
    create_task(t, "Write tests", 45, 1_086_400);
}
/// The key of the task titled `title`, read from its view.
fn key_of(t: &Temp, title: &str) -> String {
    let c = Connection::open_with_flags(t.file(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    c.query_row(
        "SELECT _key FROM object_desk_task WHERE title = ?1",
        [title],
        |r| r.get(0),
    )
    .unwrap()
}

/// A refusal: the shape of the other read commands' refusals.
fn refused(answer: &(i32, Value), code: &str) -> Value {
    let (exit, body) = answer;
    assert_eq!(*exit, 2, "{body}");
    assert_eq!(body["status"], "refused", "{body}");
    assert_eq!(body["code"], code, "{body}");
    assert!(body["trust_limit"].is_string(), "{body}");
    body.clone()
}
/// A refusal of a found function: it names the function and the domain.
fn refused_fn(answer: &(i32, Value), code: &str, name: &str) -> Value {
    let body = refused(answer, code);
    assert_eq!(body["function"], name, "{body}");
    assert_eq!(body["domain"], "desk", "{body}");
    body
}
fn answered(answer: &(i32, Value), name: &str) -> Value {
    let (exit, body) = answer;
    assert_eq!(*exit, 0, "{body}");
    let keys: BTreeSet<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from(["answer", "domain", "elapsed_ms", "function"]),
        "{body}"
    );
    assert_eq!(body["function"], name);
    assert_eq!(body["domain"], "desk");
    assert!(body["elapsed_ms"].is_u64(), "{body}");
    body["answer"].clone()
}
fn violations(answer: &Value) -> BTreeSet<(String, String)> {
    answer["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["code"].as_str().unwrap().to_string(),
                v["pointer"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}
/// `ont schema check` of `schema`.
fn check(t: &Temp, schema: &Value) -> (i32, Value) {
    let file = t.path("check.json");
    std::fs::write(&file, schema.to_string()).unwrap();
    present(t, &["schema", "check", file.to_str().unwrap()], b"")
}
fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn schema_check_takes_sql_functions() {
    // spec: specs/ont/fn.md#R23
    let _g = serial();
    let t = Temp::new();
    let (code, body) = check(&t, &desk());
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["clean"], true, "{body}");
    // The present core installs it too.
    install_present(&t, &desk());
    let sql_entry = |extra: Value| {
        let mut e = total_minutes();
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                e.as_object_mut().unwrap().remove(k);
            } else {
                e[k] = v.clone();
            }
        }
        e
    };
    let functions = json!({
        "bad_kind":{"kind":"query","parameters":{},"program":"/bin/true","answer_bytes":1,"timeout_ms":1},
        "kind_number":{"kind":1,"parameters":{},"program":"/bin/true","answer_bytes":1,"timeout_ms":1},
        "program_members":sql_entry(json!({"program":"/bin/true","timeout_ms":5})),
        "unknown_member":sql_entry(json!({"extra":true})),
        "no_returns":sql_entry(json!({"returns":null})),
        "bad_returns":sql_entry(json!({"returns":"text"})),
        "deep_returns":sql_entry(json!({"returns":{"array":{"struct":{"a":{"ref":"nothing"}}}}})),
        "no_sql":sql_entry(json!({"sql":null})),
        "sql_number":sql_entry(json!({"sql":3})),
        "sql_empty":sql_entry(json!({"sql":""})),
        "bad_bytes":sql_entry(json!({"answer_bytes":0})),
        "program_with_sql":{"parameters":{},"program":"/bin/true","answer_bytes":1,"timeout_ms":1,
            "sql":"SELECT 1","returns":"integer"},
        "explicit_program":{"kind":"program","parameters":{},"program":"/bin/true","answer_bytes":1,"timeout_ms":1}
    });
    let body = refused(
        &check(&t, &desk_with(functions, grant(None))),
        "schema_violation",
    );
    let f = |p: &str| ("invalid_function".to_string(), format!("/functions/{p}"));
    assert_eq!(
        violations(&body),
        BTreeSet::from([
            f("bad_kind/kind"),
            f("kind_number/kind"),
            f("program_members/program"),
            f("program_members/timeout_ms"),
            f("unknown_member/extra"),
            f("no_returns/returns"),
            f("bad_returns/returns"),
            f("deep_returns/returns"),
            f("no_sql/sql"),
            f("sql_number/sql"),
            f("sql_empty/sql"),
            f("bad_bytes/answer_bytes"),
            f("program_with_sql/sql"),
            f("program_with_sql/returns"),
        ])
    );
    // The declared form: an sql entry's `to_value` names its kind, a
    // program entry's is unchanged (no kind), `kind: program` reads as none.
    let def = FunctionDef::from_value(&open_tasks());
    assert!(def.faults().is_empty());
    assert_eq!(def.kind, ont_core::schema::FunctionKind::Sql);
    assert_eq!((def.program.as_str(), def.timeout_ms), ("", 0));
    assert_eq!(def.sql, OPEN_TASKS_SQL);
    assert_eq!(def.to_value(), open_tasks());
    let program = json!({"description":"d","parameters":{},"program":"/bin/true","answer_bytes":1,"timeout_ms":1});
    let def = FunctionDef::from_value(&program);
    assert_eq!(def.kind, ont_core::schema::FunctionKind::Program);
    assert_eq!((def.sql.as_str(), &def.returns), ("", &None));
    assert_eq!(def.to_value(), program);
    let mut explicit = program.clone();
    explicit["kind"] = json!("program");
    assert_eq!(FunctionDef::from_value(&explicit).to_value(), program);
}

#[test]
fn sql_text_form_is_checked() {
    // spec: specs/ont/fn.md#R24
    let _g = serial();
    let declared = BTreeSet::from(["since", "word"]);
    let invalid = Err(codes::INVALID_FUNCTION);
    let long_ok = format!("SELECT 1{}", " ".repeat(16_384 - 8));
    let too_long = format!("{long_ok} ");
    for (text, want) in [
        ("SELECT 1", Ok(())),
        ("select :since, :word, :now", Ok(())),
        ("  /* lead */ -- line\n SeLeCt 1 -- ; end", Ok(())),
        (
            "SELECT 'with;' AS \"WITH\", [with], `with`, 'it''s', \"a\"\"b\"",
            Ok(()),
        ),
        ("SELECT withx, x_with, a$b FROM v", Ok(())),
        ("SELECT $1", invalid),
        ("SELECT f((1), (2))", Ok(())),
        ("SELECT 1.5e3, 0x1f, @, $, :", Ok(())),
        ("SELECT é FROM object_t", Ok(())),
        (long_ok.as_str(), Ok(())),
        ("", invalid),
        (too_long.as_str(), invalid),
        ("-- only a comment", invalid),
        ("INSERT INTO heads VALUES (1)", invalid),
        ("(SELECT 1)", invalid),
        ("'SELECT' 1", invalid),
        ("WITH a AS (SELECT 1) SELECT * FROM a", invalid),
        ("SELECT * FROM (with)", invalid),
        ("SELECT 1; SELECT 2", invalid),
        ("SELECT 1;", invalid),
        ("SELECT ?", invalid),
        ("SELECT ?1", invalid),
        ("SELECT @since", invalid),
        ("SELECT $since", invalid),
        ("SELECT :other", invalid),
        ("SELECT 'open", invalid),
        ("SELECT \"open", invalid),
        ("SELECT `open", invalid),
        ("SELECT [open", invalid),
        ("SELECT 1 /* open", invalid),
        ("SELECT (1", invalid),
        ("SELECT 1)", invalid),
        ("SELECT 1) + (2", invalid),
    ] {
        assert_eq!(check_sql_text(text, &declared), want, "{text:?}");
    }
    // In a schema: one violation at the entry's `sql`.
    let t = Temp::new();
    let mut bad = total_minutes();
    bad["sql"] = json!("SELECT minutes FROM object_desk_task WHERE minutes > ?");
    let body = refused(
        &check(&t, &desk_with(json!({"bad":bad}), grant(None))),
        "schema_violation",
    );
    assert_eq!(
        violations(&body),
        BTreeSet::from([(
            "invalid_function".to_string(),
            "/functions/bad/sql".to_string()
        )])
    );
}

#[test]
fn limit_without_order_by_is_refused() {
    // spec: specs/ont/fn.md#R25
    let _g = serial();
    let none = BTreeSet::new();
    let unordered = Err(codes::SQL_LIMIT_WITHOUT_ORDER_BY);
    for (text, want) in [
        ("SELECT a FROM v ORDER BY a LIMIT 3", Ok(())),
        ("SELECT a FROM v order\n -- c\n by a limit 3", Ok(())),
        ("SELECT row_number() OVER (ORDER BY a) FROM v", Ok(())),
        (
            "SELECT * FROM (SELECT a FROM v ORDER BY a LIMIT 2) ORDER BY a LIMIT 1",
            Ok(()),
        ),
        ("SELECT a FROM v ORDER BY (a) LIMIT 1", Ok(())),
        (
            "SELECT * FROM (SELECT a FROM v ORDER BY a) LIMIT 3",
            unordered,
        ),
        ("SELECT x FROM v LIMIT 1", unordered),
        (
            "SELECT x FROM (SELECT x FROM v LIMIT 1) ORDER BY x",
            unordered,
        ),
        ("SELECT a FROM v ORDER (BY) LIMIT 1", unordered),
        ("SELECT a FROM v ORDER x BY a LIMIT 1", unordered),
        ("SELECT a FROM v LIMIT 1 ORDER BY a", unordered),
        ("SELECT 'ORDER BY' FROM v LIMIT 1", unordered),
        // The form's faults come first.
        ("SELECT x FROM v LIMIT ?", Err(codes::INVALID_FUNCTION)),
    ] {
        assert_eq!(check_sql_text(text, &none), want, "{text:?}");
    }
    let t = Temp::new();
    let mut bad = total_minutes();
    bad["sql"] = json!("SELECT minutes FROM object_desk_task LIMIT 1");
    let body = refused(
        &check(&t, &desk_with(json!({"bad":bad}), grant(None))),
        "schema_violation",
    );
    assert_eq!(
        violations(&body),
        BTreeSet::from([(
            "sql_limit_without_order_by".to_string(),
            "/functions/bad/sql".to_string()
        )])
    );
    // Not exempt for installed bytes either: an install is refused.
    let file = t.path("bad.json");
    std::fs::write(
        &file,
        desk_with(json!({"bad":bad}), grant(None)).to_string(),
    )
    .unwrap();
    refused(
        &present(&t, &["schema", "install", file.to_str().unwrap()], b""),
        "schema_violation",
    );
}

#[test]
fn describe_lists_sql_functions_with_kind_and_returns() {
    // spec: specs/ont/fn.md#R26
    let _g = serial();
    let t = Temp::new();
    let program = json!({"description":"A program.","parameters":{"word":{"type":"string","required":true}},
        "program":"/bin/true","answer_bytes":10,"timeout_ms":20});
    let schema = desk_with(json!({"echo":program}), grant(None));
    install_sql(&t, &schema);
    install_present(&t, &schema);
    for (code, body) in [
        present(&t, &["describe"], b"{}"),
        sql(&t, &["describe"], b"{}"),
    ] {
        assert_eq!(code, 0, "{body}");
        let functions = body["result"]["functions"].as_array().unwrap();
        let entry = |name: &str| {
            functions
                .iter()
                .find(|f| f["name"] == name)
                .unwrap()
                .clone()
        };
        assert_eq!(
            entry("open_tasks"),
            json!({"domain":"desk","name":"open_tasks",
                "description":"Tasks due at or after a time, oldest first.",
                "parameters":[
                    {"name":"since","description":null,"type":"timestamp","required":true},
                    {"name":"word","description":null,"type":"string","required":false}],
                "kind":"sql",
                "returns":{"array":{"struct":{"key":"string","title":"string","late_minutes":"integer","day":"date"}}},
                "answer_bytes":65536})
        );
        assert_eq!(
            entry("total_minutes"),
            json!({"domain":"desk","name":"total_minutes","description":null,"parameters":[],
                "kind":"sql","returns":"integer","answer_bytes":64})
        );
        // A program's entry is unchanged: no kind, its time limit.
        assert_eq!(
            entry("echo"),
            json!({"domain":"desk","name":"echo","description":"A program.",
                "parameters":[{"name":"word","description":null,"type":"string","required":true}],
                "answer_bytes":10,"timeout_ms":20})
        );
    }
}

#[test]
fn present_core_refuses_an_sql_function() {
    // spec: specs/ont/fn.md#R27
    let _g = serial();
    let t = Temp::new();
    install_present(&t, &desk());
    let body = refused_fn(
        &call_present(&t, "total_minutes", json!({})),
        "function_kind_unsupported",
        "total_minutes",
    );
    assert_eq!(body["kind"], "sql");
    // After the parameters are checked (R6).
    refused(
        &call_present(&t, "open_tasks", json!({"parameters":{"since":"soon"}})),
        "invalid_parameter",
    );
    // After the grant (R21): a role-checked domain that lists another function.
    let t2 = Temp::new();
    install_present(
        &t2,
        &desk_with(json!({}), grant(Some(json!(["open_tasks"])))),
    );
    refused_fn(
        &call_present(&t2, "total_minutes", json!({})),
        "not_granted",
        "total_minutes",
    );
    // `ont_fn` answers the same.
    let mut server = ont::mcp::Server::new(
        ont::mcp::Config {
            store: t.store().into(),
            now: Some(NOW),
            client: "test".into(),
            read_only: false,
        },
        &ont::cli::execute,
    );
    let response = server
        .handle_line(
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"ont_fn","arguments":{"name":"total_minutes"}}})
            .to_string()
            .as_bytes(),
        )
        .unwrap();
    assert_eq!(response["result"]["isError"], true, "{response}");
    let text: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["code"], "function_kind_unsupported", "{text}");
    assert_eq!(text["kind"], "sql");
}

#[test]
fn fn_takes_sql_store() {
    // spec: specs/ont/fn.md#R28
    let _g = serial();
    let t = Temp::new();
    let out = ont::run(&["help".to_string(), "fn".to_string()], &b""[..], 0, 0);
    let help: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(
        help["commands"][0]["options"],
        json!(["--sql-store"]),
        "{help}"
    );
    // Not with --store.
    let now = NOW.to_string();
    let both = ont::run(
        &strings(&[
            "--store",
            &t.store(),
            "--sql-store",
            t.dir().to_str().unwrap(),
            "--now",
            &now,
            "fn",
            "total_minutes",
        ]),
        &b"{}"[..],
        0,
        0,
    );
    let body: Value = serde_json::from_str(&both.stdout).unwrap();
    assert_eq!(body["code"], "invalid_argument", "{body}");
    assert_eq!(body["field"], "--sql-store", "{body}");
    // The request is parsed before the open.
    let missing = t.path("missing").display().to_string();
    refused(
        &sub("--sql-store", &missing, &["fn", "total_minutes"], b"[1]"),
        "invalid_request",
    );
    refused(
        &sub(
            "--sql-store",
            &missing,
            &["fn", "total_minutes"],
            b"{\"other\":1}",
        ),
        "invalid_request",
    );
    let body = refused(
        &sub("--sql-store", &missing, &["fn", "total_minutes"], b""),
        "store_not_found",
    );
    assert_eq!(body["path"], missing);
    install_sql(&t, &desk());
    assert_eq!(
        answered(&call_sql(&t, "total_minutes", json!({})), "total_minutes"),
        json!(0)
    );
    // Empty input is `{}`.
    assert_eq!(
        answered(&sql(&t, &["fn", "total_minutes"], b"  "), "total_minutes"),
        json!(0)
    );
    refused(&call_sql(&t, "nothing", json!({})), "unknown_function");
    refused(
        &call_sql(&t, "total_minutes", json!({"domain":"other"})),
        "unknown_function",
    );
    refused(
        &call_sql(
            &t,
            "open_tasks",
            json!({"parameters":{"since":1,"extra":1}}),
        ),
        "invalid_parameter",
    );
}

#[test]
fn sql_function_answers_from_one_snapshot() {
    // spec: specs/ont/fn.md#R29
    // spec: specs/ont/fn.md#R30
    let _g = serial();
    let t = Temp::new();
    install_sql(&t, &desk());
    three_tasks(&t);
    let report = key_of(&t, "Write report");
    let tests = key_of(&t, "Write tests");
    let both = json!([
        {"key":report,"title":"WRITE REPORT","late_minutes":-10,"day":"1970-01-12"},
        {"key":tests,"title":"WRITE TESTS","late_minutes":-1440,"day":"1970-01-13"}
    ]);
    let answer = answered(
        &call_sql(&t, "open_tasks", json!({"parameters":{"since":950_000}})),
        "open_tasks",
    );
    assert_eq!(answer, both);
    // An optional parameter given null is left out: bound as NULL.
    let answer = answered(
        &call_sql(
            &t,
            "open_tasks",
            json!({"parameters":{"since":950_000,"word":null}}),
        ),
        "open_tasks",
    );
    assert_eq!(answer, both);
    let answer = answered(
        &call_sql(
            &t,
            "open_tasks",
            json!({"parameters":{"since":950_000,"word":"tests"},"domain":"desk"}),
        ),
        "open_tasks",
    );
    assert_eq!(answer, json!([both[1]]));
    let answer = answered(
        &call_sql(&t, "open_tasks", json!({"parameters":{"since":2_000_000}})),
        "open_tasks",
    );
    assert_eq!(answer, json!([]));
    assert_eq!(
        answered(&call_sql(&t, "total_minutes", json!({})), "total_minutes"),
        json!(90)
    );
    // The answer's line is the one line of standard output.
    let out = ont::run(
        &strings(&[
            "--sql-store",
            t.dir().to_str().unwrap(),
            "--now",
            &NOW.to_string(),
            "fn",
            "total_minutes",
        ]),
        &b"{}"[..],
        0,
        0,
    );
    assert_eq!(out.stdout.lines().count(), 1);
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    // The value types of the answer: booleans, values and struct members.
    let typed = json!({
        "flags":{"kind":"sql","parameters":{},
            "returns":{"array":{"struct":{"title":"string","long":"boolean","minutes":"integer"}}},
            "sql":"SELECT title, minutes > 20 AS long, minutes FROM object_desk_task ORDER BY minutes","answer_bytes":4096},
        "titles":{"kind":"sql","parameters":{},"returns":{"array":"string"},
            "sql":"SELECT title FROM object_desk_task ORDER BY title","answer_bytes":4096},
        "listed":{"kind":"sql","parameters":{},"returns":{"array":"integer"},
            "sql":"SELECT json_group_array(minutes) FROM object_desk_task","answer_bytes":4096},
        "array_text":{"kind":"sql","parameters":{},"returns":{"array":"integer"},
            "sql":"SELECT '[1,2]'","answer_bytes":4096}
    });
    let t2 = Temp::new();
    install_sql(&t2, &desk_with(typed, grant(None)));
    three_tasks(&t2);
    assert_eq!(
        answered(&call_sql(&t2, "flags", json!({})), "flags"),
        json!([
            {"title":"Read mail","long":false,"minutes":15},
            {"title":"Write report","long":true,"minutes":30},
            {"title":"Write tests","long":true,"minutes":45}
        ])
    );
    assert_eq!(
        answered(&call_sql(&t2, "titles", json!({})), "titles"),
        json!(["Read mail", "Write report", "Write tests"])
    );
    // A function outside the list is refused even when its form is clean.
    let body = refused_fn(
        &call_sql(&t2, "listed", json!({})),
        "function_sql_refused",
        "listed",
    );
    assert_eq!(
        body["detail"],
        json!({"denied":"function","name":"json_group_array"})
    );
    // One row of a TEXT cell, its element type an integer: not JSON-parsed
    // for an array of scalars, so the answer's type does not hold.
    let body = refused_fn(
        &call_sql(&t2, "array_text", json!({})),
        "function_answer_invalid",
        "array_text",
    );
    assert_eq!(body["detail"], json!({"violation":"wrong_value_type"}));
}

#[test]
fn sql_function_refusals_and_bounds() {
    // spec: specs/ont/fn.md#R30
    let _g = serial();
    let t = Temp::new();
    let entry = |returns: Value, sql: &str, answer_bytes: u64| json!({"kind":"sql","parameters":{},"returns":returns,"sql":sql,"answer_bytes":answer_bytes});
    let items = json!({"items":{"type":{"array":"integer"},"required":true}});
    let mut rows = entry(
        json!({"array":"integer"}),
        "SELECT value FROM json_each(:items)",
        1_048_576,
    );
    rows["parameters"] = items.clone();
    let mut steps = entry(
        json!("integer"),
        "SELECT count(*) FROM json_each(:items) AS a, json_each(:items) AS b, json_each(:items) AS c",
        64,
    );
    steps["parameters"] = items;
    let extra = json!({
        "heads":entry(json!("string"), "SELECT key FROM heads", 64),
        "rand":entry(json!("integer"), "SELECT random()", 64),
        "nowhere":entry(json!("string"), "SELECT x FROM object_nothing", 64),
        "mismatch":entry(json!("integer"), "SELECT title FROM object_desk_task ORDER BY _key LIMIT 1", 64),
        "many":entry(json!("string"), "SELECT title FROM object_desk_task", 64),
        "none":entry(json!("string"), "SELECT title FROM object_desk_task WHERE 0", 64),
        "wide":entry(json!("string"), "SELECT title, minutes FROM object_desk_task ORDER BY _key LIMIT 1", 64),
        "twice":entry(json!({"struct":{"a":"string"}}), "SELECT title AS a, title AS a FROM object_desk_task ORDER BY _key LIMIT 1", 64),
        "blob":entry(json!("string"), "SELECT x'00' AS b", 64),
        "small":entry(json!({"array":"string"}), "SELECT title FROM object_desk_task ORDER BY due", 10),
        "rows":rows,
        "steps":steps
    });
    install_sql(&t, &desk_with(extra, grant(None)));
    three_tasks(&t);
    let detail = |name: &str, code: &str| {
        refused_fn(&call_sql(&t, name, json!({})), code, name)["detail"].clone()
    };
    assert_eq!(
        detail("heads", "function_sql_refused"),
        json!({"denied":"read","name":"heads"})
    );
    assert_eq!(
        detail("rand", "function_sql_refused"),
        json!({"denied":"function","name":"random"})
    );
    let prepare = detail("nowhere", "function_sql_refused");
    assert!(
        prepare["prepare"]
            .as_str()
            .is_some_and(|m| m.contains("object_nothing") && m.len() <= 200),
        "{prepare}"
    );
    assert_eq!(
        detail("mismatch", "function_answer_invalid"),
        json!({"violation":"wrong_value_type"})
    );
    assert_eq!(detail("many", "function_answer_invalid"), json!({"rows":3}));
    assert_eq!(detail("none", "function_answer_invalid"), json!({"rows":0}));
    assert_eq!(
        detail("wide", "function_answer_invalid"),
        json!({"columns":2})
    );
    assert_eq!(
        detail("twice", "function_answer_invalid"),
        json!({"column":"a"})
    );
    assert_eq!(
        detail("blob", "function_answer_invalid"),
        json!({"column":"b"})
    );
    let body = refused_fn(
        &call_sql(&t, "small", json!({})),
        "function_answer_too_large",
        "small",
    );
    assert_eq!(body["answer_bytes"], 10);
    let list = |n: usize| json!({"parameters":{"items":(0..n).collect::<Vec<_>>()}});
    assert_eq!(
        answered(&call_sql(&t, "rows", list(10_000)), "rows")
            .as_array()
            .map(Vec::len),
        Some(10_000)
    );
    let body = refused_fn(
        &call_sql(&t, "rows", list(10_001)),
        "function_row_bound",
        "rows",
    );
    assert_eq!(body["rows"], 10_000);
    let body = refused_fn(
        &call_sql(&t, "steps", list(1000)),
        "function_step_bound",
        "steps",
    );
    assert_eq!(body["steps"], 10_000_000);
    // The store reads as before.
    assert_eq!(
        answered(&call_sql(&t, "total_minutes", json!({})), "total_minutes"),
        json!(90)
    );
}

#[test]
fn program_function_runs_on_the_sql_core() {
    // spec: specs/ont/fn.md#R31
    let _g = serial();
    let t = Temp::new();
    let program = t.program(
        "where.sh",
        r#"input=$(cat)
printf '{"sql_store":"%s","store":"%s","read_only":"%s","input":%s}' "$ONT_FN_SQL_STORE" "${ONT_FN_STORE-unset}" "$ONT_FN_READ_ONLY" "$input""#,
    );
    let entry = json!({"parameters":{"word":{"type":"string","required":true}},
        "program":program,"answer_bytes":4096,"timeout_ms":10_000});
    install_sql(&t, &desk_with(json!({"where":entry}), grant(None)));
    create_task(&t, "Write report", 30, 1_000_600);
    let answer = answered(
        &call_sql(&t, "where", json!({"parameters":{"word":"hi"}})),
        "where",
    );
    let canonical = std::fs::canonicalize(t.dir()).unwrap();
    assert_eq!(
        answer,
        json!({"sql_store":canonical.display().to_string(),"store":"unset","read_only":"1",
            "input":{"word":"hi"}})
    );
    // The program's refusals are R7 to R12's.
    let t2 = Temp::new();
    let gone = t2.path("gone.sh").display().to_string();
    let slow = t2.program("slow.sh", "exec sleep 5");
    let entry = |program: &str, timeout_ms: u64| json!({"parameters":{},"program":program,"answer_bytes":64,"timeout_ms":timeout_ms});
    install_sql(
        &t2,
        &desk_with(
            json!({"gone":entry(&gone, 1000),"slow":entry(&slow, 200)}),
            grant(None),
        ),
    );
    let body = refused_fn(
        &call_sql(&t2, "gone", json!({})),
        "function_program_unusable",
        "gone",
    );
    assert_eq!(body["detail"], "not_found");
    let body = refused_fn(
        &call_sql(&t2, "slow", json!({})),
        "function_timeout",
        "slow",
    );
    assert_eq!(body["timeout_ms"], 200);
}

/// The rows of `fn_calls`, oldest first, as JSON objects.
fn fn_calls(t: &Temp) -> Vec<Value> {
    let c = Connection::open_with_flags(t.file(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut stmt = c
        .prepare("SELECT json_object('function',function,'kind',kind,'schema_version',schema_version,'schema_sha256',schema_sha256,'text_sha256',text_sha256,'actor',json(actor),'called_at',called_at,'parameters_sha256',parameters_sha256,'outcome',outcome,'code',code,'answer',answer,'answer_sha256',answer_sha256,'elapsed_ms',elapsed_ms,'action_seq',action_seq) FROM fn_calls ORDER BY seq")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
        .collect()
}
fn installed_sha256(t: &Temp) -> String {
    let c = Connection::open_with_flags(t.file(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    c.query_row("SELECT sha256 FROM schema_installs", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn each_call_appends_one_fn_calls_row() {
    // spec: specs/ont/fn.md#R32
    let _g = serial();
    let t = Temp::new();
    let program = t.program("echo.sh", "cat");
    let echo = json!({"parameters":{"word":{"type":"string","required":true}},
        "program":program,"answer_bytes":4096,"timeout_ms":10_000});
    // Role-checked: a grant lists open_tasks and echo, not total_minutes.
    install_sql(
        &t,
        &desk_with(
            json!({"echo":echo}),
            grant(Some(json!(["open_tasks", "echo"]))),
        ),
    );
    create_task(&t, "Write report", 30, 1_000_600);
    create_task(&t, "Read mail", 15, 900_000);
    let request = json!({"parameters":{"since":950_000}});
    let answer = answered(&call_sql(&t, "open_tasks", request), "open_tasks");
    refused_fn(
        &call_sql(&t, "total_minutes", json!({})),
        "not_granted",
        "total_minutes",
    );
    refused(
        &call_sql(&t, "open_tasks", json!({"parameters":{"since":"x"}})),
        "invalid_parameter",
    );
    assert_eq!(
        answered(
            &call_sql(&t, "echo", json!({"parameters":{"word":"hi"}})),
            "echo"
        ),
        json!({"word":"hi"})
    );
    // Before the find: no row.
    refused(&call_sql(&t, "nothing", json!({})), "unknown_function");
    refused(&call_sql(&t, "open_tasks", json!([])), "invalid_request");
    let rows = fn_calls(&t);
    assert_eq!(rows.len(), 4, "{rows:?}");
    let schema_sha256 = installed_sha256(&t);
    let answer_text = serde_json::to_string(&answer).unwrap();
    let first = &rows[0];
    assert_eq!(first["actor"]["client"], "cli", "{first}");
    assert_eq!(first["actor"]["claimed"], json!(["client"]), "{first}");
    assert!(first["actor"]["principal"].is_string(), "{first}");
    assert!(first["elapsed_ms"].is_u64(), "{first}");
    let mut fixed = first.clone();
    fixed["actor"] = json!(null);
    fixed["elapsed_ms"] = json!(null);
    assert_eq!(
        fixed,
        json!({"function":"open_tasks","kind":"sql","schema_version":1,
            "schema_sha256":schema_sha256,"text_sha256":sha256(OPEN_TASKS_SQL.as_bytes()),
            "actor":null,"called_at":NOW,"parameters_sha256":sha256(br#"{"since":950000}"#),
            "outcome":"answered","code":null,"answer":answer_text,
            "answer_sha256":sha256(answer_text.as_bytes()),"elapsed_ms":null,"action_seq":2})
    );
    let short = |r: &Value| {
        (
            r["function"].as_str().unwrap().to_string(),
            r["kind"].as_str().unwrap().to_string(),
            r["outcome"].as_str().unwrap().to_string(),
            r["code"].clone(),
            r["parameters_sha256"].as_str().unwrap().to_string(),
            r["action_seq"].clone(),
        )
    };
    assert_eq!(
        rows[1..].iter().map(short).collect::<Vec<_>>(),
        [
            (
                "total_minutes".to_string(),
                "sql".to_string(),
                "refused".to_string(),
                json!("not_granted"),
                sha256(b"{}"),
                Value::Null
            ),
            (
                "open_tasks".to_string(),
                "sql".to_string(),
                "refused".to_string(),
                json!("invalid_parameter"),
                sha256(br#"{"since":"x"}"#),
                Value::Null
            ),
            (
                "echo".to_string(),
                "program".to_string(),
                "answered".to_string(),
                Value::Null,
                sha256(br#"{"word":"hi"}"#),
                json!(2)
            ),
        ]
    );
    assert_eq!(rows[3]["text_sha256"], sha256(program.as_bytes()));
    assert_eq!(rows[1]["answer"], Value::Null);
    assert_eq!(rows[1]["answer_sha256"], Value::Null);
    // No refusals.jsonl beside either store on this core.
    assert!(!t.dir().join("refusals.jsonl").exists());
    assert!(!t.path("p").join("refusals.jsonl").exists());
    // A read-only call answers and appends nothing.
    let mut ctx = ont::Context::new(t.path("p").join("store.sqlite"), NOW);
    ctx.read_only = true;
    let req = ont::function::FnRequest::parse_stdin(
        "open_tasks",
        json!({"parameters":{"since":950_000}})
            .to_string()
            .as_bytes(),
    )
    .unwrap();
    match ont::function::call_sql(&ctx, &req, &t.dir()) {
        Ok(ont::Answer::Plain(line)) => assert_eq!(line["answer"], answer),
        _ => panic!("no answer"),
    }
    assert_eq!(fn_calls(&t).len(), 4);
}

#[test]
fn last_stderr_line_error_object_is_relayed() {
    // spec: specs/ont/fn.md#R33
    let _g = serial();
    let t = Temp::new();
    let pad = |n: usize| "x".repeat(n);
    // `{"code":"c","pad":""}` is 21 bytes.
    let exact = json!({"code":"c","pad":pad(4096 - 21)}).to_string();
    let over = json!({"code":"c","pad":pad(4097 - 21)}).to_string();
    assert_eq!((exact.len(), over.len()), (4096, 4097));
    let cases: Vec<(&str, String, Option<Value>)> = vec![
        (
            "coded",
            r#"echo noise >&2; echo '{"code":"bad_input","field":"/word"}' >&2; exit 3"#.into(),
            Some(json!({"code":"bad_input","field":"/word"})),
        ),
        (
            "blank_after",
            r#"printf '{"code":"late"}\n\n' >&2; exit 1"#.into(),
            Some(json!({"code":"late"})),
        ),
        (
            "exact",
            format!("printf '%s' '{exact}' >&2; exit 1"),
            Some(serde_json::from_str(&exact).unwrap()),
        ),
        ("over", format!("printf '%s' '{over}' >&2; exit 1"), None),
        (
            "plain_last",
            r#"echo '{"code":"early"}' >&2; echo 'plain words' >&2; exit 1"#.into(),
            None,
        ),
        (
            "no_code",
            r#"echo '{"message":"x"}' >&2; exit 1"#.into(),
            None,
        ),
        (
            "number_code",
            r#"echo '{"code":1}' >&2; exit 1"#.into(),
            None,
        ),
        ("array", r#"echo '["code"]' >&2; exit 1"#.into(), None),
        ("silent", "exit 1".into(), None),
    ];
    let mut functions = serde_json::Map::new();
    for (name, body, _) in &cases {
        let program = t.program(&format!("{name}.sh"), body);
        functions.insert(
            name.to_string(),
            json!({"parameters":{},"program":program,"answer_bytes":64,"timeout_ms":10_000}),
        );
    }
    let schema = desk_with(Value::Object(functions), grant(None));
    install_sql(&t, &schema);
    install_present(&t, &schema);
    for (name, _, error) in &cases {
        for answer in [
            call_present(&t, name, json!({})),
            call_sql(&t, name, json!({})),
        ] {
            let body = refused_fn(&answer, "function_failed", name);
            assert_eq!(body.get("error"), error.as_ref(), "{name}: {body}");
            assert!(body["detail"]["stderr_bytes"].is_u64(), "{body}");
        }
    }
}

#[test]
fn present_core_function_calls_are_unchanged() {
    // spec: specs/ont/fn.md#R34
    let _g = serial();
    let t = Temp::new();
    let echo = t.program("echo.sh", "cat");
    let fail = t.program("fail.sh", "echo 'not an object' >&2; exit 4");
    let entry = |program: &str| {
        json!({"description":"A program.","parameters":{"word":{"type":"string","required":true}},
            "program":program,"answer_bytes":4096,"timeout_ms":10_000})
    };
    let schema = desk_with(
        json!({"echo":entry(&echo),"fail":entry(&fail)}),
        grant(None),
    );
    install_present(&t, &schema);
    let answer = call_present(&t, "echo", json!({"parameters":{"word":"hi"}}));
    assert_eq!(answered(&answer, "echo"), json!({"word":"hi"}));
    let body = refused_fn(
        &call_present(&t, "fail", json!({"parameters":{"word":"hi"}})),
        "function_failed",
        "fail",
    );
    assert_eq!(body["detail"], json!({"exit":4,"stderr_bytes":14}));
    let keys: BTreeSet<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "status",
            "code",
            "detail",
            "function",
            "domain",
            "trust_limit"
        ])
    );
    // A program entry reads and writes back as before, with no kind.
    let def = FunctionDef::from_value(&entry(&echo));
    assert_eq!(def.to_value(), entry(&echo));
    // `ont describe` of the present core lists it as before.
    let (code, described) = present(&t, &["describe"], b"{}");
    assert_eq!(code, 0, "{described}");
    let listed = described["result"]["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "echo")
        .unwrap()
        .clone();
    assert_eq!(
        listed,
        json!({"domain":"desk","name":"echo","description":"A program.",
            "parameters":[{"name":"word","description":null,"type":"string","required":true}],
            "answer_bytes":4096,"timeout_ms":10_000})
    );
    // A role-checked refusal still appends its refusals.jsonl line.
    let t2 = Temp::new();
    let program = t2.program("echo.sh", "cat");
    install_present(
        &t2,
        &desk_with(
            json!({"echo":entry(&program)}),
            grant(Some(json!(["open_tasks"]))),
        ),
    );
    refused_fn(
        &call_present(&t2, "echo", json!({"parameters":{"word":"hi"}})),
        "not_granted",
        "echo",
    );
    let lines = std::fs::read_to_string(t2.path("p").join("refusals.jsonl")).unwrap();
    let line: Value = serde_json::from_str(lines.lines().last().unwrap()).unwrap();
    assert_eq!(line["function"], "echo");
    assert_eq!(line["code"], "not_granted");
    assert!(Path::new(&t2.store()).exists());
}
