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
        fresh_until: ont_store::NEVER_STALE,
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
        std::fs::create_dir(root.join("sql")).unwrap();
        let pair = Pair(root);
        pair.install(V1);
        pair.install("sql-reads-beta.schema.json");
        pair
    }
    fn store(&self) -> PathBuf {
        self.0.join("store.sqlite")
    }
    fn dir(&self) -> PathBuf {
        self.0.join("sql")
    }
    fn install(&self, name: &str) {
        let file = fixture(name);
        let out = ont::run(
            &[
                "--store".to_string(),
                self.store().display().to_string(),
                "schema".into(),
                "install".into(),
                file.display().to_string(),
            ],
            &b""[..],
            0,
            0,
        );
        assert_eq!(out.code, 0, "{}{}", out.stdout, out.stderr);
        let mut sql = ont_sql::Store::open(&self.dir()).unwrap();
        sql.install_schema(
            &std::fs::read(&file).unwrap(),
            &ont_sql::Install {
                installed_at: 1,
                ..ont_sql::Install::default()
            },
        )
        .unwrap();
    }
    /// Append one observation to both stores.
    fn put(&self, ty: &str, key: &str, tenant: &str, observation: Observation) {
        ont_store::Store::open_schema_existing_writable(&self.store())
            .unwrap()
            .append_schema(
                &[ont_store::Append {
                    id: serde_json::from_value(id(ty, key)).unwrap(),
                    scope: scope_of(ty, tenant),
                    observation: observation.clone(),
                }],
                NOW,
            )
            .unwrap();
        let mut sql = ont_sql::Store::open(&self.dir()).unwrap();
        sql.write(domain(ty), |w| {
            w.append(&ont_sql::Edit {
                object_type: ty.into(),
                key: key.into(),
                scope: scope_of(ty, tenant),
                observation,
                ingested_at: NOW,
            })
            .map(|_| ())
        })
        .unwrap();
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
    // The present core refuses both members as before.
    let (answer, _) = p.one_core(false, "get", &json!({"id":a,"history":0}));
    refused(&answer, "invalid_request", "/history");
    let (answer, _) = p.one_core(false, "get", &json!({"id":a,"select":["name"]}));
    refused(&answer, "invalid_request", "/select");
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
    let present = |request: Value| p.one_core(false, "search", &request);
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
    let (answer, _) = present(json!({"object_type":"item","select":["code"]}));
    refused(&answer, "invalid_request", "/select");
    // limit 0: an empty set.
    let (empty, code) = sql(json!({"object_type":"item","limit":0}));
    assert_eq!(code, 0, "{empty}");
    assert_eq!(empty["result"]["objects"], json!([]));
    assert_eq!(empty["result"]["continuation"], Value::Null);
    assert_eq!(empty["result"]["basis"]["scanned"], 0);
    assert_eq!(empty["result"]["basis"]["matched"], 0);
    assert_eq!(empty["result"]["basis"]["qualified"], true);
    let (answer, _) = present(json!({"object_type":"item","limit":0}));
    refused(&answer, "invalid_request", "/limit");
    let around = json!({"from":{"object_type":"item"},"path":["parts"],"limit":0});
    let (empty, code) = p.one_core(true, "around", &around);
    assert_eq!(code, 0, "{empty}");
    assert_eq!(empty["result"]["objects"], json!([]));
    assert_eq!(empty["result"]["basis"]["matched"], 1);
    let (answer, _) = p.one_core(false, "around", &around);
    refused(&answer, "invalid_request", "/limit");
    // The null rule: `name` absent on n2.
    let filter = |f: Value| sql(json!({"object_type":"item","where":f})).0;
    let eq = filter(json!({"eq":["name","A"]}));
    assert_eq!(keys(&eq), ["n1"], "{eq}");
    let basis = &eq["result"]["basis"];
    assert_eq!(basis["scanned"], 1, "{eq}");
    assert_eq!(basis["unresolved_excluded"], 0);
    assert_eq!(basis["qualified"], true);
    let (before, _) = present(json!({"object_type":"item","where":{"eq":["name","A"]}}));
    assert_eq!(before["result"]["basis"]["scanned"], 2, "{before}");
    assert_eq!(before["result"]["basis"]["unresolved_excluded"], 1);
    assert_eq!(before["result"]["basis"]["qualified"], false);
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
        json!(["--sql-store"]),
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
            let appends: Vec<ont_store::Append> = batch
                .iter()
                .map(|(ty, key, tenant, observation)| ont_store::Append {
                    id: serde_json::from_value(id(ty, key)).unwrap(),
                    scope: scope_of(ty, tenant),
                    observation: observation.clone(),
                })
                .collect();
            ont_store::Store::open_schema_existing_writable(&self.store())
                .unwrap()
                .append_schema(&appends, NOW)
                .unwrap();
            let mut sql = ont_sql::Store::open(&self.dir()).unwrap();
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
    let present_refused = |request: &Value| {
        let (answer, code) = p.one_core(false, "search", request);
        assert_eq!(answer["status"], "refused", "{answer}");
        assert_eq!(answer["code"], "result_too_large", "{answer}");
        assert_ne!(code, 0, "{answer}");
    };
    let sql = |request: &Value| {
        let (answer, code) = p.one_core(true, "search", request);
        assert_eq!(code, 0, "{answer}");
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
    present_refused(&a);
    let answer = sql(&a);
    assert_eq!(answer["result"]["objects"], json!([]), "{answer}");
    assert_eq!(answer["result"]["continuation"], Value::Null, "{answer}");
    assert_eq!(answer["result"]["basis"], basis(3, 0, 1, 1, 1), "{answer}");

    // b. A range three heads match.
    let b = item(json!({"ge":["count",9998]}));
    present_refused(&b);
    let answer = sql(&b);
    assert_eq!(keys(&answer), ["i09998", "i09999", "i10000"], "{answer}");
    assert_eq!(answer["result"]["continuation"], Value::Null, "{answer}");
    assert_eq!(answer["result"]["basis"], basis(6, 3, 1, 1, 1), "{answer}");

    // c. The leaf under nested `all` nodes beside an equality condition.
    let c = item(json!({"all":[{"eq":["code","c"]},{"all":[{"ge":["count",9998]}]}]}));
    present_refused(&c);
    assert_eq!(sql(&c), answer);

    // d. A second scan that ends at the row limit has no continuation.
    let d = json!({"op":"search","object_type":"item","where":{"ge":["count",9998]},"limit":3});
    present_refused(&d);
    assert_eq!(sql(&d), answer);

    // e. A scan that reaches the row limit answers on both cores; they
    // differ only by i00003, null by R11 (R5).
    let e = json!({"op":"search","object_type":"item","where":{"ge":["count",9998]},"limit":2});
    let (present, code) = p.one_core(false, "search", &e);
    assert_eq!(code, 0, "{present}");
    let answer = sql(&e);
    for (answer, unresolved) in [(&present, 2), (&answer, 1)] {
        assert_eq!(keys(answer), ["i09998", "i09999"], "{answer}");
        assert_eq!(
            answer["result"]["continuation"], "c1:693039393939",
            "{answer}"
        );
        assert_eq!(
            answer["result"]["basis"],
            basis(10_000, 2, unresolved, 1, 1),
            "{answer}"
        );
    }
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
    present_refused(&f);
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
}
