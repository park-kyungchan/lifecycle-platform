#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The reads of the second store core (`specs/ont/read-sql.md`): one synthetic
//! schema (domain `alpha`) and the same observations, appended in the same
//! order with the same `ingested_at`, in a present store and an SQL store; the
//! read cases of get, search and around run against both cores.
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1000;
const V1: &str = "sql-reads.schema.json";
const V2: &str = "sql-reads-v2.schema.json";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}
fn domain(ty: &str) -> &'static str {
    if ty == "task" { "beta" } else { "alpha" }
}
fn id(ty: &str, key: &str) -> Value {
    json!({"object_type":ty,"namespace":{"instance":"test","account":domain(ty)},"native_key":key})
}
fn scope_of(ty: &str, tenant: &str) -> Scope {
    let d = domain(ty);
    Scope::Domain {
        namespace: Namespace {
            instance: "test".into(),
            account: d.into(),
        },
        domain: d.into(),
        keys: if d == "beta" {
            BTreeMap::new()
        } else {
            BTreeMap::from([("tenant".to_string(), tenant.to_string())])
        },
    }
}
fn val(v: Value) -> Knowledge {
    Knowledge::Value(v)
}
fn fields(items: &[(&str, Knowledge)]) -> BTreeMap<String, Knowledge> {
    items
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}
/// An observation of an Ontology-owned object: complete, never stale.
fn obs(
    revision: &str,
    change: Change,
    supersedes: Option<&str>,
    fields: BTreeMap<String, Knowledge>,
) -> Observation {
    Observation {
        revision: revision.into(),
        source_revision: format!("s-{revision}"),
        observed_at: 1,
        fresh_until: ont::action::FRESH_UNTIL_MAX,
        change,
        supersedes: supersedes.map(str::to_string),
        coverage: Coverage::Complete,
        fields,
        lineage: Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: "/synthetic".into(),
        },
    }
}

/// A present store and an SQL store of the same schema and observations.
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
            "ont-sql-reads-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(root.join("p")).unwrap();
        std::fs::create_dir(root.join("sql")).unwrap();
        let pair = Pair(root);
        pair.install(V1);
        pair.install("sql-reads-beta.schema.json");
        pair
    }
    /// Both stores with `alpha` from `alpha` and `beta` from its fixture.
    fn with_alpha(alpha: &Value) -> Self {
        let pair = Self::new();
        let bytes = serde_json::to_vec_pretty(alpha).unwrap();
        for dir in [pair.store(), pair.dir()] {
            let mut sql = ont_sql::Store::open(&dir).unwrap();
            sql.install_schema(
                &bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        }
        pair
    }
    fn store(&self) -> PathBuf {
        self.0.join("p")
    }
    fn dir(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn install(&self, name: &str) {
        let file = fixture(name);
        let bytes = std::fs::read(&file).unwrap();
        for dir in [self.store(), self.dir()] {
            let mut sql = ont_sql::Store::open(&dir).unwrap();
            sql.install_schema(
                &bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        }
    }
    /// Append one observation to both stores.
    fn put(&self, ty: &str, key: &str, tenant: &str, observation: Observation) {
        for dir in [self.store(), self.dir()] {
            let mut sql = ont_sql::Store::open(&dir).unwrap();
            sql.write(domain(ty), |w| {
                w.append(&ont_sql::Edit {
                    object_type: ty.into(),
                    key: key.into(),
                    scope: scope_of(ty, tenant),
                    observation: observation.clone(),
                    ingested_at: NOW,
                })
                .map(|_| ())
            })
            .unwrap();
        }
    }
    /// One `initial` of an Ontology-owned object.
    fn one(&self, ty: &str, key: &str, tenant: &str, items: &[(&str, Knowledge)]) {
        self.put(
            ty,
            key,
            tenant,
            obs("r0", Change::Initial, None, fields(items)),
        );
    }
    fn run(&self, sql: bool, now: u64, command: &str, request: &Value) -> ont::Outcome {
        let (option, path) = if sql {
            ("--sql-store", self.dir())
        } else {
            ("--store", self.store())
        };
        ont::run(
            &[
                option.to_string(),
                path.display().to_string(),
                "--now".into(),
                now.to_string(),
                command.into(),
            ],
            request.to_string().as_bytes(),
            0,
            0,
        )
    }
    /// The answer of both cores, asserted equal (stdout and exit code).
    fn same_at(&self, now: u64, command: &str, request: &Value) -> Value {
        let present = self.run(false, now, command, request);
        let sql = self.run(true, now, command, request);
        assert!(present.stderr.is_empty(), "{}", present.stderr);
        assert!(sql.stderr.is_empty(), "{}", sql.stderr);
        assert_eq!(
            (&present.stdout, present.code),
            (&sql.stdout, sql.code),
            "{command} {request}"
        );
        serde_json::from_str(&present.stdout).unwrap()
    }
    fn same(&self, command: &str, request: &Value) -> Value {
        self.same_at(NOW, command, request)
    }
    /// The answer of one core and its exit code.
    fn one_core(&self, sql: bool, command: &str, request: &Value) -> (Value, i32) {
        let out = self.run(sql, NOW, command, request);
        assert!(out.stderr.is_empty(), "{}", out.stderr);
        (serde_json::from_str(&out.stdout).unwrap(), out.code)
    }
}

fn keys(answer: &Value) -> Vec<String> {
    answer["result"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"]["native_key"].as_str().unwrap().to_string())
        .collect()
}
fn refused(answer: &Value, code: &str, field: &str) {
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(answer["code"], code, "{answer}");
    assert_eq!(answer["field"], field, "{answer}");
}

/// The objects of the get cases: values, `missing` and absence across
/// `initial`, `update`, `refresh`; retractions; 102 observations; hidden.
fn get_pair() -> Pair {
    let p = Pair::new();
    let a1 = fields(&[
        ("code", val(json!("x"))),
        ("name", val(json!("A"))),
        ("count", val(json!(1))),
    ]);
    let a2 = fields(&[
        ("code", val(json!("x"))),
        ("name", Knowledge::Missing),
        ("count", val(json!(2))),
    ]);
    let a4 = fields(&[("code", val(json!("x"))), ("name", val(json!("A2")))]);
    p.put("item", "a", "public", obs("r0", Change::Initial, None, a1));
    p.put(
        "item",
        "a",
        "public",
        obs("r1", Change::Update, Some("r0"), a2.clone()),
    );
    p.put(
        "item",
        "a",
        "public",
        obs("r2", Change::Refresh, Some("r1"), a2),
    );
    p.put(
        "item",
        "a",
        "public",
        obs("r3", Change::Update, Some("r2"), a4),
    );
    let r = fields(&[("code", val(json!("r")))]);
    p.put(
        "item",
        "r",
        "public",
        obs("r0", Change::Initial, None, r.clone()),
    );
    p.put(
        "item",
        "r",
        "public",
        obs("r1", Change::Retraction, Some("r0"), BTreeMap::new()),
    );
    p.put(
        "item",
        "r",
        "public",
        obs("r2", Change::Initial, None, r.clone()),
    );
    p.put(
        "item",
        "gone",
        "public",
        obs("r0", Change::Initial, None, r),
    );
    p.put(
        "item",
        "gone",
        "public",
        obs("r1", Change::Retraction, Some("r0"), BTreeMap::new()),
    );
    p.one("item", "many", "public", &[("code", val(json!("m")))]);
    for n in 1..102 {
        p.put(
            "item",
            "many",
            "public",
            obs(
                &format!("r{n}"),
                Change::Update,
                Some(&format!("r{}", n - 1)),
                fields(&[("code", val(json!("m"))), ("count", val(json!(n)))]),
            ),
        );
    }
    p.one("item", "h", "private", &[("code", val(json!("h")))]);
    let task = fields(&[("directory", val(json!("t1"))), ("label", val(json!("x")))]);
    p.put(
        "task",
        "t1",
        "",
        Observation {
            fresh_until: 5000,
            ..obs("r0", Change::Initial, None, task.clone())
        },
    );
    p.put(
        "task",
        "t1",
        "",
        Observation {
            fresh_until: 5000,
            ..obs("r1", Change::Refresh, Some("r0"), task)
        },
    );
    p
}

#[test]
fn get_is_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R4
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R7
    let p = get_pair();
    let a = p.same("get", &json!({"id":id("item","a")}));
    assert_eq!(a["status"], "ok", "{a}");
    let observations = a["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap();
    assert_eq!(observations.len(), 4);
    assert_eq!(observations[1]["fields"]["name"], json!({"kind":"missing"}));
    assert!(observations[3]["fields"].get("count").is_none());
    // An object of the second domain, read from its own file.
    let task = p.same("get", &json!({"id":id("task","t1")}));
    assert_eq!(task["status"], "ok", "{task}");
    assert_eq!(
        task["schema"].as_object().map(|s| s.len()),
        Some(1),
        "{task}"
    );
    assert!(task["schema"].get("beta").is_some(), "{task}");
    assert_eq!(
        task["result"]["objects"][0]["observations"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    let r = p.same("get", &json!({"op":"get","id":id("item","r")}));
    assert_eq!(r["status"], "ok", "{r}");
    p.same("get", &json!({"id":id("item","gone")}));
    let many = p.same("get", &json!({"id":id("item","many")}));
    assert_eq!(many["result"]["basis"]["older_omitted"], 2, "{many}");
    assert_eq!(
        many["result"]["objects"][0]["observations"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    let mut other = id("item", "a");
    other["namespace"]["account"] = json!("beta");
    let empty_type = id("", "a");
    for request in [
        json!({"id":id("item","h")}),
        json!({"id":id("item","zz")}),
        json!({"id":id("nope","a")}),
        json!({"id":other}),
        json!({"id":id("item","")}),
        json!({"id":empty_type}),
        json!({"id":id("vault","a")}),
    ] {
        let answer = p.same("get", &request);
        assert_eq!(answer["status"], "refused", "{answer}");
    }
    assert_eq!(
        p.same("get", &json!({"id":id("item","h")}))["code"],
        "unavailable"
    );
    assert_eq!(
        p.same("get", &json!({"id":id("item","")}))["code"],
        "unavailable"
    );
    for request in [
        json!({"op":"search","id":id("item","a")}),
        json!({"id":id("item","a"),"other":1}),
        json!({}),
    ] {
        p.same("get", &request);
    }
}

/// The objects of the search cases: no item lacks `name` or `count`.
fn search_pair() -> Pair {
    let p = Pair::new();
    let item = |key: &str, tenant: &str, name: Knowledge, count: Knowledge, code: &str| {
        p.one(
            "item",
            key,
            tenant,
            &[("name", name), ("count", count), ("code", val(json!(code)))],
        );
    };
    item("i1", "public", val(json!("Iron")), val(json!(1)), "a");
    item("i2", "public", val(json!("Ink")), val(json!(2)), "b");
    item("i3", "public", Knowledge::Missing, val(json!(3)), "c");
    item("i4", "public", val(json!("Oak")), Knowledge::Missing, "a");
    item("i5", "public", val(json!("Ivy")), val(json!(2)), "d");
    item("i6", "private", val(json!("Ice")), val(json!(2)), "a");
    item("i7", "public", val(json!("Ion")), val(json!(2)), "a");
    p.put(
        "item",
        "i7",
        "public",
        obs("r1", Change::Retraction, Some("r0"), BTreeMap::new()),
    );
    let task = |key: &str, label: Option<Knowledge>, coverage: Coverage, fresh_until: u64| {
        let mut items = vec![("directory", val(json!(key)))];
        if let Some(label) = label {
            items.push(("label", label));
        }
        let mut o = obs("r0", Change::Initial, None, fields(&items));
        o.coverage = coverage;
        o.fresh_until = fresh_until;
        p.put("task", key, "public", o);
    };
    task("t1", Some(val(json!("x"))), Coverage::Complete, 5000);
    task("t2", Some(val(json!("y"))), Coverage::Complete, 5000);
    task("t3", Some(Knowledge::Missing), Coverage::Complete, 5000);
    task("t4", None, Coverage::Complete, 5000);
    task("t5", Some(val(json!("x"))), Coverage::Partial, 5000);
    task("t6", Some(val(json!("y"))), Coverage::Complete, 500);
    p
}

fn search_cases(p: &Pair) {
    let filters = [
        json!({"eq":["count",2]}),
        json!({"ne":["count",2]}),
        json!({"lt":["count",3]}),
        json!({"le":["count",2]}),
        json!({"gt":["count",1]}),
        json!({"ge":["count",2]}),
        json!({"in":["code",["a","b"]]}),
        json!({"in":["code",[]]}),
        json!({"prefix":["name","I"]}),
        json!({"unresolved":"name"}),
        json!({"all":[{"eq":["code","a"]},{"prefix":["name","I"]}]}),
        json!({"all":[{"in":["count",[2,3]]},{"ne":["code","d"]}]}),
        json!({"any":[{"eq":["count",3]},{"prefix":["name","O"]}]}),
        json!({"none":[{"eq":["count",2]}]}),
        json!({"none":[{"unresolved":"count"}]}),
    ];
    for filter in filters {
        p.same(
            "search",
            &json!({"op":"search","object_type":"item","where":filter}),
        );
    }
    p.same("search", &json!({"object_type":"item"}));
    for now in [NOW, 20_000] {
        for filter in [json!({"eq":["label","x"]}), json!({"in":["label",["y"]]})] {
            p.same_at(now, "search", &json!({"object_type":"task","where":filter}));
        }
        p.same_at(now, "search", &json!({"object_type":"task"}));
    }
}

#[test]
fn search_is_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R6
    let p = search_pair();
    search_cases(&p);
    let all = p.same("search", &json!({"object_type":"item"}));
    assert_eq!(keys(&all), ["i1", "i2", "i3", "i4", "i5"], "{all}");
    let eq = p.same(
        "search",
        &json!({"object_type":"item","where":{"eq":["count",2]}}),
    );
    assert_eq!(keys(&eq), ["i2", "i5"], "{eq}");
    assert_eq!(eq["result"]["basis"]["unresolved_excluded"], 1, "{eq}");
    let task = p.same(
        "search",
        &json!({"object_type":"task","where":{"eq":["label","x"]}}),
    );
    assert_eq!(keys(&task), ["t1", "t5"], "{task}");
    let stale = p.same_at(20_000, "search", &json!({"object_type":"task"}));
    assert_eq!(
        stale["result"]["basis"]["stale_sources"],
        json!(["feed: ont index --source feed"]),
        "{stale}"
    );
    let one_stale = p.same(
        "search",
        &json!({"object_type":"task","where":{"eq":["label","q"]}}),
    );
    assert_eq!(one_stale["result"]["basis"]["stale"], 1, "{one_stale}");
    // Continuation over pages of 2.
    let mut request = json!({"object_type":"item","limit":2});
    let mut pages = 0;
    loop {
        let page = p.same("search", &request);
        pages += 1;
        match page["result"]["continuation"].as_str() {
            Some(token) => request["continuation"] = json!(token),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    let mut request = json!({"object_type":"item","limit":2,"where":{"ne":["code","z"]}});
    loop {
        let page = p.same("search", &request);
        match page["result"]["continuation"].as_str() {
            Some(token) => request["continuation"] = json!(token),
            None => break,
        }
    }
    for (request, code) in [
        (
            json!({"object_type":"item","continuation":"c1:zz"}),
            "invalid_continuation",
        ),
        (json!({"object_type":"vault"}), "unavailable"),
        (json!({"object_type":"nope"}), "unavailable"),
        (
            json!({"object_type":"item","limit":1001}),
            "limit_too_large",
        ),
        (
            json!({"object_type":"item","where":{"eq":["nope",1]}}),
            "undeclared_property",
        ),
        (
            json!({"object_type":"item","where":{"eq":["count","two"]}}),
            "wrong_value_type",
        ),
        (
            json!({"object_type":"item","where":{"prefix":["count","1"]}}),
            "invalid_filter_operator",
        ),
        (json!({"op":"get","object_type":"item"}), "invalid_request"),
    ] {
        assert_eq!(p.same("search", &request)["code"], code, "{request}");
    }
    // After version 2: every head holds an older pin; a new one the latest.
    p.install(V2);
    p.install("sql-reads-beta-v2.schema.json");
    p.put(
        "task",
        "t7",
        "public",
        Observation {
            fresh_until: 5000,
            ..obs(
                "r0",
                Change::Initial,
                None,
                fields(&[("directory", val(json!("t7"))), ("label", val(json!("x")))]),
            )
        },
    );
    search_cases(&p);
    let task = p.same(
        "search",
        &json!({"object_type":"task","where":{"eq":["label","x"]}}),
    );
    assert_eq!(keys(&task), ["t1", "t5", "t7"], "{task}");
}

/// The objects of the around cases: parts, items linking them, dangling,
/// hidden and retracted targets.
fn around_pair() -> Pair {
    let p = Pair::new();
    for key in ["p1", "p2", "p3", "p4"] {
        p.one(
            "part",
            key,
            "public",
            &[("name", val(json!(format!("part {key}"))))],
        );
    }
    p.one("part", "p5", "private", &[("name", val(json!("hidden")))]);
    p.one("part", "p6", "public", &[("name", val(json!("gone")))]);
    p.put(
        "part",
        "p6",
        "public",
        obs("r1", Change::Retraction, Some("r0"), BTreeMap::new()),
    );
    let part = |key: &str| val(id("part", key));
    p.one(
        "item",
        "i1",
        "public",
        &[
            ("code", val(json!("a"))),
            ("name", val(json!("one"))),
            ("parts", val(json!([id("part", "p1"), id("part", "p2")]))),
            ("main", part("p1")),
            ("about", part("p1")),
        ],
    );
    p.one(
        "item",
        "i2",
        "public",
        &[
            ("code", val(json!("b"))),
            ("name", val(json!("two"))),
            (
                "parts",
                val(json!([
                    id("part", "p2"),
                    id("part", "p3"),
                    id("part", "p5"),
                    id("part", "p9"),
                    id("part", "p2")
                ])),
            ),
            ("main", part("p6")),
            ("about", val(id("item", "i1"))),
        ],
    );
    p.one(
        "item",
        "i3",
        "public",
        &[
            ("code", val(json!("a"))),
            ("name", Knowledge::Missing),
            ("parts", val(json!([id("part", "p4")]))),
            ("about", part("p4")),
        ],
    );
    p.one(
        "item",
        "i4",
        "private",
        &[
            ("code", val(json!("a"))),
            ("parts", val(json!([id("part", "p1")]))),
        ],
    );
    p
}

#[test]
fn around_is_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R6
    // spec: specs/ont/read-sql.md#R7
    let p = around_pair();
    let around = |from: Value, path: Value, limit: Option<u64>| {
        let mut request = json!({"op":"search_around","from":from,"path":path});
        if let Some(limit) = limit {
            request["limit"] = json!(limit);
        }
        p.same("around", &request)
    };
    let item = json!({"object_type":"item"});
    let parts = around(item.clone(), json!(["parts"]), None);
    assert_eq!(keys(&parts), ["p1", "p2", "p3", "p4"], "{parts}");
    assert_eq!(parts["result"]["basis"]["dangling"], 2, "{parts}");
    around(item.clone(), json!(["main"]), None);
    around(item.clone(), json!(["parts", "part_of"]), None);
    around(item.clone(), json!(["parts", "part_of", "main"]), None);
    around(item.clone(), json!(["parts"]), Some(1));
    around(item.clone(), json!(["about"]), None);
    let part = json!({"object_type":"part"});
    let back = around(part.clone(), json!(["part_of"]), None);
    assert_eq!(keys(&back), ["i1", "i2", "i3"], "{back}");
    around(part.clone(), json!(["main_of"]), None);
    around(
        part.clone(),
        json!(["part_of", "parts", "part_of"]),
        Some(2),
    );
    around(
        json!({"object_type":"part","where":{"eq":["name","part p1"]}}),
        json!(["part_of"]),
        None,
    );
    let filtered = around(
        json!({"object_type":"item","where":{"eq":["name","one"]}}),
        json!(["parts"]),
        None,
    );
    assert_eq!(
        filtered["result"]["basis"]["unresolved_excluded"], 1,
        "{filtered}"
    );
    around(
        json!({"object_type":"item","where":{"unresolved":"name"}}),
        json!(["parts"]),
        None,
    );
    for (path, code) in [
        (json!([]), "invalid_path"),
        (
            json!(["parts", "part_of", "parts", "part_of"]),
            "invalid_path",
        ),
        (json!(["nope"]), "invalid_link"),
    ] {
        assert_eq!(around(item.clone(), path, None)["code"], code);
    }
    for request in [
        json!({"from":{"object_type":"vault"},"path":["x"]}),
        json!({"from":{"object_type":"nope"},"path":["x"]}),
        json!({"from":{"object_type":"item"},"path":["parts"],"limit":1001}),
        json!({"from":{"object_type":"item","where":{"eq":["nope",1]}},"path":["parts"]}),
    ] {
        assert_eq!(p.same("around", &request)["status"], "refused");
    }
}

#[test]
fn interface_reads_are_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R4
    // spec: specs/ont/read-sql.md#R5
    let p = around_pair();
    let mut request = json!({"object_type":"thing","limit":2});
    let mut rows = Vec::new();
    let mut tokens = 0;
    loop {
        let page = p.same("search", &request);
        rows.extend(keys(&page));
        match page["result"]["continuation"].as_str() {
            Some(token) => {
                assert!(token.starts_with("i1:"), "{token}");
                tokens += 1;
                request["continuation"] = json!(token);
            }
            None => break,
        }
    }
    assert!(tokens >= 2);
    assert_eq!(rows, ["i1", "i2", "i3", "p1", "p2", "p3", "p4"]);
    p.same(
        "search",
        &json!({"object_type":"thing","where":{"prefix":["name","part"]}}),
    );
    p.same(
        "search",
        &json!({"object_type":"thing","continuation":"c1:6161"}),
    );
    let about = p.same(
        "around",
        &json!({"from":{"object_type":"thing"},"path":["about_of"]}),
    );
    assert_eq!(keys(&about), ["i1", "i2", "i3"], "{about}");
    p.same(
        "around",
        &json!({"from":{"object_type":"part"},"path":["about_of"]}),
    );
    p.same(
        "around",
        &json!({"from":{"object_type":"item"},"path":["about"]}),
    );
}

#[test]
fn get_history_and_select_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R8
    // spec: specs/ont/read-sql.md#R9
    // spec: specs/ont/read-sql.md#R12
    let p = get_pair();
    let a = id("item", "a");
    let sql = |request: Value| p.one_core(true, "get", &request);
    let revisions = |answer: &Value| -> Vec<String> {
        answer["result"]["objects"][0]["observations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["revision"].as_str().unwrap().to_string())
            .collect()
    };
    for (history, expected, omitted) in [
        (0, vec!["r3"], 3),
        (1, vec!["r3"], 3),
        (2, vec!["r2", "r3"], 2),
    ] {
        let (answer, code) = sql(json!({"id":a,"history":history}));
        assert_eq!(code, 0, "{answer}");
        assert_eq!(revisions(&answer), expected, "{answer}");
        assert_eq!(answer["result"]["basis"]["older_omitted"], omitted);
    }
    let (zero, _) = sql(json!({"id":id("item","many"),"history":0}));
    assert_eq!(zero["result"]["basis"]["older_omitted"], 101, "{zero}");
    let present = p.run(false, NOW, "get", &json!({"id":a}));
    for request in [json!({"id":a,"history":100}), json!({"id":a})] {
        let out = p.run(true, NOW, "get", &request);
        assert_eq!(
            (out.stdout, out.code),
            (present.stdout.clone(), present.code)
        );
    }
    let present_many = p.run(false, NOW, "get", &json!({"id":id("item","many")}));
    let sql_many = p.run(
        true,
        NOW,
        "get",
        &json!({"id":id("item","many"),"history":100}),
    );
    assert_eq!(present_many.stdout, sql_many.stdout);
    let (refusal, code) = sql(json!({"id":a,"history":101}));
    assert_eq!(code, 2);
    refused(&refusal, "limit_too_large", "/history");
    // select narrows each observation's fields.
    let (selected, _) = sql(json!({"id":a,"select":["name","count"]}));
    let observations = selected["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap();
    assert_eq!(observations.len(), 4);
    assert_eq!(
        observations[0]["fields"],
        json!({"count":{"kind":"value","value":1},"name":{"kind":"value","value":"A"}})
    );
    assert_eq!(
        observations[3]["fields"],
        json!({"name":{"kind":"value","value":"A2"}})
    );
    let (narrow, _) = sql(json!({"id":a,"select":["code"],"history":1}));
    assert_eq!(
        narrow["result"]["objects"][0]["observations"][0]["fields"],
        json!({"code":{"kind":"value","value":"x"}})
    );
    assert_eq!(narrow["result"]["basis"]["older_omitted"], 3);
    let names: Vec<String> = (0..65).map(|n| format!("p{n}")).collect();
    for select in [json!([]), json!(names), json!(["name", "name"])] {
        let (refusal, _) = sql(json!({"id":a,"select":select}));
        refused(&refusal, "invalid_request", "/select");
    }
    let (refusal, _) = sql(json!({"id":a,"select":["nope"]}));
    refused(&refusal, "undeclared_property", "/select/0");
    let (refusal, _) = sql(json!({"id":a,"select":["name","nope"]}));
    refused(&refusal, "undeclared_property", "/select/1");
    for request in [
        json!({"id":id("item","zz"),"select":["nope"]}),
        json!({"id":id("item","h"),"select":["nope"]}),
        json!({"id":id("vault","a"),"select":["nope"]}),
    ] {
        let (answer, _) = sql(request);
        assert_eq!(answer["code"], "unavailable", "{answer}");
    }
    // Both `--store` and `--sql-store` support history and select identically.
    p.same("get", &json!({"id":a,"history":0}));
    p.same("get", &json!({"id":a,"select":["name"]}));
}

#[test]
fn search_additions_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R9
    // spec: specs/ont/read-sql.md#R10
    // spec: specs/ont/read-sql.md#R11
    // spec: specs/ont/read-sql.md#R12
    let p = Pair::new();
    p.one("part", "p1", "public", &[("name", val(json!("part")))]);
    p.one(
        "item",
        "n1",
        "public",
        &[
            ("name", val(json!("A"))),
            ("count", val(json!(1))),
            ("code", val(json!("a"))),
            ("parts", val(json!([id("part", "p1")]))),
        ],
    );
    p.one(
        "item",
        "n2",
        "public",
        &[("count", val(json!(1))), ("code", val(json!("b")))],
    );
    p.one(
        "item",
        "n3",
        "public",
        &[
            ("name", val(json!("B"))),
            ("count", val(json!(1))),
            ("code", val(json!("c"))),
        ],
    );
    let sql = |request: Value| p.one_core(true, "search", &request);
    // select on search rows; the title comes from the whole head.
    let (rows, code) = sql(json!({"object_type":"item","select":["code"]}));
    assert_eq!(code, 0, "{rows}");
    assert_eq!(rows["result"]["objects"][0]["title"], "A");
    assert_eq!(rows["result"]["objects"][1]["title"], "n2");
    assert_eq!(
        rows["result"]["objects"][0]["head"]["fields"],
        json!({"code":{"kind":"value","value":"a"}})
    );
    let (rows, _) = sql(json!({"object_type":"thing","select":["name"]}));
    assert_eq!(
        rows["result"]["objects"][0]["head"]["fields"],
        json!({"name":{"kind":"value","value":"A"}}),
        "{rows}"
    );
    let (refusal, _) = sql(json!({"object_type":"item","select":["code","nope"]}));
    refused(&refusal, "undeclared_property", "/select/1");
    let (refusal, _) = sql(json!({"object_type":"thing","select":["code"]}));
    refused(&refusal, "undeclared_property", "/select/0");
    let (refusal, _) = sql(json!({"object_type":"item","select":[]}));
    refused(&refusal, "invalid_request", "/select");
    let (answer, _) = sql(json!({"object_type":"vault","select":["nope"]}));
    assert_eq!(answer["code"], "unavailable", "{answer}");
    let (answer, _) =
        sql(json!({"object_type":"item","select":["nope"],"where":{"eq":["nope",1]}}));
    refused(&answer, "undeclared_property", "/where");
    let (answer, _) = sql(json!({"object_type":"item","select":["nope"],"continuation":"c1:zz"}));
    refused(&answer, "undeclared_property", "/select/0");
    p.same("search", &json!({"object_type":"item","select":["code"]}));
    // limit 0: an empty set.
    let (empty, code) = sql(json!({"object_type":"item","limit":0}));
    assert_eq!(code, 0, "{empty}");
    assert_eq!(empty["result"]["objects"], json!([]));
    assert_eq!(empty["result"]["continuation"], Value::Null);
    assert_eq!(empty["result"]["basis"]["scanned"], 0);
    assert_eq!(empty["result"]["basis"]["matched"], 0);
    assert_eq!(empty["result"]["basis"]["qualified"], true);
    p.same("search", &json!({"object_type":"item","limit":0}));
    let around = json!({"from":{"object_type":"item"},"path":["parts"],"limit":0});
    let (empty, code) = p.one_core(true, "around", &around);
    assert_eq!(code, 0, "{empty}");
    assert_eq!(empty["result"]["objects"], json!([]));
    assert_eq!(empty["result"]["basis"]["matched"], 1);
    p.same("around", &around);
    // The null rule: `name` absent on n2.
    let filter = |f: Value| sql(json!({"object_type":"item","where":f})).0;
    let eq = filter(json!({"eq":["name","A"]}));
    assert_eq!(keys(&eq), ["n1"], "{eq}");
    let basis = &eq["result"]["basis"];
    assert_eq!(basis["scanned"], 1, "{eq}");
    assert_eq!(basis["unresolved_excluded"], 0);
    assert_eq!(basis["qualified"], true);
    for (f, expected) in [
        (json!({"ne":["name","A"]}), vec!["n2", "n3"]),
        (json!({"none":[{"eq":["name","A"]}]}), vec!["n2", "n3"]),
        (json!({"unresolved":"name"}), vec!["n2"]),
        (json!({"lt":["name","Z"]}), vec!["n1", "n3"]),
        (json!({"prefix":["name",""]}), vec!["n1", "n3"]),
        (json!({"in":["name",["A","B"]]}), vec!["n1", "n3"]),
        (
            json!({"any":[{"eq":["name","A"]},{"eq":["code","b"]}]}),
            vec!["n1", "n2"],
        ),
    ] {
        let answer = filter(f.clone());
        assert_eq!(keys(&answer), expected, "{f} {answer}");
        assert_eq!(answer["result"]["basis"]["unresolved_excluded"], 0);
        assert_eq!(answer["result"]["basis"]["qualified"], true, "{f} {answer}");
    }
    // Unknown still: `missing`, an absent required property, a source-owned
    // type; equal to the present answer.
    let q = Pair::new();
    q.one(
        "item",
        "m1",
        "public",
        &[("name", Knowledge::Missing), ("code", val(json!("a")))],
    );
    q.one(
        "item",
        "m2",
        "public",
        &[
            ("name", val(json!("A"))),
            ("count", val(json!(1))),
            ("code", val(json!("b"))),
        ],
    );
    q.put(
        "task",
        "t1",
        "public",
        Observation {
            fresh_until: 5000,
            ..obs(
                "r0",
                Change::Initial,
                None,
                fields(&[("directory", val(json!("t1")))]),
            )
        },
    );
    let missing = q.same(
        "search",
        &json!({"object_type":"item","where":{"eq":["name","A"]}}),
    );
    assert_eq!(
        missing["result"]["basis"]["unresolved_excluded"], 1,
        "{missing}"
    );
    let task = q.same(
        "search",
        &json!({"object_type":"task","where":{"eq":["label","x"]}}),
    );
    assert_eq!(task["result"]["basis"]["unresolved_excluded"], 1, "{task}");
    q.same(
        "search",
        &json!({"object_type":"task","where":{"ne":["label","x"]}}),
    );
    q.install(V2);
    let required = q.same(
        "search",
        &json!({"object_type":"item","where":{"eq":["count",1]}}),
    );
    assert_eq!(
        required["result"]["basis"]["unresolved_excluded"], 1,
        "{required}"
    );
    q.same(
        "search",
        &json!({"object_type":"item","where":{"unresolved":"count"}}),
    );
}

#[test]
fn sql_store_option_and_open_refusals() {
    // spec: specs/ont/read-sql.md#R1
    // spec: specs/ont/read-sql.md#R2
    // spec: specs/ont/read-sql.md#R3
    // spec: specs/ont/read-sql.md#R4
    let p = Pair::new();
    p.one("item", "a", "public", &[("code", val(json!("x")))]);
    let dir = p.dir().display().to_string();
    let run = |args: &[&str], request: &Value| {
        let out = ont::run(
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            request.to_string().as_bytes(),
            0,
            0,
        );
        assert!(out.stderr.is_empty(), "{}", out.stderr);
        (
            serde_json::from_str::<Value>(&out.stdout).unwrap(),
            out.code,
        )
    };
    let get = json!({"id":id("item","a")});
    // `action list` takes no `--sql-store` (`mcp` and `serve` do, R1).
    let (answer, code) = run(&["--sql-store", &dir, "action", "list"], &json!({}));
    assert_eq!(code, 2);
    refused(&answer, "invalid_argument", "--sql-store");
    let store = p.store().display().to_string();
    let (answer, _) = run(&["--store", &store, "--sql-store", &dir, "get"], &get);
    refused(&answer, "invalid_argument", "--sql-store");
    assert_eq!(
        answer["rule"],
        "use --store PATH or --sql-store DIR, not both"
    );
    let (answer, _) = run(&["--sql-store"], &get);
    refused(&answer, "invalid_argument", "--sql-store");
    let (answer, code) = run(&["--now", "5", "--sql-store", &dir, "get"], &get);
    assert_eq!((code, &answer["now"]), (0, &json!(5)), "{answer}");
    let (answer, _) = run(&["--now", "5", "get"], &get);
    refused(&answer, "now_requires_store", "--store");
    let missing = p.0.join("absent").display().to_string();
    let (answer, code) = run(
        &["--sql-store", &missing, "search"],
        &json!({"object_type":"item"}),
    );
    assert_eq!(code, 2);
    assert_eq!(answer["code"], "store_not_found", "{answer}");
    assert_eq!(answer["path"], missing);
    let link = p.0.join("link");
    std::os::unix::fs::symlink(p.dir(), &link).unwrap();
    let (answer, _) = run(
        &["--sql-store", &link.display().to_string(), "around"],
        &json!({"from":{"object_type":"item"},"path":["parts"]}),
    );
    refused(&answer, "store_path_is_symlink", "--sql-store");
    let ctx = ont::Context::new(p.store(), NOW);
    match ont::cli::execute_sql(ont::cli::Op::Index, b"{}", &ctx, &p.dir()) {
        Err(ont::Failure::Refused(r)) => {
            assert_eq!(r.code, "invalid_argument");
            assert_eq!(r.extra["field"], "--sql-store");
        }
        other => panic!("{other:?}"),
    }
    match ont::cli::execute_sql(
        ont::cli::Op::Get,
        get.to_string().as_bytes(),
        &ctx,
        &p.dir(),
    ) {
        Ok(ont::Answer::Enveloped { .. }) => {}
        other => panic!("{other:?}"),
    }
    let (help, code) = run(&["get", "--help"], &json!({}));
    assert_eq!(code, 0);
    assert_eq!(
        help["commands"][0]["options"],
        json!(["--sql-store", "--door-assertion-fd"]),
        "{help}"
    );
    assert_eq!(help["options"]["--sql-store"], "DIR");
    // store_busy: another handle installs a later version between the open
    // and the snapshot.
    let first = ont_sql::Store::open(&p.dir()).unwrap();
    assert!(first.snapshot("alpha").is_ok());
    let mut second = ont_sql::Store::open(&p.dir()).unwrap();
    second
        .install_schema(
            &std::fs::read(fixture(V2)).unwrap(),
            &ont_sql::Install::default(),
        )
        .unwrap();
    assert_eq!(
        first.snapshot("alpha").err().map(|e| e.code),
        Some("store_busy")
    );
    assert_eq!(second.snapshot("alpha").err().map(|e| e.code), None);
    assert_eq!(
        first.snapshot("gamma").err().map(|e| e.code),
        Some("unknown_domain")
    );
}

/// The heads of the range searches: one more than the scan budget.
const RANGE_HEADS: usize = 10_001;

impl Pair {
    /// Append `items` (type, key, tenant, observation) to both stores in
    /// order, with `ingested_at` NOW as `put`, at most 1,000 a write.
    fn put_many(&self, items: &[(&str, String, &str, Observation)]) {
        for batch in items.chunks(1_000) {
            for dir in [self.store(), self.dir()] {
                let mut sql = ont_sql::Store::open(&dir).unwrap();
                sql.write(domain(batch[0].0), |w| {
                    for (ty, key, tenant, observation) in batch {
                        w.append(&ont_sql::Edit {
                            object_type: (*ty).into(),
                            key: key.clone(),
                            scope: scope_of(ty, tenant),
                            observation: observation.clone(),
                            ingested_at: NOW,
                        })?;
                    }
                    Ok(())
                })
                .unwrap();
            }
        }
    }
}

/// RANGE_HEADS heads of `item`, `i00000` to `i10000`, each with code "c",
/// name `n<n>` and count n; `i00000` stale at NOW, `i00001` of partial
/// coverage, `i00002`'s count missing, `i00003` without a count (R11).
fn range_pair() -> Pair {
    let p = Pair::new();
    let items: Vec<_> = (0..RANGE_HEADS)
        .map(|n| {
            let mut members = vec![
                ("code", val(json!("c"))),
                ("name", val(json!(format!("n{n:05}")))),
            ];
            match n {
                2 => members.push(("count", Knowledge::Missing)),
                3 => {}
                _ => members.push(("count", val(json!(n)))),
            }
            let mut o = obs("r0", Change::Initial, None, fields(&members));
            o.fresh_until = if n == 0 { 500 } else { 2000 };
            if n == 1 {
                o.coverage = Coverage::Partial;
            }
            ("item", format!("i{n:05}"), "public", o)
        })
        .collect();
    p.put_many(&items);
    p
}

#[test]
fn range_search_past_the_scan_budget_on_both_cores() {
    // spec: specs/ont/read-sql.md#R32
    // spec: specs/ont/read-sql.md#R5
    let p = range_pair();
    let item = |filter: Value| json!({"op":"search","object_type":"item","where":filter});
    let sql = |request: &Value| {
        let answer = p.same("search", request);
        assert_eq!(answer["status"], "ok", "{answer}");
        assert_eq!(answer["result"]["kind"], "object_set", "{answer}");
        answer
    };
    let basis = |scanned: u64, matched: u64, unresolved: u64, stale: u64, partial: u64| {
        json!({
            "scanned":scanned,"matched":matched,"unresolved_excluded":unresolved,
            "oversized_excluded":0,"stale":stale,"partial":partial,
            "qualified":unresolved == 0 && stale == 0 && partial == 0,
            "stale_sources":[]
        })
    };

    // a. A range no head matches: every fresh, complete, resolved head is
    // left out (i00003 by R11), the stale, partial and missing ones stay.
    let a = item(json!({"gt":["count",20000]}));
    let answer = sql(&a);
    assert_eq!(answer["result"]["objects"], json!([]), "{answer}");
    assert_eq!(answer["result"]["continuation"], Value::Null, "{answer}");
    assert_eq!(answer["result"]["basis"], basis(3, 0, 1, 1, 1), "{answer}");

    // b. A range three heads match.
    let b = item(json!({"ge":["count",9998]}));
    let answer = sql(&b);
    assert_eq!(keys(&answer), ["i09998", "i09999", "i10000"], "{answer}");
    assert_eq!(answer["result"]["continuation"], Value::Null, "{answer}");
    assert_eq!(answer["result"]["basis"], basis(6, 3, 1, 1, 1), "{answer}");

    // c. The leaf under nested `all` nodes beside an equality condition.
    let c = item(json!({"all":[{"eq":["code","c"]},{"all":[{"ge":["count",9998]}]}]}));
    assert_eq!(sql(&c), answer);

    // d. A second scan that ends at the row limit has no continuation.
    let d = json!({"op":"search","object_type":"item","where":{"ge":["count",9998]},"limit":3});
    assert_eq!(sql(&d), answer);

    // e. A scan that reaches the row limit answers identically on --store and --sql-store.
    let e = json!({"op":"search","object_type":"item","where":{"ge":["count",9998]},"limit":2});
    let answer = sql(&e);
    assert_eq!(keys(&answer), ["i09998", "i09999"], "{answer}");
    assert_eq!(
        answer["result"]["continuation"], "c1:693039393939",
        "{answer}"
    );
    assert_eq!(
        answer["result"]["basis"],
        basis(10_000, 2, 1, 1, 1),
        "{answer}"
    );
    let next = p.same(
        "search",
        &json!({"op":"search","object_type":"item","where":{"ge":["count",9998]},
            "limit":2,"continuation":"c1:693039393939"}),
    );
    assert_eq!(keys(&next), ["i10000"], "{next}");
    assert_eq!(next["result"]["continuation"], Value::Null, "{next}");
    assert_eq!(next["result"]["basis"], basis(1, 1, 0, 0, 0), "{next}");

    // f. An interface: each implementing type's heads, by the interface's
    // properties.
    let f = json!({"op":"search","object_type":"thing","where":{"gt":["name","o"]}});
    let answer = sql(&f);
    assert_eq!(answer["result"]["objects"], json!([]), "{answer}");
    assert_eq!(answer["result"]["continuation"], Value::Null, "{answer}");
    assert_eq!(answer["result"]["basis"], basis(2, 0, 0, 1, 1), "{answer}");

    // g. A range under `any` is no range leaf: no second scan.
    let g = p.same("search", &item(json!({"any":[{"gt":["count",20000]}]})));
    assert_eq!(g["status"], "refused", "{g}");
    assert_eq!(g["code"], "result_too_large", "{g}");

    // h. Every head stale: every head stays a candidate.
    let h = p.same_at(3000, "search", &a);
    assert_eq!(h["status"], "refused", "{h}");
    assert_eq!(h["code"], "result_too_large", "{h}");

    // i. Under the scan budget a range search is byte-equal on both cores.
    let i = p.same(
        "search",
        &json!({"op":"search","object_type":"item","where":{"ge":["count",4]},
            "limit":5,"continuation":"c1:693030303033"}),
    );
    assert_eq!(
        keys(&i),
        ["i00004", "i00005", "i00006", "i00007", "i00008"],
        "{i}"
    );
    assert_eq!(i["result"]["continuation"], "c1:693030303038", "{i}");
    assert_eq!(i["result"]["basis"], basis(5, 5, 0, 0, 0), "{i}");
    let i = p.same(
        "search",
        &json!({"op":"search","object_type":"item",
            "where":{"all":[{"ge":["count",5000]},{"lt":["count",5003]}]},
            "continuation":"c1:693030303033"}),
    );
    assert_eq!(keys(&i), ["i05000", "i05001", "i05002"], "{i}");
    assert_eq!(i["result"]["continuation"], Value::Null, "{i}");
    assert_eq!(i["result"]["basis"], basis(9997, 3, 0, 0, 0), "{i}");

    // j. After version 2 every head holds an older version, and the second
    // scan still leaves out what the range excludes; i00003 has no value of
    // `count`, now required, and stays.
    p.install(V2);
    let answer = sql(&a);
    assert_eq!(answer["result"]["objects"], json!([]), "{answer}");
    assert_eq!(answer["result"]["basis"], basis(4, 0, 2, 1, 1), "{answer}");
    let answer = sql(&b);
    assert_eq!(keys(&answer), ["i09998", "i09999", "i10000"], "{answer}");
    assert_eq!(answer["result"]["basis"], basis(7, 3, 2, 1, 1), "{answer}");
}

#[test]
fn read_only_directory_store_answers() {
    // spec: specs/ont/read-sql.md#R39
    // spec: specs/ont/fn.md#R42
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    const ONT: &str = env!("CARGO_BIN_EXE_ont");

    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let ro = self.0.join("ro");
            let _ = std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755));
            if let Ok(entries) = std::fs::read_dir(&ro) {
                for entry in entries.flatten() {
                    let _ = std::fs::set_permissions(
                        entry.path(),
                        std::fs::Permissions::from_mode(0o644),
                    );
                }
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "ont-ro-dir-{}-{nonce}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let src = root.join("src");
    let ro = root.join("ro");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _guard = Guard(root.clone());

    // Build a schema with object types, a link, a view, an action type, and an SQL function.
    let mut schema: Value = serde_json::from_slice(&std::fs::read(fixture(V1)).unwrap()).unwrap();
    schema["scope_keys"] = json!([]);
    schema["grants"][0]["scope"] = json!({});
    schema["grants"][0]["derive"] = json!(["item"]);
    schema["grants"][0]["actions"] = json!(["create_item"]);
    schema["grants"][0]["functions"] = json!(["count_items"]);
    schema["views"] = json!({
        "item_list": {
            "object_type": "item",
            "columns": [
                {"header": "Code", "property": "code"},
                {"header": "Name", "property": "name"}
            ],
            "order": [{"property": "code", "direction": "asc"}]
        }
    });
    schema["action_types"] = json!({
        "create_item": {
            "description": "Create an item.",
            "parameters": {
                "code": {"type": "string", "required": true},
                "name": {"type": "string", "required": false}
            },
            "submission_criteria": [],
            "rules": [{
                "create_object": "item",
                "set": {
                    "code": "$code",
                    "name": "$name"
                }
            }]
        }
    });
    schema["functions"] = json!({
        "count_items": {
            "kind": "sql",
            "description": "Count items.",
            "parameters": {},
            "returns": "integer",
            "sql": "SELECT count(*) FROM object_item",
            "answer_bytes": 1024
        }
    });
    let schema_bytes = serde_json::to_vec(&schema).unwrap();

    // Populate a writable WAL-mode store and close all connections.
    {
        let mut sql = ont_sql::Store::open(&src).unwrap();
        sql.install_schema(
            &schema_bytes,
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
        let alpha_scope = Scope::Domain {
            namespace: Namespace {
                instance: "test".into(),
                account: "alpha".into(),
            },
            domain: "alpha".into(),
            keys: BTreeMap::new(),
        };
        sql.write("alpha", |w| {
            w.append(&ont_sql::Edit {
                object_type: "part".into(),
                key: "p1".into(),
                scope: alpha_scope.clone(),
                observation: obs(
                    "r0",
                    Change::Initial,
                    None,
                    fields(&[("name", val(json!("bolt")))]),
                ),
                ingested_at: NOW,
            })?;
            w.append(&ont_sql::Edit {
                object_type: "item".into(),
                key: "k1".into(),
                scope: alpha_scope.clone(),
                observation: obs(
                    "r0",
                    Change::Initial,
                    None,
                    fields(&[
                        ("code", val(json!("C1"))),
                        ("name", val(json!("widget"))),
                        ("count", val(json!(7))),
                        ("main", val(id("part", "p1"))),
                    ]),
                ),
                ingested_at: NOW,
            })
        })
        .unwrap();
    }

    // Confirm on the writable store that basis has no `immutable` member,
    // using an explicit role-free Context so caller env vars (e.g. ONT_ROLE)
    // do not affect the test.
    let writable_ctx = ont::Context::new(src.clone(), NOW);
    let writable_answer = ont::cli::execute_sql(
        ont::cli::Op::Search,
        br#"{"object_type":"item"}"#,
        &writable_ctx,
        &src,
    )
    .unwrap();
    match writable_answer {
        ont::Answer::Enveloped { result, .. } => {
            assert!(result["basis"].get("immutable").is_none(), "{result}");
        }
        other => panic!("unexpected answer: {other:?}"),
    }

    // Copy only the WAL-mode .sqlite file (no -wal and no -shm) into `ro`.
    let dst = ro.join("alpha.sqlite");
    std::fs::copy(src.join("alpha.sqlite"), &dst).unwrap();
    assert!(!ro.join("alpha.sqlite-wal").exists());
    assert!(!ro.join("alpha.sqlite-shm").exists());
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o444)).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();

    // Determine how this host enforces a genuinely read-only directory for `ont`.
    enum Mode {
        DirectBin,
        UnshareMount { user_ns: bool, via_sudo: bool },
        InProcess,
    }

    let kernel_uid = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Uid:"))
                .and_then(|r| r.split_whitespace().next())
                .and_then(|u| u.parse::<u32>().ok())
        })
        .unwrap_or(u32::MAX);

    let chmod_enforced = match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(ro.join(".probe"))
    {
        Ok(_) => {
            let _ = std::fs::remove_file(ro.join(".probe"));
            false
        }
        Err(_) => true,
    };

    let probe_bind = |user_ns: bool, via_sudo: bool| -> bool {
        let mut cmd = if via_sudo {
            let mut c = Command::new("sudo");
            c.args(["-n", "unshare", "-m"]);
            c
        } else {
            let mut c = Command::new("unshare");
            if user_ns {
                c.arg("-r");
            }
            c.arg("-m");
            c
        };
        let status = cmd
            .args([
                "sh",
                "-c",
                "mount --bind \"$1\" \"$1\" && mount -o remount,ro,bind \"$1\" && ! touch \"$1/.probe\" 2>/dev/null",
                "--",
                ro.to_str().unwrap(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        status.is_ok_and(|s| s.success())
    };

    let mode = if chmod_enforced && kernel_uid == 0 {
        Mode::DirectBin
    } else if kernel_uid == 0 && probe_bind(false, false) {
        Mode::UnshareMount {
            user_ns: false,
            via_sudo: false,
        }
    } else if kernel_uid != 0 && probe_bind(true, false) {
        Mode::UnshareMount {
            user_ns: true,
            via_sudo: false,
        }
    } else if kernel_uid != 0 && probe_bind(false, true) {
        Mode::UnshareMount {
            user_ns: false,
            via_sudo: true,
        }
    } else if chmod_enforced {
        Mode::InProcess
    } else {
        panic!("cannot enforce a read-only directory on this host (uid={kernel_uid})");
    };

    let run_ro = |sub_args: &[&str], stdin_json: &Value| -> (i32, Value, String) {
        let input = stdin_json.to_string();
        let ro_str = ro.to_str().unwrap();
        let now_str = NOW.to_string();
        let mut ont_args = vec!["--store", ro_str, "--now", &now_str];
        ont_args.extend_from_slice(sub_args);
        match &mode {
            Mode::DirectBin => {
                let mut child = Command::new(ONT)
                    .args(&ont_args)
                    .env_remove("ONT_FN_READ_ONLY")
                    .env_remove("ONT_ROLE")
                    .env_remove("ONT_AGENT")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(input.as_bytes())
                    .unwrap();
                let out = child.wait_with_output().unwrap();
                let stdout = String::from_utf8(out.stdout).unwrap();
                let stderr = String::from_utf8(out.stderr).unwrap();
                let body: Value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
                (out.status.code().unwrap_or(-1), body, stderr)
            }
            Mode::UnshareMount { user_ns, via_sudo } => {
                let mut cmd = if *via_sudo {
                    let mut c = Command::new("sudo");
                    c.args(["-n", "unshare", "-m"]);
                    c
                } else {
                    let mut c = Command::new("unshare");
                    if *user_ns {
                        c.arg("-r");
                    }
                    c.arg("-m");
                    c
                };
                let mut sh_args: Vec<&str> = vec![
                    "sh",
                    "-c",
                    "ro=\"$1\"; bin=\"$2\"; shift 2; mount --bind \"$ro\" \"$ro\" && mount -o remount,ro,bind \"$ro\" && exec \"$bin\" \"$@\"",
                    "--",
                    ro_str,
                    ONT,
                ];
                sh_args.extend_from_slice(&ont_args);
                let mut child = cmd
                    .args(&sh_args)
                    .env_remove("ONT_FN_READ_ONLY")
                    .env_remove("ONT_ROLE")
                    .env_remove("ONT_AGENT")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(input.as_bytes())
                    .unwrap();
                let out = child.wait_with_output().unwrap();
                let stdout = String::from_utf8(out.stdout).unwrap();
                let stderr = String::from_utf8(out.stderr).unwrap();
                let body: Value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
                (out.status.code().unwrap_or(-1), body, stderr)
            }
            Mode::InProcess => {
                // Dispatch with an explicit role-free Context so caller env vars
                // (e.g. ONT_ROLE, ONT_AGENT, ONT_FN_READ_ONLY) are ignored.
                let ctx = ont::Context::new(ro.clone(), NOW);
                let bytes = input.as_bytes();
                let res = match sub_args {
                    ["search"] => ont::cli::execute_sql(ont::cli::Op::Search, bytes, &ctx, &ro),
                    ["get"] => ont::cli::execute_sql(ont::cli::Op::Get, bytes, &ctx, &ro),
                    ["around"] => ont::cli::execute_sql(ont::cli::Op::Around, bytes, &ctx, &ro),
                    ["aggregate"] => {
                        ont::cli::execute_sql(ont::cli::Op::Aggregate, bytes, &ctx, &ro)
                    }
                    ["describe"] => ont::cli::execute_sql(ont::cli::Op::Describe, bytes, &ctx, &ro),
                    ["log"] => ont::cli::execute_sql(ont::cli::Op::Log, bytes, &ctx, &ro),
                    ["render"] => ont::render::render(
                        &ctx,
                        &ont::render::RenderRequest::parse(bytes).unwrap(),
                    ),
                    ["fn", name] => ont::function::call_sql(
                        &ctx,
                        &ont::function::FnRequest::parse_stdin(name, bytes).unwrap(),
                        &ro,
                    ),
                    ["action", "list"] => ont::action::list_actions_sql(
                        &ctx,
                        &ont::action::ListActionsRequest::parse(bytes).unwrap(),
                        &ro,
                    ),
                    ["action", "validate"] => ont::action::validate_action_sql(
                        &ctx,
                        &ont::action::ValidateActionRequest::parse(bytes).unwrap(),
                        &ro,
                    ),
                    other => panic!("unexpected sub_args in InProcess mode: {other:?}"),
                };
                match res {
                    Ok(ont::Answer::Plain(v)) => (0, v, String::new()),
                    Ok(ont::Answer::Enveloped { result, .. }) => {
                        (0, json!({"status": "ok", "result": result}), String::new())
                    }
                    Ok(ont::Answer::Failed { result, .. }) => (
                        2,
                        json!({"status": "source_failed", "result": result}),
                        String::new(),
                    ),
                    Err(ont::Failure::Refused(r)) => (
                        2,
                        json!({"status": "refused", "code": r.code}),
                        String::new(),
                    ),
                    Err(ont::Failure::Internal(i)) => {
                        (1, Value::Null, format!("{}@{}:{}", i.code, i.file, i.line))
                    }
                }
            }
        }
    };

    // 1. search answers and reports basis.immutable.
    let (code, search_ans, err) = run_ro(&["search"], &json!({"object_type":"item"}));
    assert_eq!(code, 0, "{err} {search_ans}");
    assert_eq!(keys(&search_ans), ["k1"], "{search_ans}");
    assert_eq!(search_ans["result"]["basis"]["immutable"], json!(["alpha"]));

    // 2. get answers and reports basis.immutable.
    let (code, get_ans, err) = run_ro(&["get"], &json!({"id": id("item", "k1")}));
    assert_eq!(code, 0, "{err} {get_ans}");
    assert_eq!(
        get_ans["result"]["objects"][0]["id"]["native_key"], "k1",
        "{get_ans}"
    );
    assert_eq!(get_ans["result"]["basis"]["immutable"], json!(["alpha"]));

    // 3. around answers and reports basis.immutable.
    let (code, around_ans, err) = run_ro(
        &["around"],
        &json!({"from": {"object_type":"item","where":{"eq":["code","C1"]}}, "path": ["main"]}),
    );
    assert_eq!(code, 0, "{err} {around_ans}");
    assert_eq!(keys(&around_ans), ["p1"], "{around_ans}");
    assert_eq!(around_ans["result"]["basis"]["immutable"], json!(["alpha"]));

    // 4. aggregate answers and reports basis.immutable.
    let (code, agg_ans, err) = run_ro(
        &["aggregate"],
        &json!({"object_type":"item","metrics":["count"]}),
    );
    assert_eq!(code, 0, "{err} {agg_ans}");
    assert_eq!(agg_ans["result"]["groups"][0]["count"], 1, "{agg_ans}");
    assert_eq!(agg_ans["result"]["basis"]["immutable"], json!(["alpha"]));

    // 5. fn answers (skipping fn_calls append silently) and reports no immutable.
    let (code, fn_ans, err) = run_ro(&["fn", "count_items"], &json!({}));
    assert_eq!(code, 0, "{err} {fn_ans}");
    assert_eq!(fn_ans["answer"], 1, "{fn_ans}");
    assert!(fn_ans.get("immutable").is_none(), "{fn_ans}");

    // 6. render, describe, log, action list, action validate answer and report no immutable.
    let (code, render_ans, err) = run_ro(&["render"], &json!({"view":"item_list"}));
    assert_eq!(code, 0, "{err} {render_ans}");
    assert!(
        render_ans["result"].get("immutable").is_none(),
        "{render_ans}"
    );

    let (code, desc_ans, err) = run_ro(&["describe"], &json!({}));
    assert_eq!(code, 0, "{err} {desc_ans}");
    assert!(desc_ans["result"].get("immutable").is_none(), "{desc_ans}");

    let (code, log_ans, err) = run_ro(&["log"], &json!({}));
    assert_eq!(code, 0, "{err} {log_ans}");
    assert!(log_ans["result"].get("immutable").is_none(), "{log_ans}");

    let (code, list_ans, err) = run_ro(&["action", "list"], &json!({}));
    assert_eq!(code, 0, "{err} {list_ans}");
    assert!(list_ans["result"].get("immutable").is_none(), "{list_ans}");

    let (code, val_ok, err) = run_ro(
        &["action", "validate"],
        &json!({"action_type":"create_item","parameters":{"code":"C2"}}),
    );
    assert_eq!(code, 0, "{err} {val_ok}");
    assert_eq!(val_ok["result"]["valid"], true, "{val_ok}");

    let (code, val_refused, err) = run_ro(
        &["action", "validate"],
        &json!({"action_type":"create_item","parameters":{}}),
    );
    assert_eq!(code, 2, "{err} {val_refused}");
    assert_eq!(val_refused["code"], "invalid_parameter", "{val_refused}");

    // No sidecars or busy.jsonl were created in the read-only directory.
    assert!(!ro.join("alpha.sqlite-wal").exists());
    assert!(!ro.join("alpha.sqlite-shm").exists());
    assert!(!ro.join("busy.jsonl").exists());
}

/// `alpha` at version 2 with `item.name` (its title) and `item.count`
/// marked restricted.
fn restricted_alpha() -> Value {
    let mut v: Value = serde_json::from_slice(&std::fs::read(fixture(V1)).unwrap()).unwrap();
    v["version"] = json!(2);
    for p in ["name", "count"] {
        v["object_types"]["item"]["properties"][p]["restricted"] = json!(true);
    }
    v
}

#[test]
fn export_drops_restricted_properties() {
    // spec: specs/ont/read-sql.md#R9
    // spec: specs/ont/read-sql.md#R44
    // spec: specs/ont/schema-language.md#R36
    // spec: specs/ont/log.md#R34
    let p = Pair::with_alpha(&restricted_alpha());
    let a1 = fields(&[
        ("code", val(json!("x"))),
        ("name", val(json!("SECRET-NAME-1"))),
        ("count", val(json!(7001))),
    ]);
    let a2 = fields(&[
        ("code", val(json!("x"))),
        ("name", val(json!("SECRET-NAME-2"))),
        ("count", val(json!(7002))),
    ]);
    p.put("item", "a", "public", obs("r0", Change::Initial, None, a1));
    p.put(
        "item",
        "a",
        "public",
        obs("r1", Change::Update, Some("r0"), a2),
    );
    p.one(
        "part",
        "p1",
        "public",
        &[("name", val(json!("plain part")))],
    );
    let a = id("item", "a");
    let run = |command: &str, request: Value| {
        let out = p.run(true, NOW, command, &request);
        assert!(out.stderr.is_empty(), "{}", out.stderr);
        (out.stdout, out.code)
    };
    let leaks = |stdout: &str| {
        ["SECRET-NAME", "7001", "7002"]
            .iter()
            .any(|s| stdout.contains(s))
    };

    // Without export, and with export false, every read is as before.
    let (plain, _) = run("get", json!({"id":a}));
    assert!(leaks(&plain), "{plain}");
    assert_eq!(
        run("get", json!({"id":a,"export":false})),
        run("get", json!({"id":a}))
    );
    let search = json!({"object_type":"item"});
    let (plain_search, _) = run("search", search.clone());
    assert!(leaks(&plain_search));
    assert_eq!(
        run("search", json!({"object_type":"item","export":false})),
        run("search", search)
    );

    // get with export: the head only, no restricted member.
    let (out, code) = run("get", json!({"id":a,"export":true}));
    assert_eq!(code, 0, "{out}");
    assert!(!leaks(&out), "{out}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    let observations = answer["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap();
    assert_eq!(observations.len(), 1, "{answer}");
    assert_eq!(observations[0]["revision"], "r1");
    assert_eq!(
        observations[0]["fields"],
        json!({"code":{"kind":"value","value":"x"}})
    );
    assert_eq!(answer["result"]["basis"]["older_omitted"], 1);
    for history in [0, 1] {
        let (out, code) = run("get", json!({"id":a,"export":true,"history":history}));
        assert_eq!(code, 0, "{out}");
        assert!(!leaks(&out), "{out}");
    }
    let (out, code) = run("get", json!({"id":a,"export":true,"history":2}));
    assert_eq!(code, 2);
    refused(
        &serde_json::from_str(&out).unwrap(),
        "history_forbidden_in_export",
        "/history",
    );
    let (out, _) = run("get", json!({"id":a,"export":true,"history":101}));
    refused(
        &serde_json::from_str(&out).unwrap(),
        "limit_too_large",
        "/history",
    );
    let (out, _) = run(
        "get",
        json!({"id":a,"export":true,"select":["code","name"]}),
    );
    refused(
        &serde_json::from_str(&out).unwrap(),
        "restricted_property_in_export",
        "/select/1",
    );
    let (out, _) = run(
        "get",
        json!({"id":a,"export":true,"select":["nope","name"]}),
    );
    refused(
        &serde_json::from_str(&out).unwrap(),
        "undeclared_property",
        "/select/0",
    );
    let (out, _) = run(
        "get",
        json!({"id":id("item","zz"),"export":true,"select":["name"]}),
    );
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()["code"],
        "unavailable"
    );
    let (out, code) = run("get", json!({"id":a,"export":true,"select":["code"]}));
    assert_eq!(code, 0, "{out}");
    assert!(!leaks(&out), "{out}");

    // search with export: no restricted member, the key as a restricted title.
    let (out, code) = run("search", json!({"object_type":"item","export":true}));
    assert_eq!(code, 0, "{out}");
    assert!(!leaks(&out), "{out}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    let row = &answer["result"]["objects"][0];
    assert_eq!(row["title"], "a");
    assert_eq!(
        row["head"]["fields"],
        json!({"code":{"kind":"value","value":"x"}})
    );
    let (out, _) = run(
        "search",
        json!({"object_type":"item","export":true,"select":["count"]}),
    );
    refused(
        &serde_json::from_str(&out).unwrap(),
        "restricted_property_in_export",
        "/select/0",
    );
    let (out, _) = run(
        "search",
        json!({"object_type":"item","export":true,"where":{"all":[{"eq":["code","x"]},{"prefix":["name","SECRET"]}]}}),
    );
    refused(
        &serde_json::from_str(&out).unwrap(),
        "restricted_property_in_export",
        "/where",
    );
    let (out, code) = run(
        "search",
        json!({"object_type":"item","export":true,"where":{"eq":["code","x"]}}),
    );
    assert_eq!(code, 0, "{out}");
    assert!(!leaks(&out));
    // An interface: each row by its own type; part's name stays.
    let (out, code) = run("search", json!({"object_type":"thing","export":true}));
    assert_eq!(code, 0, "{out}");
    assert!(!leaks(&out), "{out}");
    assert!(out.contains("plain part"), "{out}");
    let (out, _) = run(
        "search",
        json!({"object_type":"thing","export":true,"select":["name"]}),
    );
    refused(
        &serde_json::from_str(&out).unwrap(),
        "restricted_property_in_export",
        "/select/0",
    );

    // log refuses export; export false is as without it.
    let (out, code) = run("log", json!({"export":true,"parameters":true}));
    assert_eq!(code, 2);
    refused(
        &serde_json::from_str(&out).unwrap(),
        "export_forbidden_on_log",
        "/export",
    );
    assert_eq!(run("log", json!({"export":false})), run("log", json!({})));

    // describe lists the mark on marked properties only.
    let (out, _) = run("describe", json!({"object_type":"item"}));
    let answer: Value = serde_json::from_str(&out).unwrap();
    let props = answer["result"]["object_types"][0]["properties"]
        .as_array()
        .unwrap();
    for prop in props {
        let marked = ["name", "count"].contains(&prop["name"].as_str().unwrap());
        assert_eq!(
            prop.get("restricted") == Some(&json!(true)),
            marked,
            "{prop}"
        );
        assert_eq!(prop.get("restricted").is_some(), marked, "{prop}");
    }
}

#[test]
fn search_and_around_support_dollar_key_filters() {
    // spec: specs/ont/read-sql.md#R47
    let p = Pair::new();
    p.one(
        "item",
        "req-1",
        "public",
        &[("code", val(json!("a"))), ("name", val(json!("One")))],
    );
    p.one(
        "item",
        "req-2",
        "public",
        &[("code", val(json!("b"))), ("name", val(json!("Two")))],
    );
    p.one(
        "item",
        "req-3",
        "public",
        &[("code", val(json!("a"))), ("name", val(json!("Three")))],
    );
    p.one(
        "item",
        "req-hidden",
        "private",
        &[("code", val(json!("a"))), ("name", val(json!("Hidden")))],
    );
    p.one(
        "item",
        "req-retracted",
        "public",
        &[("code", val(json!("a"))), ("name", val(json!("Gone")))],
    );
    p.put(
        "item",
        "req-retracted",
        "public",
        obs("r1", Change::Retraction, Some("r0"), BTreeMap::new()),
    );
    p.one("part", "req-2", "public", &[("name", val(json!("P2")))]);
    p.one("part", "p-target", "public", &[("name", val(json!("PT")))]);
    p.one(
        "item",
        "req-link",
        "public",
        &[
            ("code", val(json!("c"))),
            ("name", val(json!("Link"))),
            ("main", val(id("part", "p-target"))),
        ],
    );

    // eq, in (with duplicates, nonexistent, hidden, retracted), compound all, ne, prefix, ordering
    let ans = p.same(
        "search",
        &json!({"object_type": "item", "where": {"eq": ["$key", "req-2"]}}),
    );
    assert_eq!(keys(&ans), ["req-2"]);
    assert_eq!(ans["result"]["basis"]["qualified"], true);

    let ans = p.same(
        "search",
        &json!({"object_type": "item", "where": {"in": ["$key", ["req-3", "req-1", "req-3", "missing", "req-hidden", "req-retracted"]]}}),
    );
    assert_eq!(keys(&ans), ["req-1", "req-3"]);
    assert_eq!(ans["result"]["basis"]["qualified"], true);

    // Pagination over $key `in` filter.
    let page1 = p.same(
        "search",
        &json!({"object_type": "item", "where": {"in": ["$key", ["req-1", "req-2", "req-3"]]}, "limit": 2}),
    );
    assert_eq!(keys(&page1), ["req-1", "req-2"]);
    let cont = page1["result"]["continuation"].as_str().unwrap();
    let page2 = p.same(
        "search",
        &json!({"object_type": "item", "where": {"in": ["$key", ["req-1", "req-2", "req-3"]]}, "limit": 2, "continuation": cont}),
    );
    assert_eq!(keys(&page2), ["req-3"]);
    assert!(page2["result"]["continuation"].is_null());

    // Compound `all` with $key second still narrows and evaluates cleanly.
    let ans = p.same(
        "search",
        &json!({"object_type": "item", "where": {"all": [{"eq": ["code", "a"]}, {"in": ["$key", ["req-1", "req-2", "req-3"]]}]}}),
    );
    assert_eq!(keys(&ans), ["req-1", "req-3"]);
    assert_eq!(ans["result"]["basis"]["qualified"], true);

    // prefix, ne, range ordering on $key.
    let ans = p.same(
        "search",
        &json!({"object_type": "item", "where": {"all": [{"prefix": ["$key", "req-"]}, {"ne": ["$key", "req-2"]}]}}),
    );
    assert_eq!(keys(&ans), ["req-1", "req-3", "req-link"]);

    let ans = p.same(
        "search",
        &json!({"object_type": "item", "where": {"all": [{"ge": ["$key", "req-2"]}, {"lt": ["$key", "req-3"]}]}}),
    );
    assert_eq!(keys(&ans), ["req-2"]);

    // Interface search with $key.
    let ans = p.same(
        "search",
        &json!({"object_type": "thing", "where": {"eq": ["$key", "req-2"]}}),
    );
    let pairs: Vec<(&str, &str)> = ans["result"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| {
            (
                o["id"]["object_type"].as_str().unwrap(),
                o["id"]["native_key"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(pairs, [("item", "req-2"), ("part", "req-2")]);

    // Non-string value on $key is wrong_value_type; unresolved on $key is undeclared_property.
    let (bad_val, code) = p.one_core(
        true,
        "search",
        &json!({"object_type": "item", "where": {"eq": ["$key", 123]}}),
    );
    assert_eq!(code, 2);
    refused(&bad_val, "wrong_value_type", "/where");

    let (bad_unres, code) = p.one_core(
        true,
        "search",
        &json!({"object_type": "item", "where": {"unresolved": "$key"}}),
    );
    assert_eq!(code, 2);
    refused(&bad_unres, "undeclared_property", "/where");

    // around `from.where` with $key.
    let around_ans = p.same(
        "around",
        &json!({"from": {"object_type": "item", "where": {"eq": ["$key", "req-link"]}}, "path": ["main"]}),
    );
    assert_eq!(keys(&around_ans), ["p-target"]);
}

#[test]
fn get_head_after_history_prune() {
    // spec: specs/ont/read-sql.md#R7
    // spec: specs/ont/read-sql.md#R8
    // spec: specs/ont/store-sql.md#R10
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "ont-get-head-{}-{nonce}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _guard = Guard(root.clone());
    std::fs::create_dir(&root).unwrap();
    let work_bytes = std::fs::read(fixture("action-work.json")).unwrap();
    let ns = ont_core::Namespace {
        instance: "vps://palantirkc".into(),
        account: "root".into(),
    };
    let task_id = json!({
        "object_type": "task",
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "native_key": "task1"
    });
    {
        let mut store = ont_sql::Store::open(&root).unwrap();
        store
            .install_schema(
                &work_bytes,
                &ont_sql::Install {
                    installed_at: 1,
                    ..ont_sql::Install::default()
                },
            )
            .unwrap();
        store
            .write("work", |w| {
                w.append(&ont_sql::Edit {
                    object_type: "task".into(),
                    key: "task1".into(),
                    scope: Scope::domain(ns.clone(), "work", BTreeMap::new()).unwrap(),
                    observation: Observation {
                        revision: "r1".into(),
                        source_revision: "s1".into(),
                        observed_at: 10,
                        fresh_until: 2000,
                        change: Change::Initial,
                        supersedes: None,
                        coverage: Coverage::Complete,
                        fields: fields(&[
                            ("directory", val(json!("/tmp/task1"))),
                            ("state_sha256", val(json!("abc"))),
                            ("checkpoint_line", val(json!("line"))),
                        ]),
                        lineage: Lineage {
                            artifact_sha256: "a".repeat(64),
                            pointer: "/0".into(),
                        },
                    },
                    ingested_at: 10,
                })
                .map(|_| ())
            })
            .unwrap();
    }
    let run_ont = |args: &[&str], body: &Value| -> ont::Outcome {
        let mut argv: Vec<String> = vec![
            "--sql-store".into(),
            root.display().to_string(),
            "--now".into(),
            NOW.to_string(),
        ];
        argv.extend(args.iter().map(|s| s.to_string()));
        ont::run(&argv, body.to_string().as_bytes(), 0, 0)
    };
    let apply = |action_type: &str, params: Value| -> Value {
        let out = run_ont(
            &["action", "apply"],
            &json!({
                "action_type": action_type,
                "parameters": params,
            }),
        );
        assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
        serde_json::from_str(&out.stdout).unwrap()
    };
    let get = |req: Value| -> ont::Outcome { run_ont(&["get"], &req) };
    let head_fields = |object_type: &str, key: &str| -> Value {
        let db = ont_sql::rusqlite::Connection::open(root.join("work.sqlite")).unwrap();
        let raw: String = db
            .query_row(
                "SELECT fields FROM heads WHERE type=?1 AND key=?2",
                ont_sql::rusqlite::params![object_type, key],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    };
    let delete_history_seq = |seq: i64| {
        let db = ont_sql::rusqlite::Connection::open(root.join("work.sqlite")).unwrap();
        let edits = db
            .execute(
                "DELETE FROM action_edits WHERE history_sequence=?1",
                ont_sql::rusqlite::params![seq],
            )
            .unwrap();
        assert_eq!(edits, 1, "expected one action_edits row for sequence {seq}");
        let rows = db
            .execute(
                "DELETE FROM history WHERE sequence=?1",
                ont_sql::rusqlite::params![seq],
            )
            .unwrap();
        assert_eq!(rows, 1, "expected one history row for sequence {seq}");
    };
    let sequences = |object_type: &str, key: &str| -> Vec<i64> {
        let db = ont_sql::rusqlite::Connection::open(root.join("work.sqlite")).unwrap();
        let mut stmt = db
            .prepare("SELECT sequence FROM history WHERE type=?1 AND key=?2 ORDER BY sequence")
            .unwrap();
        stmt.query_map(ont_sql::rusqlite::params![object_type, key], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };

    // Case 1: create a hold, update it, delete the create's action_edits and
    // history rows; get returns only the head with every field from heads.
    let created = apply(
        "set_hold",
        json!({"task": task_id, "effect": "merge", "until": "later"}),
    );
    let hold_id = created["result"]["edits"][0]["id"].clone();
    let hold_key = hold_id["native_key"].as_str().unwrap().to_string();
    apply("lift_hold", json!({"hold": hold_id}));
    let hold_seqs = sequences("hold", &hold_key);
    assert_eq!(hold_seqs.len(), 2);
    let expected_hold = head_fields("hold", &hold_key);
    delete_history_seq(hold_seqs[0]);

    let out = get(json!({"id": hold_id}));
    assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
    let answer: Value = serde_json::from_str(&out.stdout).unwrap();
    let obs_list = answer["result"]["objects"][0]["observations"]
        .as_array()
        .unwrap();
    assert_eq!(obs_list.len(), 1, "{answer}");
    assert_eq!(obs_list[0]["fields"], expected_hold, "{answer}");
    assert_eq!(answer["result"]["basis"]["older_omitted"], 0, "{answer}");

    // Case 2: create a note, update it twice, delete the create row; two
    // non-initial rows remain, so get returns only the head and counts the
    // other remaining row in older_omitted.
    let created_note = apply(
        "record_note_optlabel",
        json!({"title": "N1", "task": task_id, "label_opt": "L1"}),
    );
    let note_id = created_note["result"]["edits"][0]["id"].clone();
    let note_key = note_id["native_key"].as_str().unwrap().to_string();
    apply(
        "upsert_note",
        json!({"note": note_id, "title": "N2", "task": task_id}),
    );
    apply("clear_note_task", json!({"note": note_id}));
    let note_seqs = sequences("note", &note_key);
    assert_eq!(note_seqs.len(), 3);
    let expected_note = head_fields("note", &note_key);
    delete_history_seq(note_seqs[0]);

    for req in [
        json!({"id": note_id}),
        json!({"id": note_id, "history": 100}),
        json!({"id": note_id, "history": 2}),
        json!({"id": note_id, "history": 1}),
        json!({"id": note_id, "history": 0}),
    ] {
        let out = get(req);
        assert_eq!(out.code, 0, "{} {}", out.stdout, out.stderr);
        let answer: Value = serde_json::from_str(&out.stdout).unwrap();
        let obs_list = answer["result"]["objects"][0]["observations"]
            .as_array()
            .unwrap();
        assert_eq!(obs_list.len(), 1, "{answer}");
        assert_eq!(obs_list[0]["fields"], expected_note, "{answer}");
        assert_eq!(answer["result"]["basis"]["older_omitted"], 1, "{answer}");
    }

    // Case 3: when the first remaining row is initial and the fold differs
    // from heads (a middle update row was removed), get refuses store_failure.
    let created_bad = apply(
        "record_note_optlabel",
        json!({"title": "M1", "task": task_id, "label_opt": "L1"}),
    );
    let bad_id = created_bad["result"]["edits"][0]["id"].clone();
    let bad_key = bad_id["native_key"].as_str().unwrap().to_string();
    apply(
        "upsert_note",
        json!({"note": bad_id, "title": "M2", "task": task_id}),
    );
    apply("clear_note_task", json!({"note": bad_id}));
    let bad_seqs = sequences("note", &bad_key);
    assert_eq!(bad_seqs.len(), 3);
    delete_history_seq(bad_seqs[1]);

    for req in [json!({"id": bad_id}), json!({"id": bad_id, "history": 1})] {
        let out = get(req);
        assert_eq!(out.code, 1, "{} {}", out.stdout, out.stderr);
        assert!(out.stderr.starts_with("store_failure@"), "{}", out.stderr);
    }
}

#[test]
fn false_verdict_does_not_set_used_unresolved() {
    // spec: specs/ont/read-sql.md#R11
    let p = Pair::new();
    p.one(
        "item",
        "r1",
        "public",
        &[
            ("code", val(json!("subject"))),
            ("about", val(id("part", "p1"))),
        ],
    );
    p.one(
        "item",
        "r2",
        "public",
        &[("code", val(json!("aside"))), ("about", Knowledge::Missing)],
    );
    let search = |pair: &Pair, f: Value| -> Value {
        let (ans, code) = pair.one_core(true, "search", &json!({"object_type":"item","where":f}));
        assert_eq!(code, 0, "{ans}");
        ans
    };
    let keys = |ans: &Value| -> Vec<String> {
        ans["result"]["objects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"]["native_key"].as_str().unwrap().to_string())
            .collect()
    };

    // Cleared optional ref `about`, conjunction false by `code`.
    let conj = json!({"all":[{"eq":["code","subject"]},{"eq":["about",id("part","p1")]}]});
    let ans = search(&p, conj.clone());
    assert_eq!(keys(&ans), ["r1"], "{ans}");
    assert_eq!(ans["result"]["basis"]["unresolved_excluded"], 0, "{ans}");
    assert_eq!(ans["result"]["basis"]["qualified"], true, "{ans}");

    // `any` form: True OR Unknown = True (keeps used_unresolved -> qualified false).
    let any_true = search(
        &p,
        json!({"any":[{"eq":["code","aside"]},{"eq":["about",id("part","p1")]}]}),
    );
    assert_eq!(keys(&any_true), ["r1", "r2"], "{any_true}");
    assert_eq!(
        any_true["result"]["basis"]["unresolved_excluded"], 0,
        "{any_true}"
    );
    assert_eq!(
        any_true["result"]["basis"]["qualified"], false,
        "{any_true}"
    );

    // `any` form: False OR Unknown = Unknown (unresolved_excluded 1, qualified false).
    let any_unk = search(
        &p,
        json!({"any":[{"eq":["code","other"]},{"eq":["about",id("part","p1")]}]}),
    );
    assert_eq!(keys(&any_unk), ["r1"], "{any_unk}");
    assert_eq!(
        any_unk["result"]["basis"]["unresolved_excluded"], 1,
        "{any_unk}"
    );
    assert_eq!(any_unk["result"]["basis"]["qualified"], false, "{any_unk}");

    // `none` form: NOT (True OR Unknown) = False (does not set used_unresolved -> qualified true).
    let none_false = search(
        &p,
        json!({"none":[{"any":[{"eq":["code","aside"]},{"eq":["about",id("part","p1")]}]}]}),
    );
    assert_eq!(keys(&none_false), Vec::<String>::new(), "{none_false}");
    assert_eq!(
        none_false["result"]["basis"]["unresolved_excluded"], 0,
        "{none_false}"
    );
    assert_eq!(
        none_false["result"]["basis"]["qualified"], true,
        "{none_false}"
    );

    // `none` form: NOT (False AND Unknown) = True (keeps used_unresolved -> qualified false).
    let none_true = search(
        &p,
        json!({"none":[{"all":[{"eq":["code","subject"]},{"eq":["about",id("part","p1")]}]}]}),
    );
    assert_eq!(keys(&none_true), ["r2"], "{none_true}");
    assert_eq!(
        none_true["result"]["basis"]["unresolved_excluded"], 0,
        "{none_true}"
    );
    assert_eq!(
        none_true["result"]["basis"]["qualified"], false,
        "{none_true}"
    );

    // `ne` form: False AND Unknown = False (qualified true); bare `ne` is Unknown (qualified false).
    let conj_ne = search(
        &p,
        json!({"all":[{"eq":["code","subject"]},{"ne":["about",id("part","p1")]}]}),
    );
    assert_eq!(keys(&conj_ne), Vec::<String>::new(), "{conj_ne}");
    assert_eq!(
        conj_ne["result"]["basis"]["unresolved_excluded"], 0,
        "{conj_ne}"
    );
    assert_eq!(conj_ne["result"]["basis"]["qualified"], true, "{conj_ne}");

    let bare_ne = search(&p, json!({"ne":["about",id("part","p1")]}));
    assert_eq!(keys(&bare_ne), Vec::<String>::new(), "{bare_ne}");
    assert_eq!(
        bare_ne["result"]["basis"]["unresolved_excluded"], 1,
        "{bare_ne}"
    );
    assert_eq!(bare_ne["result"]["basis"]["qualified"], false, "{bare_ne}");

    // Same filter where the other property matches the head with cleared optional ref.
    p.one(
        "item",
        "r3",
        "public",
        &[
            ("code", val(json!("subject"))),
            ("about", Knowledge::Missing),
        ],
    );
    let matched_other = search(&p, conj);
    assert_eq!(keys(&matched_other), ["r1"], "{matched_other}");
    assert_eq!(
        matched_other["result"]["basis"]["unresolved_excluded"], 1,
        "{matched_other}"
    );
    assert_eq!(
        matched_other["result"]["basis"]["qualified"], false,
        "{matched_other}"
    );
}
