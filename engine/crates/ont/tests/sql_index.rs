//! `ont --sql-store DIR index` (`specs/ont/index.md` R44 to R47): the sources
//! of the schema language on the second store core, beside the present core.
//! Temporary directories only; every file and value is synthetic.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use ont_sql::rusqlite::{self, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The test schema of domain `site`: a `file_digest` source over three
/// literal paths and a `markdown_fields` source over notes.
const SITE: &str = r#"{"format":"ontology-schema/v1","domain":"site","version":1,"namespace":{"instance":"test","account":"root"},"scope_keys":[],"value_types":{},"sources":{"artifacts":{"kind":"file_digest","paths":["@DIR@/bin/a","@DIR@/bin/b","@DIR@/bin/c"],"complete_listing":true,"fresh_for_s":100},"notes":{"kind":"markdown_fields","glob":"@DIR@/notes/*/NOTE.md","head_lines":40,"complete_listing":true,"fresh_for_s":100}},"object_types":{"artifact":{"owner":{"source":"artifacts"},"primary_key":{"from":"/path"},"title":"path","properties":{"path":{"type":"string","required":true,"from":"/path"},"sha256":{"type":"string","required":true,"from":"/sha256"},"size":{"type":"integer","required":true,"from":"/size"},"mtime":{"type":"integer","required":true,"from":"/mtime"},"mode":{"type":"integer","required":true,"from":"/mode"}}},"note":{"owner":{"source":"notes"},"primary_key":{"from":"/dir"},"title":"label","properties":{"label":{"type":"string","required":true,"from":"/line1"},"owner":{"type":"string","required":false,"from":"/fields/Owner"},"count":{"type":"integer","required":false,"from":"/fields/Count","transform":"parse_integer"}}}},"link_types":{},"action_types":{},"functions":{},"grants":[{"principal":"agent","scope":{},"read":["artifact","note"],"derive":[],"actions":[]}]}"#;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ont-sql-index-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("notes")).unwrap();
        std::fs::create_dir_all(dir.join("sql")).unwrap();
        Self(dir)
    }
    fn store(&self) -> PathBuf {
        self.0.join("store.sqlite")
    }
    fn sql(&self) -> PathBuf {
        self.0.join("sql")
    }
    /// The site schema with `@DIR@` this directory, as a JSON value.
    fn site(&self) -> Value {
        serde_json::from_str(&SITE.replace("@DIR@", &self.0.display().to_string())).unwrap()
    }
    fn bin(&self, name: &str, bytes: &str) {
        std::fs::write(self.0.join("bin").join(name), bytes).unwrap();
    }
    fn note(&self, name: &str, text: &str) {
        let dir = self.0.join("notes").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("NOTE.md"), text).unwrap();
    }
    /// Install `schema` into the present store by `schema install`.
    fn install_present(&self, schema: &Value) {
        let file = self.0.join(format!(
            "{}-{}.json",
            schema["domain"].as_str().unwrap(),
            schema["version"]
        ));
        std::fs::write(&file, serde_json::to_vec(schema).unwrap()).unwrap();
        let (code, out) = run(
            &[
                "--store",
                &self.store().display().to_string(),
                "schema",
                "install",
                &file.display().to_string(),
            ],
            "",
        );
        assert_eq!(code, 0, "{out}");
    }
    /// Install `schema` into the second store by `install_schema`.
    fn install_sql(&self, schema: &Value) {
        ont_sql::Store::open(&self.sql())
            .unwrap()
            .install_schema(
                &serde_json::to_vec(schema).unwrap(),
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
    }
    fn install_both(&self, schema: &Value) {
        self.install_present(schema);
        self.install_sql(schema);
    }
    /// `ont --store` or `ont --sql-store` with `--now`: exit code and stdout.
    fn ont(&self, sql: bool, now: u64, args: &[&str], stdin: &str) -> (i32, String) {
        let (option, path) = if sql {
            ("--sql-store", self.sql())
        } else {
            ("--store", self.store())
        };
        let path = path.display().to_string();
        let now = now.to_string();
        let mut all = vec![option, path.as_str(), "--now", now.as_str()];
        all.extend_from_slice(args);
        run(&all, stdin)
    }
    /// `index` and `get` of each of `objects` on both cores at `now`: equal
    /// standard output and exit code; the index answer of the present core.
    fn alike(&self, now: u64, index: &[&str], objects: &[(&str, &str)]) -> (i32, Value) {
        let mut args = vec!["index"];
        args.extend_from_slice(index);
        let present = self.ont(false, now, &args, "");
        let sql = self.ont(true, now, &args, "");
        assert_eq!(sql, present, "index at {now}");
        for (object_type, key) in objects {
            let request = json!({"id":{"object_type":object_type,
                "namespace":{"instance":"test","account":"root"},"native_key":key}})
            .to_string();
            let a = self.ont(false, now, &["get"], &request);
            let b = self.ont(true, now, &["get"], &request);
            assert_eq!(b, a, "get {object_type} {key} at {now}");
        }
        (present.0, serde_json::from_str(present.1.trim()).unwrap())
    }
    /// A domain file of the second store, read-only.
    fn file(&self, domain: &str) -> rusqlite::Connection {
        rusqlite::Connection::open_with_flags(
            self.sql().join(format!("{domain}.sqlite")),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).display().to_string()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str], stdin: &str) -> (i32, String) {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let out = ont::run(&args, stdin.as_bytes(), 0, 0);
    assert_eq!(out.stderr, "", "{args:?}: {}", out.stderr);
    (out.code, out.stdout)
}
fn parse(text: &str) -> Value {
    serde_json::from_str(text.trim()).unwrap()
}
fn source<'a>(answer: &'a Value, name: &str) -> &'a Value {
    answer["result"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["source"] == name)
        .unwrap()
}
fn appended(entry: &Value) -> [u64; 4] {
    ["initial", "update", "refresh", "retraction"].map(|k| entry["appended"][k].as_u64().unwrap())
}
fn count(c: &rusqlite::Connection, sql: &str) -> i64 {
    c.query_row(sql, [], |r| r.get(0)).unwrap()
}
fn table(c: &rusqlite::Connection, sql: &str) -> Vec<Vec<rusqlite::types::Value>> {
    let mut stmt = c.prepare(sql).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| (0..n).map(|i| r.get(i)).collect())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn sql_index_writes_each_source_in_its_declaring_domain() {
    // spec: specs/ont/index.md#R44
    // spec: specs/ont/read-sql.md#R1
    let t = Temp::new();
    t.bin("a", "alpha");
    t.bin("b", "beta");
    t.note("n1", "# first\nOwner: lead\n");
    std::fs::create_dir_all(t.0.join("side")).unwrap();
    std::fs::write(t.0.join("side/x"), "x").unwrap();
    t.install_sql(&t.site());
    let side = json!({"format":"ontology-schema/v1","domain":"side","version":1,
        "namespace":{"instance":"test","account":"root"},"scope_keys":[],"value_types":{},
        "sources":{"side_files":{"kind":"file_digest","paths":[t.path("side/x")],
            "complete_listing":true,"fresh_for_s":100}},
        "object_types":{"side_file":{"owner":{"source":"side_files"},"primary_key":{"from":"/path"},
            "properties":{"sha256":{"type":"string","required":true,"from":"/sha256"}}}},
        "link_types":{},"action_types":{},"functions":{},
        "grants":[{"principal":"agent","scope":{},"read":["side_file"],"derive":[],"actions":[]}]});
    t.install_sql(&side);
    let (code, out) = t.ont(true, 10, &["index"], "");
    let answer = parse(&out);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["status"], "ok");
    let order: Vec<(&str, &str)> = answer["result"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["domain"].as_str().unwrap(), s["source"].as_str().unwrap()))
        .collect();
    assert_eq!(
        order,
        [
            ("side", "side_files"),
            ("site", "artifacts"),
            ("site", "notes")
        ]
    );
    assert_eq!(appended(source(&answer, "artifacts")), [2, 0, 0, 0]);
    assert_eq!(appended(source(&answer, "notes")), [1, 0, 0, 0]);
    assert_eq!(appended(source(&answer, "side_files")), [1, 0, 0, 0]);
    // Each file holds its own types' rows and no action or function row.
    let types = |domain: &str| -> Vec<Vec<rusqlite::types::Value>> {
        table(
            &t.file(domain),
            "SELECT DISTINCT type FROM history ORDER BY type",
        )
    };
    let text = |s: &str| vec![rusqlite::types::Value::Text(s.into())];
    assert_eq!(types("site"), [text("artifact"), text("note")]);
    assert_eq!(types("side"), [text("side_file")]);
    for domain in ["site", "side"] {
        let c = t.file(domain);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM action_log"), 0);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM action_edits"), 0);
        assert_eq!(count(&c, "SELECT COUNT(*) FROM fn_calls"), 0);
        assert_eq!(
            count(
                &c,
                "SELECT COUNT(*) FROM history WHERE ingested_at != 10 OR schema_version != 1"
            ),
            0
        );
    }
    for name in ["refusals.jsonl", "busy.jsonl"] {
        assert!(!t.sql().join(name).exists(), "{name}");
    }
    // The run lock: `DIR/index.lock`, mode 0600.
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(t.sql().join("index.lock"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    // Help lists the options of index.
    let (code, out) = run(&["help"], "");
    assert_eq!(code, 0);
    let help = parse(&out);
    let index = help["commands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["command"] == "index")
        .unwrap();
    assert_eq!(index["options"], json!(["--source", "--sql-store"]));
    // The request is checked before the open; a missing DIR has its path.
    let (code, out) = t.ont(true, 10, &["index", "--source", "nope"], "");
    let answer = parse(&out);
    assert_eq!(
        (code, answer["code"].as_str(), answer["field"].as_str()),
        (2, Some("unknown_source"), Some("/sources")),
        "{answer}"
    );
    let missing = t.path("none");
    let (code, out) = run(&["--sql-store", &missing, "--now", "10", "index"], "");
    let answer = parse(&out);
    assert_eq!(
        (code, answer["code"].as_str(), answer["path"].as_str()),
        (2, Some("store_not_found"), Some(missing.as_str())),
        "{answer}"
    );
    assert!(!Path::new(&missing).exists());
}

#[test]
fn sql_index_reads_heads_and_renews_in_the_transaction() {
    // spec: specs/ont/index.md#R45
    let t = Temp::new();
    t.bin("a", "alpha");
    t.bin("b", "beta");
    t.bin("c", "gamma");
    t.note("n1", "# first\nOwner: lead\n");
    t.note("n2", "# second\nCount: 2\n");
    t.install_sql(&t.site());
    let (code, out) = t.ont(true, 10, &["index"], "");
    assert_eq!(code, 0, "{out}");
    let c = t.file("site");
    let history = table(&c, "SELECT * FROM history ORDER BY sequence");
    let heads = table(&c, "SELECT * FROM heads ORDER BY type,key");
    drop(c);
    // Every head is stale at 500: each is renewed in place.
    let (code, out) = t.ont(true, 500, &["index"], "");
    let answer = parse(&out);
    assert_eq!(code, 0, "{answer}");
    for (name, n) in [("artifacts", 3), ("notes", 2)] {
        let entry = source(&answer, name);
        assert_eq!(entry["renewed"], n, "{name}");
        assert_eq!(appended(entry), [0; 4], "{name}");
        assert_eq!(entry["unchanged"], 0, "{name}");
    }
    let c = t.file("site");
    assert_eq!(
        table(&c, "SELECT * FROM heads ORDER BY type,key"),
        heads,
        "heads unchanged"
    );
    assert_eq!(
        count(&c, "SELECT COUNT(*) FROM history"),
        i64::try_from(history.len()).unwrap()
    );
    let times = table(
        &c,
        "SELECT h.observed_at,h.fresh_until,h.ingested_at FROM heads AS d JOIN history AS h ON h.sequence=d.sequence",
    );
    assert_eq!(times.len(), 5);
    use rusqlite::types::Value::Integer;
    for row in times {
        assert_eq!(row, [Integer(500), Integer(600), Integer(10)]);
    }
    // The same files later and fresh: unchanged.
    let (code, out) = t.ont(true, 550, &["index"], "");
    assert_eq!(code, 0, "{out}");
    assert_eq!(source(&parse(&out), "artifacts")["unchanged"], 3);
}

#[test]
fn a_refused_append_fails_the_source_alike_on_both_cores() {
    // spec: specs/ont/index.md#R46
    let t = Temp::new();
    t.bin("a", "alpha");
    t.note("n1", "# first\n");
    let mut schema = t.site();
    schema["object_types"]["note"]["properties"]["label"]["type"] = json!("integer");
    t.install_both(&schema);
    let present = t.ont(false, 10, &["index"], "");
    let sql = t.ont(true, 10, &["index"], "");
    assert_eq!(sql, present);
    assert_eq!(present.0, 2, "{}", present.1);
    let answer = parse(&present.1);
    assert_eq!(answer["status"], "source_failed");
    let notes = source(&answer, "notes");
    assert_eq!(notes["status"], "source_failed");
    assert_eq!(notes["code"], "schema_violation:wrong_value_type");
    assert_eq!(
        notes["cause"],
        "schema_violation:wrong_value_type@/fields/label"
    );
    assert_eq!(appended(notes), [0; 4]);
    let artifacts = source(&answer, "artifacts");
    assert_eq!(artifacts["status"], "ok");
    assert_eq!(appended(artifacts), [1, 0, 0, 0]);
    let c = t.file("site");
    assert_eq!(
        count(&c, "SELECT COUNT(*) FROM history WHERE type='note'"),
        0
    );
    assert_eq!(count(&c, "SELECT COUNT(*) FROM heads WHERE type='note'"), 0);
    assert_eq!(count(&c, "SELECT COUNT(*) FROM history"), 1);
}

#[test]
fn index_answers_alike_on_both_cores() {
    // spec: specs/ont/index.md#R47
    let t = Temp::new();
    t.bin("a", "alpha");
    t.bin("b", "beta");
    t.bin("c", "gamma");
    t.note("a", "# note a\nOwner: lead\nCount: 1\n");
    t.note("b", "# note b\n");
    let mut schema = t.site();
    t.install_both(&schema);
    let a = t.path("bin/a");
    let b = t.path("bin/b");
    let c = t.path("bin/c");
    let objects = [
        ("artifact", a.as_str()),
        ("artifact", b.as_str()),
        ("artifact", c.as_str()),
        ("note", "a"),
        ("note", "b"),
    ];
    let entries = |answer: &Value| -> Vec<(u64, u64, u64)> {
        ["artifacts", "notes"]
            .map(|n| {
                let e = source(answer, n);
                let a = appended(e);
                (
                    a[0] * 1000 + a[1] * 100 + a[2] * 10 + a[3],
                    e["renewed"].as_u64().unwrap(),
                    e["unchanged"].as_u64().unwrap(),
                )
            })
            .to_vec()
    };
    // 10: initial.
    let (code, answer) = t.alike(10, &[], &objects);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(entries(&answer), [(3000, 0, 0), (2000, 0, 0)]);
    // 20: update of note a's Owner and of bin/a's bytes.
    t.note("a", "# note a\nOwner: other\nCount: 1\n");
    t.bin("a", "alpha two");
    let (_, answer) = t.alike(20, &[], &objects);
    assert_eq!(entries(&answer), [(100, 0, 2), (100, 0, 1)]);
    // 30: refresh by bytes, an unmapped line in note b.
    t.note("b", "# note b\nunmapped prose\n");
    let (_, answer) = t.alike(30, &[], &objects);
    assert_eq!(entries(&answer), [(0, 0, 3), (10, 0, 1)]);
    // 35: on each core a refresh of note a with its head's fields and
    // coverage partial; 40: the index refreshes it by coverage.
    let id: ont_core::Id = serde_json::from_value(
        json!({"object_type":"note","namespace":{"instance":"test","account":"root"},"native_key":"a"}),
    )
    .unwrap();
    let head = ont_store::Store::open_schema_existing(&t.store())
        .unwrap()
        .head(&id)
        .unwrap()
        .unwrap();
    let mut obs = head.head.observation.clone();
    obs.supersedes = Some(obs.revision.clone());
    obs.revision = "r2@35".into();
    obs.change = ont_core::Change::Refresh;
    obs.coverage = ont_core::Coverage::Partial;
    obs.observed_at = 35;
    obs.fresh_until = 135;
    ont_store::Store::open_schema_existing_writable(&t.store())
        .unwrap()
        .append_schema(
            &[ont_store::Append {
                id: head.id.clone(),
                scope: head.scope.clone(),
                observation: obs.clone(),
            }],
            35,
        )
        .unwrap();
    ont_sql::Store::open(&t.sql())
        .unwrap()
        .write("site", |w| {
            w.append(&ont_sql::Edit {
                object_type: "note".into(),
                key: "a".into(),
                scope: head.scope.clone(),
                observation: obs.clone(),
                ingested_at: 35,
            })
        })
        .unwrap();
    let (_, answer) = t.alike(40, &[], &objects);
    assert_eq!(entries(&answer), [(0, 0, 3), (10, 0, 1)]);
    // 50: refresh by pin, version 2 installed on both.
    schema["version"] = json!(2);
    t.install_both(&schema);
    let (_, answer) = t.alike(50, &[], &objects);
    assert_eq!(entries(&answer), [(30, 0, 0), (20, 0, 0)]);
    // 500: renewal of every stale head.
    let (_, answer) = t.alike(500, &[], &objects);
    assert_eq!(entries(&answer), [(0, 3, 0), (0, 2, 0)]);
    // 600: retraction of bin/b and note b.
    std::fs::remove_file(t.0.join("bin/b")).unwrap();
    std::fs::remove_dir_all(t.0.join("notes/b")).unwrap();
    let (_, answer) = t.alike(600, &[], &objects);
    assert_eq!(entries(&answer), [(1, 0, 2), (1, 0, 1)]);
    // 700: note b back is initial again; the other heads are stale again.
    t.note("b", "# note b\n");
    let (code, answer) = t.alike(700, &[], &objects);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(entries(&answer), [(0, 2, 0), (1000, 1, 0)]);
    // One source by name too.
    let (code, _) = t.alike(710, &["--source", "notes"], &objects);
    assert_eq!(code, 0);
}

#[test]
fn converted_store_indexes_as_the_present_core() {
    // spec: specs/ont/index.md#R47
    // spec: specs/ont/convert.md#R1
    let t = Temp::new();
    t.bin("a", "alpha");
    t.bin("b", "beta");
    t.install_present(&t.site());
    let present = |now: u64| t.ont(false, now, &["index", "--source", "artifacts"], "");
    assert_eq!(present(10).0, 0);
    let (code, out) = present(5000);
    assert_eq!(code, 0, "{out}");
    assert_eq!(source(&parse(&out), "artifacts")["renewed"], 2);
    // The copy: `store convert` into a new directory.
    let dir = t.0.join("converted");
    let (code, out) = run(
        &[
            "--store",
            &t.store().display().to_string(),
            "store",
            "convert",
            &dir.display().to_string(),
        ],
        "",
    );
    assert_eq!(code, 0, "{out}");
    std::fs::remove_dir_all(t.sql()).unwrap();
    std::fs::rename(&dir, t.sql()).unwrap();
    t.bin("a", "alpha changed");
    std::fs::remove_file(t.0.join("bin/b")).unwrap();
    t.bin("c", "gamma");
    let (a, b, c) = (t.path("bin/a"), t.path("bin/b"), t.path("bin/c"));
    let (code, answer) = t.alike(
        6000,
        &["--source", "artifacts"],
        &[("artifact", &a), ("artifact", &b), ("artifact", &c)],
    );
    assert_eq!(code, 0, "{answer}");
    assert_eq!(appended(source(&answer, "artifacts")), [1, 1, 0, 1]);
}
