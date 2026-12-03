#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `aggregate` and `log` on the second store core (`specs/ont/read-sql.md`
//! R13 to R23). Aggregate cases write the same observations, with the same
//! `ingested_at`, to a present store and an SQL store of the synthetic
//! schema `sql-aggregate.schema.json` (domain `agg`); log cases apply
//! actions with `ont --store SRC action apply` and convert SRC with
//! `ont --store SRC store convert DIR`, its `refusals.jsonl` copied into DIR.
use ont_core::{Change, Coverage, Knowledge, Lineage, Namespace, Observation, Scope};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const NOW: u64 = 1000;
const V1: &str = "sql-aggregate.schema.json";
const V2: &str = "sql-aggregate-v2.schema.json";
/// The domain `feed`: one source-owned type, `entry`.
const FEED: &str = "sql-aggregate-feed.schema.json";
const WORK: &[u8] = include_bytes!("fixtures/action-work.json");

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}
/// A new empty directory under the system's temporary directory.
fn temp_root(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "ont-sql-{tag}-{}-{nonce}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&root).unwrap();
    root
}
fn domain(ty: &str) -> &'static str {
    if ty == "entry" { "feed" } else { "agg" }
}
fn id(ty: &str, key: &str) -> Value {
    json!({"object_type":ty,"namespace":{"instance":"test","account":domain(ty)},"native_key":key})
}
fn scope(ty: &str, tenant: &str) -> Scope {
    let d = domain(ty);
    Scope::Domain {
        namespace: Namespace {
            instance: "test".into(),
            account: d.into(),
        },
        domain: d.into(),
        keys: if d == "feed" {
            BTreeMap::new()
        } else {
            BTreeMap::from([("tenant".to_string(), tenant.to_string())])
        },
    }
}
fn val(v: Value) -> Knowledge {
    Knowledge::Value(v)
}
/// An `initial` observation: complete, never stale.
fn obs(items: &[(&str, Knowledge)]) -> Observation {
    Observation {
        revision: "r0".into(),
        source_revision: "s-r0".into(),
        observed_at: 1,
        fresh_until: ont_store::NEVER_STALE,
        change: Change::Initial,
        supersedes: None,
        coverage: Coverage::Complete,
        fields: items
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
        lineage: Lineage {
            artifact_sha256: "a".repeat(64),
            pointer: "/synthetic".into(),
        },
    }
}
fn refused(answer: &Value, code: &str, field: &str) {
    assert_eq!(answer["status"], "refused", "{answer}");
    assert_eq!(answer["code"], code, "{answer}");
    assert_eq!(answer["field"], field, "{answer}");
}
fn groups(answer: &Value) -> Value {
    assert_eq!(answer["status"], "ok", "{answer}");
    answer["result"]["groups"].clone()
}
fn basis(answer: &Value) -> Value {
    answer["result"]["basis"].clone()
}
fn outcome(args: &[String], request: &[u8]) -> (Value, i32) {
    let out = ont::run(args, request, 0, 0);
    assert!(out.stderr.is_empty(), "{}", out.stderr);
    (serde_json::from_str(&out.stdout).unwrap(), out.code)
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
        let pair = Pair(temp_root("aggregate"));
        std::fs::create_dir(pair.dir()).unwrap();
        pair.install(V1);
        pair.install(FEED);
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
    /// One `initial` of `ty`/`key` in both stores.
    fn one(&self, ty: &str, key: &str, tenant: &str, items: &[(&str, Knowledge)]) {
        let observation = obs(items);
        ont_store::Store::open_schema_existing_writable(&self.store())
            .unwrap()
            .append_schema(
                &[ont_store::Append {
                    id: serde_json::from_value(id(ty, key)).unwrap(),
                    scope: scope(ty, tenant),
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
                scope: scope(ty, tenant),
                observation,
                ingested_at: NOW,
            })
            .map(|_| ())
        })
        .unwrap();
    }
    fn args(&self, sql: bool, command: &str) -> Vec<String> {
        let (option, path) = if sql {
            ("--sql-store", self.dir())
        } else {
            ("--store", self.store())
        };
        vec![
            option.to_string(),
            path.display().to_string(),
            "--now".into(),
            NOW.to_string(),
            command.into(),
        ]
    }
    /// The answer of one core and its exit code.
    fn one_core(&self, sql: bool, command: &str, request: &Value) -> (Value, i32) {
        outcome(&self.args(sql, command), request.to_string().as_bytes())
    }
    fn sql(&self, request: &Value) -> Value {
        self.one_core(true, "aggregate", request).0
    }
    /// The answer of both cores, asserted byte-equal with the same exit code.
    fn same(&self, command: &str, request: &Value) -> Value {
        let bytes = request.to_string();
        let present = ont::run(&self.args(false, command), bytes.as_bytes(), 0, 0);
        let sql = ont::run(&self.args(true, command), bytes.as_bytes(), 0, 0);
        assert!(present.stderr.is_empty() && sql.stderr.is_empty());
        assert_eq!(
            (&present.stdout, present.code),
            (&sql.stdout, sql.code),
            "{command} {request}"
        );
        serde_json::from_str(&present.stdout).unwrap()
    }
}

fn count(group_by: Value) -> Value {
    json!({"object_type":"unit","group_by":group_by,"metrics":["count"]})
}

#[test]
fn aggregate_count_is_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R13
    // spec: specs/ont/read-sql.md#R6
    let p = Pair::new();
    let empty = p.same("aggregate", &count(json!(["status"])));
    assert_eq!(
        groups(&empty),
        json!([{"key":{"status":"open"},"count":0},{"key":{"status":"done"},"count":0}])
    );
    let unit = |key: &str, tenant: &str, status: Knowledge, kind: &str, old: &str| {
        p.one(
            "unit",
            key,
            tenant,
            &[
                ("status", status),
                ("kind", val(json!(kind))),
                ("old", val(json!(old))),
            ],
        );
    };
    unit("u1", "public", val(json!("open")), "a", "x");
    unit("u2", "public", val(json!("done")), "b", "y");
    unit("u3", "public", val(json!("done")), "a", "x");
    // A hidden object counts nowhere; a missing value is unresolved.
    unit("h1", "private", val(json!("open")), "a", "x");
    unit("m1", "public", Knowledge::Missing, "a", "x");
    let one = p.same("aggregate", &count(json!(["status"])));
    assert_eq!(
        groups(&one),
        json!([{"key":{"status":"open"},"count":1},{"key":{"status":"done"},"count":2}])
    );
    assert_eq!(basis(&one)["unresolved_excluded"], 1);
    assert_eq!(basis(&one)["scanned"], 4);
    assert_eq!(basis(&one)["qualified"], false);
    let two = p.same("aggregate", &count(json!(["status", "kind"])));
    assert_eq!(groups(&two).as_array().unwrap().len(), 4, "{two}");
    assert_eq!(
        groups(&two)[0],
        json!({"key":{"status":"open","kind":"a"},"count":1})
    );
    let all = p.same(
        "aggregate",
        &json!({"op":"aggregate","object_type":"unit","metrics":["count"]}),
    );
    assert_eq!(groups(&all), json!([{"key":{},"count":4}]));
    assert_eq!(basis(&all)["qualified"], true);
    p.same("aggregate", &count(json!([])));
    // `where` is search's membership.
    for filter in [
        json!({"unresolved":"status"}),
        json!({"any":[{"eq":["status","done"]},{"eq":["kind","a"]}]}),
        json!({"none":[{"all":[{"eq":["status","open"]},{"eq":["kind","a"]}]}]}),
        json!({"in":["old",["x"]]}),
    ] {
        let a = p.same(
            "aggregate",
            &json!({"object_type":"unit","where":filter,"metrics":["count"]}),
        );
        let s = p.same("search", &json!({"object_type":"unit","where":filter}));
        assert_eq!(
            groups(&a)[0]["count"],
            s["result"]["basis"]["matched"],
            "{filter}"
        );
    }
    // The derive refusal, an unknown type and the refusals of the count-only set.
    let derive = p.same(
        "aggregate",
        &json!({"object_type":"secret","metrics":["count"]}),
    );
    assert_eq!(derive["code"], "derive_forbidden", "{derive}");
    let unknown = p.same(
        "aggregate",
        &json!({"object_type":"nope","metrics":["count"]}),
    );
    assert_eq!(unknown["code"], "unavailable");
    refused(
        &p.same("aggregate", &count(json!(["status", "kind", "old"]))),
        "invalid_group_by",
        "/group_by",
    );
    let undeclared = p.same("aggregate", &count(json!(["nope"])));
    refused(&undeclared, "invalid_group_by", "/group_by/0");
    assert!(undeclared["available"].is_array());
    refused(
        &p.same("aggregate", &count(json!(["kind", "kind"]))),
        "invalid_group_by",
        "/group_by/1",
    );
    refused(
        &p.same(
            "aggregate",
            &json!({"op":"search","object_type":"unit","metrics":["count"]}),
        ),
        "invalid_request",
        "/op",
    );
    for request in [
        json!({"object_type":"unit","metrics":["count"],"unknown":1}),
        json!({"object_type":"unit"}),
        json!({"metrics":["count"]}),
        json!({"object_type":"unit","metrics":"count"}),
    ] {
        assert_eq!(p.same("aggregate", &request)["code"], "invalid_request");
    }
    // A historical filter value excluded after a v2 install (`old` becomes
    // an integer; `label` becomes required, which no request here reads).
    let q = Pair::new();
    q.one(
        "unit",
        "u1",
        "public",
        &[("kind", val(json!("a"))), ("old", val(json!("x")))],
    );
    q.install(V2);
    let a = q.same(
        "aggregate",
        &json!({"object_type":"unit","where":{"unresolved":"old"},"metrics":["count"]}),
    );
    assert_eq!(basis(&a)["unresolved_excluded"], 1, "{a}");
    assert_eq!(groups(&a), json!([{"key":{},"count":0}]));
}

#[test]
fn aggregate_enum_buckets_and_bounds_are_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R5
    // spec: specs/ont/read-sql.md#R13
    // spec: specs/ont/read-sql.md#R15
    let p = Pair::new();
    let product = p.same("aggregate", &count(json!(["p7", "status"])));
    let keys: Vec<Value> = groups(&product)
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["key"].clone())
        .collect();
    assert_eq!(keys.len(), 14);
    assert_eq!(keys[0], json!({"p7":"0","status":"open"}));
    assert_eq!(keys[1], json!({"p7":"0","status":"done"}));
    assert_eq!(keys[13], json!({"p7":"6","status":"done"}));
    p.one(
        "unit",
        "u1",
        "public",
        &[
            ("p7", val(json!("3"))),
            ("status", val(json!("done"))),
            ("p20", val(json!("1"))),
            ("p50", val(json!("2"))),
            ("p143", val(json!("4"))),
            ("note", val(json!("n"))),
            ("tags", val(json!(["t"]))),
        ],
    );
    let product = p.same("aggregate", &count(json!(["p7", "status"])));
    assert_eq!(groups(&product)[7]["count"], 1, "{product}");
    let full = p.same("aggregate", &count(json!(["p20", "p50"])));
    assert_eq!(groups(&full).as_array().unwrap().len(), 1_000);
    let over = p.same("aggregate", &count(json!(["p7", "p143"])));
    assert_eq!(over["code"], "result_too_large", "{over}");
    for (property, field) in [("note", "/group_by/0"), ("tags", "/group_by/1")] {
        let group_by = if property == "note" {
            json!(["note"])
        } else {
            json!(["status", "tags"])
        };
        let a = p.same("aggregate", &count(group_by));
        refused(&a, "unsupported_group_property", field);
        assert_eq!(a["property"], property);
    }
    // A group value over 1,024 compact bytes after the declaration narrows.
    let q = Pair::new();
    for (key, digits) in [("at", 1_022), ("above", 1_023)] {
        q.one(
            "unit",
            key,
            "public",
            &[("wide", val(json!("1".repeat(digits))))],
        );
    }
    let wide = q.same("aggregate", &count(json!(["wide"])));
    refused(&wide, "unsupported_group_property", "/group_by/0");
    q.install(V2);
    let wide = q.same("aggregate", &count(json!(["wide"])));
    assert_eq!(groups(&wide).as_array().unwrap().len(), 1);
    assert_eq!(groups(&wide)[0]["count"], 1);
    assert_eq!(basis(&wide)["unresolved_excluded"], 1);
}

#[test]
fn aggregate_sums_an_integer_property_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R13
    // spec: specs/ont/read-sql.md#R14
    // spec: specs/ont/read-sql.md#R16
    let p = Pair::new();
    let unit = |key: &str, kind: &str, cost: Option<Knowledge>| {
        let mut items = vec![("kind", val(json!(kind)))];
        if let Some(c) = cost {
            items.push(("cost", c));
        }
        p.one("unit", key, "public", &items);
    };
    unit("u1", "a", Some(val(json!(5))));
    unit("u2", "a", Some(val(json!(7))));
    unit("u3", "a", None);
    unit("u4", "b", None);
    unit("u5", "big", Some(val(json!(i64::MAX))));
    unit("u6", "big", Some(val(json!(1))));
    unit("u7", "c", Some(Knowledge::Missing));
    let sum = |filter: Value| {
        p.sql(
            &json!({"object_type":"unit","where":filter,"group_by":["kind"],
            "metrics":["count",{"sum":"cost"}]}),
        )
    };
    let a = sum(json!({"in":["kind",["a","b"]]}));
    assert_eq!(
        groups(&a),
        json!([{"key":{"kind":"a"},"count":3,"sum":{"cost":12}},
            {"key":{"kind":"b"},"count":1,"sum":{"cost":null}}])
    );
    assert_eq!(basis(&a)["unresolved_excluded"], 0);
    assert_eq!(basis(&a)["qualified"], true);
    // A metric value of another knowledge state is unresolved.
    let c = sum(json!({"eq":["kind","c"]}));
    assert_eq!(groups(&c), json!([]));
    assert_eq!(basis(&c)["unresolved_excluded"], 1);
    assert_eq!(basis(&c)["qualified"], false);
    // The exact sum outside i64.
    let big = sum(json!({"eq":["kind","big"]}));
    refused(&big, "value_out_of_range", "/metrics/1");
    let (_, code) = p.one_core(
        true,
        "aggregate",
        &json!({"object_type":"unit","where":{"eq":["kind","big"]},"metrics":[{"sum":"cost"}]}),
    );
    assert_eq!(code, 2);
    // Without a group key, every counted head is one group; `count` adds no member.
    let whole = p.sql(&json!({"object_type":"unit","where":{"ne":["kind","big"]},
        "metrics":[{"sum":"cost"}]}));
    assert_eq!(
        groups(&whole),
        json!([{"key":{},"count":4,"sum":{"cost":12}}])
    );
}

#[test]
fn aggregate_min_max_avg_and_metric_refusals_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R13
    // spec: specs/ont/read-sql.md#R14
    let p = Pair::new();
    let row = |key: &str, kind: &str, items: &[(&str, Value)]| {
        let mut all = vec![("kind", val(json!(kind)))];
        all.extend(items.iter().map(|(k, v)| (*k, val(v.clone()))));
        p.one("unit", key, "public", &all);
    };
    row(
        "u1",
        "m",
        &[
            ("cost", json!(4)),
            ("at", json!(1_000)),
            ("due", json!("2026-01-05")),
            ("price", json!("10.5")),
            ("when", json!("2026-02-01")),
        ],
    );
    row(
        "u2",
        "m",
        &[
            ("cost", json!(9)),
            ("at", json!(50)),
            ("due", json!("2025-12-31")),
            ("price", json!("9.75")),
            ("when", json!("2026-03-01")),
        ],
    );
    row(
        "u3",
        "m",
        &[
            ("cost", json!(4)),
            ("at", json!(3_000)),
            ("due", json!("2026-03-01")),
            ("price", json!("100")),
        ],
    );
    row("u4", "m", &[]);
    row("t1", "t", &[("price", json!("1.0"))]);
    row("t2", "t", &[("price", json!("1"))]);
    let of = |kind: &str, metrics: Value| {
        groups(
            &p.sql(&json!({"object_type":"unit","where":{"eq":["kind",kind]},"metrics":metrics})),
        )[0]
        .clone()
    };
    assert_eq!(
        of(
            "m",
            json!([{"min":"cost"},{"max":"cost"},{"avg":"cost"},{"sum":"cost"}])
        ),
        json!({"key":{},"count":4,"min":{"cost":4},"max":{"cost":9},
            "avg":{"cost":17f64 / 3f64},"sum":{"cost":17}})
    );
    assert_eq!(
        of(
            "m",
            json!([{"min":"at"},{"max":"at"},{"min":"due"},{"max":"due"}])
        ),
        json!({"key":{},"count":4,"min":{"at":50,"due":"2025-12-31"},
            "max":{"at":3_000,"due":"2026-03-01"}})
    );
    // Decimals compare by value, not as text; a value type by its base.
    assert_eq!(
        of("m", json!([{"min":"price"},{"max":"price"},{"max":"when"}])),
        json!({"key":{},"count":4,"min":{"price":"9.75"},
            "max":{"price":"100","when":"2026-03-01"}})
    );
    // Among equal values the first in key order wins.
    assert_eq!(
        of("t", json!([{"min":"price"},{"max":"price"}])),
        json!({"key":{},"count":2,"min":{"price":"1.0"},"max":{"price":"1.0"}})
    );
    // An empty enum bucket holds null for every metric.
    let zero = groups(&p.sql(&json!({"object_type":"unit","group_by":["status"],
        "where":{"eq":["kind","t"]},"metrics":[{"avg":"cost"},{"min":"due"}]})));
    assert_eq!(
        zero[0],
        json!({"key":{"status":"open"},"count":0,"avg":{"cost":null},"min":{"due":null}})
    );
    // Point 4: the form, checked before the store is opened.
    let missing = p.0.join("absent");
    for (request, code, field) in [
        (
            json!({"group_by":["a","b","c"],"metrics":["count"]}),
            "invalid_group_by",
            "/group_by",
        ),
        (
            json!({"group_by":[1],"metrics":["count"]}),
            "invalid_group_by",
            "/group_by/0",
        ),
        (
            json!({"group_by":["kind",{"property":"at"}],"metrics":["count"]}),
            "invalid_group_by",
            "/group_by/1",
        ),
        (
            json!({"group_by":[{"property":"at","bucket":"week"}],"metrics":["count"]}),
            "invalid_group_by",
            "/group_by/0",
        ),
        (
            json!({"group_by":[{"property":"at","bucket":"day","x":1}],"metrics":["count"]}),
            "invalid_group_by",
            "/group_by/0",
        ),
        (
            json!({"group_by":[{"property":1,"bucket":"day"}],"metrics":["count"]}),
            "invalid_group_by",
            "/group_by/0",
        ),
        (json!({"metrics":[]}), "unsupported_metric", "/metrics"),
        (
            json!({"metrics":["count",{"sum":"cost"},{"min":"cost"},{"max":"cost"},{"avg":"cost"}]}),
            "unsupported_metric",
            "/metrics",
        ),
        (
            json!({"metrics":[{"sum":"cost"},"count",{"sum":"cost"}]}),
            "unsupported_metric",
            "/metrics",
        ),
        (
            json!({"metrics":["count","sum"]}),
            "unsupported_metric",
            "/metrics/1",
        ),
        (
            json!({"metrics":[{"sum":1}]}),
            "unsupported_metric",
            "/metrics/0",
        ),
        (
            json!({"metrics":[{"sum":"cost","min":"cost"}]}),
            "unsupported_metric",
            "/metrics/0",
        ),
        (
            json!({"metrics":[{"median":"cost"}]}),
            "unsupported_metric",
            "/metrics/0",
        ),
        (json!({"metrics":[{}]}), "unsupported_metric", "/metrics/0"),
        (
            json!({"op":"search","metrics":["count"]}),
            "invalid_request",
            "/op",
        ),
    ] {
        let mut request = request;
        request["object_type"] = json!("unit");
        let a = p.sql(&request);
        refused(&a, code, field);
        if code == "unsupported_metric" {
            assert_eq!(
                a["rule"],
                "1 to 4 distinct metrics: count or {sum|min|max|avg: property}"
            );
        }
        let (before_open, _) = outcome(
            &[
                "--sql-store".to_string(),
                missing.display().to_string(),
                "aggregate".into(),
            ],
            request.to_string().as_bytes(),
        );
        refused(&before_open, code, field);
    }
    let (opened, _) = outcome(
        &[
            "--sql-store".to_string(),
            missing.display().to_string(),
            "aggregate".into(),
        ],
        json!({"object_type":"unit","metrics":[{"sum":"due"}]})
            .to_string()
            .as_bytes(),
    );
    assert_eq!(opened["code"], "store_not_found");
    // Point 6: the property of each metric, after the group keys.
    for (metrics, field, property) in [
        (json!([{"sum":"due"}]), "/metrics/0", "due"),
        (json!(["count", {"avg":"price"}]), "/metrics/1", "price"),
        (json!([{"avg":"at"}]), "/metrics/0", "at"),
        (json!([{"min":"kind"}]), "/metrics/0", "kind"),
        (json!([{"max":"status"}]), "/metrics/0", "status"),
        (json!([{"max":"owner"}]), "/metrics/0", "owner"),
        (json!([{"max":"nope"}]), "/metrics/0", "nope"),
        (
            json!([{"sum":"cost"}, {"min":"tags"}, {"sum":"kind"}]),
            "/metrics/1",
            "tags",
        ),
    ] {
        let a = p.sql(&json!({"object_type":"unit","metrics":metrics}));
        refused(&a, "unsupported_metric", field);
        assert_eq!(a["property"], property, "{a}");
    }
    let keys_first = p.sql(&json!({"object_type":"unit","group_by":["nope"],
        "metrics":[{"sum":"due"}]}));
    refused(&keys_first, "invalid_group_by", "/group_by/0");
    let derive_first = p.sql(&json!({"object_type":"secret","metrics":[{"sum":"kind"}]}));
    assert_eq!(derive_first["code"], "derive_forbidden");
}

#[test]
fn aggregate_groups_by_reference_and_date_bucket_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R13
    // spec: specs/ont/read-sql.md#R15
    let p = Pair::new();
    p.one("person", "pa", "public", &[("name", val(json!("A")))]);
    p.one("person", "pb", "public", &[("name", val(json!("B")))]);
    let day = 1_796_256_000; // 2026-12-03T00:00:00Z
    for (key, owner, at, due) in [
        ("u1", "pa", json!(day), "2026-12-03"),
        ("u2", "pa", json!(day + 3_600), "2026-12-31"),
        ("u3", "pb", json!(day - 1), "2027-01-01"),
        ("u4", "pb", json!(253_402_300_800u64), "2026-12-03"),
        ("u5", "pb", json!(-1), "2026-12-03"),
        ("u6", "pa", json!(253_402_300_799u64), "2026-12-03"),
    ] {
        p.one(
            "unit",
            key,
            "public",
            &[
                ("owner", val(id("person", owner))),
                ("at", val(at)),
                ("due", val(json!(due))),
                ("when", val(json!(due))),
            ],
        );
    }
    let a = p.sql(&count(json!(["owner"])));
    assert_eq!(
        groups(&a),
        json!([{"key":{"owner":id("person","pa")},"count":3},
            {"key":{"owner":id("person","pb")},"count":3}])
    );
    assert_eq!(basis(&a)["qualified"], true);
    let a = p.sql(&count(json!([{"property":"at","bucket":"day"}])));
    assert_eq!(
        groups(&a),
        json!([{"key":{"at":"2026-12-02"},"count":1},{"key":{"at":"2026-12-03"},"count":2},
            {"key":{"at":"9999-12-31"},"count":1}])
    );
    assert_eq!(basis(&a)["unresolved_excluded"], 2);
    let a = p.sql(&count(json!([{"property":"at","bucket":"month"}])));
    assert_eq!(
        groups(&a),
        json!([{"key":{"at":"2026-12"},"count":3},{"key":{"at":"9999-12"},"count":1}])
    );
    let a = p.sql(&count(json!([{"property":"due","bucket":"day"}])));
    assert_eq!(groups(&a)[0], json!({"key":{"due":"2026-12-03"},"count":4}));
    let a = p.sql(&count(json!([{"property":"when","bucket":"month"}])));
    assert_eq!(
        groups(&a),
        json!([{"key":{"when":"2026-12"},"count":5},{"key":{"when":"2027-01"},"count":1}])
    );
    let a = p.sql(&count(
        json!(["owner", {"property":"due","bucket":"month"}]),
    ));
    assert_eq!(
        groups(&a),
        json!([{"key":{"owner":id("person","pa"),"due":"2026-12"},"count":3},
            {"key":{"owner":id("person","pb"),"due":"2026-12"},"count":2},
            {"key":{"owner":id("person","pb"),"due":"2027-01"},"count":1}])
    );
    // A property named twice, a bucket of another type, an undeclared one.
    for (group_by, code, field) in [
        (
            json!(["at", {"property":"at","bucket":"day"}]),
            "invalid_group_by",
            "/group_by/1",
        ),
        (
            json!([{"property":"due","bucket":"day"}, {"property":"due","bucket":"month"}]),
            "invalid_group_by",
            "/group_by/1",
        ),
        (
            json!([{"property":"nope","bucket":"day"}]),
            "invalid_group_by",
            "/group_by/0",
        ),
        (
            json!(["owner", {"property":"cost","bucket":"day"}]),
            "unsupported_group_property",
            "/group_by/1",
        ),
        (json!(["tags"]), "unsupported_group_property", "/group_by/0"),
    ] {
        let a = p.sql(&count(group_by));
        refused(&a, code, field);
        if code == "invalid_group_by" {
            assert_eq!(
                a["rule"],
                "choose distinct properties of this readable type"
            );
            assert!(a["available"].is_array());
        } else {
            assert!(a["property"].is_string());
        }
    }
}

#[test]
fn aggregate_null_rule_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R16
    // spec: specs/ont/read-sql.md#R11
    // spec: specs/ont/read-sql.md#R6
    let p = Pair::new();
    p.one(
        "unit",
        "n1",
        "public",
        &[
            ("status", val(json!("open"))),
            ("kind", val(json!("a"))),
            ("cost", val(json!(1))),
        ],
    );
    p.one("unit", "n2", "public", &[("status", val(json!("done")))]);
    p.one("unit", "n3", "public", &[("kind", val(json!("a")))]);
    p.one(
        "unit",
        "n4",
        "public",
        &[("status", Knowledge::Missing), ("kind", val(json!("a")))],
    );
    let filtered =
        |filter: Value| p.sql(&json!({"object_type":"unit","where":filter,"metrics":["count"]}));
    for (filter, n) in [
        (json!({"eq":["kind","a"]}), 3),
        (json!({"ne":["kind","a"]}), 1),
        (json!({"unresolved":"kind"}), 1),
        (json!({"lt":["cost",5]}), 1),
        (json!({"none":[{"eq":["cost",1]}]}), 3),
    ] {
        let a = filtered(filter.clone());
        assert_eq!(groups(&a), json!([{"key":{},"count":n}]), "{filter}");
        assert_eq!(basis(&a)["unresolved_excluded"], 0, "{filter}");
        assert_eq!(basis(&a)["qualified"], true, "{filter}");
    }
    // The present core counts a null as unknown.
    let present = p
        .one_core(
            false,
            "aggregate",
            &json!({"object_type":"unit","where":{"eq":["kind","a"]},"metrics":["count"]}),
        )
        .0;
    assert_eq!(basis(&present)["unresolved_excluded"], 1, "{present}");
    let a = p.sql(&count(json!(["kind"])));
    assert_eq!(
        groups(&a),
        json!([{"key":{"kind":"a"},"count":3},{"key":{"kind":null},"count":1}])
    );
    // A null enum component sorts after every declared value; a missing
    // value stays unknown.
    let a = p.sql(&count(json!(["status"])));
    assert_eq!(
        groups(&a),
        json!([{"key":{"status":"open"},"count":1},{"key":{"status":"done"},"count":1},
            {"key":{"status":null},"count":1}])
    );
    assert_eq!(basis(&a)["unresolved_excluded"], 1);
    let a = p.sql(&count(json!(["status", "kind"])));
    assert_eq!(
        groups(&a),
        json!([{"key":{"status":"open","kind":"a"},"count":1},
            {"key":{"status":"open","kind":null},"count":0},
            {"key":{"status":"done","kind":"a"},"count":0},
            {"key":{"status":"done","kind":null},"count":1},
            {"key":{"status":null,"kind":"a"},"count":1}])
    );
    // A null metric property is skipped; the head still counts.
    let a = p.sql(&json!({"object_type":"unit","metrics":["count",{"sum":"cost"},{"min":"cost"}]}));
    assert_eq!(
        groups(&a),
        json!([{"key":{},"count":4,"sum":{"cost":1},"min":{"cost":1}}])
    );
    assert_eq!(basis(&a)["unresolved_excluded"], 0);
    // Every property of a source-owned type stays unknown.
    let s = Pair::new();
    for (key, label) in [("e1", Some("x")), ("e2", None)] {
        let mut items = vec![("directory", val(json!(key)))];
        if let Some(l) = label {
            items.push(("label", val(json!(l))));
        }
        s.one("entry", key, "public", &items);
    }
    let a = s.sql(&json!({"object_type":"entry","group_by":["label"],"metrics":["count"]}));
    assert_eq!(groups(&a), json!([{"key":{"label":"x"},"count":1}]));
    assert_eq!(basis(&a)["unresolved_excluded"], 1);
    let a = s.sql(&json!({"object_type":"entry","where":{"eq":["label","x"]},"metrics":["count"]}));
    assert_eq!(basis(&a)["unresolved_excluded"], 1);
    // An absent required property stays unknown (v2 makes `label` required).
    p.install(V2);
    let a = p.sql(&count(json!(["label"])));
    assert_eq!(groups(&a), json!([]));
    assert_eq!(basis(&a)["unresolved_excluded"], 4);
    let a = filtered(json!({"eq":["label","x"]}));
    assert_eq!(basis(&a)["unresolved_excluded"], 4);
    let a = p.sql(&json!({"object_type":"unit","metrics":[{"sum":"cost"}]}));
    assert_eq!(basis(&a)["unresolved_excluded"], 0);
}

/// A present store with the work fixture, converted on request.
struct Logs(PathBuf);
impl Drop for Logs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Logs {
    fn new(schema: &Value) -> Self {
        let logs = Logs(temp_root("log"));
        std::fs::create_dir(logs.0.join("src")).unwrap();
        logs.install(schema);
        logs
    }
    fn store(&self) -> String {
        self.0.join("src/store.sqlite").display().to_string()
    }
    fn refusals(&self) -> PathBuf {
        self.0.join("src/refusals.jsonl")
    }
    fn present(&self, now: u64, command: &[&str], stdin: &[u8]) -> (Value, i32) {
        let mut args = vec![
            "--store".to_string(),
            self.store(),
            "--now".into(),
            now.to_string(),
        ];
        args.extend(command.iter().map(|s| s.to_string()));
        outcome(&args, stdin)
    }
    fn install(&self, schema: &Value) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let file = self.0.join(format!(
            "schema-{}.json",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&file, serde_json::to_vec(schema).unwrap()).unwrap();
        let (answer, code) = self.present(NOW, &["schema", "install", file.to_str().unwrap()], b"");
        assert_eq!(code, 0, "{answer}");
    }
    fn apply_at(&self, now: u64, request: &Value) -> (Value, i32) {
        self.present(now, &["action", "apply"], request.to_string().as_bytes())
    }
    fn apply(&self, request: Value) -> Value {
        let (answer, code) = self.apply_at(NOW, &request);
        assert_eq!(code, 0, "{answer}");
        answer["result"].clone()
    }
    /// A new conversion of SRC with its refusals.
    fn convert(&self) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = self
            .0
            .join(format!("sql-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        let (answer, code) = self.present(NOW, &["store", "convert", dir.to_str().unwrap()], b"");
        assert_eq!(code, 0, "{answer}");
        if self.refusals().exists() {
            std::fs::copy(self.refusals(), dir.join("refusals.jsonl")).unwrap();
        }
        dir
    }
    fn sql(&self, dir: &Path, request: &Value) -> (Value, i32) {
        sql_log(dir, request)
    }
    /// `log` on SRC and on DIR, asserted byte-equal with the same exit code.
    fn same(&self, dir: &Path, request: &Value) -> Value {
        let bytes = request.to_string();
        let present = ont::run(
            &[
                "--store".to_string(),
                self.store(),
                "--now".into(),
                NOW.to_string(),
                "log".into(),
            ],
            bytes.as_bytes(),
            0,
            0,
        );
        let sql = ont::run(
            &[
                "--sql-store".to_string(),
                dir.display().to_string(),
                "--now".into(),
                NOW.to_string(),
                "log".into(),
            ],
            bytes.as_bytes(),
            0,
            0,
        );
        assert!(present.stderr.is_empty() && sql.stderr.is_empty());
        assert_eq!(
            (&present.stdout, present.code),
            (&sql.stdout, sql.code),
            "{request}"
        );
        serde_json::from_str(&present.stdout).unwrap()
    }
}
fn sql_log(dir: &Path, request: &Value) -> (Value, i32) {
    outcome(
        &[
            "--sql-store".to_string(),
            dir.display().to_string(),
            "--now".into(),
            NOW.to_string(),
            "log".into(),
        ],
        request.to_string().as_bytes(),
    )
}
fn work() -> Value {
    serde_json::from_slice(WORK).unwrap()
}
fn with_lead_tag(mut schema: Value) -> Value {
    schema["action_types"]["lead_tag"] = json!({
        "description":"Create a tag; only a lead may.",
        "parameters":{"label":{"type":"string","required":true}},
        "submission_criteria":[{"code":"lead_only","message":"Only a lead may.","all":[{"actor":{"role":"lead"}}]}],
        "rules":[{"create_object":"tag","set":{"label":"$label"}}]
    });
    schema["grants"][0]["actions"]
        .as_array_mut()
        .unwrap()
        .push(json!("lead_tag"));
    schema
}
fn rows(result: &Value) -> Vec<Value> {
    result["result"]["rows"].as_array().unwrap().clone()
}
fn kinds(result: &Value) -> Vec<String> {
    rows(result)
        .iter()
        .map(|r| r["action_type"].as_str().unwrap().to_string())
        .collect()
}
fn append(path: &Path, bytes: &[u8]) {
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
        .unwrap();
}

#[test]
fn log_is_byte_equal_on_both_cores() {
    // spec: specs/ont/read-sql.md#R22
    // spec: specs/ont/read-sql.md#R4
    // spec: specs/ont/read-sql.md#R17
    // spec: specs/ont/read-sql.md#R18
    // spec: specs/ont/read-sql.md#R19
    // spec: specs/ont/read-sql.md#R20
    // Newest first, filters and paging.
    let t = Logs::new(&with_lead_tag(work()));
    for (now, label, role) in [
        (1000, "a", "lead"),
        (2000, "b", "verifier"),
        (3000, "c", "lead"),
    ] {
        let (answer, code) = t.apply_at(
            now,
            &json!({"action_type":"create_tag","parameters":{"label":label},"request_id":label,"role":role,"agent":"ag"}),
        );
        assert_eq!(code, 0, "{answer}");
    }
    let dir = t.convert();
    let all = t.same(&dir, &json!({}));
    assert_eq!(rows(&all).len(), 3);
    assert_eq!(rows(&all)[0]["submitted_at"], "1970-01-01T00:50:00Z");
    t.same(&dir, &json!({"parameters":true,"limit":1}));
    for filter in [
        json!({"actor":{"role":"lead"}}),
        json!({"actor":{"role":"lead","client":"cli"}}),
        json!({"actor":{"agent":"nobody"}}),
        json!({"since":"1970-01-01T00:33:20Z","until":"1970-01-01T00:50:00Z"}),
        json!({"since":"1970-01-01T00:33:20Z"}),
        json!({"action_type":"create_probe"}),
        json!({"action_type":"create_tag","outcome":"applied"}),
    ] {
        t.same(&dir, &filter);
    }
    let mut continuation = Value::Null;
    let mut seen = 0;
    loop {
        let page = t.same(
            &dir,
            &json!({"parameters":true,"limit":1,"continuation":continuation}),
        );
        seen += rows(&page).len();
        continuation = page["result"]["continuation"].clone();
        if continuation.is_null() {
            break;
        }
        assert_eq!(continuation.as_str().unwrap().matches(':').count(), 1);
    }
    assert_eq!(seen, 3);
    t.apply(json!({"action_type":"create_tag","parameters":{"label":"d"}}));
    let (_, code) = t.apply_at(
        NOW,
        &json!({"action_type":"create_tag","parameters":{"label":5}}),
    );
    assert_eq!(code, 2);
    t.apply_at(
        NOW,
        &json!({"action_type":"create_tag","parameters":{"label":6}}),
    );
    let dir = t.convert();
    let token =
        t.same(&dir, &json!({"outcome":"refused","limit":1}))["result"]["continuation"].clone();
    assert!(token.is_string());
    t.same(
        &dir,
        &json!({"outcome":"refused","limit":1,"continuation":token}),
    );
    // Malformed requests and an unknown member.
    for request in [
        json!({"unknown":1}),
        json!({"outcome":"maybe"}),
        json!({"since":"2026-11-17"}),
        json!({"until":"2026-02-30T00:00:00Z"}),
        json!({"actor":{"role":5}}),
        json!({"parameters":"yes"}),
        json!({"limit":0}),
        json!({"limit":1001}),
        json!({"continuation":"garbage"}),
        json!({"continuation":token}),
        json!({"continuation":"l1:a9223372036854775808"}),
        json!({"outcome":"refused","continuation":"l1:a3"}),
    ] {
        let answer = t.same(&dir, &request);
        assert_eq!(answer["status"], "refused", "{request}");
    }
    // Refused rows: a bad line is skipped and counted, an incomplete last
    // line is not read.
    let id = t.apply(
        json!({"action_type":"create_probe","parameters":{"kind":"x","note":"n","count":1},"request_id":"probe-1"}),
    )["edits"][0]["id"]
        .clone();
    append(&t.refusals(), b"not json\n[1,2]\n");
    t.apply_at(
        2000,
        &json!({"action_type":"check_probe_kind","parameters":{"probe":id},"request_id":"k1","role":"lead"}),
    );
    append(&t.refusals(), br#"{"incomplete":"#);
    let dir = t.convert();
    let refused = t.same(&dir, &json!({"outcome":"refused"}));
    assert_eq!(refused["result"]["skipped"], 2, "{refused}");
    t.same(&dir, &json!({"outcome":"refused","parameters":true}));
    t.same(&dir, &json!({}));
    // Withheld rows and a removed action type still readable.
    let w = Logs::new(&work());
    let probe = w.apply(
        json!({"action_type":"create_probe","parameters":{"kind":"x","note":"n","count":1}}),
    )["edits"][0]["id"]
        .clone();
    w.apply(json!({"action_type":"create_tag","parameters":{"label":"a"},"request_id":"t1"}));
    w.apply_at(
        NOW,
        &json!({"action_type":"create_tag","parameters":{"label":5}}),
    );
    w.apply_at(
        NOW,
        &json!({"action_type":"check_probe_kind","parameters":{"probe":probe}}),
    );
    let version = |n: u64, removed: bool| {
        let mut s = work();
        let types = ["task", "hold", "note", "tag", "widget"];
        s["version"] = json!(n);
        s["grants"][0]["actions"] = json!(["create_probe", "check_probe_kind"]);
        s["grants"][0]["read"] = json!(types);
        s["grants"][0]["derive"] = json!(types);
        if removed {
            s["action_types"]
                .as_object_mut()
                .unwrap()
                .remove("create_tag");
        }
        s
    };
    w.install(&version(2, false));
    let dir = w.convert();
    let applied = w.same(&dir, &json!({}));
    assert_eq!(applied["result"]["withheld"], 2, "{applied}");
    w.same(&dir, &json!({"outcome":"refused"}));
    w.same(&dir, &json!({"action_type":"create_probe"}));
    w.install(&version(3, true));
    let dir = w.convert();
    let applied = w.same(&dir, &json!({}));
    assert_eq!(kinds(&applied), ["create_tag"]);
    w.same(&dir, &json!({"outcome":"refused"}));
    let removed = w.same(&dir, &json!({"outcome":"refused","parameters":true}));
    assert_eq!(rows(&removed)[1]["parameters_withheld"], true);
    // The scan bound of the file.
    let b = Logs::new(&with_lead_tag(work()));
    let line = r#"{"action_type":"create_tag","actor":{"actor_trust":"self_reported","client":"cli","principal":"agent"},"code":"invalid_parameter","domain":"work","outcome":"refused","parameters":{"label":5},"schema_version":1,"submitted_at":1000}"#;
    let mut bytes = String::new();
    for _ in 0..30_000 {
        bytes.push_str(line);
        bytes.push('\n');
    }
    std::fs::write(b.refusals(), bytes).unwrap();
    let dir = b.convert();
    let mut continuation = Value::Null;
    for call in 0..3 {
        let page = b.same(
            &dir,
            &json!({"outcome":"refused","action_type":"none","continuation":continuation}),
        );
        assert_eq!(page["result"]["scan_limited"], call < 2);
        continuation = page["result"]["continuation"].clone();
    }
    assert!(continuation.is_null());
    b.same(&dir, &json!({"outcome":"refused","limit":1000}));
    b.same(&dir, &json!({}));
}

#[test]
fn log_reads_a_units_actions_by_object_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R18
    // spec: specs/ont/read-sql.md#R17
    let t = Logs::new(&work());
    let create = |note: &str| {
        t.apply(
            json!({"action_type":"create_probe","parameters":{"kind":"note","note":note,"count":1}}),
        )
    };
    let a = create("a");
    let a_id = a["edits"][0]["id"].clone();
    let b = create("b");
    let b_id = b["edits"][0]["id"].clone();
    t.apply(json!({"action_type":"create_tag","parameters":{"label":"x"}}));
    let counted = t.apply(json!({"action_type":"check_probe_count","parameters":{"probe":a_id}}));
    let kinded = t.apply(json!({"action_type":"check_probe_kind","parameters":{"probe":a_id}}));
    let dir = t.convert();
    let (answer, code) = t.sql(&dir, &json!({"object":a_id}));
    assert_eq!(code, 0, "{answer}");
    assert_eq!(
        kinds(&answer),
        ["check_probe_kind", "check_probe_count", "create_probe"]
    );
    let ids: Vec<Value> = rows(&answer)
        .iter()
        .map(|r| r["action_id"].clone())
        .collect();
    assert_eq!(
        ids,
        [
            kinded["action_id"].clone(),
            counted["action_id"].clone(),
            a["action_id"].clone()
        ]
    );
    for row in rows(&answer) {
        assert_eq!(row["edits"][0]["id"], a_id, "{row}");
    }
    let (answer, _) = t.sql(&dir, &json!({"object":b_id}));
    assert_eq!(kinds(&answer), ["create_probe"]);
    assert_eq!(rows(&answer)[0]["action_id"], b["action_id"]);
    // Another object, another namespace: no row.
    let mut other = a_id.clone();
    other["native_key"] = json!("none");
    let (answer, _) = t.sql(&dir, &json!({"object":other}));
    assert_eq!(rows(&answer), Vec::<Value>::new());
    let mut elsewhere = a_id.clone();
    elsewhere["namespace"]["account"] = json!("elsewhere");
    let (answer, _) = t.sql(&dir, &json!({"object":elsewhere}));
    assert_eq!(rows(&answer), Vec::<Value>::new());
    // Pages of one over the object's actions.
    let mut continuation = Value::Null;
    let mut seen = Vec::new();
    loop {
        let (page, code) = t.sql(
            &dir,
            &json!({"object":a_id,"limit":1,"continuation":continuation}),
        );
        assert_eq!(code, 0, "{page}");
        seen.extend(kinds(&page));
        continuation = page["result"]["continuation"].clone();
        if continuation.is_null() {
            break;
        }
    }
    assert_eq!(
        seen,
        ["check_probe_kind", "check_probe_count", "create_probe"]
    );
    let (answer, _) = t.sql(&dir, &json!({"object":{"object_type":"probe"}}));
    assert_eq!(answer["code"], "invalid_request");
}

#[test]
fn log_action_id_domain_and_basis_on_the_sql_core() {
    // spec: specs/ont/read-sql.md#R17
    // spec: specs/ont/read-sql.md#R18
    // spec: specs/ont/read-sql.md#R20
    // spec: specs/ont/read-sql.md#R21
    let t = Logs::new(&work());
    let other: Value = serde_json::from_slice(&std::fs::read(fixture(V1)).unwrap()).unwrap();
    t.install(&other);
    let a = t.apply(json!({"action_type":"create_tag","parameters":{"label":"a"}}));
    t.apply(json!({"action_type":"create_tag","parameters":{"label":"b"}}));
    t.apply_at(
        NOW,
        &json!({"action_type":"create_tag","parameters":{"label":5}}),
    );
    append(
        &t.refusals(),
        br#"{"action_type":"elsewhere","actor":{"principal":"agent"},"code":"invalid_parameter","domain":"agg","outcome":"refused","submitted_at":1000}
"#,
    );
    let dir = t.convert();
    let (answer, code) = t.sql(&dir, &json!({"action_id":a["action_id"]}));
    assert_eq!(code, 0, "{answer}");
    assert_eq!(rows(&answer).len(), 1);
    assert_eq!(rows(&answer)[0]["action_id"], a["action_id"]);
    let (answer, _) = t.sql(&dir, &json!({"action_id":"none"}));
    assert_eq!(rows(&answer), Vec::<Value>::new());
    let (answer, _) = t.sql(&dir, &json!({"domain":"work"}));
    assert_eq!(kinds(&answer), ["create_tag", "create_tag"]);
    let (answer, _) = t.sql(&dir, &json!({"domain":"agg"}));
    assert_eq!(rows(&answer), Vec::<Value>::new());
    let (answer, _) = t.sql(&dir, &json!({"outcome":"refused"}));
    assert_eq!(kinds(&answer), ["elsewhere", "create_tag"]);
    let (answer, _) = t.sql(&dir, &json!({"outcome":"refused","domain":"work"}));
    assert_eq!(kinds(&answer), ["create_tag"]);
    let (answer, _) = t.sql(&dir, &json!({"outcome":"refused","domain":"agg"}));
    assert_eq!(kinds(&answer), ["elsewhere"]);
    for domain in ["nope", "Not-A-Name"] {
        let (answer, code) = t.sql(&dir, &json!({"domain":domain}));
        assert_eq!(code, 2);
        refused(&answer, "unknown_domain", "/domain");
        assert_eq!(answer["rule"], "a readable domain listed by describe");
    }
    // `basis: true` adds the logged basis.
    let connection = ont_sql::rusqlite::Connection::open(dir.join("work.sqlite")).unwrap();
    let stored: String = connection
        .query_row(
            "SELECT basis FROM action_log WHERE action_id=?1",
            [a["action_id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    drop(connection);
    let (answer, _) = t.sql(&dir, &json!({"basis":true,"action_id":a["action_id"]}));
    assert_eq!(
        rows(&answer)[0]["basis"],
        serde_json::from_str::<Value>(&stored).unwrap()
    );
    let (answer, _) = t.sql(&dir, &json!({"basis":false}));
    assert!(rows(&answer).iter().all(|r| r.get("basis").is_none()));
    // The refused outcome takes none of the applied rows' filters, before the open.
    let missing = t.0.join("absent");
    for (request, field) in [
        (
            json!({"outcome":"refused","object":a["edits"][0]["id"]}),
            "/object",
        ),
        (json!({"outcome":"refused","action_id":"x"}), "/action_id"),
        (json!({"outcome":"refused","basis":true}), "/basis"),
        (
            json!({"outcome":"refused","basis":true,"action_id":"x","object":a["edits"][0]["id"]}),
            "/object",
        ),
        (
            json!({"outcome":"refused","basis":true,"action_id":"x"}),
            "/action_id",
        ),
    ] {
        for at in [&dir, &missing] {
            let (answer, code) = t.sql(at, &request);
            assert_eq!(code, 2);
            refused(&answer, "invalid_request", field);
            assert_eq!(answer["rule"], "filters applied rows only");
        }
    }
    let (answer, code) = t.sql(&dir, &json!({"outcome":"refused","basis":false}));
    assert_eq!(code, 0, "{answer}");
    let (answer, _) = t.sql(&missing, &json!({"domain":"nope"}));
    assert_eq!(answer["code"], "store_not_found");
    let (answer, _) = t.sql(
        &dir,
        &json!({"outcome":"refused","continuation":"l1:a3:work"}),
    );
    refused(&answer, "invalid_continuation", "/continuation");
}

/// An SQL store of the `alpha` and `beta` fixtures with applied rows written
/// through `ont_sql`: `seqs` of each domain, `action_id` `<domain>-<seq>`.
fn tied(root: &Path, seqs: &[(&str, i64)]) -> PathBuf {
    let dir = root.join("tied");
    std::fs::create_dir(&dir).unwrap();
    let mut store = ont_sql::Store::open(&dir).unwrap();
    for name in ["sql-reads.schema.json", "sql-reads-beta.schema.json"] {
        store
            .install_schema(
                &std::fs::read(fixture(name)).unwrap(),
                &ont_sql::Install::default(),
            )
            .unwrap();
    }
    for (domain, last) in seqs {
        store
            .write(domain, |w| {
                for seq in 1..=*last {
                    let s = w.log_action(&action_row(&format!("{domain}-{seq}"), "note"))?;
                    assert_eq!(s, seq);
                }
                Ok(())
            })
            .unwrap();
    }
    dir
}
fn action_row(action_id: &str, action_type: &str) -> ont_sql::ActionRow {
    ont_sql::ActionRow {
        action_id: Some(action_id.into()),
        action_type: action_type.into(),
        actor: json!({"principal":"agent"}),
        submitted_at: 7,
        parameters: json!({}),
        basis: json!({"why":action_id}),
        edits: Vec::new(),
        outcome: "applied".into(),
        code: None,
        failed: None,
        request_id: None,
        elapsed_ms: None,
        functions: Vec::new(),
    }
}

#[test]
fn log_merges_files_by_seq_with_ties_by_domain() {
    // spec: specs/ont/read-sql.md#R19
    // spec: specs/ont/read-sql.md#R18
    let root = temp_root("tied");
    let dir = tied(&root, &[("alpha", 3), ("beta", 2)]);
    // A refused row of the file's action log is read by neither outcome.
    let mut store = ont_sql::Store::open(&dir).unwrap();
    store
        .write("alpha", |w| {
            let mut row = action_row("", "note");
            row.action_id = None;
            row.outcome = "refused".into();
            row.code = Some("invalid_parameter".into());
            w.log_action(&row).map(|_| ())
        })
        .unwrap();
    drop(store);
    let ids = |answer: &Value| -> Vec<String> {
        rows(answer)
            .iter()
            .map(|r| r["action_id"].as_str().unwrap().to_string())
            .collect()
    };
    let (all, code) = sql_log(&dir, &json!({}));
    assert_eq!(code, 0, "{all}");
    assert_eq!(
        ids(&all),
        ["alpha-3", "alpha-2", "beta-2", "alpha-1", "beta-1"]
    );
    let (refused_rows, _) = sql_log(&dir, &json!({"outcome":"refused"}));
    assert_eq!(rows(&refused_rows), Vec::<Value>::new());
    let mut continuation = Value::Null;
    let mut walk = Vec::new();
    loop {
        let (page, code) = sql_log(&dir, &json!({"limit":1,"continuation":continuation}));
        assert_eq!(code, 0, "{page}");
        walk.extend(ids(&page));
        continuation = page["result"]["continuation"].clone();
        if continuation.is_null() {
            break;
        }
        walk.push(continuation.as_str().unwrap().to_string());
    }
    assert_eq!(
        walk,
        [
            "alpha-3",
            "l1:a3",
            "alpha-2",
            "l1:a2:alpha",
            "beta-2",
            "l1:a2",
            "alpha-1",
            "l1:a1:alpha",
            "beta-1"
        ]
    );
    let (page, _) = sql_log(&dir, &json!({"limit":2}));
    assert_eq!(page["result"]["continuation"], "l1:a2:alpha");
    let (page, _) = sql_log(&dir, &json!({"continuation":"l1:a2:beta"}));
    assert_eq!(ids(&page), ["alpha-1", "beta-1"]);
    let (page, _) = sql_log(&dir, &json!({"continuation":"l1:a3:alpha"}));
    assert_eq!(ids(&page), ["alpha-2", "beta-2", "alpha-1", "beta-1"]);
    for token in [
        "l1:a2:",
        "l1:a:alpha",
        "l1:a2:Bad-Name",
        "l1:a2:alpha:x",
        "l1:r2:alpha",
    ] {
        let (answer, code) = sql_log(&dir, &json!({"continuation":token}));
        assert_eq!(code, 2, "{token}");
        refused(&answer, "invalid_continuation", "/continuation");
    }
    // The bound counts the rows the SQL selection returns.
    std::fs::create_dir(root.join("big")).unwrap();
    let dir = tied(&root.join("big"), &[("alpha", 10_002)]);
    let (page, _) = sql_log(&dir, &json!({"action_type":"none"}));
    assert_eq!(rows(&page), Vec::<Value>::new());
    assert_eq!(page["result"]["scan_limited"], true);
    assert_eq!(page["result"]["continuation"], "l1:a3");
    let (page, _) = sql_log(&dir, &json!({"action_type":"none","continuation":"l1:a3"}));
    assert_eq!(page["result"]["scan_limited"], false);
    assert_eq!(page["result"]["continuation"], Value::Null);
    let (page, _) = sql_log(&dir, &json!({"action_id":"alpha-1"}));
    assert_eq!(ids(&page), ["alpha-1"]);
    assert_eq!(page["result"]["scan_limited"], false);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn log_reads_refusals_from_the_sql_store_directory() {
    // spec: specs/ont/read-sql.md#R20
    // spec: specs/ont/read-sql.md#R2
    let root = temp_root("refusals");
    let dir = root.join("sql");
    std::fs::create_dir(&dir).unwrap();
    ont_sql::Store::open(&dir)
        .unwrap()
        .install_schema(
            &std::fs::read(fixture("sql-reads.schema.json")).unwrap(),
            &ont_sql::Install::default(),
        )
        .unwrap();
    let line = |action_type: &str| {
        format!(
            "{{\"action_type\":\"{action_type}\",\"actor\":{{\"principal\":\"agent\"}},\"code\":\"invalid_parameter\",\"domain\":\"alpha\",\"outcome\":\"refused\",\"submitted_at\":1000}}\n"
        )
    };
    std::fs::write(dir.join("refusals.jsonl"), line("first") + &line("second")).unwrap();
    // A present store beside other refusals: the SQL core never reads them.
    let present = root.join("present");
    std::fs::create_dir(&present).unwrap();
    std::fs::write(present.join("refusals.jsonl"), line("elsewhere")).unwrap();
    let ctx = ont::Context::new(present.join("store.sqlite"), NOW);
    let request = br#"{"outcome":"refused"}"#;
    match ont::cli::execute_sql(ont::cli::Op::Log, request, &ctx, &dir) {
        Ok(ont::Answer::Enveloped { result, .. }) => {
            let kinds: Vec<&str> = result["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["action_type"].as_str().unwrap())
                .collect();
            assert_eq!(kinds, ["second", "first"]);
        }
        other => panic!("{other:?}"),
    }
    let (answer, code) = sql_log(&dir, &json!({"outcome":"refused"}));
    assert_eq!(code, 0, "{answer}");
    assert_eq!(kinds(&answer), ["second", "first"]);
    // Without the file, no refused row.
    std::fs::remove_file(dir.join("refusals.jsonl")).unwrap();
    let (answer, _) = sql_log(&dir, &json!({"outcome":"refused"}));
    assert_eq!(rows(&answer), Vec::<Value>::new());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn aggregate_and_log_additions_are_refused_on_the_present_core() {
    // spec: specs/ont/read-sql.md#R23
    // spec: specs/ont/read-sql.md#R12
    // spec: specs/ont/read-sql.md#R1
    let p = Pair::new();
    p.one(
        "unit",
        "u1",
        "public",
        &[("owner", val(id("person", "pa"))), ("cost", val(json!(1)))],
    );
    let present = |request: Value| p.one_core(false, "aggregate", &request);
    for metrics in [
        json!(["count", {"sum":"cost"}]),
        json!([{"sum":"cost"}]),
        json!([{"avg":"cost"}]),
    ] {
        let (answer, code) = present(json!({"object_type":"unit","metrics":metrics}));
        assert_eq!(code, 2);
        refused(&answer, "unsupported_metric", "/metrics");
        assert_eq!(
            p.sql(&json!({"object_type":"unit","metrics":metrics}))["status"],
            "ok"
        );
    }
    let (answer, _) = present(count(json!([{"property":"at","bucket":"day"}])));
    refused(&answer, "invalid_request", "/group_by/0");
    let (answer, _) = present(count(json!(["owner"])));
    refused(&answer, "unsupported_group_property", "/group_by/0");
    assert_eq!(answer["property"], "owner");
    assert_eq!(groups(&p.sql(&count(json!(["owner"]))))[0]["count"], 1);
    // The log additions and the second token form.
    let t = Logs::new(&work());
    let tag = t.apply(json!({"action_type":"create_tag","parameters":{"label":"a"}}));
    for (request, code, field) in [
        (
            json!({"object":tag["edits"][0]["id"]}),
            "invalid_request",
            "/object",
        ),
        (json!({"action_id":"x"}), "invalid_request", "/action_id"),
        (json!({"domain":"work"}), "invalid_request", "/domain"),
        (json!({"basis":true}), "invalid_request", "/basis"),
        (
            json!({"continuation":"l1:a5:work"}),
            "invalid_continuation",
            "/continuation",
        ),
    ] {
        let (answer, exit) = t.present(NOW, &["log"], request.to_string().as_bytes());
        assert_eq!(exit, 2, "{request}");
        assert_eq!(answer["code"], code, "{answer}");
        if code == "invalid_request" {
            assert_eq!(
                answer["rule"], "field is not allowed in this object",
                "{answer}"
            );
        } else {
            assert_eq!(answer["field"], field);
        }
    }
    // The help lists --sql-store for aggregate and log.
    for command in ["aggregate", "log"] {
        let (help, code) = outcome(&[command.to_string(), "--help".to_string()], b"");
        assert_eq!(code, 0);
        assert_eq!(
            help["commands"][0]["options"],
            json!(["--sql-store"]),
            "{help}"
        );
    }
}
