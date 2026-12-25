#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Render, describe and backup on the second store core
//! (`specs/ont/read-sql.md` R24 to R31): synthetic schemas written under each
//! test's temporary directory, the same bytes installed into a present store
//! and an SQL store, and the same observations appended to both in the same
//! order with the same `ingested_at`.
use ont_core::{Change, Coverage, Id, Knowledge, Lineage, Namespace, Observation, Scope};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1000;
const INGESTED: u64 = 15;
const ONT: &str = env!("CARGO_BIN_EXE_ont");
const BOARD: &[u8] = include_bytes!("fixtures/render-board.json");
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const STAMP: &str = "19700101T001640Z";

fn board() -> Value {
    serde_json::from_slice(BOARD).unwrap()
}
fn ns() -> Namespace {
    Namespace {
        instance: "test".into(),
        account: "root".into(),
    }
}
fn item(key: &str) -> Id {
    Id {
        object_type: "item".into(),
        namespace: ns(),
        native_key: key.into(),
    }
}
fn note(key: &str) -> Id {
    Id {
        object_type: "note".into(),
        namespace: ns(),
        native_key: key.into(),
    }
}
fn scope() -> Scope {
    Scope::domain(ns(), "board", BTreeMap::new()).unwrap()
}
fn val(v: Value) -> Knowledge {
    Knowledge::Value(v)
}
fn fields(title: &str, rank: i64) -> BTreeMap<String, Knowledge> {
    BTreeMap::from([
        ("title".into(), val(json!(title))),
        ("rank".into(), val(json!(rank))),
    ])
}
fn obs(fields: BTreeMap<String, Knowledge>, fresh_until: u64) -> Observation {
    Observation {
        revision: "r1".into(),
        source_revision: "s1".into(),
        observed_at: 10,
        fresh_until,
        change: Change::Initial,
        supersedes: None,
        coverage: Coverage::Complete,
        fields,
        lineage: Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: "/0".into(),
        },
    }
}
fn edit(id: &Id, observation: &Observation) -> ont_sql::Edit {
    ont_sql::Edit {
        object_type: id.object_type.clone(),
        key: id.native_key.clone(),
        scope: scope(),
        observation: observation.clone(),
        ingested_at: INGESTED,
    }
}
fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A present store `store.sqlite` and an SQL store `sql/` under one
/// temporary directory.
struct Pair(PathBuf);
impl Drop for Pair {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Pair {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-sql-render-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::fs::create_dir(root.join("sql")).unwrap();
        Pair(root)
    }
    fn store(&self) -> PathBuf {
        self.0.join("p")
    }
    fn dir(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
    fn file(&self, name: &str, bytes: &[u8]) -> String {
        std::fs::write(self.0.join(name), bytes).unwrap();
        self.path(name)
    }
    /// Install the same bytes into both cores, with or without a repository
    /// and a commit as provenance.
    fn install_with(&self, schema: &Value, provenance: Option<&str>) {
        let bytes = serde_json::to_vec_pretty(schema).unwrap();
        let name = format!(
            "{}-{}.schema.json",
            schema["domain"].as_str().unwrap(),
            schema["version"]
        );
        let file = self.file(&name, &bytes);
        let mut args = vec![
            "--store".to_string(),
            self.store().display().to_string(),
            "schema".into(),
            "install".into(),
            file,
        ];
        if let Some(repository) = provenance {
            args.extend([
                "--source-repository".to_string(),
                repository.to_string(),
                "--source-commit".into(),
                COMMIT.into(),
            ]);
        }
        let out = ont::run(&args, &b""[..], 0, 0);
        assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
        let mut sql = ont_sql::Store::open(&self.dir()).unwrap();
        sql.install_schema(
            &bytes,
            &ont_sql::Install {
                installed_at: 1,
                source_repository: provenance.map(str::to_string),
                source_commit: provenance.map(|_| COMMIT.to_string()),
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    }
    fn install(&self, schema: &Value) {
        self.install_with(schema, None);
    }
    /// Append the same observations of domain `board` to both cores.
    fn put(&self, entries: &[(Id, Observation)]) {
        self.put_present(entries);
        self.put_sql(entries);
    }
    fn put_present(&self, entries: &[(Id, Observation)]) {
        let mut sql = ont_sql::Store::open(&self.store()).unwrap();
        sql.write("board", |w| {
            for (id, observation) in entries {
                w.append(&edit(id, observation))?;
            }
            Ok(())
        })
        .unwrap();
    }
    fn put_sql(&self, entries: &[(Id, Observation)]) {
        let mut sql = ont_sql::Store::open(&self.dir()).unwrap();
        sql.write("board", |w| {
            for (id, observation) in entries {
                w.append(&edit(id, observation))?;
            }
            Ok(())
        })
        .unwrap();
    }
    /// `ont` in process on one core: (exit code, stdout).
    fn run_on(
        &self,
        core: &Path,
        sql: bool,
        now: u64,
        args: &[&str],
        stdin: &Value,
    ) -> (i32, String) {
        let mut all = vec![
            if sql { "--sql-store" } else { "--store" }.to_string(),
            core.display().to_string(),
            "--now".into(),
            now.to_string(),
        ];
        all.extend(args.iter().map(|s| s.to_string()));
        let out = ont::run(&all, stdin.to_string().as_bytes(), 0, 0);
        assert!(out.stderr.is_empty(), "{}", out.stderr);
        (out.code, out.stdout)
    }
    fn run(&self, sql: bool, now: u64, args: &[&str], stdin: &Value) -> (i32, String) {
        let core = if sql { self.dir() } else { self.store() };
        self.run_on(&core, sql, now, args, stdin)
    }
    fn one(&self, sql: bool, args: &[&str], stdin: &Value) -> (i32, Value) {
        let (code, out) = self.run(sql, NOW, args, stdin);
        (code, serde_json::from_str(&out).unwrap())
    }
    /// The answer of both cores, asserted equal (stdout and exit code).
    fn same_at(&self, now: u64, args: &[&str], stdin: &Value) -> (i32, Value) {
        let present = self.run(false, now, args, stdin);
        let sql = self.run(true, now, args, stdin);
        assert_eq!(present, sql, "{args:?} {stdin}");
        (present.0, serde_json::from_str(&present.1).unwrap())
    }
    fn same(&self, args: &[&str], stdin: &Value) -> (i32, Value) {
        self.same_at(NOW, args, stdin)
    }
    fn render_at(&self, now: u64, view: &str, args: Value) -> (i32, Value) {
        self.same_at(now, &["render"], &json!({"view":view,"args":args}))
    }
}

fn refused(answer: &Value, code: &str, field: &str) {
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(answer["code"], code, "{answer}");
    assert_eq!(answer["field"], field, "{answer}");
}
fn markdown(answer: &Value) -> &str {
    answer["markdown"].as_str().unwrap()
}

/// The board fixture with the table views of tests/render.rs: a column for
/// every cell form, descending order, a limit, arguments against a pattern,
/// a prefix and a reference argument, and a view over an unreadable type.
fn table_schema() -> Value {
    let mut s = board();
    s["value_types"] =
        json!({"day_text":{"base":"string","pattern":"^[0-9]{4}-[0-9]{2}-[0-9]{2}$"}});
    s["object_types"]["item"]["properties"]["day"] = json!({"type":{"value_type":"day_text"}});
    s["object_types"]["hidden"] = json!({"owner":"ontology","primary_key":{"from":"$action_id"},
        "properties":{"title":{"type":"string"}}});
    s["views"]["hidden_view"] = json!({"object_type":"hidden",
        "order":[{"property":"title","direction":"asc"}],"columns":[{"header":"Title","property":"title"}]});
    let names = [
        "$key",
        "title",
        "rank",
        "flag",
        "ref",
        "tags",
        "meta",
        "missing",
        "null",
        "blank",
        "unknown",
        "not_performed",
    ];
    let mut cells = s["views"]["items"].clone();
    cells["columns"] = Value::Array(
        names
            .iter()
            .map(|p| json!({"header":p,"property":p}))
            .collect(),
    );
    s["views"]["cells"] = cells;
    let mut desc = s["views"]["items"].clone();
    desc["order"] = json!([{"property":"rank","direction":"desc"}]);
    s["views"]["desc"] = desc;
    let mut limited = s["views"]["items"].clone();
    limited["limit"] = json!(1);
    s["views"]["limited"] = limited;
    for (name, args, filter) in [
        ("day_eq", json!(["when"]), json!({"eq":["day","$when"]})),
        ("day_ge", json!(["when"]), json!({"ge":["day","$when"]})),
        (
            "day_prefix",
            json!(["when"]),
            json!({"prefix":["day","$when"]}),
        ),
        ("ref_eq", json!(["key"]), json!({"eq":["ref","$key"]})),
    ] {
        let mut view = s["views"]["items"].clone();
        view["args"] = args;
        view["filter"] = filter;
        s["views"][name] = view;
    }
    s
}

#[test]
fn render_table_views_are_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R24
    // spec: specs/ont/read-sql.md#R25
    let p = Pair::new();
    p.install(&table_schema());
    let reference = "/synthetic/item-1";
    let mut day = fields("equal", 2);
    day.insert("day".into(), val(json!("2040-06-15")));
    let mut later = fields("after", 3);
    later.insert("day".into(), val(json!("2040-07-01")));
    let mut matched = fields("matched", 1);
    matched.insert("ref".into(), val(json!(item(reference))));
    let mut every = fields("pipe|\n<!--x-->", 42);
    every.extend([
        ("flag".into(), val(json!(true))),
        ("ref".into(), val(json!(item("self")))),
        ("tags".into(), val(json!(["one", "two"]))),
        ("meta".into(), val(json!({"x":"v"}))),
        ("missing".into(), Knowledge::Missing),
        ("null".into(), Knowledge::Null),
        ("blank".into(), Knowledge::Blank),
        ("unknown".into(), Knowledge::Unknown),
        ("not_performed".into(), Knowledge::NotPerformed),
    ]);
    p.put(&[
        (item("z"), obs(fields("last", 10), 2000)),
        (item("b"), obs(fields("equal", 2), 2000)),
        (item("a"), obs(day, 2000)),
        (item("after"), obs(later, 2000)),
        (item("match"), obs(matched, 2000)),
        (item("self"), obs(every, 20)),
    ]);
    // Ties by key, arguments, every cell form and its escaping, `(stale)`.
    let (code, answer) = p.render_at(NOW, "items", json!({}));
    assert_eq!(code, 0, "{answer}");
    assert!(
        markdown(&answer).starts_with(
            "<!-- ont:render items schema=board@1 -->\n| Key | Title | Rank |\n| --- | --- | --- |\n| match | matched | 1 |\n| a | equal | 2 |\n| b | equal | 2 |\n"
        ),
        "{answer}"
    );
    let (code, answer) = p.render_at(NOW, "cells", json!({}));
    assert_eq!(code, 0, "{answer}");
    assert!(markdown(&answer).contains("| self | pipe\\| <\\!--x--\\> (stale) | 42 (stale) | true (stale) | self (stale) | one, two (stale) | {\"x\":\"v\"} (stale) | (missing) | (null) | (blank) | (unknown) | (not_performed) |"), "{answer}");
    // A later `--now` makes every head stale on both cores.
    let (code, answer) = p.render_at(3000, "items", json!({}));
    assert_eq!(code, 0, "{answer}");
    assert!(markdown(&answer).contains("| z | last (stale) | 10 (stale) |"));
    let (_, answer) = p.render_at(NOW, "desc", json!({}));
    assert!(
        markdown(&answer).contains("| --- | --- | --- |\n| self |"),
        "{answer}"
    );
    let (_, answer) = p.render_at(NOW, "limited", json!({}));
    assert_eq!(answer["truncated"], true);
    assert!(markdown(&answer).contains("| (+5 more; limit 1) |  |  |\n<!-- /ont:render -->"));
    for (view, args, rows) in [
        ("named_items", json!({"title":"equal"}), 2),
        ("day_eq", json!({"when":"2040-06-15"}), 1),
        ("day_ge", json!({"when":"2040-06-15"}), 2),
        ("day_prefix", json!({"when":"2040-06"}), 1),
        ("ref_eq", json!({"key":reference}), 1),
    ] {
        let (code, answer) = p.render_at(NOW, view, args);
        assert_eq!((code, &answer["rows"]), (0, &json!(rows)), "{answer}");
    }
    // Argument refusals, a reference argument, `unavailable`.
    for (view, args, code) in [
        ("named_items", json!({}), "invalid_argument"),
        (
            "named_items",
            json!({"title":"equal","extra":"x"}),
            "invalid_argument",
        ),
        (
            "named_items",
            json!({"title":"bad value"}),
            "invalid_argument",
        ),
        ("day_eq", json!({"when":"2040-6-1"}), "invalid_argument"),
        (
            "ref_eq",
            json!({"key":"bad key"}),
            "reference_argument_unrepresentable",
        ),
        ("hidden_view", json!({}), "unavailable"),
        ("absent", json!({}), "unavailable"),
    ] {
        let (exit, answer) = p.render_at(NOW, view, args);
        assert_eq!((exit, answer["code"].as_str()), (2, Some(code)), "{answer}");
    }
    let (exit, answer) = p.same(&["render"], &json!({"view":"items","extra":1}));
    assert_eq!(
        (exit, answer["code"].as_str()),
        (2, Some("invalid_request"))
    );
}

/// The board fixture with a readable type `note`, the document `overview`
/// of `render.md` R53 and a document of lists.
fn document_schema() -> Value {
    let mut s = board();
    s["object_types"]["note"] = json!({"owner":"ontology","primary_key":{"from":"$action_id"},
        "properties":{"text":{"type":"string"},"item":{"type":{"ref":"item"}}}});
    s["grants"][0]["read"] = json!(["item", "note"]);
    s["views"]["overview"] = json!({"args":["title"],"blocks":[
        {"heading":"Items","table":{"object_type":"item","filter":{"eq":["title","$title"]},
            "order":[{"property":"rank","direction":"asc"}],
            "columns":[{"header":"Key","property":"$key"},{"header":"Rank","property":"rank"}]}},
        {"heading":"Notes","list":{"object_type":"note",
            "order":[{"property":"text","direction":"asc"}],"properties":["$key","text"]}}]});
    s["views"]["lists"] = json!({"blocks":[
        {"heading":"Empty","list":{"object_type":"note","filter":{"eq":["text","nothing"]},
            "order":[{"property":"text","direction":"asc"}],"properties":["text"]}},
        {"heading":"Cut | <!-- x -->","list":{"object_type":"item",
            "order":[{"property":"rank","direction":"asc"}],"properties":["$key","title","rank"],"limit":1}},
        {"heading":"Escaped","list":{"object_type":"note",
            "order":[{"property":"$key","direction":"asc"}],"properties":["$key","text"]}}]});
    s
}

#[test]
fn render_documents_are_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R24
    // spec: specs/ont/read-sql.md#R25
    let p = Pair::new();
    p.install(&document_schema());
    let text = |s: &str| BTreeMap::from([("text".to_string(), val(json!(s)))]);
    p.put(&[
        (item("z"), obs(fields("last", 10), 2000)),
        (item("b"), obs(fields("equal", 2), 2000)),
        (item("a"), obs(fields("equal", 2), 2000)),
        (note("n2"), obs(text("second"), 2000)),
        (note("n1"), obs(text("first"), 2000)),
        (
            note("e1"),
            obs(text("line\nbreak|pipe\\back<!--c-->"), 2000),
        ),
        (note("e2"), obs(text("old"), 20)),
        (
            note("e3"),
            obs(BTreeMap::from([("text".into(), Knowledge::Null)]), 2000),
        ),
    ]);
    let (code, answer) = p.render_at(NOW, "overview", json!({"title":"equal"}));
    assert_eq!(code, 0, "{answer}");
    assert!(
        markdown(&answer).starts_with(
            "<!-- ont:render overview title=equal schema=board@1 -->\n## Items\n| Key | Rank |\n| --- | --- |\n| a | 2 |\n| b | 2 |\n\n## Notes\n"
        ),
        "{answer}"
    );
    let (code, answer) = p.render_at(NOW, "lists", json!({}));
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["truncated"], true);
    let lists = markdown(&answer);
    for part in [
        "## Empty\n- (none)\n",
        "## Cut \\| <\\!-- x --\\>\n- a: equal: 2\n- (+2 more; limit 1)\n",
        "- e1: line break\\|pipe\\\\back<\\!--c--\\>\n- e2: old (stale)\n- e3: (null)\n",
    ] {
        assert!(lists.contains(part), "{lists}");
    }
    for args in [
        json!({}),
        json!({"title":"bad value"}),
        json!({"title":"equal","other":"x"}),
    ] {
        let (code, answer) = p.render_at(NOW, "overview", args);
        assert_eq!(
            (code, answer["code"].as_str()),
            (2, Some("invalid_argument"))
        );
    }
}

#[test]
fn render_check_and_write_are_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R24
    // spec: specs/ont/read-sql.md#R25
    let p = Pair::new();
    p.install(&board());
    p.put(&[
        (item("z"), obs(fields("last", 10), 2000)),
        (item("a"), obs(fields("equal", 2), 2000)),
    ]);
    let original = b"before\r\n<!-- ont:render items schema=board@0 -->\nold\n<!-- /ont:render -->\nmiddle\n<!-- ont:render named_items title=equal schema=board@0 -->\nold\n<!-- /ont:render -->\nafter\n";
    let file = p.file("check.md", original);
    // Drift, and the recorded count before the contents.
    let (code, answer) = p.same(&["render", "--check", &file], &json!({}));
    assert_eq!((code, answer["code"].as_str()), (2, Some("render_drift")));
    assert_eq!(answer["drift"].as_array().map(Vec::len), Some(2));
    let (code, answer) = p.same(
        &["render", "--check", &file, "--expect-blocks", "3"],
        &json!({}),
    );
    assert_eq!(
        (code, answer["code"].as_str()),
        (2, Some("render_block_count"))
    );
    // One copy of the same file per core.
    let present = p.file("present.md", original);
    let sql = p.file("sql.md", original);
    let preimages = p.path("");
    let write = |sql_core: bool, file: &str, view: &str, args: &[&str]| {
        let mut all = vec![
            "render",
            "--write",
            file,
            "--section",
            view,
            "--preimage-dir",
            preimages.as_str(),
        ];
        all.extend(args);
        p.one(sql_core, &all, &json!({}))
    };
    for (view, args) in [
        ("items", vec![]),
        ("named_items", vec!["--arg", "title=equal"]),
    ] {
        for changed in [true, false] {
            let (code_p, a) = write(false, &present, view, &args);
            let (code_s, b) = write(true, &sql, view, &args);
            assert_eq!((code_p, code_s), (0, 0), "{a} {b}");
            for member in ["status", "view", "changed", "rows"] {
                assert_eq!(a[member], b[member], "{member}: {a} {b}");
            }
            assert_eq!(a["changed"], changed);
            assert_eq!(
                std::fs::read(&present).unwrap(),
                std::fs::read(&sql).unwrap()
            );
        }
    }
    let written = std::fs::read_to_string(&sql).unwrap();
    assert!(
        written.contains("| a | equal | 2 |\n| z | last | 10 |"),
        "{written}"
    );
    assert!(written.starts_with("before\r\n") && written.ends_with("after\n"));
    // Clean on both cores, with and without the count.
    for args in [vec![], vec!["--expect-blocks", "2"]] {
        let mut all = vec!["render", "--check", sql.as_str()];
        all.extend(args);
        let (code, answer) = p.same(&all, &json!({}));
        assert_eq!(
            (code, answer),
            (0, json!({"status":"ok","blocks":2,"drift":[]}))
        );
    }
    // A missing DIR is the drift entry's refusal code.
    let (code, out) = p.run_on(
        &p.0.join("absent"),
        true,
        NOW,
        &["render", "--check", &sql],
        &json!({}),
    );
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!((code, answer["code"].as_str()), (2, Some("render_drift")));
    assert_eq!(answer["drift"][0]["refusal_code"], "store_not_found");
    assert_eq!(answer["drift"][0]["view"], "items");
}

#[test]
fn render_view_filter_has_no_null_rule_and_keeps_the_bound() {
    // spec: specs/ont/read-sql.md#R24
    // spec: specs/ont/read-sql.md#R25
    let p = Pair::new();
    let mut s = board();
    s["views"]["untitled"] = json!({"object_type":"item","filter":{"ne":["title","x"]},
        "order":[{"property":"rank","direction":"asc"}],"columns":[{"header":"Key","property":"$key"}]});
    p.install(&s);
    p.put(&[
        (
            item("a"),
            obs(BTreeMap::from([("rank".into(), val(json!(1)))]), 2000),
        ),
        (item("b"), obs(fields("y", 2), 2000)),
    ]);
    let (code, answer) = p.render_at(NOW, "untitled", json!({}));
    assert_eq!(code, 0, "{answer}");
    assert_eq!(
        markdown(&answer),
        "<!-- ont:render untitled schema=board@1 -->\n| Key |\n| --- |\n| b |\n<!-- /ont:render -->"
    );
    // The search of the second core reads the absent title as null (R11).
    let request = json!({"object_type":"item","where":{"ne":["title","x"]}});
    let (code, answer) = p.one(true, &["search"], &request);
    assert_eq!(code, 0, "{answer}");
    let keys: Vec<_> = answer["result"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"]["native_key"].clone())
        .collect();
    assert_eq!(keys, [json!("a"), json!("b")]);
    // SCAN_LIMIT + 1 heads exceed the shared bound on both cores.
    let p = Pair::new();
    p.install(&board());
    let entries: Vec<_> = (0..=ont::search::SCAN_LIMIT)
        .map(|i| {
            (
                item(&format!("k{i:05}")),
                obs(fields("bulk", i64::try_from(i).unwrap()), 2000),
            )
        })
        .collect();
    p.put(&entries);
    let (code, answer) = p.render_at(NOW, "items", json!({}));
    assert_eq!(
        (code, answer["code"].as_str()),
        (2, Some("result_too_large"))
    );
    assert!(answer.get("markdown").is_none(), "{answer}");
}

#[test]
fn render_pages_read_one_snapshot_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R24
    let p = Pair::new();
    let mut s = board();
    s["views"]["items"]["limit"] = json!(2);
    p.install(&s);
    let entries: Vec<_> = (0..1002)
        .map(|i| {
            (
                item(&format!("k{i:04}")),
                obs(fields("page", 1002 - i), 2000),
            )
        })
        .collect();
    p.put_sql(&entries);
    let dir = p.dir();
    ont::render::__set_between_pages_hook(move || {
        let mut sql = ont_sql::Store::open(&dir).unwrap();
        sql.write("board", |w| {
            w.append(&edit(&item("added"), &obs(fields("concurrent", 0), 2000)))
                .map(|_| ())
        })
        .unwrap();
    });
    let request = json!({"view":"items"});
    let (code, answer) = p.one(true, &["render"], &request);
    assert_eq!(code, 0, "{answer}");
    let block = markdown(&answer);
    assert!(!block.contains("concurrent"), "{block}");
    assert!(
        block.contains(
            "| k1001 | page | 1 |\n| k1000 | page | 2 |\n| (+1000 more; limit 2) |  |  |"
        ),
        "{block}"
    );
    let (code, answer) = p.one(true, &["render"], &request);
    assert_eq!(code, 0, "{answer}");
    assert!(
        markdown(&answer).contains(
            "| added | concurrent | 0 |\n| k1001 | page | 1 |\n| (+1001 more; limit 2) |"
        ),
        "{answer}"
    );
}

#[test]
fn sql_store_is_taken_by_describe_render_and_backup() {
    // spec: specs/ont/read-sql.md#R1
    // spec: specs/ont/read-sql.md#R2
    // spec: specs/ont/read-sql.md#R24
    // spec: specs/ont/read-sql.md#R26
    // spec: specs/ont/read-sql.md#R30
    let p = Pair::new();
    p.install(&board());
    let run = |args: &[&str]| {
        let out = ont::run(
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            &b"{}"[..],
            0,
            0,
        );
        assert!(out.stderr.is_empty(), "{}", out.stderr);
        (
            out.code,
            serde_json::from_str::<Value>(&out.stdout).unwrap(),
        )
    };
    let (code, help) = run(&["help"]);
    assert_eq!(code, 0);
    let command = |name: &str| {
        help["commands"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["command"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(
        command("describe")["options"],
        json!(["--sql-store", "--door-assertion-fd"])
    );
    assert_eq!(
        command("describe")["notes"],
        "{} is an index; domain or one scope (object_type, about?, action_type?, function?, view?: string|null) gives whole entries in pages (continuation?: string|null); names?: bool|null"
    );
    assert_eq!(command("backup")["options"], json!(["--sql-store"]));
    assert_eq!(
        command("render")["options"],
        json!([
            "--check",
            "--expect-blocks",
            "--write",
            "--section",
            "--preimage-dir",
            "--arg",
            "--sql-store",
            "--door-assertion-fd"
        ])
    );
    let dir = p.dir().display().to_string();
    let store = p.store().display().to_string();
    // `action list` takes no `--sql-store` (`mcp` and `serve` do, R1).
    let (code, answer) = run(&["--sql-store", &dir, "action", "list"]);
    assert_eq!(code, 2);
    refused(&answer, "invalid_argument", "--sql-store");
    for command in ["render", "backup", "describe"] {
        let (code, answer) = run(&["--store", &store, "--sql-store", &dir, command]);
        assert_eq!(code, 2);
        refused(&answer, "invalid_argument", "--sql-store");
        assert_eq!(
            answer["rule"],
            "use --store PATH or --sql-store DIR, not both"
        );
    }
    for command in ["describe", "render", "backup"] {
        let (_, answer) = run(&["--sql-store", &dir, command]);
        assert_ne!(answer["code"], "invalid_argument", "{command}: {answer}");
    }
}

/// A domain with an interface, links, actions with and without a rule on a
/// type, a function, a source-owned type, a hidden type and its view.
fn desk_schema() -> Value {
    json!({
        "format":"ontology-schema/v1","domain":"desk","version":1,
        "namespace":{"instance":"test","account":"desk"},
        "interfaces":{"named":{"description":"A named thing.",
            "properties":{"name":{"type":"string","required":false}}}},
        "object_types":{
            "card":{"description":"A card.","owner":"ontology","primary_key":{"from":"$action_id"},
                "title":"name","implements":["named"],
                "properties":{"name":{"type":"string","required":false},
                    "rank":{"type":"integer","required":false},
                    "lane":{"type":{"ref":"lane"},"required":false}}},
            "lane":{"owner":"ontology","primary_key":{"from":"$action_id"},"implements":["named"],
                "properties":{"name":{"type":"string","required":false}}},
            "entry":{"description":"A row of the source.","owner":{"source":"feed"},
                "primary_key":{"from":"/dir"},"title":"directory",
                "properties":{"directory":{"type":"string","required":true,"from":"/dir_path"}}},
            "vault":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"secret":{"type":"string","required":false}}}
        },
        "link_types":{"card_lane":{"from":"card","via":"lane","to":"lane","cardinality":"many_to_one",
            "names":{"forward":"lane","reverse":"cards"}}},
        "action_types":{
            "create_card":{"parameters":{"name":{"type":"string","required":true}},
                "rules":[{"create_object":"card","set":{"name":"$name"}}]},
            "create_lane":{"parameters":{"name":{"type":"string","required":true}},
                "rules":[{"create_object":"lane","set":{"name":"$name"}}]},
            "move_card":{"parameters":{"card":{"type":{"ref":"card"},"required":true},
                    "lane":{"type":{"ref":"lane"},"required":true}},
                "rules":[{"set_reference":{"object_type":"card","property":"lane","value":"$lane"}}]}
        },
        "functions":{"lookup":{"description":"A synthetic function.",
            "parameters":{"word":{"type":"string","required":true}},
            "program":"/bin/true","answer_bytes":64,"timeout_ms":1000}},
        "grants":[{"principal":"agent","read":["card","lane","entry"],
            "actions":["create_card","create_lane","move_card"]}],
        "views":{
            "cards":{"object_type":"card","order":[{"property":"rank","direction":"asc"}],
                "columns":[{"header":"Name","property":"name"}]},
            "lanes":{"object_type":"lane","order":[{"property":"name","direction":"asc"}],
                "columns":[{"header":"Name","property":"name"}]},
            "secrets":{"object_type":"vault","order":[{"property":"secret","direction":"asc"}],
                "columns":[{"header":"Secret","property":"secret"}]}
        },
        "sources":{"feed":{"kind":"markdown_fields","glob":"/tmp/ont-sql-render-fixture/*/STATE.md",
            "head_lines":40,"complete_listing":true,"fresh_for_s":3600}}
    })
}
fn desk_pair() -> Pair {
    let p = Pair::new();
    p.install_with(&board(), Some("example/board"));
    p.install_with(&desk_schema(), Some("example/desk"));
    p
}
/// `domains` of an index without the `whole_bytes` of each.
fn without_whole(domains: &Value) -> Value {
    let mut domains = domains.clone();
    for d in domains.as_array_mut().unwrap() {
        d.as_object_mut().unwrap().remove("whole_bytes");
    }
    domains
}
fn names(answer: &Value, list: &str) -> Vec<String> {
    answer["result"][list]
        .as_array()
        .unwrap_or_else(|| panic!("{list}: {answer}"))
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn describe_is_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R26
    let p = desk_pair();
    let (code, answer) = p.same(&["describe"], &json!({}));
    assert_eq!(code, 0, "{answer}");
    let domains = &answer["result"]["domains"];
    assert_eq!(domains[0]["domain"], "board");
    assert_eq!(domains[0]["repository"], "example/board");
    assert_eq!(domains[1]["repository"], "example/desk");
    assert_eq!(domains[1]["commit"], COMMIT);
    assert_eq!(names(&answer, "interfaces"), ["named"]);
    assert_eq!(names(&answer, "functions"), ["lookup"]);
    assert_eq!(names(&answer, "sources"), ["feed"]);
    assert_eq!(
        names(&answer, "views"),
        ["items", "named_items", "cards", "lanes"]
    );
    for request in [
        json!({"domain":"desk"}),
        json!({"domain":"board","op":"describe"}),
        json!({"object_type":"card"}),
        json!({"object_type":"named"}),
        json!({"object_type":"vault"}),
        json!({"op":null,"domain":null,"object_type":null}),
    ] {
        let (code, answer) = p.same(&["describe"], &request);
        assert_eq!(code, 0, "{request}: {answer}");
    }
    for (request, code, field) in [
        (json!({"domain":"absent"}), "unknown_domain", "/domain"),
        (json!({"op":"get"}), "invalid_request", "/op"),
        (json!({"extra":1}), "invalid_request", "/extra"),
        (json!({"domain":1}), "invalid_request", "/domain"),
    ] {
        let (exit, answer) = p.same(&["describe"], &request);
        assert_eq!(exit, 2);
        refused(&answer, code, field);
    }
}

#[test]
fn describe_about_and_names_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R27
    // spec: specs/ont/read-sql.md#R28
    let p = desk_pair();
    let describe = |request: Value| {
        let (code, answer) = p.one(true, &["describe"], &request);
        assert_eq!(code, 0, "{request}: {answer}");
        answer
    };
    let all = describe(json!({}));
    let card = describe(json!({"about":"card"}));
    assert_eq!(names(&card, "object_types"), ["card"]);
    assert_eq!(names(&card, "link_types"), ["card_lane"]);
    assert_eq!(names(&card, "action_types"), ["create_card", "move_card"]);
    assert_eq!(names(&card, "views"), ["cards"]);
    assert_eq!(card["result"]["functions"], json!([]));
    assert_eq!(card["result"]["sources"], json!([]));
    assert!(card["result"].get("interfaces").is_none(), "{card}");
    // `{}` is the index (R40): its domains carry `whole_bytes` besides.
    assert_eq!(
        card["result"]["domains"],
        without_whole(&all["result"]["domains"])
    );
    assert_eq!(card["schema"], all["schema"]);
    assert_eq!(
        card["authorization_revision"],
        all["authorization_revision"]
    );
    // The link into the type, the action with a rule on it only.
    let lane = describe(json!({"about":"lane"}));
    assert_eq!(names(&lane, "link_types"), ["card_lane"]);
    assert_eq!(names(&lane, "action_types"), ["create_lane"]);
    assert_eq!(names(&lane, "views"), ["lanes"]);
    let entry = describe(json!({"about":"entry"}));
    assert_eq!(names(&entry, "object_types"), ["entry"]);
    assert_eq!(names(&entry, "sources"), ["feed"]);
    assert_eq!(entry["result"]["action_types"], json!([]));
    // A full entry and its name-only form, in the same order.
    let named = describe(json!({"names":true}));
    for list in [
        "object_types",
        "interfaces",
        "link_types",
        "action_types",
        "functions",
        "sources",
        "views",
    ] {
        let expected: Vec<Value> = all["result"][list]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| json!({"domain":e["domain"],"name":e["name"]}))
            .collect();
        assert!(!expected.is_empty(), "{list}");
        assert_eq!(named["result"][list], json!(expected), "{list}");
    }
    assert_eq!(named["result"]["domains"], card["result"]["domains"]);
    let both = describe(json!({"about":"card","names":true,"domain":"desk"}));
    assert_eq!(
        both["result"]["action_types"],
        json!([{"domain":"desk","name":"create_card"},{"domain":"desk","name":"move_card"}])
    );
    assert!(both["result"].get("interfaces").is_none());
    assert_eq!(
        describe(json!({"names":false})).to_string(),
        all.to_string()
    );
    // An unknown or unreadable type, or an interface, lists nothing.
    for about in ["absent", "vault", "named"] {
        let answer = describe(json!({"about":about}));
        for list in [
            "object_types",
            "link_types",
            "action_types",
            "functions",
            "sources",
            "views",
        ] {
            assert_eq!(answer["result"][list], json!([]), "{about} {list}");
        }
        assert!(answer["result"].get("interfaces").is_none());
    }
    let (code, answer) = p.one(
        true,
        &["describe"],
        &json!({"about":"card","object_type":"card"}),
    );
    assert_eq!(code, 2);
    refused(&answer, "invalid_request", "/about");
    assert_eq!(answer["rule"], "object_type or about, not both");
    let (code, answer) = p.one(true, &["describe"], &json!({"names":"yes"}));
    assert_eq!(code, 2);
    refused(&answer, "invalid_request", "/names");
}

#[test]
fn describe_about_and_names_work_via_store_flag() {
    // spec: specs/ont/read-sql.md#R29
    let p = desk_pair();
    for request in [json!({"about":"card"}), json!({"names":true})] {
        p.same(&["describe"], &request);
    }
    let (code, answer) = p.one(false, &["describe"], &json!({}));
    assert_eq!(code, 0, "{answer}");
    let (code, answer) = p.one(false, &["render"], &json!({"view":"items"}));
    assert_eq!(code, 0, "{answer}");
    let (code, answer) = p.one(false, &["backup"], &json!({}));
    assert_eq!(code, 0, "{answer}");
    assert!(answer["result"]["files"].is_array(), "{answer}");
}

/// The entry lists of a describe answer, in page order (`read-sql.md` R41).
const LISTS: [&str; 7] = [
    "object_types",
    "interfaces",
    "link_types",
    "action_types",
    "functions",
    "sources",
    "views",
];
const BOUND: usize = ont::describe::MAX_ANSWER_BYTES;

/// A domain whose whole answer passes the bound: 120 action types with long
/// descriptions (a first line of 200 bytes and a second line) and parameters,
/// a type, a link, a function and a view; with `huge`, also an action whose
/// entry alone passes the bound (800 parameters of 300-byte descriptions).
fn big_schema(huge: bool) -> Value {
    let long = |i: usize| format!("{} {i}\nA second line.", "é".repeat(100));
    let mut actions = serde_json::Map::new();
    let mut granted = vec![];
    let rules = json!([{"create_object":"thing","set":{"name":"$name"}}]);
    for i in 0..120 {
        let name = format!("act_{i:03}");
        let mut parameters = serde_json::Map::new();
        for j in 0..5 {
            parameters.insert(
                format!("p{j}"),
                json!({"type":"string","required":false,"description":"x".repeat(200)}),
            );
        }
        parameters.insert("name".into(), json!({"type":"string","required":true}));
        actions.insert(
            name.clone(),
            json!({"description":long(i),"parameters":parameters,"rules":rules}),
        );
        granted.push(name);
    }
    if huge {
        let mut parameters = serde_json::Map::new();
        for j in 0..800 {
            parameters.insert(
                format!("p{j:03}"),
                json!({"type":"string","required":false,"description":"y".repeat(300)}),
            );
        }
        parameters.insert("name".into(), json!({"type":"string","required":true}));
        actions.insert(
            "huge".into(),
            json!({"description":"Many parameters.","parameters":parameters,"rules":rules}),
        );
        granted.push("huge".into());
    }
    json!({
        "format":"ontology-schema/v1","domain":"big","version":1,
        "namespace":{"instance":"test","account":"big"},
        "object_types":{"thing":{"description":long(0),"owner":"ontology",
            "primary_key":{"from":"$action_id"},"title":"name",
            "properties":{"name":{"type":"string","required":false},
                "other":{"type":{"ref":"thing"},"required":false}}}},
        "link_types":{"thing_other":{"from":"thing","via":"other","to":"thing",
            "cardinality":"many_to_one","names":{"forward":"other","reverse":"others"}}},
        "action_types":actions,
        "functions":{"look":{"description":"A synthetic function.",
            "parameters":{"word":{"type":"string","required":true}},
            "program":"/bin/true","answer_bytes":64,"timeout_ms":1000}},
        "grants":[{"principal":"agent","read":["thing"],"actions":granted}],
        "views":{"things":{"object_type":"thing","order":[{"property":"name","direction":"asc"}],
            "columns":[{"header":"Name","property":"name"}]}}
    })
}

/// Every page of `request` on the SQL core, following each continuation;
/// every line within the bound, its newline included.
fn pages(p: &Pair, request: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = vec![];
    let mut request = request.clone();
    loop {
        let (code, line) = p.run(true, NOW, &["describe"], &request);
        assert_eq!(code, 0, "{request}: {line}");
        assert!(line.len() <= BOUND, "{request}: {}", line.len());
        let answer: Value = serde_json::from_str(&line).unwrap();
        let next = answer["result"]["continuation"].clone();
        out.push(answer);
        match next {
            Value::String(c) => request["continuation"] = json!(c),
            Value::Null => return out,
            other => panic!("{other}"),
        }
        assert!(out.len() < 100, "{request}");
    }
}

/// The answer the pages make together: the first page's envelope and
/// `domains`, each list the lists of every page in order, without `form` and
/// `continuation` (today's whole answer). Every page has the same envelope
/// and `domains` and the form `entries`.
fn joined(pages: &[Value]) -> Value {
    let mut whole = pages[0].clone();
    for page in pages {
        assert_eq!(page["result"]["form"], "entries", "{page}");
        assert_eq!(page["result"]["domains"], pages[0]["result"]["domains"]);
        assert_eq!(page["schema"], pages[0]["schema"]);
        assert_eq!(
            page["authorization_revision"],
            pages[0]["authorization_revision"]
        );
    }
    let result = whole["result"].as_object_mut().unwrap();
    result.remove("form");
    result.remove("continuation");
    for list in LISTS {
        let all: Vec<Value> = pages
            .iter()
            .flat_map(|p| p["result"][list].as_array().cloned().unwrap_or_default())
            .collect();
        if list == "interfaces" && all.is_empty() {
            result.remove(list);
        } else {
            result.insert(list.into(), json!(all));
        }
    }
    whole
}

/// `list` of each answer in turn: the entries of several domains, by kind
/// and then by domain as one answer lists them.
fn merged(wholes: &[&Value], list: &str) -> Vec<Value> {
    wholes
        .iter()
        .flat_map(|w| w["result"][list].as_array().cloned().unwrap_or_default())
        .collect()
}

/// The bytes of the line `ont` prints for `answer`.
fn line_bytes(answer: &Value) -> usize {
    answer.to_string().len() + 1
}

#[test]
fn describe_without_scope_answers_the_index_under_the_bound() {
    // spec: specs/ont/read-sql.md#R40
    // spec: specs/ont/read-sql.md#R41
    let p = desk_pair();
    p.install(&big_schema(false));
    let (code, line) = p.run(true, NOW, &["describe"], &json!({}));
    assert_eq!(code, 0, "{line}");
    assert!(line.len() <= BOUND, "{}", line.len());
    let index: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(index["result"]["form"], "index");
    assert_eq!(index["result"]["continuation"], Value::Null);
    // The envelope is today's: the pins of every listed domain, the revision.
    let pinned: Vec<&String> = index["schema"].as_object().unwrap().keys().collect();
    assert_eq!(pinned, ["big", "board", "desk"]);
    assert_eq!(index["schema"]["big"]["version"], 1);
    assert!(index["authorization_revision"].is_u64(), "{index}");
    // Each domain's `whole_bytes` is the bytes of its unbounded answer,
    // which its pages joined give.
    let mut wholes = vec![];
    for d in index["result"]["domains"].as_array().unwrap() {
        let whole = joined(&pages(&p, &json!({"domain":d["domain"]})));
        assert_eq!(d["whole_bytes"], json!(line_bytes(&whole)), "{d}");
        wholes.push(whole);
    }
    assert!(wholes[0].to_string().len() > BOUND);
    assert_eq!(index["result"]["domains"][1]["repository"], "example/board");
    // The unbounded `{}`: every domain's entries, by kind then domain.
    let mut all = wholes[0].clone();
    all["schema"] = index["schema"].clone();
    all["result"]["domains"] = without_whole(&index["result"]["domains"]);
    let wholes: Vec<&Value> = wholes.iter().collect();
    for list in LISTS {
        let entries = merged(&wholes, list);
        if list == "interfaces" && entries.is_empty() {
            all["result"].as_object_mut().unwrap().remove(list);
        } else {
            all["result"][list] = json!(entries);
        }
    }
    assert_eq!(index["result"]["whole_bytes"], json!(line_bytes(&all)));
    // Each entry in its index form: a name, a one-line description of at
    // most 160 bytes cut at a character boundary, `from` and `to` of a link,
    // `object_type` of a view.
    let one_line = |d: &Value| -> Value {
        let Some(text) = d.as_str() else {
            return Value::Null;
        };
        let first = text.lines().next().unwrap_or("");
        let mut end = first.len().min(160);
        while !first.is_char_boundary(end) {
            end -= 1;
        }
        json!(first[..end])
    };
    for list in LISTS {
        let short: Vec<Value> = all["result"][list]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|e| match list {
                "link_types" => {
                    json!({"domain":e["domain"],"name":e["name"],"from":e["from"],"to":e["to"]})
                }
                "views" => {
                    json!({"domain":e["domain"],"name":e["name"],"object_type":e["object_type"]})
                }
                "sources" => json!({"domain":e["domain"],"name":e["name"]}),
                _ => {
                    json!({"domain":e["domain"],"name":e["name"],"description":one_line(&e["description"])})
                }
            })
            .collect();
        assert!(!short.is_empty(), "{list}");
        assert_eq!(index["result"][list], json!(short), "{list}");
    }
    let first = &index["result"]["action_types"][0];
    assert_eq!(first["name"], "act_000");
    assert_eq!(first["description"], json!("é".repeat(80)));
    // `names: false` is the index too; `names: true` lists every entry by name.
    let (_, same) = p.run(true, NOW, &["describe"], &json!({"names":false}));
    assert_eq!(same, line);
    let named = joined(&pages(&p, &json!({"names":true})));
    for list in LISTS {
        let expected: Vec<Value> = index["result"][list]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| json!({"domain":e["domain"],"name":e["name"]}))
            .collect();
        assert_eq!(named["result"][list], json!(expected), "{list}");
    }
}

#[test]
fn describe_scoped_pages_join_to_the_whole_answer() {
    // spec: specs/ont/read-sql.md#R41
    // spec: specs/ont/read-sql.md#R43
    let p = desk_pair();
    p.install(&big_schema(false));
    let big_pages = pages(&p, &json!({"domain":"big"}));
    assert!(big_pages.len() > 1, "{}", big_pages.len());
    assert_eq!(big_pages[0]["schema"].as_object().unwrap().len(), 1);
    let big = joined(&big_pages);
    let desk = joined(&pages(&p, &json!({"domain":"desk"})));
    let board = joined(&pages(&p, &json!({"domain":"board"})));
    let acts: Vec<String> = (0..120).map(|i| format!("act_{i:03}")).collect();
    assert_eq!(names(&big, "action_types"), acts);
    assert_eq!(names(&big, "object_types"), ["thing"]);
    assert_eq!(names(&big, "link_types"), ["thing_other"]);
    assert_eq!(names(&big, "functions"), ["look"]);
    assert_eq!(names(&big, "views"), ["things"]);
    // A page holds whole entries: each listed entry is as its domain lists it.
    assert_eq!(
        big["result"]["action_types"][7]["parameters"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    // `object_type` keeps every admitted action and function, as today.
    let thing = joined(&pages(&p, &json!({"object_type":"thing"})));
    assert_eq!(names(&thing, "object_types"), ["thing"]);
    assert_eq!(names(&thing, "views"), ["things"]);
    for list in ["action_types", "functions", "sources"] {
        assert_eq!(
            thing["result"][list],
            json!(merged(&[&big, &board, &desk], list)),
            "{list}"
        );
    }
    // `about` keeps the actions with a rule on the type.
    let about = pages(&p, &json!({"about":"thing","domain":"big"}));
    assert!(about.len() > 1);
    let about = joined(&about);
    assert_eq!(
        about["result"]["action_types"],
        big["result"]["action_types"]
    );
    assert_eq!(about["result"]["functions"], json!([]));
    // One action type, function or view by name.
    let one = |request: Value| -> Value {
        let all = pages(&p, &request);
        assert_eq!(all.len(), 1, "{request}");
        let only = joined(&all);
        assert_eq!(only["result"]["domains"], without_whole(&index_domains(&p)));
        only
    };
    let act = one(json!({"action_type":"act_007"}));
    assert_eq!(
        act["result"]["action_types"],
        json!([big["result"]["action_types"][7].clone()])
    );
    for list in [
        "object_types",
        "link_types",
        "functions",
        "sources",
        "views",
    ] {
        assert_eq!(act["result"][list], json!([]), "{list}");
    }
    assert!(act["result"].get("interfaces").is_none());
    let lookup = one(json!({"function":"lookup"}));
    assert_eq!(lookup["result"]["functions"], desk["result"]["functions"]);
    assert_eq!(lookup["result"]["action_types"], json!([]));
    let cards = one(json!({"view":"cards"}));
    assert_eq!(names(&cards, "views"), ["cards"]);
    assert_eq!(cards["result"]["object_types"], json!([]));
    for (request, list) in [
        (json!({"view":"secrets"}), "views"),
        (json!({"view":"absent"}), "views"),
        (json!({"function":"absent"}), "functions"),
    ] {
        assert_eq!(one(request.clone())["result"][list], json!([]), "{request}");
    }
    let (code, answer) = p.one(
        true,
        &["describe"],
        &json!({"action_type":"act_007","domain":"desk"}),
    );
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["result"]["action_types"], json!([]));
    assert_eq!(answer["result"]["form"], "entries");
    assert_eq!(answer["result"]["continuation"], Value::Null);
    // At most one scope; the later one is refused.
    for (request, field) in [
        (json!({"object_type":"thing","view":"things"}), "/view"),
        (json!({"action_type":"a","function":"f"}), "/function"),
        (json!({"about":"thing","action_type":"a"}), "/action_type"),
        (json!({"object_type":"thing","about":"thing"}), "/about"),
        (json!({"continuation":7}), "/continuation"),
    ] {
        let (code, answer) = p.one(true, &["describe"], &request);
        assert_eq!(code, 2, "{request}");
        refused(&answer, "invalid_request", field);
    }
    // A continuation is for the request it was issued for.
    let token = big_pages[0]["result"]["continuation"].as_str().unwrap();
    for request in [
        json!({"about":"thing","domain":"big","continuation":token}),
        json!({"domain":"big","names":true,"continuation":token}),
        json!({"continuation":token}),
        json!({"domain":"big","continuation":"d1:0:0000000000000000"}),
        json!({"domain":"big","continuation":"l1:a1"}),
        json!({"domain":"big","continuation":format!("{token}0")}),
    ] {
        let (code, answer) = p.one(true, &["describe"], &request);
        assert_eq!(code, 2, "{request}: {answer}");
        refused(&answer, "invalid_continuation", "/continuation");
    }
    let (code, answer) = p.one(
        true,
        &["describe"],
        &json!({"domain":"big","names":false,"continuation":token}),
    );
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer, big_pages[1]);
}

/// `domains` of the index, each with its `whole_bytes`.
fn index_domains(p: &Pair) -> Value {
    let (_, index) = p.one(true, &["describe"], &json!({}));
    index["result"]["domains"].clone()
}

#[test]
fn describe_an_entry_over_the_bound_is_its_index_form() {
    // spec: specs/ont/read-sql.md#R42
    let p = Pair::new();
    p.install(&big_schema(true));
    let (code, answer) = p.one(true, &["describe"], &json!({"action_type":"huge"}));
    assert_eq!(code, 0, "{answer}");
    let entry = &answer["result"]["action_types"][0];
    assert_eq!(
        entry.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["description", "domain", "name", "whole_bytes"]
    );
    assert_eq!(entry["description"], "Many parameters.");
    assert!(
        entry["whole_bytes"].as_u64().unwrap() > 800 * 300,
        "{entry}"
    );
    assert_eq!(answer["result"]["continuation"], Value::Null);
    // In the domain's pages it keeps its place, after the entries before it.
    let all = joined(&pages(&p, &json!({"domain":"big"})));
    let actions = all["result"]["action_types"].as_array().unwrap();
    assert_eq!(actions.len(), 121);
    assert_eq!(actions[120], *entry);
    assert!(actions[119]["parameters"].is_array());
    // The index lists it as any other, without its size.
    let (_, index) = p.one(true, &["describe"], &json!({}));
    assert_eq!(
        index["result"]["action_types"][120],
        json!({"domain":"big","name":"huge","description":"Many parameters."})
    );
    assert!(
        index["result"]["domains"][0]["whole_bytes"]
            .as_u64()
            .unwrap()
            > 800 * 300
    );
}

#[test]
fn backup_copies_each_domain_file_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R30
    // spec: specs/ont/read-sql.md#R31
    let p = desk_pair();
    p.put_sql(&[(item("a"), obs(fields("kept", 1), 2000))]);
    let dir = p.dir().display().to_string();
    // A function's program only reads.
    let out = Command::new(ONT)
        .env("ONT_FN_READ_ONLY", "1")
        .args(["--sql-store", &dir, "--now", "1000", "backup"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(answer["code"], "read_only_call", "{answer}");
    assert!(!p.dir().join("backup").exists());
    let (code, out) = p.run_on(&p.0.join("absent"), true, NOW, &["backup"], &json!({}));
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        (code, answer["code"].as_str()),
        (2, Some("store_not_found"))
    );
    assert_eq!(answer["path"], p.path("absent"));
    let (code, answer) = p.one(true, &["backup"], &json!({}));
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["result"]["retention_failure"], Value::Null);
    assert!(answer["result"].get("edits_log").is_none());
    let files = answer["result"]["files"].as_array().unwrap();
    let source = ont_sql::Store::open(&p.dir()).unwrap();
    let pins = source.schema_set().pins().clone();
    assert_eq!(files.len(), 2);
    for (file, domain) in files.iter().zip(["board", "desk"]) {
        assert_eq!(file["domain"], domain);
        let path = format!("{dir}/backup/{domain}-{STAMP}.sqlite");
        assert_eq!(file["path"], path);
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(file["sha256"], sha256(&bytes));
        // The header's read and write versions are 2: WAL mode.
        assert_eq!((bytes[18], bytes[19]), (2, 2));
        assert_eq!(answer["schema"][domain]["sha256"], pins[domain].sha256);
        // The copy opens as a domain file of this core with the same pin.
        let alone = p.0.join(format!("restore-{domain}"));
        std::fs::create_dir(&alone).unwrap();
        std::fs::copy(&path, alone.join(format!("{domain}.sqlite"))).unwrap();
        let copy = ont_sql::Store::open(&alone).unwrap();
        assert_eq!(copy.schema_set().pin(domain), Some(&pins[domain]));
    }
    let restored = ont_sql::Store::open(&p.0.join("restore-board")).unwrap();
    let snapshot = restored.snapshot("board").unwrap();
    assert!(snapshot.head("item", "a").unwrap().is_some());
    // With no domain file the answer has no file.
    let empty = p.0.join("empty");
    std::fs::create_dir(&empty).unwrap();
    let (code, out) = p.run_on(&empty, true, NOW, &["backup"], &json!({}));
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(code, 0, "{answer}");
    assert_eq!(answer["result"]["files"], json!([]));
}

#[test]
fn backup_keeps_the_newest_three_of_each_domain() {
    // spec: specs/ont/read-sql.md#R31
    let p = desk_pair();
    let backup = p.dir().join("backup");
    std::fs::create_dir(&backup).unwrap();
    let others = [
        "notes.txt",
        "board-foo.sqlite",
        "ontology-19700101T001640Z.sqlite",
        "board-19700101T001640Z.sqlite.bak",
    ];
    for name in others {
        std::fs::write(backup.join(name), b"other").unwrap();
    }
    std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o755)).unwrap();
    let name = |domain: &str, n: u32| {
        if n == 1 {
            format!("{domain}-{STAMP}.sqlite")
        } else {
            format!("{domain}-{STAMP}-{n}.sqlite")
        }
    };
    for call in 1..=4 {
        let (code, answer) = p.one(true, &["backup"], &json!({}));
        assert_eq!(code, 0, "{answer}");
        assert_eq!(answer["result"]["retention_failure"], Value::Null);
        for (file, domain) in answer["result"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .zip(["board", "desk"])
        {
            assert_eq!(
                file["path"],
                backup.join(name(domain, call)).display().to_string()
            );
        }
    }
    assert_eq!(
        std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for domain in ["board", "desk"] {
        assert!(!backup.join(name(domain, 1)).exists(), "{domain}");
        for n in 2..=4 {
            assert!(backup.join(name(domain, n)).exists(), "{domain} {n}");
        }
    }
    for other in others {
        assert_eq!(std::fs::read(backup.join(other)).unwrap(), b"other");
    }
}

/// `ont --sql-store DIR --now NOW backup` in process: (exit, stdout, stderr).
fn backup_at(dir: &Path, now: u64) -> (i32, String, String) {
    let args = [
        "--sql-store".to_string(),
        dir.display().to_string(),
        "--now".into(),
        now.to_string(),
        "backup".into(),
    ];
    let out = ont::run(&args, &b""[..], 0, 0);
    (out.code, out.stdout, out.stderr)
}
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn backup_works_under_an_alias_above_the_store() {
    // spec: specs/ont/read-sql.md#R30
    // spec: specs/ont/read-sql.md#R31
    let p = Pair::new();
    let real = p.0.join("real").join("sub").join("store");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(p.0.join("real"), p.0.join("alias")).unwrap();
    let mut sql = ont_sql::Store::open(&real).unwrap();
    for schema in [board(), desk_schema()] {
        sql.install_schema(
            &serde_json::to_vec_pretty(&schema).unwrap(),
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    }
    drop(sql);
    let given = p.0.join("alias").join("sub").join("store");
    let (code, out, err) = backup_at(&given, NOW);
    assert_eq!(code, 0, "{out}{err}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    let files = answer["result"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    for (file, domain) in files.iter().zip(["board", "desk"]) {
        let path = format!("{}/backup/{domain}-{STAMP}.sqlite", given.display());
        assert_eq!(file["path"], path);
        assert_eq!(file["sha256"], sha256(&std::fs::read(&path).unwrap()));
    }
    assert_eq!(
        entries(&real.join("backup")),
        [
            format!("board-{STAMP}.sqlite"),
            format!("desk-{STAMP}.sqlite")
        ]
    );
}

#[test]
fn backup_keeps_a_name_another_call_made() {
    // spec: specs/ont/read-sql.md#R30
    let p = desk_pair();
    let backup = p.dir().join("backup");
    std::fs::create_dir(&backup).unwrap();
    let foreign = p.0.join("foreign");
    std::fs::write(&foreign, b"foreign").unwrap();
    let shm = backup.join(format!("desk-{STAMP}.sqlite-shm"));
    std::os::unix::fs::symlink(&foreign, &shm).unwrap();
    // Another call makes `board-<stamp>.sqlite` between the name's check and
    // the link.
    let hooked = backup.join(format!("board-{STAMP}.sqlite"));
    let at = hooked.clone();
    ont::backup::__set_before_publish_hook(move || std::fs::write(&at, b"hooked").unwrap());
    let (code, out, err) = backup_at(&p.dir(), NOW);
    assert_eq!(code, 0, "{out}{err}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    for (file, domain) in answer["result"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .zip(["board", "desk"])
    {
        let path = backup.join(format!("{domain}-{STAMP}-2.sqlite"));
        assert_eq!(file["path"], path.display().to_string());
        assert_eq!(file["sha256"], sha256(&std::fs::read(&path).unwrap()));
    }
    assert_eq!(std::fs::read(&hooked).unwrap(), b"hooked");
    assert_eq!(std::fs::read_link(&shm).unwrap(), foreign);
    assert_eq!(std::fs::read(&foreign).unwrap(), b"foreign");
    assert!(!entries(&backup).iter().any(|n| n.starts_with(".tmp-")));
    // At another second the hook also removes the private copy of `desk`:
    // the call fails, and removes its own link and its private directory.
    let later = 2000;
    let stamp = "19700101T003320Z";
    let before = entries(&backup);
    let hooked = backup.join(format!("board-{stamp}.sqlite"));
    let (at, dir) = (hooked.clone(), backup.clone());
    ont::backup::__set_before_publish_hook(move || {
        std::fs::write(&at, b"hooked").unwrap();
        for name in entries(&dir) {
            if name.starts_with(".tmp-") {
                std::fs::remove_file(dir.join(name).join("desk.sqlite")).unwrap();
            }
        }
    });
    let (code, out, err) = backup_at(&p.dir(), later);
    assert_eq!(code, 1, "{out}{err}");
    assert!(err.starts_with("backup_publish_failed@"), "{err}");
    assert!(!backup.join(format!("board-{stamp}-2.sqlite")).exists());
    assert_eq!(std::fs::read(&hooked).unwrap(), b"hooked");
    let mut expected = before;
    expected.push(format!("board-{stamp}.sqlite"));
    expected.sort();
    assert_eq!(entries(&backup), expected);
}
