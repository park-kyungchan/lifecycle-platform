#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `ont store convert DIR` (`specs/ont/convert.md`): synthetic stores of the
//! present form, built through `ont::run` and `ont_store`, converted into a
//! temporary directory and compared object by object with `get` on both cores.
use ont_core::{Change, Coverage, Id, Knowledge, Lineage, Namespace, Observation, Scope};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1000;

/// A temporary root: the source store in `src/`, DIR at `out/sql`.
struct Fx(PathBuf);
impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Fx {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "ont-convert-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::create_dir(root.join("out")).unwrap();
        Fx(root)
    }
    fn src(&self) -> PathBuf {
        self.0.join("src/store.sqlite")
    }
    fn out(&self) -> PathBuf {
        self.0.join("out")
    }
    fn dir(&self) -> PathBuf {
        self.0.join("out/sql")
    }
    fn install(&self, schema: &Value) {
        let file = self.0.join(format!(
            "{}-{}.schema.json",
            schema["domain"].as_str().unwrap(),
            schema["version"]
        ));
        std::fs::write(&file, serde_json::to_vec_pretty(schema).unwrap()).unwrap();
        let out = run(&[
            "--store",
            &self.src().display().to_string(),
            "schema",
            "install",
            &file.display().to_string(),
        ]);
        assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
    }
    fn put(&self, id: &Id, observation: Observation, ingested_at: u64) {
        ont_store::Store::open_schema_existing_writable(&self.src())
            .unwrap()
            .append_schema(
                &[ont_store::Append {
                    id: id.clone(),
                    scope: scope(&id.namespace.account),
                    observation,
                }],
                ingested_at,
            )
            .unwrap();
    }
    fn renew(&self, id: &Id, observed_at: u64, fresh_until: u64) {
        ont_store::Store::open_schema_existing_writable(&self.src())
            .unwrap()
            .write(NOW, |tx| tx.renew(id, observed_at, fresh_until))
            .unwrap();
    }
    /// Apply an action on the source; the answer's first edit's id.
    fn apply(&self, action_type: &str, parameters: Value) -> Value {
        let out = ont::run(
            &args(&[
                "--store",
                &self.src().display().to_string(),
                "--now",
                &NOW.to_string(),
                "action",
                "apply",
            ]),
            json!({"op":"apply_action","action_type":action_type,"parameters":parameters})
                .to_string()
                .as_bytes(),
            0,
            0,
        );
        assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
        let answer: Value = serde_json::from_str(&out.stdout).unwrap();
        answer["result"]["edits"][0]["id"].clone()
    }
    fn convert_from(&self, store: &Path, dir: &Path) -> ont::Outcome {
        run(&[
            "--store",
            &store.display().to_string(),
            "store",
            "convert",
            &dir.display().to_string(),
        ])
    }
    /// Convert the source into DIR: the answer, asserted ok.
    fn convert(&self) -> Value {
        let out = self.convert_from(&self.src(), &self.dir());
        assert_eq!((out.code, out.stderr.as_str()), (0, ""), "{}", out.stdout);
        assert_eq!(out.stdout.lines().count(), 1);
        serde_json::from_str(&out.stdout).unwrap()
    }
    fn get(&self, sql: bool, now: u64, id: &Value) -> ont::Outcome {
        let (option, path) = if sql {
            ("--sql-store", self.dir())
        } else {
            ("--store", self.src())
        };
        ont::run(
            &args(&[
                option,
                &path.display().to_string(),
                "--now",
                &now.to_string(),
                "get",
            ]),
            json!({"id": id}).to_string().as_bytes(),
            0,
            0,
        )
    }
    /// `get` on both cores at `now`: the same stdout and exit code.
    fn same_at(&self, now: u64, id: &Value) -> (Value, i32) {
        let present = self.get(false, now, id);
        let sql = self.get(true, now, id);
        assert!(present.stderr.is_empty(), "{}", present.stderr);
        assert!(sql.stderr.is_empty(), "{}", sql.stderr);
        assert_eq!(
            (&present.stdout, present.code),
            (&sql.stdout, sql.code),
            "{id}"
        );
        (serde_json::from_str(&present.stdout).unwrap(), present.code)
    }
    /// `same_at` at `NOW`, the object found.
    fn same(&self, id: &Value) -> Value {
        let (answer, code) = self.same_at(NOW, id);
        assert_eq!(code, 0, "{answer}");
        answer
    }
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}
fn run(items: &[&str]) -> ont::Outcome {
    ont::run(&args(items), &b""[..], 0, 0)
}
fn namespace(domain: &str) -> Namespace {
    Namespace {
        instance: "test".into(),
        account: domain.into(),
    }
}
fn scope(domain: &str) -> Scope {
    Scope::Domain {
        namespace: namespace(domain),
        domain: domain.into(),
        keys: BTreeMap::new(),
    }
}
fn id(domain: &str, object_type: &str, key: &str) -> Id {
    Id {
        object_type: object_type.into(),
        namespace: namespace(domain),
        native_key: key.into(),
    }
}
fn id_json(id: &Id) -> Value {
    serde_json::to_value(id).unwrap()
}
fn fields(items: &[(&str, Value)]) -> BTreeMap<String, Knowledge> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), Knowledge::Value(v.clone())))
        .collect()
}
fn obs(
    revision: &str,
    change: Change,
    supersedes: Option<&str>,
    fields: BTreeMap<String, Knowledge>,
) -> Observation {
    Observation {
        revision: revision.into(),
        source_revision: format!("src-{revision}"),
        observed_at: 1,
        fresh_until: ont_store::NEVER_STALE,
        change,
        supersedes: supersedes.map(str::to_string),
        coverage: Coverage::Complete,
        fields,
        lineage: Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: format!("/{revision}"),
        },
    }
}
fn initial(revision: &str, fields: BTreeMap<String, Knowledge>) -> Observation {
    obs(revision, Change::Initial, None, fields)
}
fn update(revision: &str, after: &str, fields: BTreeMap<String, Knowledge>) -> Observation {
    obs(revision, Change::Update, Some(after), fields)
}

/// An Ontology-owned object type keyed by `/native_key`.
fn owned(properties: Value) -> Value {
    json!({"description":"A thing.","owner":"ontology","primary_key":{"from":"/native_key"},"properties":properties})
}
fn prop(ty: Value, required: bool) -> Value {
    json!({"type": ty, "required": required})
}
/// A schema of `domain` at `version`; every type and action granted.
fn schema(domain: &str, version: u64, object_types: Value) -> Value {
    json!({
        "format":"ontology-schema/v1","domain":domain,"version":version,
        "namespace":{"instance":"test","account":domain},"scope_keys":[],
        "value_types":{},"object_types":object_types,"link_types":{},
        "action_types":{},"functions":{},"sources":{},"grants":[]
    })
}
fn granted(mut s: Value) -> Value {
    let types: Vec<String> = s["object_types"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let actions: Vec<String> = s["action_types"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    s["grants"] =
        json!([{"principal":"agent","scope":{},"read":types,"derive":types,"actions":actions}]);
    s
}
fn listing(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}
fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}
/// DIR holds one file a domain and the archive; nothing is left beside it.
fn only_files(fx: &Fx, domains: &[&str]) {
    let mut expected: BTreeSet<String> = domains.iter().map(|d| format!("{d}.sqlite")).collect();
    expected.insert("archive.jsonl".into());
    assert_eq!(listing(&fx.dir()), expected);
    assert_eq!(listing(&fx.out()), BTreeSet::from(["sql".to_string()]));
}

/// A two-version fixture of one kind of change: `v1`, then the objects
/// before the change, `v2`, then the objects after it.
fn kind(v1: Value, before: impl FnOnce(&Fx), v2: Value, after: impl FnOnce(&Fx)) -> (Fx, Value) {
    let fx = Fx::new();
    fx.install(&granted(v1));
    before(&fx);
    fx.install(&granted(v2));
    after(&fx);
    let answer = fx.convert();
    (fx, answer)
}
fn item(key: &str) -> Id {
    id("alpha", "item", key)
}

#[test]
fn convert_builds_one_file_a_domain_and_counts_both_sides() {
    // spec: specs/ont/convert.md#R1
    // spec: specs/ont/convert.md#R3
    // spec: specs/ont/convert.md#R4
    // spec: specs/ont/convert.md#R5
    // spec: specs/ont/convert.md#R6
    // spec: specs/ont/convert.md#R7
    // spec: specs/ont/convert.md#R8
    // spec: specs/ont/convert.md#R9
    let fx = Fx::new();
    let mut alpha = schema(
        "alpha",
        1,
        json!({
            "item": owned(json!({"name": prop(json!("string"), true), "size": prop(json!("integer"), false)})),
            "tag": {"description":"A tag.","owner":"ontology","primary_key":{"from":"$action_id"},"properties":{"label": prop(json!("string"), true)}}
        }),
    );
    alpha["action_types"] = json!({"add_tag": {
        "description": "Create a tag.",
        "parameters": {"label": {"type": "string", "required": true}},
        "submission_criteria": [],
        "rules": [{"create_object": "tag", "set": {"label": "$label"}}]
    }});
    fx.install(&granted(alpha));
    fx.install(&granted(schema(
        "beta",
        1,
        json!({"box": owned(json!({"name": prop(json!("string"), true)}))}),
    )));
    let named = |text: &str| fields(&[("name", json!(format!("field-text-{text}")))]);
    // Partial coverage, lineage, supersedes and different fresh_until values.
    let one = item("key-secret-1");
    let mut first = initial("rev-secret-1a", named("one"));
    first.coverage = Coverage::Partial;
    first.fresh_until = 500;
    first.lineage.pointer = "/lineage-one".into();
    fx.put(&one, first, 10);
    let mut second = update("rev-secret-1b", "rev-secret-1a", named("one-b"));
    second.observed_at = 400;
    second.fresh_until = 2000;
    fx.put(&one, second, 20);
    let third = obs(
        "rev-secret-1c",
        Change::Correction,
        Some("rev-secret-1b"),
        fields(&[("name", json!("field-text-one-c")), ("size", json!(3))]),
    );
    fx.put(&one, third, 30);
    // A retracted object.
    let two = item("key-secret-2");
    fx.put(&two, initial("rev-secret-2a", named("two")), 10);
    fx.put(
        &two,
        obs(
            "rev-secret-2b",
            Change::Retraction,
            Some("rev-secret-2a"),
            BTreeMap::new(),
        ),
        11,
    );
    // An object made `initial` again after its retraction.
    let three = item("key-secret-3");
    fx.put(&three, initial("rev-secret-3a", named("three")), 10);
    fx.put(
        &three,
        obs(
            "rev-secret-3b",
            Change::Retraction,
            Some("rev-secret-3a"),
            BTreeMap::new(),
        ),
        11,
    );
    fx.put(&three, initial("rev-secret-3c", named("three-again")), 12);
    fx.put(
        &three,
        update("rev-secret-3d", "rev-secret-3c", named("three-d")),
        13,
    );
    // 102 observations of one object.
    let four = item("key-secret-4");
    fx.put(&four, initial("rev-secret-4-0", named("four-0")), 1);
    for i in 1..102 {
        fx.put(
            &four,
            update(
                &format!("rev-secret-4-{i}"),
                &format!("rev-secret-4-{}", i - 1),
                named(&format!("four-{i}")),
            ),
            1 + i,
        );
    }
    let tag = fx.apply("add_tag", json!({"label": "field-text-tag"}));
    let before = listing(&fx.0.join("src"));

    let answer = fx.convert();
    let counts = json!({
        "objects": {"item": 4, "tag": 1},
        "observations": {"item": 111, "tag": 1},
        "schema_installs": {"alpha": 1, "beta": 1},
        "actions": 1,
        "last_action_seq": 1
    });
    let mut target = counts.clone();
    target["domains"] = json!(["alpha", "beta"]);
    assert_eq!(
        answer,
        json!({
            "status": "ok",
            "source": counts,
            "target": target,
            "archive": {"objects": {}, "observations": {}},
            "unlinked_edits": 0,
            "oversized_observations": 0
        })
    );
    let text = answer.to_string();
    for secret in [
        "field-text",
        "key-secret",
        "rev-secret",
        "/lineage",
        &*fx.0.display().to_string(),
    ] {
        assert!(!text.contains(secret), "{secret}");
    }
    // Before the first get: one file a domain and the archive, their modes,
    // nothing left beside DIR, and the source directory as it was.
    only_files(&fx, &["alpha", "beta"]);
    assert_eq!(mode(&fx.dir()), 0o700);
    for name in ["alpha.sqlite", "beta.sqlite", "archive.jsonl"] {
        assert_eq!(mode(&fx.dir().join(name)), 0o600, "{name}");
    }
    assert_eq!(std::fs::read(fx.dir().join("archive.jsonl")).unwrap(), b"");
    assert_eq!(listing(&fx.0.join("src")), before);
    // Every object reads the same, at times before and after a freshness bound.
    for id in [&one, &two, &three, &four] {
        for now in [NOW, 450, 3000] {
            fx.same_at(now, &id_json(id));
        }
    }
    let got = fx.same(&id_json(&one));
    let observations = &got["result"]["objects"][0]["observations"];
    assert_eq!(observations.as_array().unwrap().len(), 3);
    assert_eq!(observations[0]["coverage"], "partial");
    assert_eq!(observations[1]["supersedes"], "rev-secret-1a");
    assert_eq!(observations[0]["schema"]["version"], 1);
    let got = fx.same(&id_json(&four));
    assert_eq!(got["result"]["basis"]["older_omitted"], 2);
    let got = fx.same(&tag);
    assert_eq!(
        got["result"]["objects"][0]["observations"][0]["fields"]["label"]["value"],
        "field-text-tag"
    );
    // The retracted object reads with its retraction as head on both cores.
    let got = fx.same(&id_json(&two));
    assert_eq!(got["result"]["objects"][0]["head"], "rev-secret-2b");
}

#[test]
fn convert_never_writes_the_source() {
    // spec: specs/ont/convert.md#R2
    use sha2::Digest;
    let fx = Fx::new();
    fx.install(&granted(schema(
        "alpha",
        1,
        json!({"item": owned(json!({"name": prop(json!("string"), true)}))}),
    )));
    fx.put(
        &item("k1"),
        initial("r1", fields(&[("name", json!("one"))])),
        5,
    );
    let state = || {
        let digest = format!(
            "{:x}",
            sha2::Sha256::digest(std::fs::read(fx.src()).unwrap())
        );
        let files: BTreeMap<String, u64> = std::fs::read_dir(fx.0.join("src"))
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (
                    e.file_name().into_string().unwrap(),
                    e.metadata().unwrap().len(),
                )
            })
            .collect();
        (digest, files)
    };
    let before = state();
    fx.convert();
    assert_eq!(state(), before);
    fx.same(&id_json(&item("k1")));
    assert_eq!(state(), before);
}

#[test]
fn convert_refusals_leave_no_target() {
    // spec: specs/ont/convert.md#R1
    // spec: specs/ont/convert.md#R3
    // spec: specs/ont/convert.md#R5
    let fx = Fx::new();
    fx.install(&granted(schema(
        "alpha",
        1,
        json!({"item": owned(json!({"name": prop(json!("string"), true)}))}),
    )));
    fx.put(
        &item("k1"),
        initial("r1", fields(&[("name", json!("one"))])),
        5,
    );
    let dir = fx.dir();
    let left = |kept: &[&str]| {
        assert!(!dir.exists());
        let expected: BTreeSet<String> = kept.iter().map(|s| s.to_string()).collect();
        assert_eq!(listing(&fx.out()), expected);
    };
    let refused = |out: ont::Outcome, code: &str| -> Value {
        assert_eq!(out.code, 2, "{}{}", out.stdout, out.stderr);
        let answer: Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(answer["code"], code, "{answer}");
        answer
    };
    // No --store.
    let answer = refused(
        run(&["store", "convert", &dir.display().to_string()]),
        "invalid_argument",
    );
    assert_eq!(answer["field"], "--store");
    left(&[]);
    // The default store: refused before any open.
    let answer = refused(
        fx.convert_from(Path::new(ont::DEFAULT_STORE), &dir),
        "convert_default_store",
    );
    assert_eq!(answer["field"], "--store");
    left(&[]);
    // DIR without a final name.
    let answer = refused(
        fx.convert_from(&fx.src(), &dir.join("..")),
        "invalid_argument",
    );
    assert_eq!(answer["field"], "DIR");
    // A link at DIR's parent or at its parent's parent.
    std::os::unix::fs::symlink(fx.out(), fx.0.join("link")).unwrap();
    std::os::unix::fs::symlink(&fx.0, fx.0.join("up")).unwrap();
    for target in [fx.0.join("link/sql"), fx.0.join("up/out/sql")] {
        let answer = refused(fx.convert_from(&fx.src(), &target), "store_path_is_symlink");
        assert_eq!(answer["field"], "DIR");
        left(&[]);
    }
    // A parent that does not exist.
    let missing = fx.0.join("missing");
    let answer = refused(
        fx.convert_from(&fx.src(), &missing.join("sql")),
        "store_not_found",
    );
    assert_eq!(answer["path"], missing.display().to_string());
    // Something at DIR.
    std::fs::write(&dir, b"").unwrap();
    let answer = refused(fx.convert_from(&fx.src(), &dir), "convert_target_exists");
    assert_eq!(answer["field"], "DIR");
    std::fs::remove_file(&dir).unwrap();
    // A conversion begun before: its directory is left as it is.
    let begun = fx.out().join(".sql.converting");
    std::fs::create_dir(&begun).unwrap();
    std::fs::write(begun.join("x"), b"y").unwrap();
    let answer = refused(fx.convert_from(&fx.src(), &dir), "convert_in_progress");
    assert_eq!(answer["field"], "DIR");
    left(&[".sql.converting"]);
    assert_eq!(std::fs::read(begun.join("x")).unwrap(), b"y");
    std::fs::remove_dir_all(&begun).unwrap();
    // A source that does not exist.
    refused(
        fx.convert_from(&fx.0.join("src/none.sqlite"), &dir),
        "store_not_found",
    );
    left(&[]);
    // A copy whose object has a scope of another domain.
    std::fs::create_dir(fx.0.join("copy")).unwrap();
    let copy = fx.0.join("copy/store.sqlite");
    std::fs::copy(fx.src(), &copy).unwrap();
    let c = rusqlite::Connection::open(&copy).unwrap();
    c.execute(
        "UPDATE objects SET scope=?1",
        [serde_json::to_string(&scope("beta")).unwrap()],
    )
    .unwrap();
    drop(c);
    let answer = refused(fx.convert_from(&copy, &dir), "convert_row_refused");
    assert_eq!(
        (&answer["reason"], &answer["domain"], &answer["object_type"]),
        (&json!("schema_violation"), &json!("alpha"), &json!("item"))
    );
    assert!(!answer.to_string().contains("k1"));
    left(&[]);
    // A copy with a payload that does not decode: internal.
    std::fs::copy(fx.src(), &copy).unwrap();
    let c = rusqlite::Connection::open(&copy).unwrap();
    c.execute("UPDATE observations SET payload='{'", [])
        .unwrap();
    drop(c);
    let out = fx.convert_from(&copy, &dir);
    assert_eq!(out.code, 1, "{}", out.stdout);
    assert!(out.stderr.starts_with("store_failure@"), "{}", out.stderr);
    left(&[]);
}

#[test]
fn kind_type_added_reads_the_same() {
    // spec: specs/ont/convert.md#R9
    let v1 = schema(
        "alpha",
        1,
        json!({"item": owned(json!({"name": prop(json!("string"), true)}))}),
    );
    let mut v2 = schema(
        "alpha",
        2,
        json!({
            "item": owned(json!({"name": prop(json!("string"), true), "shelf": prop(json!({"ref": "shelf"}), false)})),
            "shelf": owned(json!({"label": prop(json!("string"), true)}))
        }),
    );
    v2["link_types"] = json!({"item_shelf": {
        "from": "item", "via": "shelf", "to": "shelf", "cardinality": "many_to_one",
        "names": {"forward": "shelf", "reverse": "items"}
    }});
    let shelf = id("alpha", "shelf", "s1");
    let (fx, _) = kind(
        v1,
        |fx| {
            fx.put(
                &item("before"),
                initial("r1", fields(&[("name", json!("b"))])),
                5,
            );
            fx.put(
                &item("both"),
                initial("r1", fields(&[("name", json!("x"))])),
                5,
            );
        },
        v2,
        |fx| {
            fx.put(&shelf, initial("r1", fields(&[("label", json!("top"))])), 6);
            fx.put(
                &item("both"),
                update(
                    "r2",
                    "r1",
                    fields(&[("name", json!("x")), ("shelf", id_json(&shelf))]),
                ),
                7,
            );
        },
    );
    for id in [item("before"), item("both"), shelf] {
        fx.same(&id_json(&id));
    }
    let got = fx.same(&id_json(&item("both")));
    let observations = &got["result"]["objects"][0]["observations"];
    assert_eq!(
        (
            &observations[0]["schema"]["version"],
            &observations[1]["schema"]["version"]
        ),
        (&json!(1), &json!(2))
    );
}

#[test]
fn kind_optional_property_added_reads_the_same() {
    // spec: specs/ont/convert.md#R9
    let v1 = schema(
        "alpha",
        1,
        json!({"item": owned(json!({"name": prop(json!("string"), true)}))}),
    );
    let v2 = schema(
        "alpha",
        2,
        json!({"item": owned(json!({
            "name": prop(json!("string"), true),
            "principles": prop(json!({"array": "string"}), false)
        }))}),
    );
    let (fx, _) = kind(
        v1,
        |fx| {
            fx.put(
                &item("before"),
                initial("r1", fields(&[("name", json!("b"))])),
                5,
            );
            fx.put(
                &item("both"),
                initial("r1", fields(&[("name", json!("x"))])),
                5,
            );
        },
        v2,
        |fx| {
            fx.put(
                &item("both"),
                update(
                    "r2",
                    "r1",
                    fields(&[("name", json!("x")), ("principles", json!(["p1", "p2"]))]),
                ),
                7,
            );
        },
    );
    for key in ["before", "both"] {
        fx.same(&id_json(&item(key)));
    }
}

#[test]
fn kind_required_property_made_optional_reads_the_same() {
    // spec: specs/ont/convert.md#R9
    let hold = |required: bool, version: u64| {
        schema(
            "alpha",
            version,
            json!({"hold": owned(json!({
                "task": prop(json!("string"), required),
                "effect": prop(json!("string"), true)
            }))}),
        )
    };
    let h = |key: &str| id("alpha", "hold", key);
    let (fx, _) = kind(
        hold(true, 1),
        |fx| {
            let both = fields(&[("task", json!("t1")), ("effect", json!("merge"))]);
            fx.put(&h("before"), initial("r1", both.clone()), 5);
            fx.put(&h("both"), initial("r1", both), 5);
        },
        hold(false, 2),
        |fx| {
            fx.put(
                &h("both"),
                update("r2", "r1", fields(&[("effect", json!("merge"))])),
                7,
            );
            fx.put(
                &h("after"),
                initial("r1", fields(&[("effect", json!("push"))])),
                8,
            );
        },
    );
    for key in ["before", "both", "after"] {
        fx.same(&id_json(&h(key)));
    }
}

#[test]
fn kind_enum_value_added_reads_the_same() {
    // spec: specs/ont/convert.md#R9
    let unit = |values: Value, version: u64| {
        let mut s = schema(
            "alpha",
            version,
            json!({"unit": owned(json!({"kind": prop(json!({"value_type": "unit_kind"}), true)}))}),
        );
        s["value_types"] = json!({"unit_kind": {"base": "string", "enum": values}});
        s
    };
    let u = |key: &str| id("alpha", "unit", key);
    let (fx, _) = kind(
        unit(json!(["rust", "schema"]), 1),
        |fx| {
            fx.put(
                &u("before"),
                initial("r1", fields(&[("kind", json!("rust"))])),
                5,
            );
            fx.put(
                &u("both"),
                initial("r1", fields(&[("kind", json!("schema"))])),
                5,
            );
        },
        unit(json!(["rust", "schema", "python"]), 2),
        |fx| {
            fx.put(
                &u("both"),
                update("r2", "r1", fields(&[("kind", json!("python"))])),
                7,
            );
        },
    );
    for key in ["before", "both"] {
        fx.same(&id_json(&u(key)));
    }
}

#[test]
fn kind_property_retired_reads_the_same() {
    // spec: specs/ont/convert.md#R9
    let note = |label: bool, version: u64| {
        let mut properties = json!({"title": prop(json!("string"), true)});
        if label {
            properties["label"] = prop(json!("string"), false);
        }
        schema("alpha", version, json!({"note": owned(properties)}))
    };
    let n = |key: &str| id("alpha", "note", key);
    let labelled = || fields(&[("title", json!("t")), ("label", json!("old"))]);
    let (fx, _) = kind(
        note(true, 1),
        |fx| {
            fx.put(&n("before"), initial("r1", labelled()), 5);
            fx.put(&n("both"), initial("r1", labelled()), 5);
        },
        note(false, 2),
        |fx| {
            fx.put(
                &n("both"),
                update("r2", "r1", fields(&[("title", json!("t2"))])),
                7,
            );
        },
    );
    for key in ["before", "both"] {
        fx.same(&id_json(&n(key)));
    }
    // The retired key stays in the old observation on both cores.
    let got = fx.same(&id_json(&n("before")));
    assert_eq!(
        got["result"]["objects"][0]["observations"][0]["fields"]["label"]["value"],
        "old"
    );
}

#[test]
fn kind_type_retired_goes_to_the_archive() {
    // spec: specs/ont/convert.md#R6
    // spec: specs/ont/convert.md#R9
    let v1 = schema(
        "alpha",
        1,
        json!({
            "item": owned(json!({"name": prop(json!("string"), true)})),
            "old": owned(json!({"label": prop(json!("string"), true)}))
        }),
    );
    let v2 = schema(
        "alpha",
        2,
        json!({"item": owned(json!({"name": prop(json!("string"), true)}))}),
    );
    let old = id("alpha", "old", "o1");
    let first = initial("r1", fields(&[("label", json!("gone"))]));
    let (fx, answer) = kind(
        v1,
        |fx| {
            fx.put(&old, first.clone(), 5);
            fx.put(
                &item("both"),
                initial("r1", fields(&[("name", json!("x"))])),
                5,
            );
        },
        v2,
        |fx| {
            fx.put(
                &item("both"),
                update("r2", "r1", fields(&[("name", json!("y"))])),
                7,
            );
        },
    );
    assert_eq!(
        answer["archive"],
        json!({"objects": {"old": 1}, "observations": {"old": 1}})
    );
    assert_eq!(answer["target"]["objects"], json!({"item": 1}));
    assert_eq!(answer["source"]["objects"], json!({"item": 1, "old": 1}));
    only_files(&fx, &["alpha"]);
    // The retired type's object: unavailable on both cores.
    let (gone, code) = fx.same_at(NOW, &id_json(&old));
    assert_eq!((code, &gone["code"]), (2, &json!("unavailable")), "{gone}");
    // The kept type's object reads the same.
    let got = fx.same(&id_json(&item("both")));
    let pin_v1 = got["result"]["objects"][0]["observations"][0]["schema"].clone();
    assert_eq!(pin_v1["version"], 1);
    let text = std::fs::read_to_string(fx.dir().join("archive.jsonl")).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines,
        vec![json!({
            "id": id_json(&old),
            "scope": scope("alpha"),
            "head": "r1",
            "retracted": false,
            "observations": [{"observation": first, "ingested_at": 5, "schema_pin": pin_v1}]
        })]
    );
}

#[test]
fn kind_source_owned_type_reads_the_same() {
    // spec: specs/ont/convert.md#R9
    let task = |glob: &str, version: u64| {
        let mut s = schema(
            "alpha",
            version,
            json!({"task": {
                "description": "A task.",
                "owner": {"source": "states"},
                "primary_key": {"from": "/dir"},
                "title": "directory",
                "properties": {"directory": {"type": "string", "required": true, "from": "/dir_path"}}
            }}),
        );
        s["sources"] = json!({"states": {
            "kind": "markdown_fields", "glob": glob, "head_lines": 40,
            "complete_listing": true, "fresh_for_s": 3600
        }});
        s
    };
    let t = |key: &str| id("alpha", "task", key);
    let dir = |d: &str| fields(&[("directory", json!(d))]);
    let (fx, _) = kind(
        task("/tmp/ont-convert-fixture-a/*/STATE.md", 1),
        |fx| {
            let mut o = initial("r1", dir("/a/one"));
            o.coverage = Coverage::Partial;
            o.observed_at = 100;
            o.fresh_until = 1500;
            fx.put(&t("before"), o, 5);
            let mut o = initial("r1", dir("/a/two"));
            o.observed_at = 100;
            o.fresh_until = 900;
            fx.put(&t("both"), o, 5);
        },
        task("/tmp/ont-convert-fixture-b/*/STATE.md", 2),
        |fx| {
            let mut o = update("r2", "r1", dir("/b/two"));
            o.coverage = Coverage::Partial;
            o.observed_at = 950;
            o.fresh_until = 1200;
            fx.put(&t("both"), o, 7);
            let mut o = update("r3", "r2", dir("/b/two"));
            o.observed_at = 960;
            o.fresh_until = 1300;
            fx.put(&t("both"), o, 8);
            fx.renew(&t("both"), 990, 5000);
        },
    );
    for key in ["before", "both"] {
        for now in [NOW, 1400, 6000] {
            fx.same_at(now, &id_json(&t(key)));
        }
    }
    let got = fx.same(&id_json(&t("both")));
    let observations = &got["result"]["objects"][0]["observations"];
    assert_eq!(observations[2]["fresh_until"], 5000);
    assert_eq!(observations[2]["coverage"], "complete");
    assert_eq!(observations[1]["coverage"], "partial");
}

#[test]
fn kind_actions_across_versions_are_carried() {
    // spec: specs/ont/convert.md#R7
    // spec: specs/ont/convert.md#R9
    let notes = |version: u64, ping: bool| {
        let mut s = schema(
            "alpha",
            version,
            json!({"note": {"description":"A note.","owner":"ontology","primary_key":{"from":"$action_id"},"properties":{"title": prop(json!("string"), true)}}}),
        );
        let create = |title: &str| {
            json!({
                "description": "Create a note.",
                "parameters": {"title": {"type": "string", "required": true}},
                "submission_criteria": [],
                "rules": [{"create_object": "note", "set": {"title": title}}]
            })
        };
        s["action_types"] = json!({"add_note": create("$title")});
        if ping {
            s["action_types"]["ping"] = create("$title");
        } else {
            // Version 2 adds an action that changes a note made under version 1.
            s["action_types"]["rename_note"] = json!({
                "description": "Rename a note.",
                "parameters": {
                    "note": {"type": {"ref": "note"}, "required": true},
                    "title": {"type": "string", "required": true}
                },
                "submission_criteria": [],
                "rules": [{"modify_object": "note", "set": {"title": "$title"}}]
            });
        }
        granted(s)
    };
    let fx = Fx::new();
    fx.install(&notes(1, true));
    let a = fx.apply("add_note", json!({"title": "first"}));
    let b = fx.apply("ping", json!({"title": "pinged"}));
    fx.install(&notes(2, false));
    let c = fx.apply("add_note", json!({"title": "third"}));
    // `a` is observed on both sides of the change, `b` only before it.
    let renamed = fx.apply("rename_note", json!({"note": a, "title": "first-renamed"}));
    assert_eq!(renamed, a);
    let answer = fx.convert();
    assert_eq!(answer["source"]["actions"], 4);
    assert_eq!(answer["source"]["last_action_seq"], 4);
    assert_eq!(
        answer["source"]["last_action_seq"],
        answer["target"]["last_action_seq"]
    );
    assert_eq!(answer["unlinked_edits"], 0);
    let store = ont_sql::Store::open(&fx.dir()).unwrap();
    let r = store.reader("alpha").unwrap();
    let mut stmt = r
        .prepare(
            "SELECT l.seq,l.action_type,l.schema_version,e.ordinal,h.key FROM action_log l JOIN action_edits e ON e.action_seq=l.seq JOIN history h ON h.sequence=e.history_sequence ORDER BY l.seq",
        )
        .unwrap();
    let rows: Vec<(i64, String, i64, i64, String)> = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let key = |v: &Value| v["native_key"].as_str().unwrap().to_string();
    assert_eq!(
        rows,
        vec![
            (1, "add_note".into(), 1, 0, key(&a)),
            (2, "ping".into(), 1, 0, key(&b)),
            (3, "add_note".into(), 2, 0, key(&c)),
            (4, "rename_note".into(), 2, 0, key(&a)),
        ]
    );
    drop(stmt);
    drop(r);
    drop(store);
    for id in [&a, &b, &c] {
        fx.same(id);
    }
    let got = fx.same(&a);
    let observations = &got["result"]["objects"][0]["observations"];
    assert_eq!(
        (
            &observations[0]["schema"]["version"],
            &observations[1]["schema"]["version"]
        ),
        (&json!(1), &json!(2))
    );
    assert_eq!(observations[1]["fields"]["title"]["value"], "first-renamed");
}
