//! Functions of kind sql on the second store core (`specs/ont/store-sql.md`
//! R16, R32 to R36): the synthetic domain `desk`, temporary directories only.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_core::schema::FunctionDef;
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use ont_sql::rusqlite::{Connection, OpenFlags};
use ont_sql::{
    ActionRow, Edit, FnCall, Install, MAX_SELECT_ROWS, SelectRefusal, SelectRows, SqlCell, Store,
    run_select, types_read,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1_000_000;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-sql-select-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn file(&self) -> PathBuf {
        self.0.join("desk.sqlite")
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The page's synthetic schema `desk`: one type, one action, two functions.
fn desk() -> Value {
    json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{"desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
            "properties":{"title":{"type":"string","required":true},
                "minutes":{"type":"integer","required":true},
                "due":{"type":"timestamp","required":true}}}},
        "action_types":{"create_task":{"parameters":{"title":{"type":"string","required":true},
            "minutes":{"type":"integer","required":true},"due":{"type":"timestamp","required":true}},
            "rules":[{"create_object":"desk_task","set":{"title":"$title","minutes":"$minutes","due":"$due"}}]}},
        "functions":{
            "open_tasks":{"kind":"sql","description":"Tasks due at or after a time, oldest first.",
                "parameters":{"since":{"type":"timestamp","required":true},"word":{"type":"string","required":false}},
                "returns":{"array":{"struct":{"key":"string","title":"string","late_minutes":"integer","day":"date"}}},
                "sql":"SELECT _key AS key, upper(title) AS title, ont_minutes(due, :now) AS late_minutes, ont_day(due) AS day FROM object_desk_task WHERE due >= :since AND (:word IS NULL OR instr(title, :word) > 0) ORDER BY due, _key LIMIT 100",
                "answer_bytes":65536},
            "total_minutes":{"kind":"sql","parameters":{},"returns":"integer",
                "sql":"SELECT coalesce(sum(minutes), 0) FROM object_desk_task","answer_bytes":64}},
        "grants":[{"principal":"agent","scope":{},"read":["desk_task"],"derive":[],"actions":["create_task"]}]})
}

fn store(t: &Temp) -> Store {
    let mut store = Store::open(&t.0).unwrap();
    store
        .install_schema(
            desk().to_string().as_bytes(),
            &Install {
                installed_at: 1,
                ..Install::default()
            },
        )
        .unwrap();
    store
}

/// One desk task appended directly to the file.
fn task(store: &mut Store, key: &str, title: &str, minutes: i64, due: i64) {
    let observation = Observation {
        revision: "r1".into(),
        source_revision: "s1".into(),
        observed_at: 10,
        fresh_until: 20,
        change: Change::Initial,
        supersedes: None,
        coverage: Coverage::Complete,
        fields: BTreeMap::from([
            ("title".to_string(), Knowledge::Value(json!(title))),
            ("minutes".to_string(), Knowledge::Value(json!(minutes))),
            ("due".to_string(), Knowledge::Value(json!(due))),
        ]),
        lineage: Lineage {
            artifact_sha256: "0".repeat(64),
            pointer: format!("/{key}"),
        },
    };
    let edit = Edit {
        object_type: "desk_task".into(),
        key: key.into(),
        scope: Scope::Domain {
            namespace: Namespace {
                instance: "test".into(),
                account: "root".into(),
            },
            domain: "desk".into(),
            keys: BTreeMap::new(),
        },
        observation,
        ingested_at: 30,
    };
    store.write("desk", |w| w.append(&edit)).unwrap();
}

/// A function of kind sql over `parameters` (each optional) with `sql`.
fn def(parameters: Value, sql: &str) -> FunctionDef {
    let def = FunctionDef::from_value(&json!({
        "kind":"sql","parameters":parameters,"returns":"string","sql":sql,"answer_bytes":1024
    }));
    assert!(def.faults().is_empty(), "{:?}", def.faults());
    def
}
fn optional(names: &[(&str, &str)]) -> Value {
    names
        .iter()
        .map(|(n, t)| (n.to_string(), json!({"type":t,"required":false})))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The SELECT of `def` in a snapshot of `desk`.
fn run(
    store: &Store,
    def: &FunctionDef,
    parameters: &[(&str, Value)],
) -> Result<SelectRows, SelectRefusal> {
    let snapshot = store.snapshot("desk").unwrap();
    let schema = store.schema_set().schema("desk").unwrap();
    let parameters: BTreeMap<String, Value> = parameters
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    run_select(snapshot.connection(), schema, def, &parameters, NOW)
}
fn declared(store: &Store, name: &str) -> FunctionDef {
    store.schema_set().schema("desk").unwrap().functions[name].clone()
}
fn text(s: &str) -> SqlCell {
    SqlCell::Text(s.into())
}
fn denied(action: &'static str, name: &str) -> SelectRefusal {
    SelectRefusal::Denied {
        action,
        name: Some(name.into()),
    }
}
fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn select_admits_views_json_each_and_listed_functions() {
    // spec: specs/ont/store-sql.md#R33
    let t = Temp::new();
    let mut store = store(&t);
    task(&mut store, "t1", "Write report", 30, 1_000_600);
    task(&mut store, "t2", "Read mail", 15, 900_000);
    let rows = run(
        &store,
        &declared(&store, "open_tasks"),
        &[("since", json!(950_000))],
    )
    .unwrap();
    assert_eq!(rows.columns, ["key", "title", "late_minutes", "day"]);
    assert_eq!(
        rows.rows,
        [vec![
            text("t1"),
            text("WRITE REPORT"),
            SqlCell::Integer(-10),
            text("1970-01-12")
        ]]
    );
    let rows = run(&store, &declared(&store, "total_minutes"), &[]).unwrap();
    assert_eq!(rows.rows, [vec![SqlCell::Integer(45)]]);
    // json_each over a parameter, and every listed function outside a view.
    let each = def(
        optional(&[("items", "string")]),
        "SELECT j.value FROM json_each(:items) AS j ORDER BY j.key",
    );
    let rows = run(&store, &each, &[("items", json!("[3,1]"))]).unwrap();
    assert_eq!(
        rows.rows,
        [vec![SqlCell::Integer(3)], vec![SqlCell::Integer(1)]]
    );
    let listed = def(
        json!({}),
        "SELECT json_extract('{\"a\":1}', '$.a'), length('ab'), lower('A'), upper('a'), substr('abc', 2), substring('abc', 1, 1), trim(' a '), ltrim(' a'), rtrim('a '), replace('ab', 'b', 'c'), instr('ab', 'b'), printf('%d', 7), format('%s', 'x'), char(65), unicode('A'), concat('a', 'b'), concat_ws('-', 'a', 'b'), 'ab' LIKE 'a%', 'ab' GLOB 'a*', abs(-2), round(1.5), sign(-3), max(1, 2), min(1, 2), coalesce(NULL, 1), ifnull(NULL, 2), nullif(1, 1), iif(1, 'y', 'n'), typeof(1), ont_minutes(0, 120), ont_day(0)",
    );
    let rows = run(&store, &listed, &[]).unwrap();
    assert_eq!(
        rows.rows,
        [vec![
            SqlCell::Integer(1),
            SqlCell::Integer(2),
            text("a"),
            text("A"),
            text("bc"),
            text("a"),
            text("a"),
            text("a"),
            text("a"),
            text("ac"),
            SqlCell::Integer(2),
            text("7"),
            text("x"),
            text("A"),
            SqlCell::Integer(65),
            text("ab"),
            text("a-b"),
            SqlCell::Integer(1),
            SqlCell::Integer(1),
            SqlCell::Integer(2),
            SqlCell::Real(2.0),
            SqlCell::Integer(-1),
            SqlCell::Integer(2),
            SqlCell::Integer(1),
            SqlCell::Integer(1),
            SqlCell::Integer(2),
            SqlCell::Null,
            text("y"),
            text("integer"),
            SqlCell::Integer(2),
            text("1970-01-01"),
        ]]
    );
    let aggregates = def(
        json!({}),
        "SELECT count(*), sum(minutes), total(minutes), avg(minutes), group_concat(_key) FROM (SELECT _key, minutes FROM object_desk_task ORDER BY _key)",
    );
    let rows = run(&store, &aggregates, &[]).unwrap();
    assert_eq!(
        rows.rows,
        [vec![
            SqlCell::Integer(2),
            SqlCell::Integer(45),
            SqlCell::Real(45.0),
            SqlCell::Real(22.5),
            text("t1,t2"),
        ]]
    );
}

#[test]
fn select_refuses_writes_attach_pragma_random_dates_and_tables() {
    // spec: specs/ont/store-sql.md#R33
    let t = Temp::new();
    let store = store(&t);
    for (sql, refusal) in [
        (
            "INSERT INTO heads(type) VALUES ('x')",
            denied("insert", "heads"),
        ),
        ("ATTACH 'other.db' AS other", denied("attach", "other.db")),
        ("PRAGMA user_version", denied("pragma", "user_version")),
        ("SELECT random()", denied("function", "random")),
        ("SELECT randomblob(4)", denied("function", "randomblob")),
        ("SELECT date('now')", denied("function", "date")),
        ("SELECT datetime(0)", denied("function", "datetime")),
        ("SELECT strftime('%s', 0)", denied("function", "strftime")),
        (
            "SELECT current_timestamp",
            denied("function", "current_timestamp"),
        ),
        ("SELECT '{\"a\":1}' ->> '$.a'", denied("function", "->>")),
        ("SELECT '{\"a\":1}' -> '$.a'", denied("function", "->")),
        (
            "SELECT key FROM json_tree('[1]')",
            denied("read", "json_tree"),
        ),
        ("SELECT * FROM heads", denied("read", "heads")),
        ("SELECT * FROM history", denied("read", "history")),
        (
            "SELECT * FROM sqlite_schema",
            denied("read", "sqlite_master"),
        ),
        ("SELECT * FROM action_log", denied("read", "action_log")),
        ("SELECT * FROM fn_calls", denied("read", "fn_calls")),
        (
            "SELECT * FROM schema_installs",
            denied("read", "schema_installs"),
        ),
        // The first denial is the one kept.
        (
            "SELECT random(), key FROM heads",
            denied("function", "random"),
        ),
    ] {
        assert_eq!(
            run(&store, &def(json!({}), sql), &[]),
            Err(refusal),
            "{sql}"
        );
    }
    // An unknown view is a prepare error, not a denial.
    let unknown = run(&store, &def(json!({}), "SELECT * FROM object_nothing"), &[]);
    assert!(
        matches!(&unknown, Err(SelectRefusal::Prepare(m)) if m.contains("object_nothing")),
        "{unknown:?}"
    );
    // The connection reads as before every refusal.
    let snapshot = store.snapshot("desk").unwrap();
    let heads: i64 = snapshot
        .connection()
        .query_row("SELECT count(*) FROM heads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(heads, 0);
}

#[test]
fn select_binds_parameters_and_now() {
    // spec: specs/ont/store-sql.md#R34
    let t = Temp::new();
    let store = store(&t);
    let all = def(
        optional(&[
            ("since", "timestamp"),
            ("word", "string"),
            ("flag", "boolean"),
            ("ratio", "decimal"),
            ("list", "string"),
            ("absent", "string"),
            ("nothing", "string"),
        ]),
        "SELECT :now, :since, :word, :flag, :ratio, :list, :absent, :nothing, typeof(:ratio)",
    );
    let rows = run(
        &store,
        &all,
        &[
            ("since", json!(5)),
            ("word", json!("hi")),
            ("flag", json!(true)),
            ("ratio", json!(0.5)),
            ("list", json!([1, {"b": 2, "a": 1}])),
            ("nothing", Value::Null),
        ],
    )
    .unwrap();
    assert_eq!(
        rows.rows,
        [vec![
            SqlCell::Integer(NOW as i64),
            SqlCell::Integer(5),
            text("hi"),
            SqlCell::Integer(1),
            SqlCell::Real(0.5),
            text("[1,{\"a\":1,\"b\":2}]"),
            SqlCell::Null,
            SqlCell::Null,
            text("real"),
        ]]
    );
    // A parameter used twice is bound once; the same value both times.
    let twice = def(optional(&[("since", "integer")]), "SELECT :since + :since");
    assert_eq!(
        run(&store, &twice, &[("since", json!(4))]).unwrap().rows,
        [vec![SqlCell::Integer(8)]]
    );
    // Out of i64, an undeclared name and a positional parameter.
    let big = def(optional(&[("since", "integer")]), "SELECT :since");
    assert_eq!(
        run(&store, &big, &[("since", json!(u64::MAX))]),
        Err(SelectRefusal::Prepare("value_out_of_range".into()))
    );
    for sql in ["SELECT :other", "SELECT ?1", "SELECT @since"] {
        let result = run(&store, &def(optional(&[("since", "integer")]), sql), &[]);
        assert!(
            matches!(result, Err(SelectRefusal::Prepare(_))),
            "{sql}: {result:?}"
        );
    }
}

#[test]
fn engine_time_functions_answer_minutes_and_days() {
    // spec: specs/ont/store-sql.md#R34
    let t = Temp::new();
    let store = store(&t);
    let days = def(
        json!({}),
        "SELECT ont_day(0), ont_day(951782400), ont_day(253402300799), ont_day(253402300800), ont_day(-1), ont_day('951782400'), ont_day(1.5), ont_day(NULL)",
    );
    assert_eq!(
        run(&store, &days, &[]).unwrap().rows,
        [vec![
            text("1970-01-01"),
            text("2000-02-29"),
            text("9999-12-31"),
            SqlCell::Null,
            SqlCell::Null,
            SqlCell::Null,
            SqlCell::Null,
            SqlCell::Null,
        ]]
    );
    let minutes = def(
        json!({}),
        "SELECT ont_minutes(0, 3600), ont_minutes(3600, 0), ont_minutes(0, 59), ont_minutes(59, 0), ont_minutes(-9223372036854775808, 9223372036854775807), ont_minutes('0', 60), ont_minutes(0, NULL), ont_minutes(0, :now)",
    );
    assert_eq!(
        run(&store, &minutes, &[]).unwrap().rows,
        [vec![
            SqlCell::Integer(60),
            SqlCell::Integer(-60),
            SqlCell::Integer(0),
            SqlCell::Integer(0),
            SqlCell::Null,
            SqlCell::Null,
            SqlCell::Null,
            SqlCell::Integer(NOW as i64 / 60),
        ]]
    );
}

#[test]
fn row_and_step_bounds_end_a_call() {
    // spec: specs/ont/store-sql.md#R35
    let t = Temp::new();
    let store = store(&t);
    let items = |n: usize| ("items", json!((0..n).collect::<Vec<_>>()));
    let each = def(
        optional(&[("items", "string")]),
        "SELECT value FROM json_each(:items)",
    );
    let rows = run(&store, &each, &[items(MAX_SELECT_ROWS)]).unwrap();
    assert_eq!(rows.rows.len(), MAX_SELECT_ROWS);
    assert_eq!(
        run(&store, &each, &[items(MAX_SELECT_ROWS + 1)]),
        Err(SelectRefusal::RowBound)
    );
    let cross = def(
        optional(&[("items", "string")]),
        "SELECT count(*) FROM json_each(:items) AS a, json_each(:items) AS b, json_each(:items) AS c",
    );
    let started = std::time::Instant::now();
    assert_eq!(
        run(&store, &cross, &[items(1000)]),
        Err(SelectRefusal::StepBound)
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(60));
    // After both bounds the same connection reads any table again.
    let snapshot = store.snapshot("desk").unwrap();
    let schema = store.schema_set().schema("desk").unwrap();
    let mut parameters = BTreeMap::new();
    parameters.insert("items".to_string(), json!((0..1000).collect::<Vec<_>>()));
    assert_eq!(
        run_select(snapshot.connection(), schema, &cross, &parameters, NOW),
        Err(SelectRefusal::StepBound)
    );
    let heads: i64 = snapshot
        .connection()
        .query_row("SELECT count(*) FROM heads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(heads, 0);
    let random: i64 = snapshot
        .connection()
        .query_row("SELECT typeof(random()) = 'integer'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(random, 1);
}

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
fn last_applied_seq_reads_the_snapshot() {
    // spec: specs/ont/store-sql.md#R36
    let t = Temp::new();
    let mut store = store(&t);
    assert_eq!(
        store.snapshot("desk").unwrap().last_applied_seq().unwrap(),
        None
    );
    assert_eq!(
        store
            .write("desk", |w| w.log_action(&action(Some("a1"))))
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .write("desk", |w| w.log_action(&action(None)))
            .unwrap(),
        2
    );
    let before = store.snapshot("desk").unwrap();
    assert_eq!(before.last_applied_seq().unwrap(), Some(1));
    store
        .write("desk", |w| w.log_action(&action(Some("a2"))))
        .unwrap();
    // The snapshot taken before keeps reading its own state.
    assert_eq!(before.last_applied_seq().unwrap(), Some(1));
    drop(before);
    assert_eq!(
        store.snapshot("desk").unwrap().last_applied_seq().unwrap(),
        Some(3)
    );
}

/// `fn_calls` of the format before R32.
const VERSION_ONE_FN_CALLS: &str = "CREATE TABLE fn_calls (
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 function TEXT COLLATE BINARY NOT NULL,
 schema_version INTEGER NOT NULL REFERENCES schema_installs(version),
 actor TEXT NOT NULL CHECK(json_valid(actor)),
 called_at INTEGER NOT NULL,
 parameters TEXT NOT NULL CHECK(json_valid(parameters)),
 answer TEXT CHECK(answer IS NULL OR json_valid(answer)),
 code TEXT,
 elapsed_ms INTEGER,
 CHECK((answer IS NULL) <> (code IS NULL))
)";

/// Make the domain file of `t` a file of `version` with the version-one
/// `fn_calls`, holding one row when `row`; the connection is closed (the
/// WAL checkpointed) before the answer.
fn downgrade(t: &Temp, version: i64, row: bool) {
    let c = Connection::open_with_flags(
        t.file(),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    c.execute_batch(&format!(
        "DROP TABLE fn_calls; {VERSION_ONE_FN_CALLS}; PRAGMA user_version = {version};"
    ))
    .unwrap();
    if row {
        c.execute_batch(
            "INSERT INTO fn_calls(function,schema_version,actor,called_at,parameters,answer) VALUES ('total_minutes',1,'{}',5,'{}','0')",
        )
        .unwrap();
    }
    c.close().unwrap();
}
fn fn_calls_sql(path: &Path) -> String {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    c.query_row(
        "SELECT sql FROM sqlite_schema WHERE name='fn_calls'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}
fn user_version(path: &Path) -> i64 {
    let c = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    c.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}
fn call(answer: Result<Value, String>) -> FnCall {
    FnCall {
        function: "total_minutes".into(),
        kind: "sql".into(),
        text_sha256: sha256(b"text"),
        actor: json!({"principal": "agent"}),
        called_at: 7,
        parameters_sha256: sha256(b"{}"),
        answer,
        elapsed_ms: 3,
        action_seq: Some(4),
    }
}

#[test]
fn version_one_file_is_upgraded_at_open() {
    // spec: specs/ont/store-sql.md#R32
    // spec: specs/ont/store-sql.md#R3
    // spec: specs/ont/store-sql.md#R8
    let fresh = Temp::new();
    drop(store(&fresh));
    let new_sql = fn_calls_sql(&fresh.file());
    assert_eq!(user_version(&fresh.file()), 2);
    // An empty fn_calls of a version-one file is replaced at open.
    let t = Temp::new();
    drop(store(&t));
    downgrade(&t, 1, false);
    assert_eq!(user_version(&t.file()), 1);
    let mut upgraded = Store::open(&t.0).unwrap();
    assert_eq!(user_version(&t.file()), 2);
    assert_eq!(fn_calls_sql(&t.file()), new_sql);
    upgraded
        .write("desk", |w| w.log_fn_call(&call(Ok(json!(0)))))
        .unwrap();
    drop(upgraded);
    // A second open finds version 2 and changes nothing.
    drop(Store::open(&t.0).unwrap());
    assert_eq!(fn_calls_sql(&t.file()), new_sql);
    // A version-one file with a row, or a file of another version, is
    // refused and its bytes stay as they were.
    for (version, row, code) in [
        (1, true, "store_upgrade_required"),
        (3, false, "store_failure"),
        (0, false, "store_failure"),
    ] {
        let t = Temp::new();
        drop(store(&t));
        downgrade(&t, version, row);
        let before = std::fs::read(t.file()).unwrap();
        let refusal = Store::open(&t.0).err().unwrap();
        assert_eq!(refusal.code, code, "{version} {row}");
        assert_eq!(std::fs::read(t.file()).unwrap(), before, "{version} {row}");
        assert_eq!(user_version(&t.file()), version);
    }
}

#[test]
fn fn_call_rows_hold_digests_and_bounded_answers() {
    // spec: specs/ont/store-sql.md#R16
    let t = Temp::new();
    let mut store = store(&t);
    let pin = store.schema_set().pin("desk").unwrap().clone();
    // A compact answer of exactly 8,192 bytes is kept; 8,193 keeps the digest only.
    let kept = json!("x".repeat(8190));
    let dropped = json!("x".repeat(8191));
    let sorted = json!({"b": 1, "a": [true, null]});
    let mut seqs = Vec::new();
    for answer in [
        Ok(kept.clone()),
        Ok(dropped.clone()),
        Ok(sorted),
        Err("function_sql_refused".to_string()),
    ] {
        seqs.push(
            store
                .write("desk", |w| w.log_fn_call(&call(answer)))
                .unwrap(),
        );
    }
    assert_eq!(seqs, [1, 2, 3, 4]);
    let c = store.reader("desk").unwrap();
    type Row = (
        (String, String, i64, String, String, String, i64),
        (
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            Option<i64>,
        ),
    );
    let mut stmt = c
        .prepare("SELECT function,kind,schema_version,schema_sha256,text_sha256,actor,called_at,parameters_sha256,outcome,code,answer,answer_sha256,elapsed_ms,action_seq FROM fn_calls ORDER BY seq")
        .unwrap();
    let rows: Vec<Row> = stmt
        .query_map([], |r| {
            Ok((
                (
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ),
                (
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                ),
            ))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let row = |outcome: &str,
               code: Option<&str>,
               answer: Option<String>,
               digest: Option<String>|
     -> Row {
        (
            (
                "total_minutes".to_string(),
                "sql".to_string(),
                1,
                pin.sha256.clone(),
                sha256(b"text"),
                "{\"principal\":\"agent\"}".to_string(),
                7,
            ),
            (
                sha256(b"{}"),
                outcome.to_string(),
                code.map(str::to_string),
                answer,
                digest,
                3,
                Some(4),
            ),
        )
    };
    let kept_text = kept.to_string();
    let dropped_text = dropped.to_string();
    assert_eq!(kept_text.len(), 8192);
    assert_eq!(dropped_text.len(), 8193);
    let sorted_text = "{\"a\":[true,null],\"b\":1}".to_string();
    assert_eq!(
        rows,
        [
            row(
                "answered",
                None,
                Some(kept_text.clone()),
                Some(sha256(kept_text.as_bytes()))
            ),
            row(
                "answered",
                None,
                None,
                Some(sha256(dropped_text.as_bytes()))
            ),
            row(
                "answered",
                None,
                Some(sorted_text.clone()),
                Some(sha256(sorted_text.as_bytes()))
            ),
            row("refused", Some("function_sql_refused"), None, None),
        ]
    );
    // A function the install does not declare, another kind, a digest that
    // is not 64 lowercase hex digits.
    let mut refused = |c: FnCall| {
        store
            .write("desk", |w| w.log_fn_call(&c))
            .err()
            .unwrap()
            .code
    };
    let mut unknown = call(Ok(json!(0)));
    unknown.function = "nothing".into();
    assert_eq!(refused(unknown), "unknown_function");
    let mut program = call(Ok(json!(0)));
    program.kind = "program".into();
    assert_eq!(refused(program), "invalid_fn_call");
    let mut upper = call(Ok(json!(0)));
    upper.text_sha256 = upper.text_sha256.to_uppercase();
    assert_eq!(refused(upper), "invalid_fn_call");
    let mut short = call(Ok(json!(0)));
    short.parameters_sha256.pop();
    assert_eq!(refused(short), "invalid_fn_call");
}

#[test]
fn types_read_answers_the_types_of_the_views_a_text_reads() {
    // spec: specs/ont/fn.md#R41
    let t = Temp::new();
    let schema = json!({"format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"root"},
        "object_types":{
            "desk_task":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"title":{"type":"string","required":true}}},
            "desk_note":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"task":{"type":{"ref":"desk_task"},"required":true}}},
            "desk_tag":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"label":{"type":"string","required":true}}}},
        "link_types":{"note_task":{"from":"desk_note","via":"task","to":"desk_task",
            "cardinality":"many_to_one","names":{"forward":"task","reverse":"notes"}}},
        "action_types":{},
        "grants":[{"principal":"agent","scope":{},"read":["desk_task"],"derive":[],"actions":[]}]});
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
    let snapshot = store.snapshot("desk").unwrap();
    let schema = store.schema_set().schema("desk").unwrap();
    let read = |sql: &str| types_read(snapshot.connection(), schema, &def(json!({}), sql));
    let set =
        |names: &[&str]| -> BTreeSet<String> { names.iter().map(|n| n.to_string()).collect() };
    // An object view: its type; a count reads the view's table through it.
    assert_eq!(
        read("SELECT count(*) FROM object_desk_task"),
        Ok(set(&["desk_task"]))
    );
    assert_eq!(
        read("SELECT title FROM object_desk_task ORDER BY title"),
        Ok(set(&["desk_task"]))
    );
    // A link view: the type of its `from`.
    assert_eq!(
        read("SELECT _from_key FROM link_note_task ORDER BY _from_key"),
        Ok(set(&["desk_note"]))
    );
    assert_eq!(
        read(
            "SELECT t._key FROM object_desk_task AS t JOIN link_note_task AS l ON l._to_key = t._key ORDER BY t._key"
        ),
        Ok(set(&["desk_note", "desk_task"]))
    );
    // `json_each` reads no view.
    assert_eq!(
        read("SELECT value FROM json_each('[1,2]') ORDER BY value"),
        Ok(set(&[]))
    );
    // A read of a table outside the views is denied, as `run_select` denies it.
    assert_eq!(
        read("SELECT count(*) FROM heads"),
        Err(denied("read", "heads"))
    );
    assert!(matches!(
        read("SELECT nope FROM object_desk_task"),
        Err(SelectRefusal::Prepare(_))
    ));
    // The hooks are gone: the connection reads `heads` after.
    let n: i64 = snapshot
        .connection()
        .query_row("SELECT count(*) FROM heads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}
