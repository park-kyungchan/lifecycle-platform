//! The routing map (`specs/ap/routing.md`) against a fake host: `ap unit add` and `amend` with the policy's member
//! `routing` (the three refusals, the size, the row, the live bars, no check without the member), and the pass
//! `ap measure routing` over the merged units of a confirmed intent (the findings it opens, sees again, reopens and
//! closes). The fake `ont` keeps a store in memory (search, get, log, render and the actions the tests apply); the
//! policy file is written under a scratch directory. No test reads the host's store or policy file.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Reply, System};
use ap::measure;
use ap::unit::object::{Refusal, arguments, execute};
use ap::unit::routing::{self, bar_key};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static NEXT: AtomicU32 = AtomicU32::new(0);
const HAIKU: &str = "claude-haiku-5-5";
const SONNET: &str = "claude-sonnet-5-5";
const OPUS: &str = "claude-opus-5-5";

fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn reply(v: &Value) -> Answer {
    let bytes = v.to_string().into_bytes();
    Ok(Reply {
        success: v["status"] == "ok",
        exit: None,
        stdout: bytes.clone(),
        bytes,
    })
}
fn wrap(f: &Value) -> Value {
    (f.as_object().unwrap().iter())
        .map(|(n, v)| (n.clone(), json!({"kind": "value", "value": v})))
        .collect()
}

/// The routing map of the tests: three Claude tiers; `schema` needs the strongest, the rest the weakest to implement
/// a small unit and the middle one to verify; a bar of 0.4 over seven days and three merged units.
fn map() -> Value {
    json!({"order": [["claude", HAIKU], ["claude", SONNET], ["claude", OPUS]],
        "large_lines": 400,
        "map": {
            "default": {"small": {"implementer": ["claude", HAIKU], "verifier": ["claude", SONNET]},
                "large": {"implementer": ["claude", SONNET], "verifier": ["claude", SONNET]}},
            "schema": {"small": {"implementer": ["claude", OPUS], "verifier": ["claude", OPUS]},
                "large": {"implementer": ["claude", OPUS], "verifier": ["claude", OPUS]}}},
        "bar": {"rate": 0.4, "window_days": 7, "min_merged": 3}})
}

/// The fake host: the wall clock, a policy file in a scratch directory, and a store in memory.
struct Fake {
    dir: PathBuf,
    wall: u64,
    policy: Option<PathBuf>,
    objects: BTreeMap<(String, String), Value>,
    requests: BTreeMap<String, (Value, Value)>,
    log: Vec<Value>,
    calls: Vec<(Vec<String>, Value)>,
    /// The finding actions the store refuses, by key.
    refuse: Vec<String>,
    fail_search: bool,
    /// Searches answer as the engine pages: `limit` objects a page, after the key of `continuation`.
    paging: bool,
    /// The searches without a filter that fail as one call of `host` fails: of the kind, of the limit, by the cause.
    fail: Vec<(&'static str, u64, &'static str)>,
    /// The time bound of each call, in the order of `calls`.
    bounds: Vec<u64>,
}
/// The limits of a read from 1,000 halved down to 1.
const HALVED: [u64; 10] = [1000, 500, 250, 125, 62, 31, 15, 7, 3, 1];
impl Fake {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ap-routing-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = Self {
            dir,
            wall: ap::watch::epoch("2026-11-23T00:20:00Z").unwrap(),
            policy: None,
            objects: BTreeMap::new(),
            requests: BTreeMap::new(),
            log: vec![],
            calls: vec![],
            refuse: vec![],
            fail_search: false,
            paging: false,
            fail: vec![],
            bounds: vec![],
        };
        f.put(
            "intent",
            "gadget",
            json!({"status": "confirmed", "outcome": "o", "first_user": "u"}),
        );
        f
    }
    /// The policy file with the member `routing` set to `routing` (none for null), or the bytes `raw`.
    fn policy(&mut self, routing: Value) {
        let mut p = json!({"models": {"allowed": [HAIKU, SONNET, OPUS], "never": []},
            "accounts": {"claude": ["/scratch/a"]}});
        if !routing.is_null() {
            p["routing"] = routing;
        }
        self.raw_policy(p.to_string().as_bytes());
    }
    fn raw_policy(&mut self, bytes: &[u8]) {
        let path = self.dir.join("policy.json");
        std::fs::write(&path, bytes).unwrap();
        self.policy = Some(path);
    }
    fn put(&mut self, kind: &str, key: &str, fields: Value) {
        self.objects.insert((kind.into(), key.into()), fields);
    }
    fn obj(&self, kind: &str, key: &str) -> &Value {
        &self.objects[&(kind.to_owned(), key.to_owned())]
    }
    fn finding(&mut self, key: &str, state: &str) {
        self.put(
            "finding",
            key,
            json!({"detector": "ap-routing", "kind": "incident", "severity": "act", "state": state,
                "summary": "s", "first_seen_at": "2026-11-01T00:00:00Z", "last_seen_at": "2026-11-01T00:00:00Z"}),
        );
    }
    fn names(&self) -> Vec<String> {
        self.calls
            .iter()
            .map(|(a, b)| match a[0].as_str() {
                "action" => format!("apply {}", b["action_type"].as_str().unwrap()),
                "search" => format!("search {}", b["object_type"].as_str().unwrap()),
                "get" => format!("get {}", b["id"]["object_type"].as_str().unwrap()),
                other => other.to_owned(),
            })
            .collect()
    }
    fn applies(&self) -> Vec<(String, String, Value)> {
        self.calls
            .iter()
            .filter(|(a, _)| a[0] == "action")
            .map(|(_, b)| {
                (
                    b["action_type"].as_str().unwrap().to_owned(),
                    b["request_id"].as_str().unwrap().to_owned(),
                    b["parameters"].clone(),
                )
            })
            .collect()
    }
    fn ok(&self, result: Value) -> Answer {
        reply(
            &json!({"status": "ok", "now": self.wall, "schema": {"work": {"version": 25}}, "result": result}),
        )
    }
    fn search(&self, b: &Value) -> Answer {
        if self.fail_search {
            return reply(&json!({"status": "refused", "code": "store_unreadable"}));
        }
        let kind = b["object_type"].as_str().unwrap();
        let all = b["where"]["all"].as_array().cloned().unwrap_or_default();
        let after = b["continuation"].as_str();
        let mut found: Vec<(String, Value)> = self
            .objects
            .iter()
            .filter(|((k, key), f)| {
                k == kind
                    && after.is_none_or(|a| key.as_str() > a)
                    && all.iter().all(|c| match (c.get("eq"), c.get("in")) {
                        (Some(e), _) => f[e[0].as_str().unwrap()] == e[1],
                        (_, Some(i)) => i[1]
                            .as_array()
                            .unwrap()
                            .contains(&f[i[0].as_str().unwrap()]),
                        // The Claude quota read of `ap status --quota` (`specs/ap/status.md` R55).
                        _ if c.get("ge").is_some() => {
                            let g = &c["ge"];
                            f[g[0].as_str().unwrap()].as_str() >= g[1].as_str()
                        }
                        _ => panic!("filter {c}"),
                    })
            })
            .map(|((k, key), f)| {
                (
                    key.clone(),
                    json!({"id": oid(k, key), "head": {"fields": wrap(f)}}),
                )
            })
            .collect();
        let limit = b["limit"]
            .as_u64()
            .map_or(usize::MAX, |l| usize::try_from(l).unwrap());
        let mut continuation = Value::Null;
        if self.paging && found.len() > limit {
            found.truncate(limit);
            continuation = json!(found[limit - 1].0);
        }
        let objects: Vec<Value> = found.into_iter().map(|(_, o)| o).collect();
        self.ok(
            json!({"basis": {"qualified": true}, "objects": objects, "continuation": continuation}),
        )
    }
    fn get(&self, b: &Value) -> Answer {
        let id = &b["id"];
        let key = (
            id["object_type"].as_str().unwrap().to_owned(),
            id["native_key"].as_str().unwrap().to_owned(),
        );
        let Some(f) = self.objects.get(&key) else {
            return reply(&json!({"status": "refused", "code": "unavailable"}));
        };
        self.ok(json!({"objects": [{"id": id, "head": "r1", "observations": [{"revision": "r1", "fields": wrap(f)}]}]}))
    }
    fn apply(&mut self, b: &Value) -> Answer {
        let (action, rid, p) = (
            b["action_type"].as_str().unwrap().to_owned(),
            b["request_id"].as_str().unwrap().to_owned(),
            b["parameters"].clone(),
        );
        assert!(rid.len() <= 64, "{rid}");
        if let Some((before, edits)) = self.requests.get(&rid) {
            if *before != p {
                return reply(&json!({"status": "refused", "code": "request_id_reused"}));
            }
            let edits = edits.clone();
            return self.ok(json!({"outcome": "already_applied", "edits": edits}));
        }
        let now = ap::watch::utc(self.wall);
        let (kind, key) = match action.as_str() {
            "add_unit" | "amend_unit" => {
                assert_eq!(b["role"], "lead");
                let key = p["unit"]["native_key"].as_str().unwrap().to_owned();
                let mut set = p.clone();
                set.as_object_mut().unwrap().remove("unit");
                let unit = self
                    .objects
                    .entry(("unit".into(), key.clone()))
                    .or_insert_with(|| json!({"state": "draft", "added_at": now}));
                for (n, v) in set.as_object().unwrap() {
                    unit[n] = v.clone();
                }
                unit["amended_at"] = json!(now);
                ("unit", key)
            }
            "open_finding" | "see_finding_again" | "reopen_finding" | "close_finding" => {
                // The pass claims `measure` as the agent `ap-measure` (specs/ap/roles.md R3).
                assert_eq!(
                    (b["agent"].as_str(), b["role"].as_str()),
                    (Some("ap-measure"), Some("measure"))
                );
                let key = p["finding"]["native_key"].as_str().unwrap().to_owned();
                assert!(key.starts_with("routing-bar-"), "{key}");
                if self.refuse.contains(&key) {
                    return reply(&json!({"status": "refused", "code": "invalid_parameter"}));
                }
                let state = self
                    .objects
                    .get(&("finding".into(), key.clone()))
                    .map(|f| f["state"].clone());
                let live = state
                    .as_ref()
                    .is_some_and(|s| s == "open" || s == "planned");
                match action.as_str() {
                    "open_finding" => {
                        assert!(state.is_none(), "{key} exists");
                        let mut f = p.clone();
                        f.as_object_mut().unwrap().remove("finding");
                        f["state"] = json!("open");
                        f["first_seen_at"] = json!(now);
                        f["last_seen_at"] = json!(now);
                        self.put("finding", &key, f);
                    }
                    "see_finding_again" | "close_finding" if !live => {
                        let failed = json!({"status": "refused", "code": "submission_criteria", "failed": ["finding_not_live"]});
                        return reply(&failed);
                    }
                    "reopen_finding" if live => {
                        let failed = json!({"status": "refused", "code": "submission_criteria", "failed": ["finding_live"]});
                        return reply(&failed);
                    }
                    _ => {
                        let f = self
                            .objects
                            .get_mut(&("finding".into(), key.clone()))
                            .unwrap();
                        match action.as_str() {
                            "close_finding" => {
                                f["state"] = json!("closed");
                                f["reason"] = p["reason"].clone();
                            }
                            _ => {
                                f["state"] = json!("open");
                                f["evidence"] = p["evidence"].clone();
                                f["last_seen_at"] = json!(now);
                            }
                        }
                    }
                }
                ("finding", key)
            }
            other => panic!("action {other}"),
        };
        let edits = json!([{"change": "update", "id": oid(kind, &key), "revision": "r1"}]);
        self.requests.insert(rid, (p, edits.clone()));
        self.ok(json!({"outcome": "applied", "edits": edits}))
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl System for Fake {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        assert_eq!(program, "ont");
        let mut args = args.to_vec();
        if let Some(i) = args.iter().position(|a| a == "--store") {
            assert!(args[i + 1].starts_with("/scratch/"), "a scratch store only");
            args.truncate(i);
        }
        self.calls.push((args.clone(), input.clone()));
        self.bounds.push(ms);
        let failing = (self.fail.iter())
            .find(|(k, l, _)| {
                args[0] == "search"
                    && input.get("where").is_none()
                    && input["object_type"] == *k
                    && input["limit"] == *l
            })
            .map(|(_, _, cause)| *cause);
        match args[0].as_str() {
            "search" if failing.is_some() => Err(ap::host::Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: json!({"cause": failing, "ms": ms, "bound_ms": ms}),
            }),
            "search" => self.search(input),
            "get" => self.get(input),
            "action" => {
                assert_eq!(args[1], "apply");
                self.apply(input)
            }
            "log" => {
                let action = input["action_type"].clone();
                let rows: Vec<Value> = (self.log.iter())
                    .filter(|r| r["action_type"] == action)
                    .cloned()
                    .collect();
                self.ok(json!({"rows": rows, "withheld": 0, "continuation": null}))
            }
            "render" => {
                let unit = input["args"]["unit"].as_str().unwrap_or_default();
                let kind = match input["view"].as_str() {
                    Some("reviews_of_unit") => "review",
                    _ => "run",
                };
                let keys: Vec<&String> = (self.objects.iter())
                    .filter(|((k, _), f)| k == kind && f["unit"]["native_key"] == unit)
                    .map(|((_, key), _)| key)
                    .collect();
                let table: String = keys.iter().map(|k| format!("| {k} |\n")).collect();
                reply(
                    &json!({"status": "ok", "now": self.wall, "truncated": false, "markdown": format!("| Key |\n| --- |\n{table}"), "rows": keys.len()}),
                )
            }
            other => panic!("ont {other}"),
        }
    }
    fn environment(&self) -> Vec<(String, String)> {
        vec![("HOME".into(), "/scratch/home".into())]
    }
    fn wall(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.wall)
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
}

fn op(f: &mut Fake, words: &[&str], r: Value) -> Result<Value, Box<Refusal>> {
    let mut argv: Vec<OsString> = words.iter().map(OsString::from).collect();
    argv.extend(["--store", "/scratch/store.sqlite"].map(OsString::from));
    let call = arguments(&argv).unwrap();
    execute(f, &call, &r).map(|out| serde_json::from_str(&out).unwrap())
}
fn tier(model: &str) -> Value {
    json!({"runtime": "claude", "model": model, "effort": "high"})
}
/// The request of `add` of a unit of `kind` (none for null) with the two tiers' models.
fn unit(key: &str, kind: &str, implementer: &str, verifier: &str) -> Value {
    let mut r = json!({"request_id": format!("a-{key}"), "agent": "lead", "session": "s-lead",
        "unit": key, "lane": "objective", "class": "plain", "intent": "gadget",
        "objective": "The gadget list holds every gadget once.", "use": "The Lead lists the gadgets.",
        "acceptance": [{"check": "test -f list.txt", "kind": "fails_on_base"}],
        "write_set": ["src/list/**"], "implementer": tier(implementer), "verifier": tier(verifier)});
    if !kind.is_empty() {
        r["kind"] = json!(kind);
    }
    if kind == "schema" {
        r["class"] = json!("contract");
    }
    r
}
fn refusal(e: &Refusal) -> (String, String, Value) {
    (e.code.clone(), e.field.clone(), e.detail.clone())
}
fn pair(model: &str) -> Value {
    json!(["claude", model])
}

// spec: specs/ap/routing.md#R1
// spec: specs/ap/routing.md#R5
#[test]
fn cross_family_refuses_a_verifier_on_its_implementers_runtime() {
    let mut f = Fake::new();
    let mut routing = map();
    routing["order"]
        .as_array_mut()
        .unwrap()
        .push(json!(["agy", "gemini-4-neon-high"]));
    // Without the member a same-runtime pair passes (absent is false).
    f.policy(routing.clone());
    let a = op(&mut f, &["add"], unit("u-same-off", "schema", OPUS, OPUS)).unwrap();
    assert_eq!(a["state"], "draft");
    routing["cross_family"] = json!(true);
    f.policy(routing.clone());
    let e = op(&mut f, &["add"], unit("u-same", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "verifier_same_family".into(),
            "verifier".into(),
            json!({"implementer": "claude"})
        )
    );
    // Another family at or above the row passes.
    let mut other = unit("u-other", "schema", OPUS, OPUS);
    other["verifier"] = json!({"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"});
    let a = op(&mut f, &["add"], other).unwrap();
    assert_eq!(a["state"], "draft");
    // The family test runs right after the effort test, before the map's tests and on a unit without a kind.
    let e = op(&mut f, &["add"], unit("u-low", "schema", HAIKU, HAIKU)).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    let e = op(&mut f, &["add"], unit("u-kindless", "", OPUS, OPUS)).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    // The dispatch pass waits on it by name (R8).
    let parsed = ap::unit::routing::routing(&json!({"routing": routing.clone()}))
        .unwrap()
        .unwrap();
    let refused =
        ap::unit::routing::family(&parsed, &unit("u-wait", "", OPUS, OPUS), |_| false).unwrap_err();
    assert_eq!(
        ap::unit::routing::wait_text(&refused),
        "verifier same family"
    );
    // The member is a boolean.
    routing["cross_family"] = json!("yes");
    f.policy(routing);
    let e = op(&mut f, &["add"], unit("u-bad", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(e.code, "policy_invalid");
}

// spec: specs/ap/routing.md#R5
// spec: specs/ap/policy.md#R22
#[test]
fn the_family_test_always_refuses_same_runtime_or_same_family_under_cross_family() {
    let mut routing = map();
    routing["cross_family"] = json!(true);
    let parsed = routing::routing(&json!({ "routing": routing }))
        .unwrap()
        .unwrap();
    // A same-runtime unit is always refused under cross_family==true; the admission callback is never invoked.
    let same = unit("u-same", "", OPUS, OPUS);
    let e = routing::family(&parsed, &same, |_| {
        panic!("same-family admission override must not be invoked under cross_family==true")
    })
    .unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), e.detail),
        (
            "verifier_same_family",
            "verifier",
            json!({"implementer": "claude"})
        )
    );
    // Different runtimes with the same model family (e.g. agy/claude-opus-5-5-high vs claude/opus) are refused.
    let mut cross_rt_same_fam = unit("u-same-fam", "", "claude-opus-5-5-high", OPUS);
    cross_rt_same_fam["implementer"]["runtime"] = json!("agy");
    let e = routing::family(&parsed, &cross_rt_same_fam, |_| false).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    // Same multi-family runtime (`agy`) with distinct known families (`google` vs `anthropic`) passes,
    // while same runtime with same family (`google` vs `google`) is refused.
    let mut agy_cross_fam = unit(
        "u-agy-cross-fam",
        "",
        "gemini-helium-high",
        "claude-opus-5-5-high",
    );
    agy_cross_fam["implementer"]["runtime"] = json!("agy");
    agy_cross_fam["verifier"]["runtime"] = json!("agy");
    routing::family(&parsed, &agy_cross_fam, |_| {
        panic!("distinct families must not ask same-family admission")
    })
    .unwrap();
    let mut agy_same_fam = unit(
        "u-agy-same-fam",
        "",
        "gemini-helium-high",
        "gemini-4-neon-high",
    );
    agy_same_fam["implementer"]["runtime"] = json!("agy");
    agy_same_fam["verifier"]["runtime"] = json!("agy");
    let e = routing::family(&parsed, &agy_same_fam, |_| false).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    // A non-google model on runtime `agy` is never admitted as an `implementer` under `cross_family`,
    // even against a distinct verifier runtime/family (preserving pure-google `agy` author history).
    let mut agy_non_google_imp = unit(
        "u-agy-non-google-imp",
        "",
        "claude-opus-5-5-high",
        "gemini-4-neon-high",
    );
    agy_non_google_imp["implementer"]["runtime"] = json!("agy");
    agy_non_google_imp["verifier"]["runtime"] = json!("agy");
    let e = routing::family(&parsed, &agy_non_google_imp, |_| false).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    // Even when a unit omits a `verifier` tier altogether, a non-google `agy` implementer is refused.
    let mut agy_non_google_no_verifier = agy_non_google_imp.clone();
    agy_non_google_no_verifier
        .as_object_mut()
        .unwrap()
        .remove("verifier");
    let e = routing::family(&parsed, &agy_non_google_no_verifier, |_| false).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    // A unit of two runtimes and distinct families passes.
    let mut other = unit("u-other", "", OPUS, OPUS);
    other["verifier"] = json!({"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"});
    routing::family(&parsed, &other, |_| {
        panic!("asked for a unit of two runtimes")
    })
    .unwrap();
    // A model without a family on the same runtime is refused.
    let unnamed = unit("u-unnamed", "", "invented-model", "invented-model");
    let e = routing::family(&parsed, &unnamed, |_| panic!("asked without a family")).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    // Without cross_family nothing is refused or asked.
    let parsed = routing::routing(&json!({ "routing": map() }))
        .unwrap()
        .unwrap();
    routing::family(&parsed, &same, |_| panic!("asked without cross_family")).unwrap();
}

/// A policy of the tests with `cross_family` true and, when `quota` is set, a `quota_routing` whose candidates are
/// Claude's own (account `/scratch/a`) and one of another family (account `/scratch/o`, read as Claude's).
fn admission_policy(f: &mut Fake, quota: bool) {
    let mut routing = map();
    routing["cross_family"] = json!(true);
    let mut p = json!({"models": {"allowed": [HAIKU, SONNET, OPUS, "gpt-6.2-sol"], "never": []},
        "accounts": {"claude": ["/scratch/a"], "claude/gpt-6.2-sol": ["/scratch/o"]},
        "routing": routing});
    if quota {
        p["quota_routing"] = json!({"min_remaining_percent": 15, "tiers": {"large": [
            {"runtime": "claude", "model": OPUS, "effort": "high"},
            {"runtime": "claude", "model": "gpt-6.2-sol", "effort": "high"}]}});
    }
    f.raw_policy(p.to_string().as_bytes());
}
/// A Claude stage record of account `account` that observed `used` of its five-hour window.
fn observed(f: &mut Fake, account: &str, used: f64) {
    let at = "2026-11-23T00:10:00Z";
    f.put(
        "run",
        &format!("quota-{account}"),
        json!({"runtime": "claude", "account": account, "started_at": at, "ended_at": at,
            "limit": json!({"window": "five_hour", "utilization": used}).to_string()}),
    );
}

// spec: specs/ap/routing.md#R5
// spec: specs/ap/policy.md#R22
#[test]
fn add_refuses_same_runtime_verifier_even_when_every_other_family_is_short() {
    let quota_reads = |f: &Fake| f.names().iter().filter(|n| *n == "search run").count();
    // Without quota_routing: refused, and no quota snapshot is taken.
    let mut f = Fake::new();
    admission_policy(&mut f, false);
    let e = op(&mut f, &["add"], unit("u-none", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    assert_eq!(quota_reads(&f), 0, "{:?}", f.names());
    // The other family unmeasured: refused, no quota snapshot taken.
    let mut f = Fake::new();
    admission_policy(&mut f, true);
    let e = op(&mut f, &["add"], unit("u-unmeasured", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    assert_eq!(quota_reads(&f), 0, "{:?}", f.names());
    // The other family at 50 per cent: refused.
    let mut f = Fake::new();
    admission_policy(&mut f, true);
    observed(&mut f, "o", 0.5);
    let e = op(&mut f, &["add"], unit("u-enough", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    // The other family at 5 per cent, under the minimum of 15: STILL refused fail-closed (no others_short override).
    let mut f = Fake::new();
    admission_policy(&mut f, true);
    observed(&mut f, "o", 0.95);
    let e = op(&mut f, &["add"], unit("u-short", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(e.code, "verifier_same_family");
    assert_eq!(quota_reads(&f), 0, "{:?}", f.names());
    assert!(!routing::admitted(
        &mut f,
        &json!({"routing": {"cross_family": true}}),
        None,
        "anthropic"
    ));
}

// spec: specs/ap/routing.md#R3
// spec: specs/ap/routing.md#R5
// spec: specs/ap/routing.md#R14
#[test]
fn add_tier_below_map_names_the_rows_lowest_tier_by_kind_and_size() {
    let mut f = Fake::new();
    f.policy(map());
    // The real run of the page: a unit of kind schema with a sonnet implementer.
    let e = op(&mut f, &["add"], unit("u-schema", "schema", SONNET, OPUS)).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_below_map".into(),
            "implementer".into(),
            json!({"lowest": pair(OPUS)})
        )
    );
    // Nothing applied, one search of findings and no function: the check costs one search.
    assert_eq!(f.names(), ["search finding"]);
    assert_eq!(
        f.calls[0].1["where"]["all"],
        json!([{"eq": ["detector", "ap-routing"]}])
    );
    // The verifier's tier, by the row `default` of a kind the map does not name.
    let e = op(&mut f, &["add"], unit("u-rust", "rust", HAIKU, HAIKU)).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_below_map".into(),
            "verifier".into(),
            json!({"lowest": pair(SONNET)})
        )
    );
    // Both fail: the implementer's is reported.
    let e = op(&mut f, &["add"], unit("u-both", "schema", HAIKU, HAIKU)).unwrap_err();
    assert_eq!(
        (e.field.as_str(), &e.detail),
        ("implementer", &json!({"lowest": pair(OPUS)}))
    );
    // The size: large from `large_lines` on.
    let mut large = unit("u-large", "rust", HAIKU, SONNET);
    large["estimate_lines"] = json!(400);
    let e = op(&mut f, &["add"], large.clone()).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_below_map".into(),
            "implementer".into(),
            json!({"lowest": pair(SONNET)})
        )
    );
    large["estimate_lines"] = json!(399);
    let a = op(&mut f, &["add"], large).unwrap();
    assert_eq!(a["state"], "draft");
    // At or above the row passes.
    let a = op(&mut f, &["add"], unit("u-ok", "schema", OPUS, OPUS)).unwrap();
    assert_eq!(a["outcome"], "applied");
    assert!(
        !f.names().iter().any(|n| n == "log" || n == "render"),
        "no function is called"
    );
}

// spec: specs/ap/routing.md#R1
// spec: specs/ap/routing.md#R5
#[test]
fn add_tier_not_in_order_names_the_order() {
    let mut f = Fake::new();
    f.policy(map());
    let order = json!({"order": [pair(HAIKU), pair(SONNET), pair(OPUS)]});
    let mut r = unit("u-codex", "rust", HAIKU, SONNET);
    r["implementer"] = json!({"runtime": "codex", "model": OPUS, "effort": "high"});
    let e = op(&mut f, &["add"], r).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_not_in_order".into(),
            "implementer".into(),
            order.clone()
        )
    );
    let e = op(
        &mut f,
        &["add"],
        unit("u-other", "rust", HAIKU, "claude-other"),
    )
    .unwrap_err();
    assert_eq!(
        refusal(&e),
        ("tier_not_in_order".into(), "verifier".into(), order)
    );
    assert!(f.applies().is_empty());
}

// spec: specs/ap/routing.md#R4
// spec: specs/ap/routing.md#R5
// spec: specs/ap/routing.md#R6
#[test]
fn add_tier_over_bar_names_the_finding_and_the_lowest_tier_without_a_bar() {
    let mut f = Fake::new();
    f.policy(map());
    f.finding(&bar_key("claude", SONNET, "rust"), "open");
    let e = op(&mut f, &["add"], unit("u1", "rust", SONNET, SONNET)).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_over_bar".into(),
            "implementer".into(),
            json!({"finding": "routing-bar-claude-claude-sonnet-5-5-rust", "lowest": pair(HAIKU)})
        )
    );
    // The bar holds the implementer only, and only on its kind.
    op(&mut f, &["add"], unit("u2", "rust", HAIKU, SONNET)).unwrap();
    op(&mut f, &["add"], unit("u3", "script", SONNET, SONNET)).unwrap();
    // A planned finding is a bar too; the lowest is the first pair from the row's on without one.
    f.finding(&bar_key("claude", HAIKU, "rust"), "planned");
    let e = op(&mut f, &["add"], unit("u4", "rust", HAIKU, SONNET)).unwrap_err();
    assert_eq!(
        e.detail,
        json!({"finding": "routing-bar-claude-claude-haiku-5-5-rust", "lowest": pair(OPUS)})
    );
    f.finding(&bar_key("claude", OPUS, "rust"), "open");
    let e = op(&mut f, &["add"], unit("u5", "rust", OPUS, SONNET)).unwrap_err();
    assert_eq!(e.detail["lowest"], Value::Null);
    // A closed or dismissed finding is no bar (the Lead lifted it), and neither is a finding of another detector.
    f.finding(&bar_key("claude", OPUS, "rust"), "dismissed");
    op(&mut f, &["add"], unit("u6", "rust", OPUS, SONNET)).unwrap();
    f.finding(&bar_key("claude", OPUS, "rust"), "closed");
    op(&mut f, &["add"], unit("u7", "rust", OPUS, SONNET)).unwrap();
    f.finding(&bar_key("claude", OPUS, "rust"), "open");
    f.objects
        .get_mut(&("finding".into(), bar_key("claude", OPUS, "rust")))
        .unwrap()["detector"] = json!("watch:x");
    op(&mut f, &["add"], unit("u8", "rust", OPUS, SONNET)).unwrap();
    // A search that fails refuses the op, nothing applied.
    f.fail_search = true;
    let before = f.applies().len();
    let e = op(&mut f, &["add"], unit("u9", "rust", OPUS, SONNET)).unwrap_err();
    assert_eq!(e.code, "store_unreadable");
    assert_eq!(f.applies().len(), before);
}

// spec: specs/ap/routing.md#R3
#[test]
fn amend_tests_the_unit_as_the_amendment_leaves_it() {
    let mut f = Fake::new();
    // Added before the map existed.
    f.policy(Value::Null);
    op(&mut f, &["add"], unit("u-old", "schema", SONNET, SONNET)).unwrap();
    f.policy(map());
    let notes = json!({"request_id": "m1", "agent": "lead", "session": "s-lead", "unit": "u-old", "notes": "More."});
    let e = op(&mut f, &["amend"], notes).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_below_map".into(),
            "implementer".into(),
            json!({"lowest": pair(OPUS)})
        )
    );
    let tiers = json!({"request_id": "m2", "agent": "lead", "session": "s-lead", "unit": "u-old",
        "implementer": tier(OPUS), "verifier": tier(OPUS)});
    let a = op(&mut f, &["amend"], tiers).unwrap();
    assert_eq!(a["outcome"], "applied");
    assert_eq!(f.obj("unit", "u-old")["implementer"]["model"], OPUS);
    // The kind the amendment sets is the one tested.
    let kind = json!({"request_id": "m3", "agent": "lead", "session": "s-lead", "unit": "u-old",
        "kind": "rust", "implementer": tier(HAIKU), "verifier": tier(SONNET)});
    op(&mut f, &["amend"], kind).unwrap();
}

// spec: specs/ap/routing.md#R3
// spec: specs/ap/routing.md#R14
#[test]
fn without_the_routing_member_nothing_is_refused_or_searched() {
    let mut f = Fake::new();
    // No policy file at all.
    op(&mut f, &["add"], unit("u1", "schema", HAIKU, HAIKU)).unwrap();
    // A file without the member.
    f.policy(Value::Null);
    op(&mut f, &["add"], unit("u2", "schema", HAIKU, HAIKU)).unwrap();
    assert!(
        !f.names().iter().any(|n| n.starts_with("search")),
        "{:?}",
        f.names()
    );
    // With the member, a unit without a kind is not checked and searches nothing.
    f.policy(map());
    op(&mut f, &["add"], unit("u3", "", HAIKU, HAIKU)).unwrap();
    assert!(
        !f.names().iter().any(|n| n.starts_with("search")),
        "{:?}",
        f.names()
    );
    // A policy file that cannot be read as one object is refused before the apply.
    f.raw_policy(b"{not json");
    let e = op(&mut f, &["add"], unit("u4", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("policy_invalid", "policy")
    );
    // A member of another form too.
    f.policy(json!({"order": []}));
    let e = op(&mut f, &["add"], unit("u5", "schema", OPUS, OPUS)).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("policy_invalid", "policy")
    );
    assert!(f.obj("unit", "u3").is_object());
    assert!(!f.objects.contains_key(&("unit".into(), "u4".into())));
}

// spec: specs/ap/routing.md#R5
// spec: specs/ap/routing.md#R8
#[test]
fn judge_and_the_wait_texts_of_the_dispatch_pass() {
    let r = routing::routing(&json!({"routing": map()}))
        .unwrap()
        .unwrap();
    let live = [bar_key("claude", HAIKU, "rust")].into_iter().collect();
    let u = |kind: &str, i: &str, v: &str| json!({"kind": kind, "implementer": tier(i), "verifier": tier(v)});
    let text = |u: Value| {
        routing::judge(&r, &live, &u)
            .err()
            .map(|e| routing::wait_text(&e))
    };
    assert_eq!(
        text(u("rust", HAIKU, SONNET)),
        Some("tier over bar: routing-bar-claude-claude-haiku-5-5-rust".into())
    );
    assert_eq!(
        text(u("schema", SONNET, OPUS)),
        Some("tier below map".into())
    );
    assert_eq!(
        text(u("rust", "other", SONNET)),
        Some("tier not in order".into())
    );
    assert_eq!(text(u("rust", SONNET, SONNET)), None);
    // Without a kind or a tier, nothing is tested.
    assert_eq!(
        text(json!({"implementer": tier("other"), "verifier": tier("other")})),
        None
    );
    assert_eq!(
        text(json!({"kind": "rust", "implementer": tier("other")})),
        None
    );
    assert!(routing::routing(&json!({})).unwrap().is_none());
}

// spec: specs/ap/routing.md#R1
// spec: specs/ap/routing.md#R3
// spec: specs/ap/routing.md#R5
// spec: specs/ap/routing.md#R8
#[test]
fn r5_an_implementer_effort_outside_the_list_is_refused() {
    let mut efforts = map();
    efforts["implementer_efforts"] = json!(["low", "medium", "high"]);
    let allowed = json!({"allowed": ["low", "medium", "high"]});
    let at = |mut u: Value, field: &str, effort: &str| {
        u[field]["effort"] = json!(effort);
        u
    };
    let refused = || {
        (
            "effort_not_allowed".to_owned(),
            "implementer".to_owned(),
            allowed.clone(),
        )
    };
    let mut f = Fake::new();
    f.policy(efforts.clone());
    // An add whose implementer effort is xhigh: refused, nothing applied.
    let e = op(
        &mut f,
        &["add"],
        at(unit("u1", "rust", HAIKU, SONNET), "implementer", "xhigh"),
    )
    .unwrap_err();
    assert_eq!(refusal(&e), refused());
    assert!(!f.objects.contains_key(&("unit".into(), "u1".into())));
    // A unit without a kind at xhigh likewise, without a search.
    f.calls.clear();
    let e = op(
        &mut f,
        &["add"],
        at(unit("u2", "", HAIKU, SONNET), "implementer", "xhigh"),
    )
    .unwrap_err();
    assert_eq!(refusal(&e), refused());
    assert!(!f.objects.contains_key(&("unit".into(), "u2".into())));
    assert!(
        !f.names().iter().any(|n| n.starts_with("search")),
        "{:?}",
        f.names()
    );
    // High passes; a verifier at xhigh is not tested.
    op(&mut f, &["add"], unit("u3", "rust", HAIKU, SONNET)).unwrap();
    op(
        &mut f,
        &["add"],
        at(unit("u4", "rust", HAIKU, SONNET), "verifier", "xhigh"),
    )
    .unwrap();
    assert!(f.obj("unit", "u4").is_object());
    // An amend to max is refused, and the unit keeps its tier.
    let amend = json!({"request_id": "m1", "agent": "lead", "session": "s-lead", "unit": "u3",
        "implementer": {"runtime": "claude", "model": HAIKU, "effort": "max"}});
    let e = op(&mut f, &["amend"], amend).unwrap_err();
    assert_eq!(refusal(&e), refused());
    assert_eq!(f.obj("unit", "u3")["implementer"]["effort"], "high");
    // Below the map at xhigh: the effort first; below the map at high: tier_below_map.
    let e = op(
        &mut f,
        &["add"],
        at(unit("u5", "schema", SONNET, OPUS), "implementer", "xhigh"),
    )
    .unwrap_err();
    assert_eq!(refusal(&e), refused());
    let e = op(&mut f, &["add"], unit("u6", "schema", SONNET, OPUS)).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_below_map".into(),
            "implementer".into(),
            json!({"lowest": pair(OPUS)})
        )
    );
    // Without the member, xhigh passes.
    f.policy(map());
    op(
        &mut f,
        &["add"],
        at(unit("u7", "rust", HAIKU, SONNET), "implementer", "xhigh"),
    )
    .unwrap();
    // judge over an order with agy tiers: the effort in the model name is tested too.
    let mut agy = efforts.clone();
    agy["order"] = json!([
        ["claude", HAIKU],
        ["agy", "g-4-high"],
        ["agy", "g-4-xhigh"],
        ["claude", SONNET],
        ["claude", OPUS]
    ]);
    let r = routing::routing(&json!({"routing": agy})).unwrap().unwrap();
    let live = std::collections::BTreeSet::new();
    let agy_unit = |model: &str| {
        json!({"kind": "rust", "implementer": {"runtime": "agy", "model": model, "effort": "high"},
            "verifier": tier(SONNET)})
    };
    assert!(routing::judge(&r, &live, &agy_unit("g-4-high")).is_ok());
    let e = routing::judge(&r, &live, &agy_unit("g-4-xhigh")).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail),
        ("effort_not_allowed", "implementer", &allowed)
    );
    assert_eq!(routing::wait_text(&e), "effort not allowed");
}

/// The map of R15: the three Claude tiers with agy gemini-4-neon-medium and gemini-4-neon-high among them, and the
/// floors of a Claude-authored unit.
fn claude_floors() -> Value {
    let mut r = map();
    r["order"] = json!([
        ["claude", HAIKU],
        ["claude", SONNET],
        ["agy", "gemini-4-neon-medium"],
        ["claude", OPUS],
        ["agy", "gemini-4-neon-high"]
    ]);
    r["claude_verifiers"] = json!({"guarded": ["agy", "gemini-4-neon-high", "high"],
        "large": ["agy", "gemini-4-neon-high", "high"],
        "small": ["agy", "gemini-4-neon-medium", "medium"]});
    r
}

// spec: specs/ap/routing.md#R1
// spec: specs/ap/routing.md#R3
// spec: specs/ap/routing.md#R5
// spec: specs/ap/routing.md#R8
// spec: specs/ap/routing.md#R15
#[test]
fn r15_a_claude_authored_units_verifier_meets_the_floor_of_its_size_or_guarding() {
    let neon =
        |model: &str, effort: &str| json!({"runtime": "agy", "model": model, "effort": effort});
    let medium = || neon("gemini-4-neon-medium", "medium");
    let high = || neon("gemini-4-neon-high", "high");
    let mut f = Fake::new();
    f.policy(claude_floors());
    // A small, unguarded Claude-authored unit: the row's claude verifier is under the floor, which names its pair.
    let e = op(&mut f, &["add"], unit("u-small", "rust", HAIKU, SONNET)).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_below_map".into(),
            "verifier".into(),
            json!({"lowest": ["agy", "gemini-4-neon-medium"]})
        )
    );
    assert!(!f.objects.contains_key(&("unit".into(), "u-small".into())));
    // On agy gemini-4-neon-medium at effort medium it passes: the floor replaces the row's verifier tier.
    let mut ok = unit("u-small", "rust", HAIKU, SONNET);
    ok["verifier"] = medium();
    ok["implementer"]["effort"] = json!("medium");
    assert_eq!(op(&mut f, &["add"], ok).unwrap()["state"], "draft");
    // The effort of either tier under the floor's: effort_below_floor, the implementer's first.
    let mut low = unit("u-low", "rust", HAIKU, SONNET);
    low["verifier"] = neon("gemini-4-neon-medium", "low");
    let e = op(&mut f, &["add"], low.clone()).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "effort_below_floor".into(),
            "verifier".into(),
            json!({"lowest": "medium"})
        )
    );
    low["implementer"]["effort"] = json!("low");
    let e = op(&mut f, &["add"], low).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "effort_below_floor".into(),
            "implementer".into(),
            json!({"lowest": "medium"})
        )
    );
    // A large one: agy gemini-4-neon-high at effort high.
    let mut large = unit("u-large", "rust", SONNET, SONNET);
    large["estimate_lines"] = json!(400);
    large["verifier"] = medium();
    let e = op(&mut f, &["add"], large.clone()).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "tier_below_map".into(),
            "verifier".into(),
            json!({"lowest": ["agy", "gemini-4-neon-high"]})
        )
    );
    large["verifier"] = neon("gemini-4-neon-high", "medium");
    let e = op(&mut f, &["add"], large.clone()).unwrap_err();
    assert_eq!(
        refusal(&e),
        (
            "effort_below_floor".into(),
            "verifier".into(),
            json!({"lowest": "high"})
        )
    );
    large["verifier"] = high();
    op(&mut f, &["add"], large).unwrap();

    // judge, as the dispatch pass runs it, over the floors with the policy's guarded patterns.
    let mut policy = json!({"routing": claude_floors(),
        "units": {"approval": {"contract": "verifier", "guarded": ["src/door.rs"], "sample": 5}}});
    let r = routing::routing(&policy).unwrap().unwrap();
    let live = std::collections::BTreeSet::new();
    let small = |write_set: Value, kind: &str, verifier: Value| json!({"kind": kind, "write_set": write_set, "implementer": tier(OPUS), "verifier": verifier});
    let judged = |u: &Value| {
        routing::judge(&r, &live, u)
            .err()
            .map(|e| (e.code, e.detail))
    };
    let below_high = Some((
        "tier_below_map",
        json!({"lowest": ["agy", "gemini-4-neon-high"]}),
    ));
    // Small and unguarded: medium passes.
    assert_eq!(
        judged(&small(json!(["src/list/**"]), "rust", medium())),
        None
    );
    // Guarded by a pattern of `units.approval.guarded`, by the engine, the schema or the deployment, by the kind
    // schema: the floor of a guarded unit, however small.
    for (set, kind) in [
        (json!(["src/door.rs"]), "rust"),
        (json!(["src/**"]), "rust"),
        (json!(["engine/src/lib.rs"]), "rust"),
        (json!(["ontology/**"]), "rust"),
        (json!(["deploy/ap.service"]), "config"),
        (json!(["src/list/**"]), "schema"),
    ] {
        let u = small(set.clone(), kind, medium());
        assert_eq!(judged(&u), below_high.clone(), "{set} {kind}");
        let u = small(set.clone(), kind, high());
        assert_eq!(judged(&u), None, "{set} {kind}");
    }
    let e = routing::judge(
        &r,
        &live,
        &small(
            json!(["engine/**"]),
            "rust",
            neon("gemini-4-neon-high", "low"),
        ),
    )
    .unwrap_err();
    assert_eq!(routing::wait_text(&e), "effort below floor");
    // An implementer on another runtime meets the row alone: no floor, no effort tested.
    let agy = json!({"kind": "rust", "write_set": ["engine/**"],
        "implementer": {"runtime": "agy", "model": "gemini-4-neon-medium", "effort": "low"},
        "verifier": tier(SONNET)});
    assert_eq!(judged(&agy), None);
    // Without the member, a Claude-authored unit meets the row as before.
    policy["routing"]
        .as_object_mut()
        .unwrap()
        .remove("claude_verifiers");
    let r = routing::routing(&policy).unwrap().unwrap();
    assert!(r.claude_verifiers.is_none());
    let u = small(json!(["engine/**"]), "rust", tier(SONNET));
    assert!(routing::judge(&r, &live, &u).is_ok());
}

// ---- The pass `ap measure routing` ----

/// The merged units of the window: `(key, kind, implementer model, stopped, repaired)`.
type Merged = (&'static str, &'static str, &'static str, bool, bool);
fn merged(f: &mut Fake, intent: &str, rows: &[Merged]) {
    for (u, kind, model, stopped, repaired) in rows {
        f.put(
            "unit",
            u,
            json!({"state": "merged", "intent": oid("intent", intent), "class": "plain", "kind": kind}),
        );
        f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T08:00:00Z", "parameters": {"unit": oid("unit", u)}}));
        f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T09:00:00Z", "parameters": {"unit": oid("unit", u)}}));
        if *stopped {
            f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T08:30:00Z", "parameters": {"unit": oid("unit", u), "cause": "ci_failed"}}));
        }
        f.put("review", &format!("{u}-k"), json!({"unit": oid("unit", u), "kind": "packet", "status": "closed", "verdict": "accept", "closed_at": "2026-11-17T08:40:00Z"}));
        let run = |role: &str, model: &str| json!({"role": role, "runtime": "claude", "model": model, "status": "closed", "started_at": "2026-11-17T08:00:00Z", "unit": oid("unit", u), "days": [{"day": "2026-11-17", "messages": 3}]});
        f.put("run", &format!("{u}-impl"), run("implementer", model));
        if *repaired {
            f.put("run", &format!("{u}-fix"), run("fixer", OPUS));
        }
    }
}
fn bar_store(f: &mut Fake) {
    f.policy(map());
    merged(
        f,
        "gadget",
        &[
            // haiku on schema: 2 of 3, above the bar, no finding yet: opened.
            ("h1", "schema", HAIKU, true, false),
            ("h2", "schema", HAIKU, false, true),
            ("h3", "schema", HAIKU, false, false),
            // sonnet on rust: 1 of 4, under the bar, its finding open: closed.
            ("s1", "rust", SONNET, false, false),
            ("s2", "rust", SONNET, false, false),
            ("s3", "rust", SONNET, false, false),
            ("s4", "rust", SONNET, true, true),
            // opus on script: 2 of 3, its finding closed: reopened.
            ("o1", "script", OPUS, true, false),
            ("o2", "script", OPUS, true, false),
            ("o3", "script", OPUS, false, false),
            // opus on typescript: 3 of 3, its finding open: seen again.
            ("t1", "typescript", OPUS, true, false),
            ("t2", "typescript", OPUS, true, false),
            ("t3", "typescript", OPUS, true, false),
            // haiku on config: 3 of 3, its finding dismissed: nothing.
            ("c1", "config", HAIKU, true, false),
            ("c2", "config", HAIKU, true, false),
            ("c3", "config", HAIKU, true, false),
        ],
    );
    // A confirmed intent of its own: its sums add to the first's (sonnet on removal, 2 + 1 merged, 3 stopped).
    f.put("intent", "widget", json!({"status": "confirmed"}));
    merged(
        f,
        "widget",
        &[
            ("w1", "removal", SONNET, true, false),
            ("w2", "removal", SONNET, true, false),
        ],
    );
    merged(f, "gadget", &[("w3", "removal", SONNET, true, false)]);
    // An intent that is not confirmed is not asked: its units would bar haiku on import.
    f.put("intent", "closed", json!({"status": "closed"}));
    merged(
        f,
        "closed",
        &[
            ("x1", "import", HAIKU, true, false),
            ("x2", "import", HAIKU, true, false),
            ("x3", "import", HAIKU, true, false),
        ],
    );
    f.finding(&bar_key("claude", SONNET, "rust"), "open");
    f.finding(&bar_key("claude", OPUS, "script"), "closed");
    f.finding(&bar_key("claude", OPUS, "typescript"), "open");
    f.finding(&bar_key("claude", HAIKU, "config"), "dismissed");
}
fn pass(f: &mut Fake, args: &[&str]) -> (Value, u8) {
    let argv: Vec<OsString> = std::iter::once("routing")
        .chain(args.iter().copied())
        .map(OsString::from)
        .collect();
    measure::run(f, &argv).unwrap()
}

// spec: specs/ap/routing.md#R9
// spec: specs/ap/routing.md#R10
// spec: specs/ap/routing.md#R11
// spec: specs/ap/routing.md#R12
// spec: specs/ap/measure.md#R18
#[test]
fn routing_pass_opens_sees_reopens_and_closes_the_bars_of_the_window() {
    let mut f = Fake::new();
    bar_store(&mut f);
    let (line, status) = pass(&mut f, &["--store", "/scratch/store.sqlite"]);
    assert_eq!(status, 0, "{line}");
    let haiku_schema = bar_key("claude", HAIKU, "schema");
    let sonnet_removal = bar_key("claude", SONNET, "removal");
    assert_eq!(
        line,
        json!({"at": "2026-11-23T00:20:00Z", "day": "2026-11-23", "since": "2026-11-16", "until": "2026-11-22",
            "opened": [haiku_schema, sonnet_removal], "seen": [bar_key("claude", OPUS, "typescript")],
            "reopened": [bar_key("claude", OPUS, "script")], "closed": [bar_key("claude", SONNET, "rust")],
            "unchanged": 0, "failed": []})
    );
    // The opened finding: detector, kind, severity, and an evidence with the rate, the two counts and the window.
    let opened = f.obj("finding", &haiku_schema).clone();
    assert_eq!(
        (
            opened["detector"].as_str(),
            opened["kind"].as_str(),
            opened["severity"].as_str(),
            opened["state"].as_str()
        ),
        (
            Some("ap-routing"),
            Some("incident"),
            Some("act"),
            Some("open")
        )
    );
    let evidence = opened["evidence"].as_str().unwrap();
    for part in [
        "0.667",
        "2 stopped or repaired of 3 merged",
        "2026-11-16..2026-11-22",
    ] {
        assert!(evidence.contains(part), "{evidence}");
    }
    let reason = f.obj("finding", &bar_key("claude", SONNET, "rust"))["reason"]
        .as_str()
        .unwrap()
        .to_owned();
    for part in [
        "0.250",
        "1 stopped or repaired of 4 merged",
        "2026-11-16..2026-11-22",
    ] {
        assert!(reason.contains(part), "{reason}");
    }
    assert_eq!(
        f.obj("finding", &bar_key("claude", HAIKU, "config"))["state"],
        "dismissed"
    );
    assert!(
        !f.objects
            .contains_key(&("finding".into(), bar_key("claude", HAIKU, "import")))
    );
    // Only the four actions, only to keys of the routing bars; the request ids are fixed by day, action and tier.
    let applies = f.applies();
    assert_eq!(applies.len(), 5);
    for (action, rid, p) in &applies {
        assert!(
            [
                "open_finding",
                "see_finding_again",
                "reopen_finding",
                "close_finding"
            ]
            .contains(&action.as_str())
        );
        assert!(
            p["finding"]["native_key"]
                .as_str()
                .unwrap()
                .starts_with("routing-bar-")
        );
        assert!(rid.starts_with("routing-20261123-"), "{rid}");
    }
    // One search of findings, one of intents, and flow by tier once for each confirmed intent.
    let names = f.names();
    assert_eq!(names.iter().filter(|n| *n == "search finding").count(), 1);
    assert_eq!(names.iter().filter(|n| *n == "search intent").count(), 1);
    let merges = f
        .calls
        .iter()
        .filter(|(a, b)| a[0] == "log" && b["action_type"] == "merge_unit")
        .count();
    assert_eq!(merges, 2);

    // A second pass of the day repeats no action: what it already did is unchanged, the newly open are seen.
    let (again, status) = pass(&mut f, &["--store", "/scratch/store.sqlite"]);
    assert_eq!(status, 0, "{again}");
    assert_eq!(again["opened"], json!([]));
    assert_eq!(again["closed"], json!([]));
    assert_eq!(again["unchanged"], 1, "{again}");
    // The Lead dismisses a bar: the pass leaves it for good.
    f.objects
        .get_mut(&("finding".into(), haiku_schema.clone()))
        .unwrap()["state"] = json!("dismissed");
    f.wall += 86_400;
    let (later, _) = pass(&mut f, &["--store", "/scratch/store.sqlite"]);
    assert!(!later.to_string().contains(&haiku_schema), "{later}");
}

// spec: specs/ap/routing.md#R9
// spec: specs/ap/routing.md#R12
#[test]
fn routing_pass_without_the_member_reads_nothing_and_counts_a_refused_apply() {
    let mut f = Fake::new();
    bar_store(&mut f);
    f.policy(Value::Null);
    let (line, status) = pass(&mut f, &[]);
    assert_eq!(
        (status, line),
        (
            0,
            json!({"at": "2026-11-23T00:20:00Z", "day": "2026-11-23", "skipped": "no routing"})
        )
    );
    f.policy = None;
    let (line, _) = pass(&mut f, &[]);
    assert_eq!(line["skipped"], "no routing");
    assert!(f.calls.is_empty());
    // The options of the pass: a day after today, a day off the calendar, an unknown option.
    for (args, code, field) in [
        (&["--day", "2026-11-24"][..], "invalid_input", "day"),
        (&["--day", "2026-02-30"][..], "invalid_input", "day"),
        (&["--store", "relative"][..], "invalid_input", "store"),
        (&["--when"][..], "usage", "args"),
        (
            &["--day", "2026-11-20", "--day", "2026-11-20"][..],
            "usage",
            "args",
        ),
    ] {
        let argv: Vec<OsString> = std::iter::once("routing")
            .chain(args.iter().copied())
            .map(OsString::from)
            .collect();
        let e = measure::run(&mut f, &argv).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), (code, field), "{args:?}");
        assert_eq!(measure::exit_of(&e), 2);
    }
    // A policy file of another form is refused, exit 2.
    f.raw_policy(b"[]");
    let argv = vec![OsString::from("routing")];
    let e = measure::run(&mut f, &argv).unwrap_err();
    assert_eq!((e.code, measure::exit_of(&e)), ("policy_invalid", 2));
    // A refused apply counts in `failed` and the pass goes on; exit 3.
    f.policy(map());
    f.refuse.push(bar_key("claude", HAIKU, "schema"));
    let (line, status) = pass(&mut f, &["--day", "2026-11-23"]);
    assert_eq!(status, 3);
    assert_eq!(
        line["failed"],
        json!([{"finding": bar_key("claude", HAIKU, "schema"), "action": "open_finding", "code": "invalid_parameter"}])
    );
    assert_eq!(line["closed"], json!([bar_key("claude", SONNET, "rust")]));
    // A search that fails ends the pass before any apply.
    let mut g = Fake::new();
    bar_store(&mut g);
    g.fail_search = true;
    let e = measure::run(&mut g, &[OsString::from("routing")]).unwrap_err();
    assert_eq!(measure::exit_of(&e), 3);
    assert!(g.applies().is_empty());
}

// spec: specs/ap/routing.md#R13
#[test]
fn routing_pass_help_names_pass() {
    // The pass is the Lead's, by hand: its usage is printed, and no unit file of deploy/ runs it.
    assert!(
        measure::HELP.contains("Usage: ap measure routing [--day <YYYY-MM-DD>] [--store <path>]")
    );
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if !(name.ends_with(".service") || name.ends_with(".timer")) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("measure routing"), "{name}");
    }
}

// spec: specs/ap/routing.md#R10
#[test]
fn routing_pass_reads_intents_by_a_thousand_halving() {
    let mut base = Fake::new();
    bar_store(&mut base);
    let want = pass(&mut base, &["--store", "/scratch/store.sqlite"]);
    assert_eq!(want.1, 0, "{}", want.0);
    let mut f = Fake::new();
    bar_store(&mut f);
    f.paging = true;
    for limit in &HALVED[..8] {
        f.fail.push(("intent", *limit, "output_too_large"));
    }
    f.fail.push(("intent", 3, "timeout"));
    assert_eq!(pass(&mut f, &["--store", "/scratch/store.sqlite"]), want);
    assert_eq!(f.applies(), base.applies());
    // The first page asks 1,000 with no filter; each failed page is asked again with half the limit, and the read
    // goes on at the limit it reached, each next page with the continuation of the last answer.
    let reads: Vec<(Value, u64)> = (f.calls.iter().zip(&f.bounds))
        .filter(|((a, b), _)| a[0] == "search" && b["object_type"] == "intent")
        .map(|((_, b), ms)| (b.clone(), *ms))
        .collect();
    let keys: Vec<String> = (f.objects.keys())
        .filter(|(k, _)| k == "intent")
        .map(|(_, key)| key.clone())
        .collect();
    assert_eq!(keys.len(), 3);
    assert_eq!(reads[0].0, json!({"object_type": "intent", "limit": 1000}));
    let limits: Vec<u64> = (reads.iter())
        .map(|(b, _)| b["limit"].as_u64().unwrap())
        .collect();
    let mut want_limits = HALVED[..9].to_vec();
    want_limits.extend([1, 1, 1]);
    assert_eq!(limits, want_limits);
    let continuations: Vec<Value> = (reads[9..].iter())
        .map(|(b, _)| b["continuation"].clone())
        .collect();
    assert_eq!(continuations, [Value::Null, json!(keys[0]), json!(keys[1])]);
    assert!(
        (reads.iter()).all(|(b, ms)| b.get("where").is_none() && *ms == 5_000),
        "{reads:?}"
    );
    // At the limit 1 the failure is returned: exit 3, nothing applied.
    for cause in ["output_too_large", "timeout"] {
        let mut g = Fake::new();
        bar_store(&mut g);
        g.fail.extend(HALVED.iter().map(|l| ("intent", *l, cause)));
        let argv: Vec<OsString> = ["routing", "--store", "/scratch/store.sqlite"]
            .iter()
            .map(OsString::from)
            .collect();
        let e = measure::run(&mut g, &argv).unwrap_err();
        assert_eq!(
            (e.code, e.detail["cause"].as_str(), measure::exit_of(&e)),
            ("process_failed", Some(cause), 3)
        );
        assert!(g.applies().is_empty());
        let asked: Vec<Value> = (g.calls.iter())
            .filter(|(a, b)| a[0] == "search" && b["object_type"] == "intent")
            .map(|(_, b)| b["limit"].clone())
            .collect();
        assert_eq!(asked, HALVED.map(|l| json!(l)));
    }
}

// spec: specs/ap/routing.md#R16
// spec: specs/ap/policy.md#R25
#[test]
fn tier_not_qualified_refuses_schema_unit_outside_ontology_qualified() {
    let mut f = Fake::new();
    let ont = json!({
        "qualified": [["claude", OPUS]],
        "suite": "oec-design-briefs",
        "bar_bps": 8000,
        "evidence": [{"pair": ["claude", OPUS], "eval_run": "act-ev-oec-1", "score_bps": 8500}]
    });
    let p = json!({
        "models": {"allowed": [HAIKU, SONNET, OPUS], "never": []},
        "accounts": {"claude": ["/scratch/a"]},
        "routing": map(),
        "ontology": ont.clone()
    });
    // Implementer outside ontology.qualified (with routing.map.default allowing SONNET).
    let mut p_default = p.clone();
    p_default["routing"]["map"]
        .as_object_mut()
        .unwrap()
        .remove("schema");
    f.raw_policy(p_default.to_string().as_bytes());
    let u_bad_impl = unit("s-bad-impl", "schema", SONNET, OPUS);
    let e = routing::check_ready(&mut f, None, &u_bad_impl).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail["qualified"]),
        (
            "tier_not_qualified",
            "implementer",
            &json!([["claude", OPUS]])
        )
    );

    // Verifier outside ontology.qualified.
    let u_bad_ver = unit("s-bad-ver", "schema", OPUS, SONNET);
    let e = routing::check_ready(&mut f, None, &u_bad_ver).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail["qualified"]),
        ("tier_not_qualified", "verifier", &json!([["claude", OPUS]]))
    );

    // Order: R51 routing check runs before tier_not_qualified.
    f.raw_policy(p.to_string().as_bytes());
    let u_below = unit("s-below", "schema", HAIKU, SONNET);
    let e = routing::check_ready(&mut f, None, &u_below).unwrap_err();
    assert_eq!(e.code, "tier_below_map");

    // Both tiers qualified: passes.
    let u_ok = unit("s-ok", "schema", OPUS, OPUS);
    assert!(routing::check_ready(&mut f, None, &u_ok).is_ok());

    // Other kinds are not judged by ontology.qualified.
    let u_rust = unit("r-ok", "rust", SONNET, SONNET);
    assert!(routing::check_ready(&mut f, None, &u_rust).is_ok());

    // Without routing member, schema qualification is still enforced.
    let p_no_routing = json!({
        "models": {"allowed": [HAIKU, SONNET, OPUS], "never": []},
        "accounts": {"claude": ["/scratch/a"]},
        "ontology": ont
    });
    f.raw_policy(p_no_routing.to_string().as_bytes());
    let e = routing::check_ready(&mut f, None, &u_bad_impl).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str()),
        ("tier_not_qualified", "implementer")
    );

    // Empty ontology.qualified: nothing is tested.
    let p_empty = json!({
        "models": {"allowed": [HAIKU, SONNET, OPUS], "never": []},
        "accounts": {"claude": ["/scratch/a"]},
        "routing": p_default["routing"].clone(),
        "ontology": {"qualified": [], "suite": "oec-design-briefs", "bar_bps": 8000, "evidence": []}
    });
    f.raw_policy(p_empty.to_string().as_bytes());
    assert!(routing::check_ready(&mut f, None, &u_bad_impl).is_ok());

    // Absent ontology: nothing is tested.
    f.policy(p_default["routing"].clone());
    assert!(routing::check_ready(&mut f, None, &u_bad_impl).is_ok());

    // End-to-end via `ap unit ready` (before acceptance checks on base).
    let mut g = Fake::new();
    g.raw_policy(p_no_routing.to_string().as_bytes());
    let mut ready_unit = json!({
        "lane": "small",
        "class": "contract",
        "state": "draft",
        "kind": "schema",
        "objective": "obj",
        "repository": "park-kyungchan/lifecycle-platform",
        "write_set": ["ontology/work.schema.json"],
        "acceptance": [{"kind": "fails_on_base", "check": "false"}],
        "implementer": {"runtime": "claude", "model": SONNET, "effort": "high"},
        "verifier": {"runtime": "claude", "model": OPUS, "effort": "high"}
    });
    ready_unit["page_digest"] = json!(ap::unit::render::page_digest(
        "s-ready-refused",
        &ready_unit
    ));
    g.put("unit", "s-ready-refused", ready_unit);
    let e = op(
        &mut g,
        &["ready"],
        json!({"request_id": "r-q-1", "agent": "lead", "session": "s1", "unit": "s-ready-refused"}),
    )
    .unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), &e.detail["qualified"]),
        (
            "tier_not_qualified",
            "implementer",
            &json!([["claude", OPUS]])
        )
    );
}
