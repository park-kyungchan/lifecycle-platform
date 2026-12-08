#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Default store flip (`specs/ont/cli.md` R15):
//! (a) No `--store` / `--sql-store` targets `ont-sql` on `DEFAULT_STORE` (`/var/lib/ontology-platform/ont/v2`).
//! (b) Explicit `--store` naming `LEGACY_DEFAULT_STORE` (`/var/lib/ontology-platform/ont/ontology.sqlite`)
//!     refuses `store_format_old` (hinting `ont store convert`) for every command except `store convert`.
//! (c) Explicit `--store DIR` on an existing real directory routes to `ont-sql`.
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: &str = "1000";

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-default-flip-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("sql")).unwrap();
        Self(root)
    }
    fn dir(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn dir_arg(&self) -> String {
        self.dir().display().to_string()
    }
    fn write(&self, name: &str, value: &Value) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        path.display().to_string()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn shelf(version: u64) -> Value {
    json!({
        "format": "ontology-schema/v1",
        "domain": "shelf",
        "version": version,
        "namespace": {"instance": "test", "account": "shelf"},
        "object_types": {
            "book": {
                "owner": "ontology",
                "primary_key": {"from": "$action_id"},
                "title": "title",
                "properties": {
                    "title": {"type": "string", "required": true},
                    "pages": {"type": "integer"}
                }
            }
        },
        "action_types": {
            "add_book": {
                "description": "Add a book.",
                "parameters": {
                    "title": {"type": "string", "required": true},
                    "pages": {"type": "integer"}
                },
                "rules": [{
                    "create_object": "book",
                    "set": {"title": "$title", "pages": "$pages"}
                }]
            }
        },
        "grants": [{
            "principal": "agent",
            "read": ["book"],
            "derive": ["book"],
            "actions": ["add_book"],
            "scope": {}
        }]
    })
}

fn run_raw(args: &[&str], stdin: &[u8]) -> ont::Outcome {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    ont::run(&args, stdin, 0, 0)
}

fn run(args: &[&str], stdin: &Value) -> (i32, Value) {
    let body = if stdin.is_null() {
        Vec::new()
    } else {
        serde_json::to_vec(stdin).unwrap()
    };
    let out = run_raw(args, &body);
    assert_eq!(out.stderr, "", "stderr: {}", out.stderr);
    let value: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    (out.code, value)
}

#[test]
fn default_without_flag_uses_sql_core_at_v2() {
    // spec: specs/ont/cli.md#R15
    assert_eq!(ont::DEFAULT_STORE, "/var/lib/ontology-platform/ont/v2");
    let t = Temp::new();
    let v1 = t.write("shelf.json", &shelf(1));

    // File install onto default store is refused before any open.
    let (code, ans) = run(&["schema", "install", &v1], &Value::Null);
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("install_requires_commit")),
        "{ans}"
    );
    assert_eq!(ans["field"], "--store");

    // `--now` with `--sql-store` naming DEFAULT_STORE is refused before uid check.
    let args: Vec<String> = ["--sql-store", ont::DEFAULT_STORE, "--now", "1", "describe"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = ont::run(&args, &b"{}"[..], 1000, 1000);
    let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
    assert_eq!(
        (out.code, v["code"].as_str()),
        (2, Some("now_at_default_store")),
        "{v}"
    );

    // Commands that previously required `--sql-store` now target DEFAULT_STORE on ont-sql.
    if !Path::new(ont::DEFAULT_STORE).exists() {
        for (argv, stdin) in [
            (vec!["describe"], json!({})),
            (vec!["schema", "plan", v1.as_str()], Value::Null),
            (
                vec!["action", "batch"],
                json!({"request_id":"b-1","actions":[{"action_type":"add_book","parameters":{"title":"A"},"request_id":"i-1"}]}),
            ),
            (
                vec!["scenario"],
                json!({"domain":"shelf","steps":[{"action_type":"add_book","parameters":{"title":"A"}}]}),
            ),
            (vec!["action", "list"], json!({})),
            (vec!["backup"], Value::Null),
        ] {
            let (code, ans) = run(&argv, &stdin);
            assert_eq!(
                (code, ans["code"].as_str(), ans["path"].as_str()),
                (2, Some("store_not_found"), Some(ont::DEFAULT_STORE)),
                "{argv:?}: {ans}"
            );
        }
    } else {
        // Live v2 store exists on host: read-only `schema plan` must route to ont-sql, not refuse `--sql-store`.
        let (_, ans) = run(&["schema", "plan", &v1], &Value::Null);
        assert_ne!(ans["code"], "invalid_argument", "{ans}");
    }
}

#[test]
fn legacy_default_store_refuses_store_format_old_except_convert() {
    // spec: specs/ont/cli.md#R15
    assert_eq!(
        ont::LEGACY_DEFAULT_STORE,
        "/var/lib/ontology-platform/ont/ontology.sqlite"
    );
    let t = Temp::new();
    let v1 = t.write("shelf.json", &shelf(1));
    let (dir, file) = ont::LEGACY_DEFAULT_STORE.rsplit_once('/').unwrap();
    let spellings = [
        ont::LEGACY_DEFAULT_STORE.to_string(),
        format!("{dir}//{file}"),
        format!("{dir}/./{file}"),
    ];
    for spelling in &spellings {
        for (argv, stdin) in [
            (vec!["--store", spelling, "describe"], json!({})),
            (vec!["--store", spelling, "backup"], Value::Null),
            (vec!["--store", spelling, "action", "list"], json!({})),
            (
                vec!["--store", spelling, "schema", "check", &v1],
                Value::Null,
            ),
            (vec!["--store", spelling, "mcp"], Value::Null),
            (
                vec!["--store", spelling, "serve", "--bind", "100.64.0.1:0"],
                Value::Null,
            ),
        ] {
            let (code, ans) = run(&argv, &stdin);
            assert_eq!(
                (code, ans["code"].as_str(), ans["field"].as_str()),
                (2, Some("store_format_old"), Some("--store")),
                "{argv:?}: {ans}"
            );
            assert!(
                ans["hint"]
                    .as_str()
                    .is_some_and(|h| h.contains("store convert")),
                "{ans}"
            );
        }
    }
    // `store convert` is NOT refused `store_format_old` (here it fails on missing target parent before opening source).
    let missing_target = t.0.join("no-such-parent").join("sql");
    let (code, ans) = run(
        &[
            "--store",
            ont::LEGACY_DEFAULT_STORE,
            "store",
            "convert",
            missing_target.to_str().unwrap(),
        ],
        &Value::Null,
    );
    assert_eq!(
        (code, ans["code"].as_str()),
        (2, Some("store_not_found")),
        "{ans}"
    );
}

#[test]
fn store_flag_on_existing_directory_routes_to_sql_core() {
    // spec: specs/ont/cli.md#R15
    let t = Temp::new();
    let dir = t.dir_arg();
    let v1 = t.write("v1.json", &shelf(1));

    // `schema check` against empty SQL dir.
    let (code, checked) = run(&["--store", &dir, "schema", "check", &v1], &Value::Null);
    assert_eq!(
        (code, checked["clean"].as_bool()),
        (0, Some(true)),
        "{checked}"
    );

    // `schema plan` (JSON and Markdown) on `--store DIR`.
    let (code, plan) = run(&["--store", &dir, "schema", "plan", &v1], &Value::Null);
    assert_eq!(
        (code, plan["domain"].as_str()),
        (0, Some("shelf")),
        "{plan}"
    );
    let md = run_raw(&["--store", &dir, "schema", "plan", &v1, "--markdown"], b"");
    assert_eq!(md.code, 0, "{}", md.stderr);
    assert!(
        md.stdout.starts_with("# Schema plan of shelf:"),
        "{}",
        md.stdout
    );

    // `schema install` on `--store DIR` writes `DIR/shelf.sqlite` (not a single legacy file).
    let (code, installed) = run(
        &["--store", &dir, "--now", NOW, "schema", "install", &v1],
        &Value::Null,
    );
    assert_eq!(
        (code, installed["result"]["domain"].as_str()),
        (0, Some("shelf")),
        "{installed}"
    );
    assert!(t.dir().join("shelf.sqlite").is_file());

    // `schema check` against populated SQL dir sees `shelf`.
    let (code, checked) = run(&["--store", &dir, "schema", "check", &v1], &Value::Null);
    assert_eq!(
        (code, checked["checked_against"].clone()),
        (0, json!(["shelf"])),
        "{checked}"
    );

    // `action list`, `action batch`, `scenario`, `describe`, `search`, `aggregate`, `backup`.
    let (code, actions) = run(
        &["--store", &dir, "--now", NOW, "action", "list"],
        &json!({}),
    );
    assert_eq!(code, 0, "{actions}");
    assert_eq!(actions["result"]["actions"][0]["name"], "add_book");

    let (code, batch) = run(
        &["--store", &dir, "--now", NOW, "action", "batch"],
        &json!({
            "request_id": "b-1",
            "actions": [
                {"action_type": "add_book", "parameters": {"title": "Dune", "pages": 412}, "request_id": "i-1"},
                {"action_type": "add_book", "parameters": {"title": "Neuromancer", "pages": 271}, "request_id": "i-2"}
            ]
        }),
    );
    assert_eq!(
        (code, batch["result"]["outcome"].as_str()),
        (0, Some("applied")),
        "{batch}"
    );

    // SQL-core-only aggregate (`sum`) works through `--store DIR`.
    let (code, agg) = run(
        &["--store", &dir, "--now", NOW, "aggregate"],
        &json!({"object_type": "book", "metrics": ["count", {"sum": "pages"}]}),
    );
    assert_eq!(code, 0, "{agg}");
    assert_eq!(agg["result"]["groups"][0]["count"], 2);
    assert_eq!(agg["result"]["groups"][0]["sum"]["pages"], 683);

    // `scenario` works through `--store DIR` and rolls back.
    let (code, sc) = run(
        &["--store", &dir, "--now", NOW, "scenario"],
        &json!({
            "domain": "shelf",
            "steps": [{"action_type": "add_book", "parameters": {"title": "Trial", "pages": 100}}]
        }),
    );
    assert_eq!(
        (
            code,
            sc["steps"][0]["outcome"].as_str(),
            sc["rolled_back"].as_bool()
        ),
        (0, Some("applied"), Some(true)),
        "{sc}"
    );
    let (_, found) = run(
        &["--store", &dir, "--now", NOW, "search"],
        &json!({"object_type": "book"}),
    );
    assert_eq!(found["result"]["objects"].as_array().unwrap().len(), 2);

    // `backup` returns SQL-core `files` array.
    let (code, bk) = run(&["--store", &dir, "--now", NOW, "backup"], &Value::Null);
    assert_eq!(code, 0, "{bk}");
    let files = bk["result"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{bk}");
    assert_eq!(files[0]["domain"], "shelf");
    assert!(Path::new(files[0]["path"].as_str().unwrap()).is_file());
    assert!(bk["result"].get("path").is_none());
}
