#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ont --sql-store DIR schema plan` and `schema install` on the second store
//! core (`specs/ont/schema-plan.md`): synthetic domains `ledger` and `shelf`;
//! temporary directories only.
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-schema-plan-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("sql")).unwrap();
        Temp(root)
    }
    fn dir(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn dir_arg(&self) -> String {
        self.dir().display().to_string()
    }
    /// Write a schema value to `<root>/<name>` and answer its path.
    fn schema(&self, name: &str, value: &Value) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        path.display().to_string()
    }
    fn kept(&self) -> PathBuf {
        self.dir().join("backup").join("shelf-install.sqlite")
    }
    /// No private copy is left in `DIR/backup`.
    fn no_private_copy(&self) -> bool {
        std::fs::read_dir(self.dir().join("backup")).map_or(true, |entries| {
            entries
                .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
                .all(|n| !n.starts_with(".install-"))
        })
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One in-process call with the root uid; the answer line parsed when it
/// is JSON.
fn ont(args: &[&str]) -> (i32, Value) {
    let out = run(args);
    let value = serde_json::from_str(&out.stdout).unwrap_or(Value::Null);
    (out.code, value)
}
fn run(args: &[&str]) -> ont::Outcome {
    ont::run(
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        &b""[..],
        0,
        0,
    )
}
fn kernel_uid() -> String {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text.lines().find(|l| l.starts_with("Uid:")).unwrap();
    line.split_whitespace().nth(1).unwrap().to_string()
}
fn pin_of(bytes: &[u8]) -> ont_core::schema::SchemaPin {
    ont_core::schema::Schema::check_bytes(bytes, &BTreeSet::new())
        .unwrap()
        .pin()
        .clone()
}

/// Version `version` of the synthetic domain `shelf`.
fn shelf(version: u64) -> Value {
    json!({
        "format":"ontology-schema/v1","domain":"shelf","version":version,
        "namespace":{"instance":"test","account":"shelf"},
        "object_types":{
            "book":{"owner":"ontology","primary_key":{"from":"$action_id"},"title":"title",
                "properties":{"title":{"type":"string","required":true},"color":{"type":"string"}}},
            "crate":{"owner":"ontology","primary_key":{"from":"$action_id"},
                "properties":{"label":{"type":"string"}}}
        },
        "grants":[{"principal":"agent","scope":{},"read":["book","crate"],"derive":[],"actions":[]}]
    })
}
/// `shelf` at `version` without the type `crate`.
fn without_crate(version: u64) -> Value {
    let mut v = shelf(version);
    v["object_types"].as_object_mut().unwrap().remove("crate");
    v["grants"][0]["read"] = json!(["book"]);
    v
}
fn scope(instance: &str, account: &str, domain: &str) -> Scope {
    Scope::Domain {
        namespace: Namespace {
            instance: instance.into(),
            account: account.into(),
        },
        domain: domain.into(),
        keys: BTreeMap::new(),
    }
}
/// One `initial` of each object of `domain`, in one transaction.
fn put(dir: &Path, domain: &str, scope: &Scope, items: &[(&str, &str, Value)]) {
    let mut store = ont_sql::Store::open(dir).unwrap();
    store
        .write(domain, |w| {
            for (ty, key, fields) in items {
                let fields: BTreeMap<String, Knowledge> = fields
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), Knowledge::Value(v.clone())))
                    .collect();
                w.append(&ont_sql::Edit {
                    object_type: ty.to_string(),
                    key: key.to_string(),
                    scope: scope.clone(),
                    observation: Observation {
                        revision: "r1".into(),
                        source_revision: "s1".into(),
                        observed_at: 5,
                        fresh_until: 50,
                        change: Change::Initial,
                        supersedes: None,
                        coverage: Coverage::Complete,
                        fields,
                        lineage: Lineage {
                            artifact_sha256: "a".repeat(64),
                            pointer: "/synthetic".into(),
                        },
                    },
                    ingested_at: 7,
                })?;
            }
            Ok(())
        })
        .unwrap();
}
fn shelf_scope() -> Scope {
    scope("test", "shelf", "shelf")
}
/// `schema_installs`, `heads` and the number of `history` rows of a file.
fn state(dir: &Path, domain: &str) -> Value {
    let c = rusqlite::Connection::open_with_flags(
        dir.join(format!("{domain}.sqlite")),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let installs: Vec<Value> = c
        .prepare("SELECT version,sha256,plan_sha256,request,principal,host,role,client FROM schema_installs ORDER BY version")
        .unwrap()
        .query_map([], |r| {
            Ok(json!([
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?
            ]))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let heads: Vec<Value> = c
        .prepare("SELECT type,key,fields,revision,retracted FROM heads ORDER BY type,key")
        .unwrap()
        .query_map([], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?
            ]))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let history: i64 = c
        .query_row("SELECT count(*) FROM history", [], |r| r.get(0))
        .unwrap();
    json!({"installs": installs, "heads": heads, "history": history})
}
/// The names in the store's directory, without SQLite's `-wal` and `-shm`.
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| !n.ends_with("-wal") && !n.ends_with("-shm"))
        .collect();
    names.sort();
    names
}
fn hostname() -> String {
    let text = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
    text.strip_suffix('\n').unwrap_or(&text).to_string()
}

#[test]
fn the_plan_names_the_objects_of_removed_types() {
    // spec: specs/ont/schema-plan.md#R4
    // spec: specs/ont/schema-plan.md#R5
    // spec: specs/ont/schema-plan.md#R12
    let t = Temp::new();
    let v1 = json!({
        "format":"ontology-schema/v1","domain":"ledger","version":1,
        "namespace":{"instance":"test","account":"ledger"},
        "sources":{"docs":{"kind":"file_digest","paths":["/x/*.md"],"complete_listing":true,"fresh_for_s":60}},
        "object_types":{
            "item":{"owner":"ontology","primary_key":{"from":"$action_id"},"title":"name",
                "properties":{"name":{"type":"string","required":true}}},
            "note":{"owner":"ontology","primary_key":{"from":"$action_id"},"title":"text",
                "properties":{"text":{"type":"string","required":true}}},
            "metric":{"owner":"ontology","primary_key":{"from":"$action_id"},"title":"name",
                "properties":{
                    "note":{"type":{"ref":"note"},"required":false},
                    "name":{"type":"string","required":true},
                    "definition":{"type":"string","required":true}
                }},
            "doc":{"owner":{"source":"docs"},"primary_key":{"from":"/path"},"title":"path",
                "properties":{
                    "path":{"type":"string","required":true,"from":"/path"},
                    "size":{"type":"integer","required":true,"from":"/size"},
                    "source_copy":{"type":{"ref":"doc"},"required":false,"from":"/path",
                        "transform":{"replace_prefix":["/a/","/b/"]}}
                }}
        },
        "grants":[{"principal":"agent","scope":{},"read":["item","note","metric","doc"],"derive":[],"actions":[]}]
    });
    let v2 = json!({
        "format":"ontology-schema/v1","domain":"ledger","version":2,
        "namespace":{"instance":"test","account":"ledger"},
        "object_types":{
            "item":{"owner":"ontology","primary_key":{"from":"$action_id"},"title":"name",
                "properties":{"name":{"type":"string","required":true}}}
        },
        "grants":[{"principal":"agent","scope":{},"read":["item"],"derive":[],"actions":[]}]
    });
    let v1_bytes = serde_json::to_vec(&v1).unwrap();
    let v2_path = t.schema("ledger-v2.json", &v2);
    let mut store = ont_sql::Store::open(&t.dir()).unwrap();
    store
        .install_schema(
            &v1_bytes,
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    drop(store);
    let ledger = scope("test", "ledger", "ledger");
    put(
        &t.dir(),
        "ledger",
        &ledger,
        &[
            ("item", "t1", json!({"name":"kept"})),
            (
                "metric",
                "m2",
                json!({"name":"lead time","definition":"days"}),
            ),
            ("metric", "m1", json!({"name":"cost","definition":"tokens"})),
            ("doc", "d1", json!({"path":"/x/AGENTS.md","size":1})),
        ],
    );
    let before = state(&t.dir(), "ledger");
    let (code, plan) = ont(&["--sql-store", &t.dir_arg(), "schema", "plan", &v2_path]);
    assert_eq!(code, 0, "{plan}");
    assert_eq!(plan["status"], "ok");
    assert_eq!(plan["domain"], "ledger");
    assert_eq!(plan["from"]["version"], 1);
    assert_eq!(plan["to"]["version"], 2);
    assert_eq!(plan["breaking"], true);
    let changes = plan["changes"].as_array().unwrap();
    let change = |pointer: &str, kind: &str| {
        changes
            .iter()
            .find(|c| c["pointer"] == pointer && c["kind"] == kind)
            .unwrap_or_else(|| panic!("{kind} {pointer}"))
            .clone()
    };
    assert_eq!(
        change("/object_types/metric", "removed"),
        json!({"kind":"removed","pointer":"/object_types/metric","breaking":true,
            "heads":2,"keys":["m1","m2"],"migration":null})
    );
    assert_eq!(
        change("/object_types/doc", "removed"),
        json!({"kind":"removed","pointer":"/object_types/doc","breaking":true,
            "heads":1,"keys":["d1"],"migration":null})
    );
    assert_eq!(
        change("/object_types/note", "removed"),
        json!({"kind":"removed","pointer":"/object_types/note","breaking":true,
            "heads":0,"keys":[],"migration":null})
    );
    let removed_types = changes
        .iter()
        .filter(|c| {
            c["kind"] == "removed"
                && c["pointer"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("/object_types/")
                    .is_some_and(|rest| !rest.contains('/'))
        })
        .count();
    assert_eq!(removed_types, 3);
    assert_eq!(
        plan["uncovered"],
        json!(["/object_types/doc", "/object_types/metric"])
    );
    // The install is refused before any write, with the plan's digest.
    let (code, refused) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "1001",
        "schema",
        "install",
        &v2_path,
        "--accepted-by",
        "req-2",
    ]);
    assert_eq!(code, 2, "{refused}");
    assert_eq!(refused["code"], "migration_missing");
    assert_eq!(refused["plan_sha256"], plan["plan_sha256"]);
    assert_eq!(refused["uncovered"], plan["uncovered"]);
    assert_eq!(state(&t.dir(), "ledger"), before);
    assert!(!t.dir().join("backup/ledger-install.sqlite").exists());
    assert!(t.no_private_copy());
}

#[test]
fn plan_answers_json_or_markdown_with_one_digest() {
    // spec: specs/ont/schema-plan.md#R7
    // spec: specs/ont/schema-plan.md#R12
    let t = Temp::new();
    let v1 = t.schema("v1.json", &shelf(1));
    let (code, answer) = ont(&["--sql-store", &t.dir_arg(), "schema", "install", &v1]);
    assert_eq!(code, 0, "{answer}");
    put(
        &t.dir(),
        "shelf",
        &shelf_scope(),
        &[("book", "b1", json!({"title":"one"}))],
    );
    let mut v2 = without_crate(2);
    v2["object_types"]["book"]["properties"]["isbn"] = json!({"type":"string","required":true});
    v2["migrations"] =
        json!([{"backfill":{"object_type":"book","property":"isbn","value":"none"}}]);
    let v2 = t.schema("v2.json", &v2);
    let before = (state(&t.dir(), "shelf"), listing(&t.dir()));
    let (code, plan) = ont(&["--sql-store", &t.dir_arg(), "schema", "plan", &v2]);
    assert_eq!(code, 0, "{plan}");
    let digest = plan["plan_sha256"].as_str().unwrap().to_string();
    // The digest is the library's over the same plan, and stable.
    let library = ont_sql::Store::open(&t.dir())
        .unwrap()
        .plan_schema(&std::fs::read(&v2).unwrap())
        .unwrap();
    assert_eq!(library.sha256(), digest);
    let mut members = plan.clone();
    members.as_object_mut().unwrap().remove("status");
    members.as_object_mut().unwrap().remove("plan_sha256");
    assert_eq!(members, library.to_value());
    let out = run(&[
        "--sql-store",
        &t.dir_arg(),
        "schema",
        "plan",
        &v2,
        "--markdown",
    ]);
    assert_eq!(out.code, 0);
    assert_eq!(
        out.stdout,
        format!(
            "# Schema plan of shelf: version 1 to 2\n\n\
             | kind | pointer | breaking | heads | migration |\n\
             | --- | --- | --- | --- | --- |\n\
             | changed | /grants | no | 0 | none |\n\
             | required | /object_types/book/properties/isbn | yes | 1 | /migrations/0 |\n\
             | removed | /object_types/crate | yes | 0 | none |\n\
             \n\
             breaking: yes\n\
             uncovered: 0\n\
             plan_sha256: {digest}\n"
        )
    );
    // A plan writes nothing.
    assert_eq!((state(&t.dir(), "shelf"), listing(&t.dir())), before);
    // A refusal stays the JSON line.
    let missing = t.0.join("missing.json").display().to_string();
    let out = run(&[
        "--sql-store",
        &t.dir_arg(),
        "schema",
        "plan",
        &missing,
        "--markdown",
    ]);
    assert_eq!(out.code, 2);
    let refused: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(refused["code"], "schema_file_unreadable");
    // A domain without a file: from null, the table says none.
    let mut other = shelf(1);
    other["domain"] = json!("other");
    other["namespace"]["account"] = json!("other");
    other["object_types"] =
        json!({"note":{"owner":"ontology","primary_key":{"from":"$action_id"},"properties":{}}});
    other["grants"][0]["read"] = json!(["note"]);
    let other = t.schema("other.json", &other);
    let out = run(&[
        "--sql-store",
        &t.dir_arg(),
        "schema",
        "plan",
        &other,
        "--markdown",
    ]);
    assert!(
        out.stdout
            .starts_with("# Schema plan of other: version none to 1\n"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("\nbreaking: no\nuncovered: 0\n"));
    assert!(!t.dir().join("other.sqlite").exists());
    // Inside a function's program a plan answers; an install is refused.
    if kernel_uid() == "0" {
        let child = |args: &[&str]| {
            let out = Command::new(env!("CARGO_BIN_EXE_ont"))
                .args(args)
                .env("ONT_FN_READ_ONLY", "1")
                .env_remove("ONT_ROLE")
                .output()
                .unwrap();
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        assert_eq!(
            child(&["--sql-store", &t.dir_arg(), "schema", "plan", &v2])["plan_sha256"],
            digest
        );
        assert_eq!(
            child(&["--sql-store", &t.dir_arg(), "schema", "install", &v2])["code"],
            "read_only_call"
        );
    }
}

#[test]
fn a_breaking_install_without_accepted_by_is_refused_and_with_it_the_row_holds_the_key() {
    // spec: specs/ont/schema-plan.md#R13
    let t = Temp::new();
    let v1 = t.schema("v1.json", &shelf(1));
    let (code, first) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "100",
        "schema",
        "install",
        &v1,
    ]);
    assert_eq!(code, 0, "{first}");
    assert_eq!(first["result"]["changed"], true);
    assert_eq!(first["result"]["previous_version"], Value::Null);
    assert_eq!(first["result"]["backup"], Value::Null);
    assert_eq!(first["result"]["breaking"], false);
    put(
        &t.dir(),
        "shelf",
        &shelf_scope(),
        &[("crate", "c1", json!({"label":"x"}))],
    );
    let mut v2 = without_crate(2);
    v2["migrations"] = json!([{"drop":{"object_type":"crate"}}]);
    let v2 = t.schema("v2.json", &v2);
    let before = state(&t.dir(), "shelf");
    let (code, refused) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "200",
        "schema",
        "install",
        &v2,
    ]);
    assert_eq!(code, 2, "{refused}");
    assert_eq!(refused["code"], "plan_not_accepted");
    assert_eq!(refused["uncovered"], json!([]));
    assert_eq!(
        refused["breaking_changes"],
        json!([{"kind": "removed", "pointer": "/object_types/crate", "heads": 1}])
    );
    let digest = refused["plan_sha256"].as_str().unwrap().to_string();
    assert_eq!(state(&t.dir(), "shelf"), before);
    assert!(!t.kept().exists() && t.no_private_copy());
    for bad in ["-x", "", &"k".repeat(129), "a b"] {
        let (code, answer) = ont(&[
            "--sql-store",
            &t.dir_arg(),
            "schema",
            "install",
            &v2,
            "--accepted-by",
            bad,
        ]);
        assert_eq!(code, 2);
        assert_eq!(answer["code"], "invalid_argument", "{answer}");
        assert_eq!(answer["field"], "--accepted-by");
    }
    assert_eq!(state(&t.dir(), "shelf"), before);
    let key = "req-7:a.b_c";
    let (code, done) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "300",
        "schema",
        "install",
        &v2,
        "--accepted-by",
        key,
    ]);
    assert_eq!(code, 0, "{done}");
    let pin2 = pin_of(&std::fs::read(&v2).unwrap());
    assert_eq!(
        done["result"],
        json!({
            "domain":"shelf","previous_version":1,"version":2,
            "pin":{"domain":"shelf","version":2,"sha256":pin2.sha256},
            "changed":true,
            "backup":t.dir().join("backup/shelf-install.sqlite").display().to_string(),
            "source_repository":null,"source_commit":null,"source_path":null,
            "breaking":true,"plan_sha256":digest,"accepted_by":key,"migrated":1
        })
    );
    assert_eq!(done["schema"]["shelf"]["version"], 2);
    let rows = state(&t.dir(), "shelf")["installs"].clone();
    let row = &rows[1];
    assert_eq!(row[2], json!(digest));
    assert_eq!(row[3], json!(key));
    assert_eq!(row[4], json!(format!("uid:{}", kernel_uid())));
    assert_eq!(row[5], json!(hostname()));
    assert_eq!(row[7], json!("cli"));
    // The role is ONT_ROLE's, set only in a child of the command.
    if kernel_uid() == "0" {
        let v3 = t.schema("v3.json", &without_crate(3));
        let child = |role: &str, now: &str| {
            let out = Command::new(env!("CARGO_BIN_EXE_ont"))
                .args([
                    "--sql-store",
                    &t.dir_arg(),
                    "--now",
                    now,
                    "schema",
                    "install",
                    &v3,
                ])
                .args(["--accepted-by", "req-8"])
                .env("ONT_ROLE", role)
                .env_remove("ONT_FN_READ_ONLY")
                .output()
                .unwrap();
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        let refused = child("bad role", "400");
        assert_eq!(refused["code"], "invalid_request");
        assert_eq!(refused["field"], "/role");
        let done = child("lead", "401");
        assert_eq!(done["status"], "ok", "{done}");
        let rows = state(&t.dir(), "shelf")["installs"].clone();
        assert_eq!(rows[2][3], json!("req-8"));
        assert_eq!(rows[2][6], json!("lead"));
        assert_eq!(rows[2][7], json!("cli"));
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("/usr/bin/git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}
/// Commit `value` as `shelf.schema.json` and make it `origin/main`.
fn commit(repo: &Path, value: &Value, message: &str) -> String {
    std::fs::write(
        repo.join("shelf.schema.json"),
        serde_json::to_vec_pretty(value).unwrap(),
    )
    .unwrap();
    git(repo, &["add", "shelf.schema.json"]);
    git(repo, &["commit", "-q", "-m", message]);
    git(repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git(repo, &["rev-parse", "HEAD"])
}

#[test]
fn a_domain_installed_from_a_commit_takes_only_the_commit_form() {
    // spec: specs/ont/schema-plan.md#R14
    let t = Temp::new();
    let repo = t.0.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "test@example.invalid"]);
    git(&repo, &["config", "user.name", "Test"]);
    let c1 = commit(&repo, &shelf(1), "one");
    let repo_arg = repo.display().to_string();
    let from = |sha: &str, now: &str| {
        ont(&[
            "--sql-store",
            &t.dir_arg(),
            "--now",
            now,
            "schema",
            "install",
            "--from",
            &repo_arg,
            "--commit",
            sha,
            "--path",
            "shelf.schema.json",
        ])
    };
    let (code, first) = from(&c1, "100");
    assert_eq!(code, 0, "{first}");
    assert_eq!(first["result"]["source_commit"], json!(c1));
    assert_eq!(first["result"]["source_path"], "shelf.schema.json");
    put(
        &t.dir(),
        "shelf",
        &shelf_scope(),
        &[("book", "b1", json!({"title":"one"}))],
    );
    let mut v2 = shelf(2);
    v2["object_types"]["book"]["properties"]["shelf_no"] = json!({"type":"integer"});
    let file = t.schema("v2.json", &v2);
    let before = state(&t.dir(), "shelf");
    let (code, refused) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "200",
        "schema",
        "install",
        &file,
    ]);
    assert_eq!(code, 2, "{refused}");
    assert_eq!(
        refused,
        json!({"status":"refused","code":"install_requires_commit","field":"--sql-store",
            "rule":"a domain installed from a commit takes schema install --from CHECKOUT --commit SHA --path PATH",
            "hint":"Install from Git with ont schema install --from CHECKOUT --commit SHA --path PATH."})
    );
    assert_eq!(state(&t.dir(), "shelf"), before);
    assert!(!t.kept().exists() && t.no_private_copy());
    // The commit form installs the same change.
    let c2 = commit(&repo, &v2, "two");
    let (code, done) = from(&c2, "300");
    assert_eq!(code, 0, "{done}");
    assert_eq!(done["result"]["version"], 2);
    assert_eq!(done["result"]["breaking"], false);
    assert!(t.kept().exists());
}

#[test]
fn the_backup_before_an_install_is_kept_until_the_next_install() {
    // spec: specs/ont/schema-plan.md#R15
    let t = Temp::new();
    let v1 = shelf(1);
    let v1_path = t.schema("v1.json", &v1);
    let (code, first) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "100",
        "schema",
        "install",
        &v1_path,
    ]);
    assert_eq!(code, 0, "{first}");
    assert_eq!(first["result"]["backup"], Value::Null);
    assert!(!t.dir().join("backup").exists());
    put(
        &t.dir(),
        "shelf",
        &shelf_scope(),
        &[("crate", "c1", json!({}))],
    );
    let mut v2 = shelf(2);
    v2["object_types"]["book"]["properties"]["shelf_no"] = json!({"type":"integer"});
    let v2_path = t.schema("v2.json", &v2);
    let (code, second) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "200",
        "schema",
        "install",
        &v2_path,
    ]);
    assert_eq!(code, 0, "{second}");
    let kept = t.kept();
    assert_eq!(
        second["result"]["backup"],
        json!(kept.display().to_string())
    );
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&kept), 0o600);
    assert_eq!(mode(&t.dir().join("backup")), 0o700);
    // The copy reads back the earlier version.
    let pin1 = pin_of(&std::fs::read(&v1_path).unwrap());
    let pin2 = pin_of(&std::fs::read(&v2_path).unwrap());
    ont_sql::verify_copy(&kept, &pin1).unwrap();
    let copy = std::fs::read(&kept).unwrap();
    // A refused install keeps it.
    let mut v3 = without_crate(3);
    v3["object_types"]["book"]["properties"]["shelf_no"] = json!({"type":"integer"});
    v3["migrations"] = json!([{"drop":{"object_type":"crate"}}]);
    let v3_path = t.schema("v3.json", &v3);
    let (code, refused) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "300",
        "schema",
        "install",
        &v3_path,
    ]);
    assert_eq!(
        (code, refused["code"].clone()),
        (2, json!("plan_not_accepted"))
    );
    assert_eq!(std::fs::read(&kept).unwrap(), copy);
    // `ont backup`'s retention leaves it.
    for now in ["1000", "2000", "3000", "4000"] {
        let (code, answer) = ont(&["--sql-store", &t.dir_arg(), "--now", now, "backup"]);
        assert_eq!(code, 0, "{answer}");
    }
    let names = listing(&t.dir().join("backup"));
    assert_eq!(
        names.iter().filter(|n| n.starts_with("shelf-1970")).count(),
        3
    );
    assert!(names.contains(&"shelf-install.sqlite".to_string()));
    assert_eq!(std::fs::read(&kept).unwrap(), copy);
    // The next install replaces it with the version before that install.
    let (code, third) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "5000",
        "schema",
        "install",
        &v3_path,
        "--accepted-by",
        "req-3",
    ]);
    assert_eq!(code, 0, "{third}");
    assert_eq!(third["result"]["migrated"], 1);
    ont_sql::verify_copy(&kept, &pin2).unwrap();
    assert_eq!(
        ont_sql::verify_copy(&kept, &pin1).unwrap_err().code,
        "backup_pin_mismatch"
    );
    assert_eq!(mode(&kept), 0o600);
    assert!(t.no_private_copy());
    // The same bytes again: a no-op that copies nothing and keeps the copy.
    let kept_now = std::fs::read(&kept).unwrap();
    let (code, again) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "6000",
        "schema",
        "install",
        &v3_path,
    ]);
    assert_eq!(code, 0, "{again}");
    assert_eq!(again["result"]["changed"], false);
    assert_eq!(again["result"]["backup"], Value::Null);
    assert_eq!(std::fs::read(&kept).unwrap(), kept_now);
    assert!(t.no_private_copy());
}

#[test]
fn plan_and_accepted_by_options_and_help() {
    // spec: specs/ont/schema-plan.md#R16
    let t = Temp::new();
    let store = t.dir_arg();
    let mut v1 = shelf(1);
    v1["object_types"]["crate"]["status"] = json!("deprecated");
    v1["migrations"] = json!([{"drop":{"object_type":"ghost"}}]);
    let file = t.schema("v1.json", &v1);
    for (args, field) in [
        (vec!["--store", &store, "get", "--markdown"], "--markdown"),
        (
            vec![
                "--store",
                &store,
                "schema",
                "check",
                &file,
                "--accepted-by",
                "r1",
            ],
            "--accepted-by",
        ),
        (
            vec!["--sql-store", &t.dir_arg(), "schema", "check", &file],
            "--sql-store",
        ),
    ] {
        let (code, answer) = ont(&args);
        assert_eq!(code, 2, "{args:?}");
        assert_eq!(answer["code"], "invalid_argument", "{args:?} {answer}");
        assert_eq!(answer["field"], field, "{args:?} {answer}");
    }
    let (code, checked) = ont(&["--store", &store, "schema", "check", &file]);
    assert_eq!(
        (code, checked["clean"].clone()),
        (0, json!(true)),
        "{checked}"
    );
    let (code, installed) = ont(&["--store", &store, "schema", "install", &file]);
    assert_eq!(code, 0, "{installed}");
    assert_eq!(installed["result"]["version"], 1);
    // Help lists the command and the options.
    let (code, help) = ont(&["help", "schema", "plan"]);
    assert_eq!(code, 0);
    assert_eq!(help["commands"][0]["form"], "schema plan FILE [--markdown]");
    assert_eq!(
        help["commands"][0]["options"],
        json!(["--sql-store", "--markdown"])
    );
    let (_, help) = ont(&["help", "schema", "install"]);
    let options = help["commands"][0]["options"].as_array().unwrap();
    assert!(options.contains(&json!("--sql-store")) && options.contains(&json!("--accepted-by")));
}

#[test]
fn r15_a_target_already_there_is_kept() {
    // spec: specs/ont/schema-plan.md#R15
    let t = Temp::new();
    let v1_path = t.schema("v1.json", &shelf(1));
    let (code, first) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "100",
        "schema",
        "install",
        &v1_path,
    ]);
    assert_eq!(code, 0, "{first}");
    put(
        &t.dir(),
        "shelf",
        &shelf_scope(),
        &[("crate", "c1", json!({}))],
    );
    let before = state(&t.dir(), "shelf");
    // A private target and its `-wal` there before the install.
    let backup = t.dir().canonicalize().unwrap().join("backup");
    std::fs::create_dir(&backup).unwrap();
    std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o700)).unwrap();
    let target = backup.join(format!(".install-{}-shelf.sqlite", std::process::id()));
    let wal = backup.join(format!(".install-{}-shelf.sqlite-wal", std::process::id()));
    std::fs::write(&target, b"not this install's copy").unwrap();
    std::fs::write(&wal, b"not this install's wal").unwrap();
    let found = |t: &Temp| {
        assert_eq!(std::fs::read(&target).unwrap(), b"not this install's copy");
        assert_eq!(std::fs::read(&wal).unwrap(), b"not this install's wal");
        assert!(!t.kept().exists());
        assert_eq!(state(&t.dir(), "shelf"), before);
    };
    // A gate refusal before any copy.
    let mut v2 = without_crate(2);
    v2["object_types"]["book"]["properties"]["shelf_no"] = json!({"type":"integer"});
    let v2_path = t.schema("v2.json", &v2);
    let (code, missing) = ont(&[
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "200",
        "schema",
        "install",
        &v2_path,
        "--accepted-by",
        "req-2",
    ]);
    assert_eq!(
        (code, missing["code"].clone()),
        (2, json!("migration_missing")),
        "{missing}"
    );
    found(&t);
    // The copy refused at its target.
    let mut v3 = shelf(3);
    v3["object_types"]["book"]["properties"]["shelf_no"] = json!({"type":"integer"});
    let v3_path = t.schema("v3.json", &v3);
    let args = [
        "--sql-store",
        &t.dir_arg(),
        "--now",
        "300",
        "schema",
        "install",
        &v3_path,
    ];
    let (code, exists) = ont(&args);
    assert_eq!(
        (code, exists["code"].clone()),
        (2, json!("backup_target_exists")),
        "{exists}"
    );
    found(&t);
    // Removed by its owner, the same install copies and keeps.
    std::fs::remove_file(&target).unwrap();
    std::fs::remove_file(&wal).unwrap();
    let (code, installed) = ont(&args);
    assert_eq!(code, 0, "{installed}");
    assert_eq!(
        installed["result"]["backup"],
        json!(t.kept().display().to_string())
    );
    assert!(t.no_private_copy());
}
