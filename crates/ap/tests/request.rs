//! `ap request` (README "One request", `specs/ap/request.md`) against a fake of `ont` that answers as
//! the engine does, and a session record of invented lines (`fixtures/request/session.jsonl`) under the
//! fake's own home.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::{
    host::{Answer, Failure, Reply, System},
    request::{
        HELP, Refusal, execute, execute_status, hook, hook_with_notice, is_hook, refusal_json, text,
    },
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const RECORD: &[u8] = include_bytes!("fixtures/request/session.jsonl");
/// The fake's home and its directory of session records (R25).
const HOME: &str = "/home/hearer";
const DIR: &str = "/home/hearer/.claude/projects/-w-work-walk/";
const PATH: &str = "/home/hearer/.claude/projects/-w-work-walk/session.jsonl";
/// The fake's work root.
const WORK: &str = "/w/work/";
/// The fake store's clock.
const NOW: &str = "2026-11-17T12:00:00Z";
const ACTIONS: [&str; 4] = [
    "record_request",
    "supersede_request",
    "route_request",
    "set_request_aside",
];
fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
/// A store of requests and intents with the four actions as the schema states them. As the engine does,
/// a request id is the client's, the agent's and the `request_id`: repeated with the same action and
/// parameters it answers `already_applied` with the first edits, with others `request_id_reused`.
struct F {
    calls: Vec<(Vec<String>, Value)>,
    stores: Vec<Option<String>>,
    files: BTreeMap<String, Vec<u8>>,
    objects: BTreeMap<String, Value>,
    applied: BTreeMap<String, (Value, Value)>,
    /// Applied rows indexed by derived R9 `action_id`, as `ont log` returns them.
    applied_log: BTreeMap<String, Value>,
    /// Count of `request_id_reused` refusals emitted by `apply`.
    refused_reused: usize,
    /// Fail `ont log` calls when true (simulates transient read failure).
    fail_log: bool,
    /// Fail `ont search` calls for `agy_line_use` (`said_at` and `words_verified`).
    fail_line_use: bool,
    /// Answer `basis.qualified = false` for `agy_line_use` (`said_at` and `words_verified`).
    unqualified_line_use: bool,
    /// Fail `ont search` calls whose filter contains a `said_at` equality leaf.
    fail_search_on_said_at: bool,
    /// The next this many calls answer `store_busy`.
    busy: usize,
    pauses: usize,
    /// The store keeps other words than it was given.
    alter_words: bool,
    /// The next apply of this action fails as a process and writes nothing.
    cut: Option<&'static str>,
    /// The next apply of this action is refused with this answer.
    refuse: Option<(&'static str, Value)>,
    unqualified: bool,
    /// Each object of a search answer is padded to the size of the largest head the engine answers.
    heavy: bool,
    /// How many times each object was written (its observations).
    written: BTreeMap<String, usize>,
    /// The port's home and work root: never the real ones, so no result depends on who runs the tests.
    home: Option<std::path::PathBuf>,
    work: std::path::PathBuf,
    /// How many files were read.
    reads: std::cell::Cell<usize>,
    /// The port's wall clock: fixed, and no later than the store's `NOW`.
    wall: std::time::SystemTime,
    /// Controlled environment variables for the fake host.
    env: Vec<(String, String)>,
}
/// The bound of `Host::call`: an answer over 1 MiB is `process_failed`.
const LIMIT: usize = 1_048_576;
/// The largest object of an engine search answer: a head of 65,536 canonical bytes, its wrappers and metadata.
const HEAD: usize = 66_700;
fn reply(success: bool, v: Value) -> Answer {
    let bytes = serde_json::to_vec(&v).unwrap();
    Ok(Reply {
        success,
        exit: None,
        stdout: bytes.clone(),
        bytes,
    })
}
fn ok(result: Value) -> Answer {
    reply(true, json!({"status": "ok", "result": result}))
}
fn refused(code: &str) -> Answer {
    reply(false, json!({"status": "refused", "code": code}))
}
impl F {
    fn new() -> Self {
        let mut f = Self {
            calls: vec![],
            stores: vec![],
            files: BTreeMap::new(),
            objects: BTreeMap::new(),
            applied: BTreeMap::new(),
            applied_log: BTreeMap::new(),
            refused_reused: 0,
            fail_log: false,
            fail_line_use: false,
            unqualified_line_use: false,
            fail_search_on_said_at: false,
            busy: 0,
            pauses: 0,
            alter_words: false,
            cut: None,
            refuse: None,
            unqualified: false,
            heavy: false,
            written: BTreeMap::new(),
            home: Some(HOME.into()),
            work: WORK.into(),
            reads: std::cell::Cell::new(0),
            wall: std::time::UNIX_EPOCH
                + std::time::Duration::from_secs(ap::watch::epoch(NOW).unwrap()),
            env: vec![("AP_STANDING_RULES_FILE".into(), String::new())],
        };
        f.files.insert(PATH.into(), RECORD.to_vec());
        for (key, status) in [("open", "draft"), ("met", "met"), ("gone", "retired")] {
            f.objects.insert(
                key.into(),
                json!({"object_type": "intent", "status": status}),
            );
        }
        // Schema 11: a unit and a finding, keyed by their native key.
        f.objects.insert(
            "u1".into(),
            json!({"object_type": "unit", "state": "ready"}),
        );
        f.objects.insert(
            "f1".into(),
            json!({"object_type": "finding", "state": "open"}),
        );
        // Schema 24: a host is a subject too.
        f.objects
            .insert("h1".into(), json!({"object_type": "host"}));
        f
    }
    fn names(&self) -> Vec<String> {
        let name = |(a, b): &(Vec<String>, Value)| match a[0].as_str() {
            "action" => format!("apply {}", b["action_type"].as_str().unwrap()),
            "get" => format!("get {}", b["id"]["object_type"].as_str().unwrap()),
            "log" => "log".to_owned(),
            other => format!("{other} {}", b["object_type"].as_str().unwrap()),
        };
        self.calls.iter().map(name).collect()
    }
    fn writes(&self) -> usize {
        self.calls.iter().filter(|c| c.0[0] == "action").count()
    }
    fn requests(&self) -> Vec<(&String, &Value)> {
        let mine = self.objects.iter();
        mine.filter(|(_, o)| o["object_type"] == "request")
            .collect()
    }
    fn request(&self, key: &str) -> &Value {
        &self.objects[key]
    }
    fn is(&self, key: &Value, kind: &str, check: impl Fn(&Value) -> bool) -> bool {
        let found = key["native_key"].as_str().and_then(|k| self.objects.get(k));
        found.is_some_and(|o| o["object_type"] == kind && check(o))
    }
    fn failed(&self, action: &str, p: &Value) -> Vec<&'static str> {
        let mut failed = vec![];
        let current = |o: &Value| o["status"] == "current";
        if action != "record_request" && !self.is(&p["request"], "request", current) {
            failed.push("request_not_current");
        }
        if action.ends_with("_request") && action != "route_request" {
            if p["words"] == "" {
                failed.push("words_empty");
            }
            if p["said_at"].as_str().unwrap() > NOW {
                failed.push("said_in_the_future");
            }
        }
        // Schema 24: the subject is any object of an implementing type; a closed intent is not refused.
        if action == "route_request" {
            let kind = p["subject"]["object_type"].as_str().unwrap_or_default();
            if !self.is(&p["subject"], kind, |_| true) {
                failed.push("unknown_subject");
            }
        }
        if action == "set_request_aside" && p["reason"] == "" {
            failed.push("reason_empty");
        }
        failed
    }
    fn create(&mut self, p: &Value) -> String {
        let key = format!("rq{}", self.requests().len() + 3);
        let mut o = p.clone();
        let o_ = o.as_object_mut().unwrap();
        o_.remove("request");
        o_.insert("object_type".into(), json!("request"));
        o_.insert("status".into(), json!("current"));
        o_.insert("route".into(), json!("unrouted"));
        if self.alter_words {
            o["words"] = json!(format!("{}!", p["words"].as_str().unwrap()));
        }
        self.objects.insert(key.clone(), o);
        key
    }
    fn apply(&mut self, body: &Value) -> Answer {
        let (action, p) = (body["action_type"].as_str().unwrap(), &body["parameters"]);
        let derived = format!("{}/{}", body["agent"], body["request_id"]);
        let content = json!([action, p]);
        if let Some((first, edits)) = self.applied.get(&derived) {
            if *first == content {
                return ok(json!({"outcome": "already_applied", "edits": edits}));
            }
            self.refused_reused += 1;
            return refused("request_id_reused");
        }
        if self.cut == Some(action) {
            self.cut = None;
            return Err(Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: Value::Null,
            });
        }
        if self.refuse.as_ref().is_some_and(|r| r.0 == action) {
            return reply(false, self.refuse.take().unwrap().1);
        }
        let failed = self.failed(action, p);
        if !failed.is_empty() {
            let failures: Vec<_> = failed
                .iter()
                .map(|c| json!({"code": c, "message": format!("the message of {c}")}))
                .collect();
            return reply(
                false,
                json!({"status": "refused", "code": "submission_criteria", "failed": failed, "failures": failures}),
            );
        }
        let target = p["request"]["native_key"].as_str().unwrap_or("").to_owned();
        let change = |key: &str, change: &str| json!({"change": change, "id": oid("request", key)});
        let edits = match action {
            "record_request" => vec![change(&self.create(p), "initial")],
            "supersede_request" => {
                self.objects.get_mut(&target).unwrap()["status"] = json!("superseded");
                let key = self.create(p);
                self.objects.get_mut(&key).unwrap()["supersedes"] = p["request"].clone();
                vec![change(&target, "modification"), change(&key, "initial")]
            }
            // The rules of schema 24: `route_request` sets the subject, `set_request_aside` the reason; both clear
            // `intent`, `unit` and `finding`, and `set_request_aside` clears the subject.
            _ => {
                let o = self.objects.get_mut(&target).unwrap();
                let o = o.as_object_mut().unwrap();
                for k in ["intent", "unit", "finding", "subject"] {
                    o.remove(k);
                }
                if action == "route_request" {
                    o.insert("route".into(), json!("subject"));
                    o.insert("subject".into(), p["subject"].clone());
                } else {
                    o.insert("route".into(), json!("aside"));
                    o.insert("route_reason".into(), p["reason"].clone());
                }
                vec![change(&target, "modification")]
            }
        };
        for e in &edits {
            let key = e["id"]["native_key"].as_str().unwrap().to_owned();
            *self.written.entry(key).or_insert(0) += 1;
        }
        self.applied
            .insert(derived, (content, json!(edits.clone())));
        let agent = body["agent"].as_str().unwrap_or("");
        let request_id = body["request_id"].as_str().unwrap_or("");
        let action_id = ap::store::request_action_id("ap", agent, request_id);
        self.applied_log.insert(
            action_id.clone(),
            json!({
                "action_id": action_id,
                "action_type": action,
                "actor": {
                    "agent": agent,
                    "session": body["session"],
                    "role": body["role"],
                },
                "outcome": "applied",
                "edits": edits,
            }),
        );
        ok(json!({"outcome": "applied", "edits": edits}))
    }
    fn fields(o: &Value) -> Value {
        let mine = o.as_object().unwrap().iter();
        let fields = mine.filter(|(k, _)| *k != "object_type");
        fields
            .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
            .collect()
    }
    fn log(&self, body: &Value) -> Answer {
        if self.fail_log {
            return Err(Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: Value::Null,
            });
        }
        let rows: Vec<Value> = body["action_id"]
            .as_str()
            .and_then(|aid| self.applied_log.get(aid))
            .filter(|row| {
                body.get("outcome")
                    .and_then(Value::as_str)
                    .is_none_or(|o| row["outcome"] == o)
            })
            .cloned()
            .into_iter()
            .collect();
        ok(json!({"rows": rows, "withheld": 0, "continuation": null}))
    }
    fn get(&self, body: &Value) -> Answer {
        let id = &body["id"];
        let kind = id["object_type"].as_str().unwrap();
        if !self.is(id, kind, |_| true) {
            return refused("unavailable");
        }
        let key = id["native_key"].as_str().unwrap();
        let o = &self.objects[key];
        // As the engine answers: every observation of the object, the last 100 at most, the head last.
        let n = self.written.get(key).copied().unwrap_or(1).max(1);
        let observations: Vec<Value> = (n.saturating_sub(99).max(1)..=n)
            .map(|i| json!({"revision": format!("r#{i}"), "change": "modification", "fields": Self::fields(o)}))
            .collect();
        ok(json!({"objects": [{"id": id, "head": format!("r#{n}"), "observations": observations}]}))
    }
    fn search(&self, body: &Value) -> Answer {
        let all = body["where"]["all"].as_array().unwrap();
        let has_said_at = all.iter().any(|c| c["eq"][0].as_str() == Some("said_at"));
        let is_line_use = has_said_at
            && all
                .iter()
                .any(|c| c["eq"][0].as_str() == Some("words_verified"));
        if (self.fail_line_use && is_line_use) || (self.fail_search_on_said_at && has_said_at) {
            return Err(Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: Value::Null,
            });
        }
        let matches = |o: &Value| {
            o["object_type"] == body["object_type"]
                && all
                    .iter()
                    .all(|c| o[c["eq"][0].as_str().unwrap()] == c["eq"][1])
        };
        let ty = body["object_type"].as_str().unwrap();
        let found: Vec<_> = (self.objects.iter())
            .filter(|(_, o)| matches(o))
            .map(|(k, o)| json!({"id": oid(ty, k), "head": {"fields": Self::fields(o)}}))
            .map(|mut o| {
                if self.heavy {
                    let size = o.to_string().len();
                    o["padding"] = json!("p".repeat(HEAD.saturating_sub(size + 14)));
                }
                o
            })
            .collect();
        let from: usize = body["continuation"]
            .as_str()
            .map_or(0, |c| c.parse().unwrap());
        let page = body["limit"].as_u64().unwrap() as usize;
        assert!((1..=1000).contains(&page), "the engine's bound of limit");
        let to = (from + page).min(found.len());
        let next = (to < found.len()).then(|| to.to_string());
        // As the engine answers: a filter on a property that a scanned object of the type lacks is
        // unqualified (absent optional `lead_session` on Ontology-owned `intent` is null, read-sql.md R11).
        let lacks = self.objects.values().any(|o| {
            o["object_type"] == ty
                && all.iter().any(|c| {
                    let p = c["eq"][0].as_str().unwrap();
                    !(ty == "intent" && p == "lead_session") && o.get(p).is_none()
                })
        });
        let unqualified = self.unqualified || (self.unqualified_line_use && is_line_use);
        ok(
            json!({"basis": {"qualified": !(unqualified || lacks)}, "objects": found[from..to],
            "continuation": next}),
        )
    }
}
impl System for F {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        assert_eq!(program, "ont", "only the store is called");
        let mut args = args.to_vec();
        let store = args.iter().position(|a| a == "--store").map(|i| {
            let s = args[i + 1].clone();
            args.truncate(i);
            s
        });
        self.stores.push(store);
        self.calls.push((args.clone(), input.clone()));
        if self.busy > 0 {
            self.busy -= 1;
            return refused("store_busy");
        }
        match args[0].as_str() {
            "action" => {
                assert_eq!(args, ["action", "apply", "--client", "ap"]);
                self.apply(input)
            }
            "get" => self.get(input),
            "log" => self.log(input),
            "search" => self.search(input),
            other => panic!("ont {other}"),
        }
        .and_then(|r| match r.bytes.len() > LIMIT {
            true => Err(Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: Value::Null,
            }),
            false => Ok(r),
        })
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.reads.set(self.reads.get() + 1);
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn pause(&mut self, _: std::time::Duration) {
        self.pauses += 1;
    }
    fn home(&self) -> Option<std::path::PathBuf> {
        self.home.clone()
    }
    fn work_root(&self) -> std::path::PathBuf {
        self.work.clone()
    }
    fn wall(&self) -> std::time::SystemTime {
        self.wall
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
}
fn rec() -> Value {
    json!({"op": "record", "request_id": "m1", "agent": "lead", "session": "s1", "topic": "walk/one",
        "kind": "order", "reading": "the reading", "words": "do the thing", "said_at": "2026-11-16T03:04:05Z"})
}
fn from(at: &str) -> Value {
    let mut q = without(without(rec(), "words"), "said_at");
    q["words_from"] = json!({"record": PATH, "at": at});
    q
}
fn with(mut v: Value, k: &str, x: Value) -> Value {
    v[k] = x;
    v
}
fn without(mut v: Value, k: &str) -> Value {
    v.as_object_mut().unwrap().remove(k);
    v
}
fn run(f: &mut F, q: &Value) -> Value {
    match execute(f, None, q) {
        Ok(v) => v,
        Err(e) => panic!("{} {} {}", e.code, e.field, e.detail),
    }
}
fn refusal(f: &mut F, q: &Value) -> Refusal {
    execute(f, None, q).expect_err("a refusal")
}
fn applied_params(f: &F, action: &str) -> Value {
    let found = f.calls.iter().rev().find(|c| c.1["action_type"] == action);
    found.unwrap().1["parameters"].clone()
}
fn ap(args: &[&str], stdin: &[u8]) -> (Option<i32>, Vec<u8>, Value) {
    let (status, out, err) = ap_raw(args, stdin);
    let err = serde_json::from_slice(&err).unwrap_or(Value::Null);
    (status, out, err)
}
/// The built binary's status, standard output and standard error as bytes.
fn ap_raw(args: &[&str], stdin: &[u8]) -> (Option<i32>, Vec<u8>, Vec<u8>) {
    use std::io::Write;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
        .arg("request")
        .args(args)
        .env("PATH", "/nonexistent")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(stdin);
    let out = child.wait_with_output().unwrap();
    (out.status.code(), out.stdout, out.stderr)
}

// spec: specs/ap/request.md#R1
#[test]
fn r1_arguments_are_store_and_text_for_list_else_usage() {
    // `PATH` names no program: none of these reaches a store.
    for (args, stdin) in [
        (vec!["--bogus"], rec()),
        (vec!["--store"], rec()),
        (vec!["--store", "relative"], rec()),
        (vec!["--store", "/a", "--store", "/b"], rec()),
        (vec!["--text", "--text"], json!({"op": "list"})),
        (vec!["--text"], rec()),
        (vec!["--store", "/s", "--text"], json!({"op": "route"})),
    ] {
        let (status, out, e) = ap(&args, stdin.to_string().as_bytes());
        assert_eq!(status, Some(2), "{args:?}");
        assert!(out.is_empty());
        assert_eq!(
            e,
            json!({"error": {"code": "usage", "field": "args", "detail": null, "after": null, "request": null, "hint": "Usage: ap request [--store <path>] [--text] < request.json"}}),
            "{args:?}"
        );
    }
    let mut f = F::new();
    execute(
        &mut f,
        Some("/s/store"),
        &with(rec(), "route", json!({"intent": "open"})),
    )
    .ok()
    .unwrap();
    execute(&mut f, Some("/s/store"), &json!({"op": "list"}))
        .ok()
        .unwrap();
    assert_eq!(f.stores.len(), 5);
    assert!(f.stores.iter().all(|s| s.as_deref() == Some("/s/store")));
}
// spec: specs/ap/request.md#R2
#[test]
fn r2_a_malformed_request_is_invalid_input_with_its_field_before_any_call() {
    let mut cases = vec![
        (json!([1]), "stdin"),
        (json!({}), "op"),
        (json!({"op": "delete"}), "op"),
        (json!({"op": 1}), "op"),
        (with(rec(), "extra", json!(1)), "extra"),
        (json!({"op": "list", "words": "x"}), "words"),
        (json!({"op": "list", "topic": ""}), "topic"),
        (with(rec(), "request", json!("rq1")), "request"),
        (with(rec(), "op", json!("supersede")), "request"),
        (with(rec(), "route", json!("open")), "route"),
        (with(rec(), "route", json!({})), "route"),
        (
            with(rec(), "route", json!({"intent": "open", "aside": "r"})),
            "route",
        ),
        (with(rec(), "route", json!({"to": "open"})), "route.to"),
        (with(rec(), "route", json!({"intent": 5})), "route.intent"),
        (
            with(rec(), "route", json!({"unit": "u1", "finding": "f1"})),
            "route",
        ),
        (with(rec(), "route", json!({"unit": ""})), "route.unit"),
        (with(rec(), "route", json!({"finding": 1})), "route.finding"),
        (with(rec(), "words_file", json!("/w/x")), "words_file"),
        (without(rec(), "words"), "words"),
        (
            with(from("2026-11-16T03:04:05"), "words", json!("x")),
            "words_from",
        ),
        (with(rec(), "words", json!(5)), "words"),
        (
            with(
                from("2026-11-16T03:04:05"),
                "said_at",
                json!("2026-11-16T03:04:05Z"),
            ),
            "said_at",
        ),
    ];
    for k in [
        "request_id",
        "agent",
        "session",
        "topic",
        "kind",
        "reading",
        "said_at",
    ] {
        cases.push((without(rec(), k), k));
    }
    let route = json!({"op": "route", "request_id": "m1", "agent": "lead", "session": "s1", "request": "rq1"});
    cases.extend([
        (route.clone(), "route"),
        (
            with(
                with(route.clone(), "intent", json!("open")),
                "aside",
                json!("r"),
            ),
            "route",
        ),
        (
            with(without(route.clone(), "request"), "intent", json!("open")),
            "request",
        ),
        (with(route, "topic", json!("t")), "topic"),
    ]);
    for (q, field) in cases {
        let mut f = F::new();
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after),
            ("invalid_input", field, None),
            "{q}"
        );
        assert!(f.calls.is_empty(), "{q}");
    }
    // More than 1 MiB, and what is no JSON, are refused before any call.
    let (status, _, e) = ap(&[], &vec![b' '; 1_048_577]);
    assert_eq!(
        (status, &e["error"]["code"]),
        (Some(2), &json!("input_too_large"))
    );
    let (status, _, e) = ap(&[], b"not json");
    assert_eq!(
        (status, &e["error"]["code"], &e["error"]["field"]),
        (Some(2), &json!("invalid_input"), &json!("stdin"))
    );
}
// spec: specs/ap/request.md#R3
#[test]
fn r3_ids_names_topic_kind_reading_and_runtime_have_their_form() {
    let long = |n: usize| json!("a".repeat(n));
    let cases = [
        ("request_id", long(51)),
        ("request_id", json!("a b")),
        ("request_id", json!("a:b")),
        ("agent", long(65)),
        ("agent", json!("a/b")),
        ("session", json!("")),
        ("session", long(65)),
        ("topic", long(121)),
        ("topic", json!("a topic")),
        ("topic", json!("가")),
        ("kind", json!("wish")),
        ("reading", json!("")),
        ("reading", long(1001)),
        ("runtime", long(41)),
        ("runtime", json!("a/b")),
    ];
    for (k, v) in cases {
        let mut f = F::new();
        let e = refusal(&mut f, &with(rec(), k, v.clone()));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", k),
            "{k} {v}"
        );
        assert!(f.calls.is_empty());
    }
    let e = refusal(&mut F::new(), &with(rec(), "reading", long(1001)));
    assert_eq!(e.detail, json!({"bytes": 1001, "limit": 1000}));
    let edges = [
        ("request_id", long(50)),
        ("request_id", json!("A.b_c-9")),
        ("agent", json!("lead:a.b_c-9")),
        ("session", long(64)),
        ("topic", json!(format!("a.b_c:d/e-{}", "f".repeat(110)))),
        ("kind", json!("delegation")),
        ("reading", long(1000)),
        ("runtime", json!("claude")),
    ];
    for (k, v) in edges {
        let mut f = F::new();
        run(&mut f, &with(rec(), k, v.clone()));
        let p = applied_params(&f, "record_request");
        if ["topic", "kind", "reading", "runtime", "session"].contains(&k) {
            assert_eq!(p[k], v, "{k}");
        }
    }
}
// spec: specs/ap/request.md#R4
#[test]
fn r4_a_refusal_says_whether_the_call_recorded_and_which_request() {
    let (status, _, e) = ap(&[], br#"{"op":"record"}"#);
    assert_eq!(status, Some(2));
    let mut keys: Vec<_> = e["error"].as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        ["after", "code", "detail", "field", "hint", "request"]
    );
    // Refused before the record.
    let mut f = F::new();
    let e = refusal(&mut f, &with(rec(), "route", json!({"intent": "gone"})));
    assert_eq!((e.after, e.request), (None, None));
    // Refused after it: the request's key.
    let mut f = F::new();
    f.cut = Some("set_request_aside");
    let e = refusal(&mut f, &with(rec(), "route", json!({"aside": "a remark"})));
    let key = f.requests()[0].0.clone();
    assert_eq!(
        (e.code.as_str(), e.after, e.request),
        ("process_failed", Some("record"), Some(key))
    );
}
// spec: specs/ap/request.md#R5
#[test]
fn r5_a_store_refusal_keeps_its_code_and_object() {
    let mut f = F::new();
    let e = refusal(
        &mut f,
        &with(rec(), "said_at", json!("2030-01-01T00:00:00Z")),
    );
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after),
        ("said_in_the_future", "record", None)
    );
    assert_eq!(e.detail["failed"], json!(["said_in_the_future"]));
    assert_eq!(
        e.detail["failures"][0]["message"],
        "the message of said_in_the_future"
    );
    let engine = json!({"status": "refused", "code": "invalid_parameter", "field": "/parameters/kind", "parameter": "kind"});
    let mut f = F::new();
    f.refuse = Some(("record_request", engine.clone()));
    let e = refusal(&mut f, &rec());
    assert_eq!((e.code.as_str(), e.detail), ("invalid_parameter", engine));
    // A supersede of a request that is not current.
    let mut f = F::new();
    let first = run(&mut f, &rec());
    let q = with(
        with(rec(), "op", json!("supersede")),
        "request",
        first["request"].clone(),
    );
    run(&mut f, &with(q.clone(), "request_id", json!("m2")));
    let e = refusal(&mut f, &with(q, "request_id", json!("m3")));
    assert_eq!((e.code.as_str(), e.after), ("request_not_current", None));
}
// spec: specs/ap/request.md#R6
#[test]
fn r6_actions_carry_their_request_ids_the_client_and_the_actor() {
    let mut f = F::new();
    let first = run(&mut f, &with(rec(), "route", json!({"intent": "open"})));
    let q = json!({"op": "supersede", "request": first["request"], "request_id": "m2", "agent": "lead",
        "session": "s1", "topic": "walk/one", "kind": "correction", "reading": "r", "words": "w", "said_at": "2026-11-16T03:04:06Z"});
    run(&mut f, &q);
    let applies: Vec<_> = f.calls.iter().filter(|c| c.0[0] == "action").collect();
    let ids: Vec<_> = applies
        .iter()
        .map(|c| c.1["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["m1-record", "m1-route", "m2-supersede", "m2-route"]);
    for c in &applies {
        assert_eq!(c.0, ["action", "apply", "--client", "ap"]);
        assert_eq!(
            (&c.1["agent"], &c.1["session"]),
            (&json!("lead"), &json!("s1"))
        );
    }
    // The same request id with another session is other content; with another agent another request.
    let e = refusal(&mut f, &with(rec(), "session", json!("s2")));
    assert_eq!((e.code.as_str(), e.after), ("request_id_reused", None));
    let other = run(&mut f, &with(rec(), "agent", json!("other")));
    assert_eq!(other["record"], "applied");
    assert_ne!(other["request"], first["request"]);
}
// spec: specs/ap/request.md#R7
#[test]
fn r7_words_from_take_the_one_string_of_the_users_lines_of_the_second() {
    // A harness line (`isMeta`) in the same second is not the user's.
    let mut f = F::new();
    run(&mut f, &from("2026-11-16T03:04:05"));
    assert_eq!(
        applied_params(&f, "record_request")["words"],
        "Make the \"list\" show\nall of it, 가나다 \u{1} "
    );
    // The same string twice in one second (a line and its queued copy) is one.
    let mut f = F::new();
    run(&mut f, &from("2026-11-16T03:04:07"));
    assert_eq!(
        applied_params(&f, "record_request")["words"],
        "same words twice"
    );
    // A compaction summary, a sub-agent's prompt, a tool result and no line at all: none.
    for at in [
        "2026-11-16T03:04:06",
        "2026-11-16T03:04:09",
        "2026-11-16T03:04:10",
        "2026-11-16T03:05:00",
    ] {
        let mut f = F::new();
        let e = refusal(&mut f, &from(at));
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), &e.detail, e.after),
            ("words_not_found", "words_from", &json!(0), None),
            "{at}"
        );
        assert!(f.calls.is_empty());
    }
    let mut f = F::new();
    let e = refusal(&mut f, &from("2026-11-16T03:04:08"));
    assert_eq!((e.code.as_str(), e.detail), ("words_ambiguous", json!(2)));
    assert!(f.calls.is_empty());
    // The time is `YYYY-MM-DDTHH:MM:SS`; the record an absolute path of at most 400 bytes that exists.
    for at in [
        "2026-11-16",
        "2026-11-16 03:04:05",
        "2026-11-16T03:04:05Z",
        "2026-11-16T03:04:0x",
    ] {
        assert_eq!(
            refusal(&mut F::new(), &from(at)).field,
            "words_from.at",
            "{at}"
        );
    }
    for path in [
        "rec/session.jsonl",
        &format!("{DIR}missing.jsonl"),
        &format!("/{}", "r".repeat(400)),
    ] {
        let mut q = from("2026-11-16T03:04:05");
        q["words_from"]["record"] = json!(path);
        let e = refusal(&mut F::new(), &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", "words_from.record")
        );
    }
    let mut q = from("2026-11-16T03:04:05");
    q["words_from"]["line"] = json!(1);
    assert_eq!(refusal(&mut F::new(), &q).field, "words_from.line");
}
// spec: specs/ap/request.md#R8
#[test]
fn r8_words_of_a_record_are_verified_with_the_record_and_the_lines_second() {
    let mut f = F::new();
    let v = run(&mut f, &from("2026-11-16T03:04:05"));
    let p = applied_params(&f, "record_request");
    assert_eq!(
        (&p["words_verified"], &p["record"], &p["said_at"]),
        (&json!(true), &json!(PATH), &json!("2026-11-16T03:04:05Z"))
    );
    assert_eq!(v["words_verified"], true);
    assert_eq!(
        f.request(v["request"].as_str().unwrap())["words_verified"],
        true
    );
}
// spec: specs/ap/request.md#R9
#[test]
fn r9_typed_words_need_said_at_and_are_not_verified() {
    let mut f = F::new();
    let v = run(&mut f, &rec());
    let p = applied_params(&f, "record_request");
    assert_eq!(
        (
            &p["words"],
            &p["words_verified"],
            &p["said_at"],
            p.get("record")
        ),
        (
            &json!("do the thing"),
            &json!(false),
            &json!("2026-11-16T03:04:05Z"),
            None
        )
    );
    assert_eq!(v["words_verified"], false);
    let words = " line one\n\tline two\r\n ";
    let mut f = F::new();
    f.files
        .insert("/w/words.txt".into(), words.as_bytes().to_vec());
    let q = with(without(rec(), "words"), "words_file", json!("/w/words.txt"));
    run(&mut f, &q);
    assert_eq!(applied_params(&f, "record_request")["words"], words);
    f.files.insert("/w/binary".into(), vec![b'a', 0xff, 0xfe]);
    let e = refusal(&mut f, &with(q.clone(), "words_file", json!("/w/binary")));
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("words_not_utf8", "words_file")
    );
    for bad in ["w/words.txt", "/w/missing"] {
        let e = refusal(&mut f, &with(q.clone(), "words_file", json!(bad)));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", "words_file")
        );
    }
    for at in [
        "2026-11-16T03:04:05",
        "2026-11-16 03:04:05Z",
        "2026-11-16T03:04:05.1Z",
    ] {
        let e = refusal(&mut f, &with(rec(), "said_at", json!(at)));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", "said_at")
        );
    }
    assert_eq!(f.writes(), 1, "no refused words reached the store");
}
// spec: specs/ap/request.md#R9
#[test]
fn r9_a_words_file_over_one_mebibyte_is_input_too_large_on_the_bytes_read() {
    let q = with(without(rec(), "words"), "words_file", json!("/w/big.txt"));
    let mut f = F::new();
    f.files.insert("/w/big.txt".into(), vec![b'a'; LIMIT + 1]);
    let e = refusal(&mut f, &q);
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after, &e.request),
        ("input_too_large", "words_file", None, &None)
    );
    assert!(f.calls.is_empty());
    // The bound is on the bytes: exactly 1 MiB is read, then cut as every long words are (R11).
    f.files.insert("/w/big.txt".into(), vec![b'a'; LIMIT]);
    let v = run(&mut f, &q);
    assert_eq!(
        (v["truncated"].clone(), v["words_bytes"].clone()),
        (json!(true), json!(4000))
    );
    // Words read from a session record are read whole.
    let mut f = F::new();
    let line = |t: &str| json!({"type": "user", "timestamp": t, "origin": {"kind": "human"}, "message": {"content": "hello"}});
    let mut record = vec![];
    for i in 0..30_000 {
        record.extend_from_slice(
            format!("{}\n", line(&format!("2026-11-16T00:00:{:02}.0Z", i % 3))).as_bytes(),
        );
    }
    assert!(record.len() > LIMIT);
    record.extend_from_slice(format!("{}\n", line("2026-11-16T03:04:05.1Z")).as_bytes());
    f.files.insert(PATH.into(), record);
    assert_eq!(
        run(&mut f, &from("2026-11-16T03:04:05"))["words_verified"],
        true
    );
}
// spec: specs/ap/request.md#R13
#[test]
fn r13_a_request_routed_often_reads_back_and_can_be_superseded() {
    // Words of 24,000 quotes: 48,000 bytes as JSON, so 25 observations of the head pass 1 MiB.
    let words = "\"".repeat(24_000);
    let mut f = F::new();
    let q = with(rec(), "words", json!(words));
    let first = run(&mut f, &q);
    let key = first["request"].as_str().unwrap().to_owned();
    for i in 0..25 {
        let route = json!({"op": "route", "request_id": format!("r{i}"), "agent": "lead", "session": "s1",
            "request": key, "aside": format!("reason {i}")});
        run(&mut f, &route);
    }
    // `ont get` of it now answers more than the verb's bound: the read is of the head only.
    let get = f.call(
        "ont",
        &["get".to_owned()],
        &json!({"id": oid("request", &key)}),
        1000,
    );
    assert!(get.is_err(), "an answer over 1 MiB is no answer");
    f.calls.clear();
    // The call repeated whole: the record is `already_applied` and reads back.
    let again = run(&mut f, &q);
    assert_eq!(
        (again["record"].as_str(), again["request"].as_str()),
        (Some("already_applied"), Some(key.as_str()))
    );
    // A search of the topic and time, to the end, and no `get` of the request.
    let last = f.calls.last().unwrap();
    assert_eq!(
        last.1["where"],
        json!({"all": [{"eq": ["topic", "walk/one"]}, {"eq": ["said_at", "2026-11-16T03:04:05Z"]}]})
    );
    assert!(f.names().iter().all(|n| n != "get request"));
    // Superseded: the route it had (aside, with its reason) is read from the superseded rows.
    let sup = with(with(rec(), "op", json!("supersede")), "request", json!(key));
    let sup = with(
        with(sup, "request_id", json!("m2")),
        "words",
        json!("corrected"),
    );
    let v = run(&mut f, &sup);
    assert_eq!(
        (v["record"].as_str(), v["route"].as_str()),
        (Some("applied"), Some("applied"))
    );
    let new = v["request"].as_str().unwrap();
    assert_eq!(f.request(new)["route_reason"], "reason 24");
    assert!(f.names().iter().all(|n| n != "get request"));
}
// spec: specs/ap/request.md#R10
#[test]
fn r10_words_are_never_changed_and_empty_words_are_refused_first() {
    let said = "  \"quoted\"\n\n가나다\t\u{7}\\ end  ";
    let mut f = F::new();
    let v = run(&mut f, &with(rec(), "words", json!(said)));
    assert_eq!(applied_params(&f, "record_request")["words"], said);
    assert_eq!(f.request(v["request"].as_str().unwrap())["words"], said);
    assert_eq!(v["words_bytes"], said.len());
    let mut f = F::new();
    let e = refusal(&mut f, &with(rec(), "words", json!("")));
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after),
        ("words_empty", "words", None)
    );
    assert!(f.calls.is_empty());
    let mut f = F::new();
    f.files.insert("/w/empty".into(), vec![]);
    let e = refusal(
        &mut f,
        &with(without(rec(), "words"), "words_file", json!("/w/empty")),
    );
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("words_empty", "words_file")
    );
    assert!(f.calls.is_empty());
}
// spec: specs/ap/request.md#R11
#[test]
fn r11_words_over_the_bound_are_their_first_4000_bytes_and_truncated() {
    let cases = [
        ("x".repeat(30_000), 4_000, true),
        ("가".repeat(10_000), 3_999, true),
        ("\u{1}".repeat(12_000), 4_000, true),
        ("x".repeat(24_000), 24_000, false),
        ("\u{1}".repeat(8_000), 8_000, false),
        ("\u{1}".repeat(8_001), 4_000, true),
        (format!("{}가", "x".repeat(23_997)), 24_000, false),
    ];
    for (said, bytes, cut) in cases {
        let (head, len) = (said.chars().next().unwrap(), said.len());
        for typed in [true, false] {
            let mut f = F::new();
            let q = if typed {
                with(rec(), "words", json!(said))
            } else {
                let line = json!({"type": "user", "timestamp": "2026-11-16T04:00:00.5Z", "origin": {"kind": "human"}, "message": {"content": said}});
                let long = format!("{DIR}long.jsonl");
                f.files
                    .insert(long.clone(), format!("{line}\n").into_bytes());
                let mut q = from("2026-11-16T04:00:00");
                q["words_from"]["record"] = json!(long);
                q
            };
            let v = run(&mut f, &q);
            let stored = applied_params(&f, "record_request")["words"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_eq!(
                (stored.len(), v["truncated"].clone()),
                (bytes, json!(cut)),
                "{head:?} {len}"
            );
            assert!(said.starts_with(&stored));
            assert_eq!(applied_params(&f, "record_request")["truncated"], cut);
            assert_eq!(v["words_bytes"], bytes);
        }
    }
}
// spec: specs/ap/request.md#R12
#[test]
fn r12_a_route_is_checked_before_anything_is_applied() {
    for (intent, code) in [
        ("none-such", "unknown_intent"),
        ("met", "intent_closed"),
        ("gone", "intent_closed"),
    ] {
        let mut f = F::new();
        let e = refusal(&mut f, &with(rec(), "route", json!({"intent": intent})));
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after, e.request),
            (code, "route.intent", None, None)
        );
        assert_eq!(f.names(), ["get intent"]);
    }
    for (aside, field) in [
        (json!(""), "route.aside"),
        (json!("r".repeat(601)), "route.aside"),
    ] {
        let mut f = F::new();
        let e = refusal(&mut f, &with(rec(), "route", json!({"aside": aside})));
        assert_eq!(
            (e.code.as_str(), e.field.as_str()),
            ("invalid_input", field)
        );
        assert!(f.calls.is_empty());
    }
    let mut f = F::new();
    run(
        &mut f,
        &with(rec(), "route", json!({"aside": "r".repeat(600)})),
    );
    assert_eq!(f.writes(), 2);
}
// spec: specs/ap/request.md#R13
#[test]
fn r13_read_back_is_qualified_when_a_stored_request_has_no_session() {
    let mut f = F::new();
    // A request recorded without the optional `session`: a filter on `session` would answer unqualified.
    f.objects.insert(
        "nosession".into(),
        json!({"object_type": "request", "status": "current", "route": "unrouted",
            "topic": "walk/other", "said_at": "2026-11-15T01:02:03Z", "words": "older"}),
    );
    let v = run(&mut f, &from("2026-11-16T03:04:05"));
    assert_eq!(v["record"], "applied");
    assert_eq!(v["words_verified"], true);
    let last = f.calls.last().unwrap();
    assert_eq!(last.1["object_type"], "request");
    assert_eq!(
        last.1["where"],
        json!({"all": [{"eq": ["topic", "walk/one"]}, {"eq": ["said_at", "2026-11-16T03:04:05Z"]}]})
    );
}
// spec: specs/ap/request.md#R13
#[test]
fn r13_record_applies_reads_back_then_routes() {
    let mut f = F::new();
    run(&mut f, &with(rec(), "route", json!({"intent": "open"})));
    assert_eq!(
        f.names(),
        [
            "get intent",
            "apply record_request",
            "search request",
            "apply route_request"
        ]
    );
    // The read-back is a search of the call's topic and time; the row of the key is the one read.
    assert_eq!(f.calls[2].1["object_type"], "request");
    assert_eq!(
        f.calls[2].1["where"],
        json!({"all": [{"eq": ["topic", "walk/one"]}, {"eq": ["said_at", "2026-11-16T03:04:05Z"]}]})
    );
    assert_eq!(
        applied_params(&f, "route_request"),
        json!({"request": oid("request", "rq3"), "subject": oid("intent", "open")})
    );
    // Other words read back: no route, and the refusal names the recorded request.
    let mut f = F::new();
    f.alter_words = true;
    let e = refusal(&mut f, &with(rec(), "route", json!({"aside": "a remark"})));
    assert_eq!(
        (e.code.as_str(), e.after, e.request.as_deref()),
        ("readback_differs", Some("record"), Some("rq3"))
    );
    assert_eq!(f.names(), ["apply record_request", "search request"]);
}
// spec: specs/ap/request.md#R14
#[test]
fn r14_a_refused_or_cut_route_is_finished_by_the_same_call_and_a_repeat_writes_nothing() {
    // The store refuses the route: the request stays recorded and unrouted.
    let mut f = F::new();
    let answer = json!({"status": "refused", "code": "submission_criteria", "failed": ["request_confirms_an_intent"]});
    f.refuse = Some(("route_request", answer));
    let q = with(rec(), "route", json!({"intent": "open"}));
    let e = refusal(&mut f, &q);
    assert_eq!(
        (
            e.code.as_str(),
            e.field.as_str(),
            e.after,
            e.request.as_deref()
        ),
        (
            "request_confirms_an_intent",
            "route",
            Some("record"),
            Some("rq3")
        )
    );
    assert_eq!(f.request("rq3")["route"], "unrouted");
    let v = run(&mut f, &with(rec(), "route", json!({"aside": "a remark"})));
    assert_eq!(
        (v["record"].as_str(), v["route"].as_str()),
        (Some("already_applied"), Some("applied"))
    );
    assert_eq!(
        (f.requests().len(), &f.request("rq3")["route"]),
        (1, &json!("aside"))
    );
    // A call cut after the record, run again.
    let mut f = F::new();
    f.cut = Some("route_request");
    assert_eq!(refusal(&mut f, &q).after, Some("record"));
    let v = run(&mut f, &q);
    assert_eq!(
        (v["record"].as_str(), v["route"].as_str()),
        (Some("already_applied"), Some("applied"))
    );
    // Repeated whole: `already_applied` for each, nothing written.
    let before = f.objects.clone();
    let again = run(&mut f, &q);
    assert_eq!(
        (
            again["record"].as_str(),
            again["route"].as_str(),
            &again["request"]
        ),
        (
            Some("already_applied"),
            Some("already_applied"),
            &v["request"]
        )
    );
    assert_eq!((f.objects == before, f.requests().len()), (true, 1));
    // Once the intent is closed the check before the record refuses the repeat.
    f.objects.get_mut("open").unwrap()["status"] = json!("met");
    let e = refusal(&mut f, &q);
    assert_eq!((e.code.as_str(), e.after), ("intent_closed", None));
}
// spec: specs/ap/request.md#R15
#[test]
fn r15_the_answer_of_record() {
    let mut f = F::new();
    let v = run(&mut f, &rec());
    assert_eq!(
        v,
        json!({"request": "rq3", "record": "applied", "route": null, "words_bytes": 12,
            "words_verified": false, "truncated": false})
    );
    let v = run(&mut f, &with(rec(), "route", json!({"aside": "a remark"})));
    assert_eq!(
        (v["record"].as_str(), v["route"].as_str()),
        (Some("already_applied"), Some("applied"))
    );
}
/// The record request `base` made a supersede of `old`, with the request id `m2`.
fn supersede(old: &Value, base: Value) -> Value {
    let q = with(with(base, "op", json!("supersede")), "request", old.clone());
    with(q, "request_id", json!("m2"))
}
// spec: specs/ap/request.md#R16
#[test]
fn r16_supersede_replaces_reads_back_and_keeps_the_route() {
    for (route, inherited) in [
        (
            Some(json!({"intent": "open"})),
            Some(("route_request", json!({"subject": oid("intent", "open")}))),
        ),
        (
            Some(json!({"aside": "a remark"})),
            Some(("set_request_aside", json!({"reason": "a remark"}))),
        ),
        (None, None),
    ] {
        let mut f = F::new();
        let first = run(&mut f, &route.map_or(rec(), |r| with(rec(), "route", r)));
        let old = first["request"].clone();
        let v = run(&mut f, &supersede(&old, from("2026-11-16T03:04:05")));
        assert_eq!(v["supersedes"], old);
        assert_eq!(
            (v["record"].as_str(), v["words_verified"].as_bool()),
            (Some("applied"), Some(true))
        );
        let p = applied_params(&f, "supersede_request");
        assert_eq!(
            (&p["request"], &p["words_verified"]),
            (&oid("request", old.as_str().unwrap()), &json!(true))
        );
        let new = v["request"].as_str().unwrap();
        assert_eq!(
            f.request(new)["supersedes"],
            oid("request", old.as_str().unwrap())
        );
        let tail: Vec<_> = f.names().into_iter().skip(f.names().len() - 3).collect();
        match inherited {
            Some((action, mut p)) => {
                // R17: an inherited intent is read once more (the check of R12) before `route_request`.
                let middle = if action == "route_request" {
                    "get intent"
                } else {
                    "search request"
                };
                assert_eq!(
                    tail,
                    ["search request", middle, format!("apply {action}").as_str()]
                );
                p["request"] = oid("request", new);
                assert_eq!(applied_params(&f, action), p);
                assert_eq!(v["route"], "applied");
            }
            None => {
                assert_eq!(f.request(new)["route"], "unrouted");
                assert_eq!(v["route"], Value::Null);
            }
        }
        // The same supersede again.
        let n = f.objects.len();
        let again = run(&mut f, &supersede(&old, from("2026-11-16T03:04:05")));
        assert_eq!(
            (again["record"].as_str(), &again["request"]),
            (Some("already_applied"), &v["request"])
        );
        assert_eq!(f.objects.len(), n);
    }
    // A given route replaces the old one.
    let mut f = F::new();
    let old = run(&mut f, &with(rec(), "route", json!({"intent": "open"})))["request"].clone();
    run(
        &mut f,
        &supersede(&old, with(rec(), "route", json!({"aside": "now a remark"}))),
    );
    assert_eq!(f.names().last().unwrap(), "apply set_request_aside");
}
// spec: specs/ap/request.md#R17
#[test]
fn r17_an_inherited_route_to_a_closed_intent_is_refused_after_the_record() {
    let mut f = F::new();
    let old = run(&mut f, &with(rec(), "route", json!({"intent": "open"})))["request"].clone();
    f.objects.get_mut("open").unwrap()["status"] = json!("retired");
    let e = refusal(&mut f, &supersede(&old, rec()));
    let new = f
        .requests()
        .iter()
        .find(|r| r.1["status"] == "current")
        .unwrap()
        .0
        .clone();
    assert_eq!(
        (
            e.code.as_str(),
            e.field.as_str(),
            e.after,
            e.request.as_deref()
        ),
        ("intent_closed", "route", Some("record"), Some(new.as_str()))
    );
    let v = run(
        &mut f,
        &supersede(
            &old,
            with(rec(), "route", json!({"aside": "the intent was retired"})),
        ),
    );
    assert_eq!(
        (v["record"].as_str(), v["route"].as_str()),
        (Some("already_applied"), Some("applied"))
    );
    assert_eq!(f.request(&new)["route"], "aside");
}
// spec: specs/ap/request.md#R18
#[test]
fn r18_route_routes_a_request_to_an_intent_or_aside() {
    let mut f = F::new();
    let key = run(&mut f, &rec())["request"].clone();
    let q = json!({"op": "route", "request_id": "m9", "agent": "lead", "session": "s1", "request": key});
    let e = refusal(&mut f, &with(q.clone(), "intent", json!("none-such")));
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after),
        ("unknown_intent", "intent", None)
    );
    assert_eq!(f.writes(), 1);
    let v = run(&mut f, &with(q.clone(), "intent", json!("open")));
    assert_eq!(v, json!({"request": key, "route": "applied"}));
    assert_eq!(f.calls.last().unwrap().1["request_id"], "m9-route");
    let v = run(
        &mut f,
        &with(
            with(q.clone(), "request_id", json!("m10")),
            "aside",
            json!("a remark"),
        ),
    );
    assert_eq!(v["route"], "applied");
    let o = f.request(key.as_str().unwrap());
    assert_eq!(
        (&o["route"], &o["route_reason"], o.get("intent")),
        (&json!("aside"), &json!("a remark"), None)
    );
    let e = refusal(&mut f, &with(q, "aside", json!("r".repeat(601))));
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("invalid_input", "aside")
    );
}
fn many(f: &mut F, n: usize, topic: &str) {
    for i in 0..n {
        let q = json!({"op": "record", "request_id": format!("{topic}-{i}"), "agent": "lead", "session": "s1",
            "topic": topic, "kind": "order", "reading": "r", "words": format!("w{i}"),
            "said_at": format!("2026-11-16T{:02}:{:02}:00Z", i / 60, i % 60)});
        run(f, &q);
    }
}
// spec: specs/ap/request.md#R19
#[test]
fn r19_list_searches_every_page_qualified_and_writes_nothing() {
    let mut f = F::new();
    many(&mut f, 250, "big");
    many(&mut f, 3, "small");
    f.calls.clear();
    let v = run(&mut f, &json!({"op": "list", "topic": "big"}));
    assert_eq!(v["requests"].as_array().unwrap().len(), 250);
    assert_eq!(f.names(), ["search request"; 17]);
    let filter = &f.calls[0].1["where"]["all"];
    assert_eq!(
        *filter,
        json!([{"eq": ["topic", "big"]}, {"eq": ["status", "current"]}])
    );
    assert_eq!(
        (&f.calls[1].1["continuation"], &f.calls[2].1["continuation"]),
        (&json!("15"), &json!("30"))
    );
    f.calls.clear();
    run(&mut f, &json!({"op": "list"}));
    assert_eq!(
        f.calls[0].1["where"]["all"],
        json!([{"eq": ["route", "unrouted"]}, {"eq": ["status", "current"]}])
    );
    assert_eq!(f.writes(), 0);
    f.unqualified = true;
    let e = refusal(&mut f, &json!({"op": "list", "topic": "small"}));
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after),
        ("store_answer_unqualified", "list", None)
    );
}
// spec: specs/ap/request.md#R19
#[test]
fn r19_list_pages_fit_the_bound_of_one_answer_with_the_largest_heads() {
    let mut f = F::new();
    f.heavy = true;
    many(&mut f, 40, "long");
    f.calls.clear();
    let v = run(&mut f, &json!({"op": "list", "topic": "long"}));
    assert_eq!(v["requests"].as_array().unwrap().len(), 40);
    let v = run(&mut f, &json!({"op": "list"}));
    assert_eq!(v["requests"].as_array().unwrap().len(), 40);
    assert!(
        f.calls
            .iter()
            .all(|c| c.1["limit"].as_u64().unwrap() as usize * HEAD + 1_000 <= LIMIT)
    );
}
// spec: specs/ap/request.md#R20
#[test]
fn r20_list_answers_the_requests_as_stored_in_their_order() {
    let mut f = F::new();
    assert_eq!(
        run(&mut f, &json!({"op": "list", "topic": "none"})),
        json!({"requests": []})
    );
    let reading = "a | pipe\nand a \\ backslash";
    let q = |id: &str, at: &str| {
        json!({"op": "record", "request_id": id, "agent": "lead", "session": "s1",
        "topic": "walk/one", "kind": "decision", "reading": reading, "words": format!("words {id}\n"), "said_at": at})
    };
    run(&mut f, &q("b", "2026-11-16T03:00:00Z"));
    run(&mut f, &q("a", "2026-11-16T03:00:00Z"));
    run(
        &mut f,
        &with(
            q("c", "2026-11-16T02:00:00Z"),
            "route",
            json!({"intent": "open"}),
        ),
    );
    run(
        &mut f,
        &with(
            q("d", "2026-11-16T04:00:00Z"),
            "route",
            json!({"aside": "a remark"}),
        ),
    );
    run(
        &mut f,
        &with(q("e", "2026-11-16T01:00:00Z"), "topic", json!("other")),
    );
    let v = run(&mut f, &json!({"op": "list", "topic": "walk/one"}));
    let order: Vec<_> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["words"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["words d\n", "words a\n", "words b\n", "words c\n"]);
    let keys: Vec<_> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["request"].as_str().unwrap())
        .collect();
    assert!(keys[1] > keys[2], "the same second: by key, newest first");
    assert_eq!(
        v["requests"][0],
        json!({"request": keys[0], "topic": "walk/one", "kind": "decision", "said_at": "2026-11-16T04:00:00Z",
            "words_verified": false, "truncated": false, "route": "aside", "intent": null,
            "unit": null, "finding": null, "host": null, "route_reason": "a remark", "reading": reading, "words": "words d\n"})
    );
    assert_eq!(
        (
            &v["requests"][3]["intent"],
            &v["requests"][3]["route_reason"]
        ),
        (&json!("open"), &Value::Null)
    );
    let v = run(&mut f, &json!({"op": "list"}));
    let order: Vec<_> = v["requests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["words"].as_str().unwrap())
        .collect();
    assert_eq!(order, ["words e\n", "words b\n", "words a\n"]);
}
// spec: specs/ap/request.md#R21
#[test]
fn r21_list_text_prints_one_block_per_request() {
    let row = |route: &str, key: Value, reason: Value, verified: bool, truncated: bool| {
        let mut r = json!({"request": "k", "topic": "walk/one", "kind": "order", "said_at": "2026-11-16T03:04:05Z",
            "words_verified": verified, "truncated": truncated, "route": route, "intent": null,
            "unit": null, "finding": null, "host": null, "route_reason": reason, "reading": "the reading", "words": "two\nlines "});
        if ["intent", "unit", "finding", "host"].contains(&route) {
            r[route] = key;
        }
        r
    };
    let v = json!({"requests": [
        row("unrouted", Value::Null, Value::Null, true, false),
        row("intent", json!("open"), Value::Null, false, true),
        row("aside", Value::Null, json!("a remark"), true, false),
        row("unit", json!("u1"), Value::Null, true, false),
        row("finding", json!("f1"), Value::Null, true, false),
    ]});
    assert_eq!(
        text(&v),
        "2026-11-16T03:04:05Z order walk/one -> unrouted\nthe reading\ntwo\nlines \n\n\
         2026-11-16T03:04:05Z order walk/one [not verified] [truncated] -> intent open\nthe reading\ntwo\nlines \n\n\
         2026-11-16T03:04:05Z order walk/one -> aside (a remark)\nthe reading\ntwo\nlines \n\n\
         2026-11-16T03:04:05Z order walk/one -> unit u1\nthe reading\ntwo\nlines \n\n\
         2026-11-16T03:04:05Z order walk/one -> finding f1\nthe reading\ntwo\nlines \n\n"
    );
    assert_eq!(text(&json!({"requests": []})), "");
}
// spec: specs/ap/request.md#R22
#[test]
fn r22_store_busy_is_asked_again_five_times_and_nothing_else_is() {
    let mut f = F::new();
    f.busy = 5;
    run(&mut f, &rec());
    assert_eq!((f.pauses, f.writes()), (5, 6));
    let mut f = F::new();
    f.busy = 6;
    let e = refusal(&mut f, &rec());
    assert_eq!(
        (e.code.as_str(), e.after, f.pauses, f.requests().len()),
        ("store_busy", None, 5, 0)
    );
    // Another refusal is answered at once.
    let mut f = F::new();
    let e = refusal(
        &mut f,
        &with(rec(), "route", json!({"intent": "none-such"})),
    );
    assert_eq!(
        (e.code.as_str(), f.calls.len(), f.pauses),
        ("unknown_intent", 1, 0)
    );
    let mut f = F::new();
    f.cut = Some("record_request");
    assert_eq!(refusal(&mut f, &rec()).code, "process_failed");
    assert_eq!(f.calls.len(), 1);
}
// spec: specs/ap/request.md#R23
#[test]
fn r23_only_the_four_actions_write() {
    let mut f = F::new();
    let first = run(
        &mut f,
        &with(
            from("2026-11-16T03:04:05"),
            "route",
            json!({"intent": "open"}),
        ),
    );
    run(&mut f, &supersede(&first["request"], rec()));
    let q = json!({"op": "route", "request_id": "m3", "agent": "lead", "session": "s1",
        "request": run(&mut f, &json!({"op": "list", "topic": "walk/one"}))["requests"][0]["request"], "aside": "r"});
    run(&mut f, &q);
    let kinds: Vec<_> = f.calls.iter().map(|c| c.0[0].as_str()).collect();
    assert!(
        kinds
            .iter()
            .all(|k| ["action", "get", "search"].contains(k)),
        "{kinds:?}"
    );
    let actions: Vec<_> = f
        .calls
        .iter()
        .filter(|c| c.0[0] == "action")
        .map(|c| c.1["action_type"].as_str().unwrap())
        .collect();
    assert!(actions.iter().all(|a| ACTIONS.contains(a)), "{actions:?}");
    assert_eq!(actions.len(), 5);
}
#[test]
fn an_unreadable_store_answer_is_a_refusal_in_the_one_form() {
    struct Down;
    impl System for Down {
        fn call(&mut self, _: &str, _: &[String], _: &Value, _: u64) -> Answer {
            Ok(Reply {
                success: false,
                exit: None,
                stdout: vec![],
                bytes: b"not json".to_vec(),
            })
        }
    }
    let e = execute(&mut Down, None, &rec()).err().unwrap();
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after),
        ("store_answer_unreadable", "record", None)
    );
}
/// A request of `rec()` (`rq3`) routed to `route`/`member` = `value` as another writer may have left it.
fn routed_by_hand(f: &mut F, route: &str, value: Value) -> Value {
    let key = run(f, &rec())["request"].clone();
    let o = f.objects.get_mut(key.as_str().unwrap()).unwrap();
    o["route"] = json!(route);
    if !value.is_null() {
        o[route] = value;
    }
    key
}
// spec: specs/ap/request.md#R16
#[test]
fn r16_an_inherited_route_to_a_unit_or_a_finding_is_applied_again() {
    // A route written before schema 24 (`unit` or `finding`) is passed on as the `subject` of `route_request`.
    for route in ["unit", "finding"] {
        let action = "route_request";
        let mut f = F::new();
        let target = oid(route, &format!("{}1", &route[..1]));
        let old = routed_by_hand(&mut f, route, target.clone());
        let v = run(&mut f, &supersede(&old, from("2026-11-16T03:04:05")));
        let new = v["request"].as_str().unwrap();
        assert_eq!(v["route"], "applied", "{route}");
        assert_eq!(f.names().last().unwrap(), &format!("apply {action}"));
        assert_eq!(
            applied_params(&f, action),
            json!({"request": oid("request", new), "subject": target})
        );
        assert_eq!(f.calls.last().unwrap().1["request_id"], "m2-route");
        assert_eq!(
            (&f.request(new)["route"], &f.request(new)["subject"]),
            (&json!("subject"), &target)
        );
        // Repeated whole: nothing written.
        let n = f.objects.clone();
        let again = run(&mut f, &supersede(&old, from("2026-11-16T03:04:05")));
        assert_eq!(again["route"], "already_applied");
        assert!(f.objects == n);
    }
}
// spec: specs/ap/request.md#R16
#[test]
fn r16_an_inherited_subject_is_passed_on_whatever_its_type() {
    for (kind, key) in [
        ("intent", "open"),
        ("unit", "u1"),
        ("finding", "f1"),
        ("host", "h1"),
    ] {
        let mut f = F::new();
        let target = oid(kind, key);
        let old = routed_by_hand(&mut f, "subject", Value::Null);
        f.objects.get_mut(old.as_str().unwrap()).unwrap()["subject"] = target.clone();
        let v = run(&mut f, &supersede(&old, from("2026-11-16T03:04:05")));
        let new = v["request"].as_str().unwrap();
        assert_eq!(v["route"], "applied", "{kind}");
        assert_eq!(
            applied_params(&f, "route_request"),
            json!({"request": oid("request", new), "subject": target})
        );
        assert_eq!(f.request(new)["subject"], target);
    }
}
// spec: specs/ap/request.md#R18
#[test]
fn r18_each_route_applies_route_request() {
    for (member, key) in [("intent", "open"), ("unit", "u1"), ("finding", "f1")] {
        let mut f = F::new();
        let request = run(&mut f, &rec())["request"].clone();
        let q = json!({"op": "route", "request_id": "m9", "agent": "lead", "session": "s1", "request": request, member: key});
        let v = run(&mut f, &q);
        assert_eq!(
            v,
            json!({"request": request, "route": "applied"}),
            "{member}"
        );
        // The action is `route_request`, and its `subject` is the object of that type and key.
        assert_eq!(
            applied_params(&f, "route_request"),
            json!({"request": oid("request", request.as_str().unwrap()), "subject": oid(member, key)})
        );
        let stored = f.request(request.as_str().unwrap());
        assert_eq!(
            (&stored["route"], &stored["subject"]),
            (&json!("subject"), &oid(member, key))
        );
        assert!(stored.get("intent").is_none() && stored.get("unit").is_none());
    }
}
// spec: specs/ap/request.md#R18
#[test]
fn r18_route_and_the_member_route_take_a_unit_or_a_finding() {
    for (route, key, action) in [
        ("unit", "u1", "route_request"),
        ("finding", "f1", "route_request"),
    ] {
        let mut f = F::new();
        let request = run(&mut f, &rec())["request"].clone();
        let q = json!({"op": "route", "request_id": "m9", "agent": "lead", "session": "s1", "request": request, route: key});
        let v = run(&mut f, &q);
        assert_eq!(v, json!({"request": request, "route": "applied"}));
        assert_eq!(
            applied_params(&f, action),
            json!({"request": oid("request", request.as_str().unwrap()), "subject": oid(route, key)})
        );
        assert_eq!(f.calls.last().unwrap().1["request_id"], "m9-route");
        // An unknown key: the store's refusal, passed on, with nothing checked before.
        let e = refusal(
            &mut f,
            &with(
                with(q, "request_id", json!("m10")),
                route,
                json!("none-such"),
            ),
        );
        let code = "unknown_subject".to_owned();
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after),
            (code.as_str(), "route", None)
        );
        // The member `route` of `record`: no read before the record; a refusal after it says so.
        let mut f = F::new();
        let v = run(&mut f, &with(rec(), "route", json!({route: key})));
        assert_eq!(v["route"], "applied");
        assert_eq!(
            f.names(),
            [
                "apply record_request",
                "search request",
                &format!("apply {action}")
            ]
        );
        assert_eq!(f.request("rq3")["subject"], oid(route, key));
        let mut f = F::new();
        let e = refusal(&mut f, &with(rec(), "route", json!({route: "none-such"})));
        assert_eq!(
            (e.code.as_str(), e.after, e.request.as_deref()),
            (code.as_str(), Some("record"), Some("rq3"))
        );
    }
}
// spec: specs/ap/request.md#R24
#[test]
fn r24_a_route_the_verb_does_not_know_is_refused_never_read_as_unrouted() {
    let mut f = F::new();
    let old = routed_by_hand(&mut f, "elsewhere", Value::Null);
    let e = refusal(&mut f, &supersede(&old, from("2026-11-16T03:04:05")));
    let new = f
        .requests()
        .iter()
        .find(|r| r.1["status"] == "current")
        .unwrap()
        .0
        .clone();
    assert_eq!(
        (
            e.code.as_str(),
            e.field.as_str(),
            &e.detail,
            e.after,
            e.request.as_deref()
        ),
        (
            "route_unknown",
            "supersedes",
            &json!("elsewhere"),
            Some("supersede"),
            Some(new.as_str())
        )
    );
    assert_eq!(f.names().last().unwrap(), "search request");
    // The same call with a route finishes it.
    let q = with(
        from("2026-11-16T03:04:05"),
        "route",
        json!({"aside": "routed by hand"}),
    );
    let v = run(&mut f, &supersede(&old, q));
    assert_eq!(
        (v["record"].as_str(), v["route"].as_str()),
        (Some("already_applied"), Some("applied"))
    );
    assert_eq!(f.request(&new)["route"], "aside");
}
// spec: specs/ap/request.md#R20
#[test]
fn r20_list_names_the_unit_or_finding_a_request_is_routed_to() {
    let mut f = F::new();
    let q = |id: &str, at: &str, route: Value| {
        let q = json!({"op": "record", "request_id": id, "agent": "lead", "session": "s1",
            "topic": "walk/one", "kind": "order", "reading": "r", "words": id, "said_at": at});
        with(q, "route", route)
    };
    run(
        &mut f,
        &q("a", "2026-11-16T03:00:00Z", json!({"unit": "u1"})),
    );
    run(
        &mut f,
        &q("b", "2026-11-16T02:00:00Z", json!({"finding": "f1"})),
    );
    let v = run(&mut f, &json!({"op": "list", "topic": "walk/one"}));
    let pick = |r: &Value| {
        (
            r["route"].clone(),
            r["intent"].clone(),
            r["unit"].clone(),
            r["finding"].clone(),
        )
    };
    assert_eq!(
        pick(&v["requests"][0]),
        (json!("unit"), Value::Null, json!("u1"), Value::Null)
    );
    assert_eq!(
        pick(&v["requests"][1]),
        (json!("finding"), Value::Null, Value::Null, json!("f1"))
    );
    assert!(text(&v).contains(" -> unit u1\n") && text(&v).contains(" -> finding f1\n"));
}
// spec: specs/ap/request.md#R20
#[test]
fn r20_list_names_a_stored_subject_by_its_type_and_a_stored_route_as_it_is() {
    let mut f = F::new();
    // A route written before schema 24 is listed as stored; a route `subject` by the subject's type.
    let mut routed = |id: &str, route: &str, member: &str, to: Value| {
        let key = run(&mut f, &with(rec(), "request_id", json!(id)))["request"].clone();
        let o = f.objects.get_mut(key.as_str().unwrap()).unwrap();
        o["route"] = json!(route);
        o[member] = to;
        key
    };
    let old = routed("m1", "unit", "unit", oid("unit", "u1"));
    let host = routed("m2", "subject", "subject", oid("host", "h1"));
    let intent = routed("m3", "subject", "subject", oid("intent", "open"));
    let v = run(&mut f, &json!({"op": "list", "topic": "walk/one"}));
    let row = |k: &Value| {
        v["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["request"] == *k)
            .unwrap()
            .clone()
    };
    let pick = |r: Value| {
        [
            &r["route"],
            &r["intent"],
            &r["unit"],
            &r["finding"],
            &r["host"],
        ]
        .map(Value::clone)
    };
    let n = Value::Null;
    assert_eq!(
        pick(row(&old)),
        [json!("unit"), n.clone(), json!("u1"), n.clone(), n.clone()]
    );
    assert_eq!(
        pick(row(&host)),
        [json!("host"), n.clone(), n.clone(), n.clone(), json!("h1")]
    );
    assert_eq!(
        pick(row(&intent)),
        [json!("intent"), json!("open"), n.clone(), n.clone(), n]
    );
    let shown = text(&v);
    assert!(
        shown.contains(" -> host h1\n")
            && shown.contains(" -> intent open\n")
            && shown.contains(" -> unit u1\n")
    );
}

/// A line of a session record: a prompt the user typed at `t` (`origin.kind` `human`).
fn typed(t: &str, words: &str) -> Value {
    json!({"type": "user", "timestamp": t, "sessionId": "sess-1", "origin": {"kind": "human"},
        "message": {"role": "user", "content": words}})
}
/// A line of an answer at `t`.
fn answer(t: &str) -> Value {
    json!({"type": "assistant", "timestamp": t, "message": {"role": "assistant", "content": "an answer"}})
}
fn lines(v: &[Value]) -> Vec<u8> {
    v.iter()
        .map(|l| format!("{l}\n"))
        .collect::<String>()
        .into_bytes()
}
/// The record the hook's input names, under the fake's home.
fn hooked() -> String {
    format!("{DIR}hooked.jsonl")
}
/// A fake whose record `hooked()` holds `record`.
fn holding(record: &[Value]) -> F {
    let mut f = F::new();
    f.files.insert(hooked(), lines(record));
    f
}
/// The input of `UserPromptSubmit` for `prompt`, with members of the CLI the verb does not read.
fn submitted(prompt: &str) -> Value {
    json!({"hook_event_name": "UserPromptSubmit", "session_id": "sess-1", "transcript_path": hooked(),
        "cwd": "/w/work/walk-topic/wt/lifecycle-platform", "permission_mode": "default", "prompt": prompt})
}
fn stopped(session: &str) -> Value {
    json!({"hook_event_name": "Stop", "session_id": session, "transcript_path": hooked(),
        "cwd": "/w/work/walk-topic", "stop_hook_active": false})
}
/// The line of 3f for `recorded`.
fn recorded(key: &str, at: &str) -> String {
    format!(
        "ap request: recorded {key} (verified, unrouted) by the hook. Do not record this message again: route it \
         (op route, request {key}), or supersede it with your kind and reading and \
         \"words_from\":{{\"record\":\"{}\",\"at\":\"{at}\"}}.",
        hooked()
    )
}
/// The line of R27 (f) for a request recorded unverified.
fn unverified(key: &str) -> String {
    format!(
        "ap request: recorded {key} (unverified, unrouted) by the hook. Do not record this message again: route it \
         (op route, request {key}), or supersede it with your kind and reading."
    )
}
/// The line of 3f for `not recorded`; the record named when it is admitted.
fn not_recorded(code: &str, record: Option<&str>) -> String {
    let tail = record.map_or(String::new(), |r| format!("; its session record is {r}"));
    format!(
        "ap request: not recorded by the hook ({code}). If this message is the user's, record it with ap request{tail}."
    )
}
const T: &str = "2026-11-16T05:00:00.250Z";
const AT: &str = "2026-11-16T05:00:00";
// spec: specs/ap/request.md#R25
#[test]
fn r25_only_a_record_under_the_users_claude_projects_gives_verified_words() {
    // Refused whether or not the file exists and whatever it holds, before any call to the store.
    let refused = |f: &mut F, record: &str| {
        let mut q = from("2026-11-16T03:04:05");
        q["words_from"]["record"] = json!(record);
        let e = refusal(f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after),
            ("invalid_input", "words_from.record", None),
            "{record}"
        );
        assert!(f.calls.is_empty(), "{record}");
    };
    for record in [
        "/tmp/session.jsonl".to_owned(),
        "/home/other/.claude/projects/-w-work-walk/session.jsonl".to_owned(),
        format!("{HOME}/.claude/projects/../projects/-w-work-walk/session.jsonl"),
        format!("{DIR}../-w-work-walk/session.jsonl"),
        format!("{DIR}./session.jsonl"),
        format!("{HOME}/.claude/projects//session.jsonl"),
        format!("{HOME}/.claude/projects/"),
        format!("{HOME}/.claude/projects"),
        format!("{DIR}session.jsonl/"),
        format!("{DIR}sess\u{7f}ion.jsonl"),
        format!("{DIR}sess\nion.jsonl"),
        format!("{HOME}/.claude/session.jsonl"),
        format!("{HOME}x/.claude/projects/-w-work-walk/session.jsonl"),
    ] {
        let mut f = F::new();
        f.files.insert(record.clone(), RECORD.to_vec());
        refused(&mut f, &record);
    }
    // At most 400 bytes.
    let long = format!("{DIR}{}", "s".repeat(400 - DIR.len()));
    let longer = format!("{long}s");
    let mut f = F::new();
    f.files.insert(long.clone(), RECORD.to_vec());
    f.files.insert(longer.clone(), RECORD.to_vec());
    refused(&mut f, &longer);
    let mut q = from("2026-11-16T03:04:05");
    q["words_from"]["record"] = json!(long);
    assert_eq!(run(&mut f, &q)["words_verified"], true);
    // No home: nothing is admitted.
    let mut f = F::new();
    f.home = None;
    refused(&mut f, PATH);
    // The home of the port, with or without a final `/`, not another.
    let mut f = F::new();
    f.home = Some("/home/other".into());
    refused(&mut f, PATH);
    let mut f = F::new();
    f.home = Some(format!("{HOME}/").into());
    assert_eq!(
        run(&mut f, &from("2026-11-16T03:04:05"))["words_verified"],
        true
    );
    // The admitted path, taken by `record` and by `supersede`.
    let mut f = F::new();
    let first = run(&mut f, &from("2026-11-16T03:04:05"));
    assert_eq!(applied_params(&f, "record_request")["record"], PATH);
    let mut sup = supersede(&first["request"], from("2026-11-16T03:04:07"));
    let v = run(&mut f, &sup);
    assert_eq!(
        (
            &v["words_verified"],
            &applied_params(&f, "supersede_request")["record"]
        ),
        (&json!(true), &json!(PATH))
    );
    f.files.insert("/tmp/session.jsonl".into(), RECORD.to_vec());
    sup["words_from"]["record"] = json!("/tmp/session.jsonl");
    sup["request_id"] = json!("m3");
    let writes = f.writes();
    let e = refusal(&mut f, &sup);
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), e.after),
        ("invalid_input", "words_from.record", None)
    );
    assert_eq!(f.writes(), writes);
    // The same file as typed words is stored, not verified.
    let mut f = F::new();
    f.files.insert("/tmp/words.txt".into(), b"typed".to_vec());
    run(
        &mut f,
        &with(
            without(rec(), "words"),
            "words_file",
            json!("/tmp/words.txt"),
        ),
    );
    assert_eq!(
        applied_params(&f, "record_request")["words_verified"],
        false
    );
    let listed = run(&mut f, &json!({"op": "list", "topic": "walk/one"}));
    assert!(
        text(&listed)
            .starts_with("2026-11-16T03:04:05Z order walk/one [not verified] -> unrouted\n")
    );
}
// spec: specs/ap/request.md#R26
#[test]
fn r26_a_hooks_input_is_its_own_form_and_unknown_events_do_nothing() {
    // An unknown event: nothing printed, no file read, no call.
    for event in ["SessionStart", "PreToolUse", "", "Stop "] {
        let mut f = holding(&[typed(T, "hello")]);
        let q = with(submitted("hello"), "hook_event_name", json!(event));
        assert!(is_hook(&q));
        assert_eq!(hook(&mut f, None, &q), None, "{event}");
        assert_eq!((f.calls.len(), f.reads.get()), (0, 0), "{event}");
    }
    // Members the verb does not read are ignored, whatever they hold.
    let mut f = holding(&[typed(T, "hello")]);
    let mut q = submitted("hello");
    q["permission_mode"] = json!({"nested": [1, 2]});
    q["a_member_of_a_later_version"] = json!(null);
    q["op_like"] = json!("record");
    assert_eq!(hook(&mut f, None, &q), Some(recorded("rq3", AT)));
    // `--store` is forwarded.
    let mut f = holding(&[typed(T, "hello")]);
    hook(&mut f, Some("/s/store"), &submitted("hello")).unwrap();
    assert!(!f.stores.is_empty());
    assert!(f.stores.iter().all(|s| s.as_deref() == Some("/s/store")));
    // An object with `op` and `hook_event_name` is no hook's input: its `op` refuses the member.
    for q in [
        json!({"op": "list", "hook_event_name": "Stop"}),
        with(rec(), "hook_event_name", json!("UserPromptSubmit")),
    ] {
        assert!(!is_hook(&q));
        let mut f = F::new();
        let e = refusal(&mut f, &q);
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after),
            ("invalid_input", "hook_event_name", None)
        );
        assert!(f.calls.is_empty());
    }
    // A `hook_event_name` that is no string is no hook's input either.
    let q = json!({"hook_event_name": 1});
    assert!(!is_hook(&q));
    assert_eq!(refusal(&mut F::new(), &q).field, "op");
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_a_typed_prompt_is_recorded_verified_and_unrouted() {
    let mut f = holding(&[
        typed("2026-11-16T04:00:00.0Z", "an earlier prompt"),
        answer("2026-11-16T04:00:01.0Z"),
        typed(T, "do \"this\"\n가나다"),
        // An answer of a sub-agent is no answer of the turn.
        json!({"type": "assistant", "timestamp": "2026-11-16T05:00:01.0Z", "isSidechain": true, "message": {"content": "x"}}),
    ]);
    let line = hook(&mut f, None, &submitted("do \"this\"\n가나다"));
    assert_eq!(line, Some(recorded("rq3", AT)));
    assert_eq!(
        f.names(),
        [
            "apply record_request",
            "search request",
            "search intent",
            "search request"
        ]
    );
    let action = &f.calls[0].1;
    assert_eq!(
        (&action["request_id"], &action["agent"], &action["session"]),
        (
            &json!("hook-7602eec8756b29f8660e7dc1097437c9ea9c33f5-record"),
            &json!("hook"),
            &json!("sess-1")
        )
    );
    assert_eq!(
        action["parameters"],
        json!({"words": "do \"this\"\n가나다", "words_verified": true, "truncated": false,
            "reading": "Recorded by the hook of the CLI; kind and reading are not yet an agent's.",
            "kind": "order", "topic": "walk-topic", "said_at": "2026-11-16T05:00:00Z", "session": "sess-1",
            "record": hooked(), "runtime": "claude"})
    );
    let stored = f.request("rq3");
    assert_eq!(
        (&stored["route"], &stored["status"]),
        (&json!("unrouted"), &json!("current"))
    );
    // The agent's supersede with the given `words_from` reads the same words.
    let q = json!({"op": "supersede", "request": "rq3", "request_id": "m9", "agent": "lead", "session": "sess-1",
        "topic": "walk-topic", "kind": "decision", "reading": "an agent's reading",
        "words_from": {"record": hooked(), "at": AT}, "route": {"aside": "an example"}});
    let v = run(&mut f, &q);
    assert_eq!(
        (v["words_verified"].clone(), v["route"].clone()),
        (json!(true), json!("applied"))
    );
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_the_topic_is_the_task_directory_else_the_last_component() {
    for (cwd, topic) in [
        (
            json!("/w/work/walk-topic/wt/lifecycle-platform"),
            "walk-topic",
        ),
        (json!("/w/work/walk-topic"), "walk-topic"),
        (json!("/w/work"), "work"),
        (json!("/w/workshop/a/b"), "b"),
        (json!("/srv/some dir/가나"), "------"),
        (json!("/w/work/a:b.c_d-e/x"), "a:b.c_d-e"),
        (json!(format!("/w/work/{}", "t".repeat(130))), "t"),
        (json!("/"), "hook"),
        (json!(5), "hook"),
        (Value::Null, "hook"),
    ] {
        let mut f = holding(&[typed(T, "hello")]);
        let q = match cwd.clone() {
            Value::Null => without(submitted("hello"), "cwd"),
            c => with(submitted("hello"), "cwd", c),
        };
        assert_eq!(hook(&mut f, None, &q), Some(recorded("rq3", AT)), "{cwd}");
        let got = applied_params(&f, "record_request")["topic"].clone();
        let want = if topic == "t" {
            "t".repeat(120)
        } else {
            topic.to_owned()
        };
        assert_eq!(got, json!(want), "{cwd}");
    }
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_an_input_out_of_form_is_not_recorded_as_invalid_input() {
    let path = hooked();
    for (q, record) in [
        (
            with(submitted("hello"), "session_id", json!("a b")),
            Some(path.as_str()),
        ),
        (
            with(submitted("hello"), "session_id", json!("s".repeat(65))),
            Some(path.as_str()),
        ),
        (
            without(submitted("hello"), "session_id"),
            Some(path.as_str()),
        ),
        (
            with(submitted("hello"), "prompt", json!("")),
            Some(path.as_str()),
        ),
        (
            with(submitted("hello"), "prompt", json!(["hello"])),
            Some(path.as_str()),
        ),
        (without(submitted("hello"), "prompt"), Some(path.as_str())),
        (
            with(
                submitted("hello"),
                "transcript_path",
                json!("/tmp/hooked.jsonl"),
            ),
            None,
        ),
        (
            with(
                submitted("hello"),
                "transcript_path",
                json!(format!("{DIR}../hooked.jsonl")),
            ),
            None,
        ),
        (without(submitted("hello"), "transcript_path"), None),
    ] {
        let mut f = holding(&[typed(T, "hello")]);
        f.files
            .insert("/tmp/hooked.jsonl".into(), lines(&[typed(T, "hello")]));
        assert_eq!(
            hook(&mut f, None, &q),
            Some(not_recorded("invalid_input", record)),
            "{q}"
        );
        assert!(f.calls.is_empty(), "{q}");
    }
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_a_prompt_the_record_does_not_hold_as_a_human_line_now_is_recorded_unverified() {
    let human_meta = with(typed(T, "hello"), "isMeta", json!(true));
    let sidechain = with(typed(T, "hello"), "isSidechain", json!(true));
    let no_origin = without(typed(T, "hello"), "origin");
    let other_origin = with(
        typed(T, "hello"),
        "origin",
        json!({"kind": "task-notification"}),
    );
    let queued = json!({"type": "queue-operation", "timestamp": T, "operation": "enqueue", "content": "hello"});
    let blocks = with(
        typed(T, "x"),
        "message",
        json!({"role": "user", "content": [{"type": "text", "text": "hello"}]}),
    );
    let bad_time = with(
        typed(T, "hello"),
        "timestamp",
        json!("2026-11-16 05:00:00Z"),
    );
    let cases: Vec<(&str, Option<Vec<Value>>)> = vec![
        // The first prompt of a session: the record does not exist yet.
        ("absent", None),
        ("empty", Some(vec![])),
        ("other text", Some(vec![typed(T, "hello!")])),
        ("no origin", Some(vec![no_origin])),
        ("another origin", Some(vec![other_origin])),
        ("isMeta", Some(vec![human_meta])),
        ("sidechain", Some(vec![sidechain])),
        ("queued", Some(vec![queued])),
        ("blocks", Some(vec![blocks])),
        ("bad time", Some(vec![bad_time])),
        // An earlier line with the same text, no request of the hook names it, and an answer follows.
        (
            "answered",
            Some(vec![typed(T, "hello"), answer("2026-11-16T05:00:02.0Z")]),
        ),
        (
            "answered then other",
            Some(vec![
                typed(T, "hello"),
                answer("2026-11-16T05:00:02.0Z"),
                typed("2026-11-16T05:01:00.0Z", "next"),
            ]),
        ),
    ];
    for (name, record) in cases {
        let mut f = F::new();
        if let Some(record) = record {
            f.files.insert(hooked(), lines(&record));
        }
        assert_eq!(
            hook(&mut f, None, &submitted("hello")),
            Some(unverified("rq3")),
            "{name}"
        );
        let p = applied_params(&f, "record_request");
        assert_eq!(
            (&p["words"], &p["words_verified"], &p["said_at"]),
            (&json!("hello"), &json!(false), &json!(NOW)),
            "{name}"
        );
        assert!(p.get("record").is_none(), "{name}");
        assert_eq!(f.requests().len(), 1, "{name}");
    }
    // The last such line counts: an answered earlier one, then the same text again unanswered.
    let mut f = holding(&[
        typed("2026-11-16T04:00:00.0Z", "hello"),
        answer("2026-11-16T04:00:01.0Z"),
        typed(T, "hello"),
    ]);
    assert_eq!(
        hook(&mut f, None, &submitted("hello")),
        Some(recorded("rq3", AT))
    );
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_pre_flush_human_prompt_records_at_wall_and_non_human_inputs_skip() {
    // No line of the prompt in the record: recorded unverified at the port's wall second.
    let cases: Vec<(&str, Option<Vec<Value>>, &str)> = vec![
        ("absent", None, "hello"),
        ("empty", Some(vec![]), "hello"),
        (
            "answered earlier turn",
            Some(vec![typed(T, "hello"), answer("2026-11-16T05:00:02.0Z")]),
            "hello",
        ),
        ("path prompt", None, "/home/x/file.rs is broken"),
        ("pasted content", None, "<pasted_content>x</pasted_content>"),
    ];
    for (name, record, prompt) in cases {
        let mut f = F::new();
        if let Some(record) = record {
            f.files.insert(hooked(), lines(&record));
        }
        assert_eq!(
            hook(&mut f, None, &submitted(prompt)),
            Some(unverified("rq3")),
            "{name}"
        );
        let p = applied_params(&f, "record_request");
        assert_eq!(
            (
                &p["words"],
                &p["words_verified"],
                &p["said_at"],
                &p["runtime"]
            ),
            (&json!(prompt), &json!(false), &json!(NOW), &json!("claude")),
            "{name}"
        );
        assert!(p.get("record").is_none(), "{name}");
        let id = f.calls[0].1["request_id"].as_str().unwrap().to_owned();
        assert_eq!(
            id, "hook-75ec691436b53573dcd4d8fd55b7c803b3137722-record",
            "{name}"
        );
        assert_eq!(
            f.names(),
            [
                "apply record_request",
                "search request",
                "search intent",
                "search request"
            ],
            "{name}"
        );
        // A second identical prompt in that second is not recorded again.
        f.calls.clear();
        assert_eq!(
            hook(&mut f, None, &submitted(prompt)),
            Some(not_recorded("words_not_found", Some(&hooked()))),
            "{name}"
        );
        assert_eq!(f.names(), ["apply record_request"], "{name}");
        assert_eq!(f.requests().len(), 1, "{name}");
        // One with other words in that second ends with the store's code.
        assert_eq!(
            hook(&mut f, None, &submitted("other words")),
            Some(not_recorded("request_id_reused", Some(&hooked()))),
            "{name}"
        );
        assert_eq!(f.requests().len(), 1, "{name}");
    }
    // A subagent's prompt and a slash command: not recorded (words_not_found), no read, no call.
    let not_recorded_skipped = [
        ("agent_id", "hello"),
        ("/compact", "/compact"),
        ("/plugin:cmd and blanks", "/plugin:cmd \n "),
        ("/etc", "/etc"),
    ];
    for (name, prompt) in not_recorded_skipped {
        let mut f = holding(&[typed(T, prompt)]);
        let mut q = submitted(prompt);
        if name == "agent_id" {
            q["agent_id"] = json!("agent-1");
        }
        assert_eq!(
            hook(&mut f, None, &q),
            Some(not_recorded("words_not_found", Some(&hooked()))),
            "{name}"
        );
        assert_eq!((f.reads.get(), f.calls.len()), (0, 0), "{name}");
    }
    // Harness and channel envelopes (notifications): print nothing (None), no read, no call.
    let silent_envelopes = [
        (
            "task-notification",
            "<task-notification>done</task-notification>",
        ),
        ("event", "<event kind=\"x\">y</event>"),
        ("agent-message", "<agent-message>hi</agent-message>"),
        ("command-message", "<command-message>x</command-message>"),
        (
            "local-command",
            "<local-command-stdout>x</local-command-stdout>",
        ),
    ];
    for (name, prompt) in silent_envelopes {
        let mut f = holding(&[typed(T, prompt)]);
        let q = submitted(prompt);
        assert_eq!(hook(&mut f, None, &q), None, "{name}");
        assert_eq!((f.reads.get(), f.calls.len()), (0, 0), "{name}");
    }
    // A null `agent_id` is no subagent's.
    let mut q = submitted("hello");
    q["agent_id"] = Value::Null;
    let mut f = F::new();
    assert_eq!(hook(&mut f, None, &q), Some(unverified("rq3")));
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_a_message_of_the_general_lead_prints_nothing_and_reads_and_calls_nothing() {
    // `ORCH` then the end or a byte that is no ASCII letter, digit or `_`: skipped as an envelope.
    for prompt in [
        "ORCH",
        "ORCH 14:43Z: start the unit",
        "ORCH:\ngo",
        "ORCH-1",
        "ORCH\tx",
    ] {
        let mut f = holding(&[typed(T, prompt)]);
        assert_eq!(hook(&mut f, None, &submitted(prompt)), None, "{prompt:?}");
        assert_eq!((f.reads.get(), f.calls.len()), (0, 0), "{prompt:?}");
    }
    // A longer word, another case or a leading byte is a prompt as any other: recorded.
    for prompt in [
        "ORCHESTRA plays",
        "ORCH_x",
        "ORCH1 go",
        "orch go",
        "Orch go",
        " ORCH go",
    ] {
        let mut f = holding(&[typed(T, prompt)]);
        let line = hook(&mut f, None, &submitted(prompt)).unwrap();
        assert!(
            line.starts_with("ap request: recorded "),
            "{prompt:?} {line}"
        );
        assert!(line.contains("(verified, unrouted)"), "{prompt:?} {line}");
    }
    // `words_from` still reads such a message: an agent records it with `ap request` when it is the user's.
    assert_eq!(
        from_record_words(&lines(&[typed(T, "ORCH go")]), AT),
        "ORCH go"
    );
    // The Antigravity `PreInvocation` hook skips it too: `{}`, no call to the store.
    let mut f = F::new();
    let pre = json!({"hookEventName": "PreInvocation", "conversationId": "conv-9",
        "lastUserInput": "ORCH 14:43Z: go", "cwd": "/work/ws-v4"});
    assert_eq!(ap::request::hook(&mut f, None, &pre).unwrap(), "{}");
    assert_eq!((f.reads.get(), f.calls.len()), (0, 0));
}
// spec: specs/ap/request.md#R7
#[test]
fn r7_envelopes_and_non_human_lines_do_not_count_and_a_human_queued_command_does() {
    let enqueue = |t: &str, c: &str| json!({"type": "queue-operation", "timestamp": t, "operation": "enqueue", "content": c});
    let at = "2026-11-16T05:00:00";
    // An `<event ...>` enqueue beside a human enqueue in one second is no ambiguity.
    let rec = lines(&[
        enqueue("2026-11-16T05:00:00.100Z", "<event kind=\"x\">y</event>"),
        enqueue("2026-11-16T05:00:00.200Z", "a human words"),
        json!({"type": "attachment", "timestamp": "2026-11-16T05:00:01.200Z",
            "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                "prompt": "a human words"}}),
    ]);
    assert_eq!(from_record_words(&rec, at), "a human words");
    // User lines of a task notification or of the harness do not count.
    let notified = with(
        typed("2026-11-16T05:00:00.300Z", "note"),
        "origin",
        json!({"kind": "task-notification"}),
    );
    let harness = with(
        typed("2026-11-16T05:00:00.400Z", "harness"),
        "rowSource",
        json!("harness"),
    );
    let rec = lines(&[notified, harness, typed(T, "the human")]);
    assert_eq!(from_record_words(&rec, at), "the human");
    // A human queued_command attachment counts; one of another origin or with an envelope does not.
    let queued = |origin: Value, prompt: &str| {
        json!({"type": "attachment", "timestamp": "2026-11-16T05:00:00.500Z",
            "attachment": {"type": "queued_command", "origin": origin, "prompt": prompt}})
    };
    let rec = lines(&[
        queued(json!({"kind": "human"}), "queued words"),
        queued(json!({"kind": "task-notification"}), "other"),
        queued(
            json!({"kind": "human"}),
            "<task-notification>x</task-notification>",
        ),
    ]);
    assert_eq!(from_record_words(&rec, at), "queued words");
}
/// The words `ap request` reads from a record at `at`, through a `record` call.
fn from_record_words(record: &[u8], at: &str) -> String {
    let mut f = F::new();
    f.files.insert(PATH.into(), record.to_vec());
    run(&mut f, &from(at));
    applied_params(&f, "record_request")["words"]
        .as_str()
        .unwrap()
        .to_owned()
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_two_strings_in_the_lines_second_are_ambiguous() {
    for other in [
        json!({"type": "user", "timestamp": "2026-11-16T05:00:00.900Z", "message": {"content": "another"}}),
        json!({"type": "queue-operation", "timestamp": "2026-11-16T05:00:00.100Z", "operation": "enqueue", "content": "another"}),
    ] {
        let mut f = holding(&[other.clone(), typed(T, "hello")]);
        assert_eq!(
            hook(&mut f, None, &submitted("hello")),
            Some(not_recorded("words_ambiguous", Some(&hooked()))),
            "{other}"
        );
        assert!(f.calls.is_empty());
    }
    // The same string twice in the second (a line and its queued copy) is one.
    let queued = json!({"type": "queue-operation", "timestamp": T, "operation": "enqueue", "content": "hello"});
    let mut f = holding(&[queued, typed(T, "hello")]);
    assert_eq!(
        hook(&mut f, None, &submitted("hello")),
        Some(recorded("rq3", AT))
    );
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_a_line_that_has_its_request_is_not_recorded_again() {
    // The same input twice: the second call sends the same action, which creates nothing.
    let mut f = holding(&[typed(T, "hello")]);
    let q = submitted("hello");
    assert_eq!(hook(&mut f, None, &q), Some(recorded("rq3", AT)));
    let first = f.calls[0].1.clone();
    f.calls.clear();
    assert_eq!(
        hook(&mut f, None, &q),
        Some(not_recorded("words_not_found", Some(&hooked())))
    );
    assert_eq!(f.names(), ["apply record_request"]);
    assert_eq!(f.calls[0].1, first);
    assert_eq!(f.requests().len(), 1);
    // An earlier line with the same text whose request is current and unrouted, then routed: a new
    // message with that text the record does not hold yet is not recorded, with one call each.
    for route in [
        None,
        Some(json!({"aside": "done"})),
        Some(json!({"intent": "open"})),
    ] {
        let mut f = holding(&[typed(T, "hello")]);
        hook(&mut f, None, &submitted("hello")).unwrap();
        if let Some(route) = route.clone() {
            let mut q = json!({"op": "route", "request_id": "r1", "agent": "lead", "session": "sess-1", "request": "rq3"});
            q.as_object_mut()
                .unwrap()
                .extend(route.as_object().unwrap().clone());
            run(&mut f, &q);
        }
        f.calls.clear();
        assert_eq!(
            hook(&mut f, None, &submitted("hello")),
            Some(not_recorded("words_not_found", Some(&hooked()))),
            "{route:?}"
        );
        assert_eq!(f.calls.len(), 1, "{route:?}");
        assert_eq!(f.requests().len(), 1, "{route:?}");
    }
}
// spec: specs/ap/request.md#R27
#[test]
fn r27_a_prompt_over_the_bound_is_stored_cut_and_truncated() {
    let said = format!("{}가", "x".repeat(3_999)) + &"y".repeat(30_000);
    let mut f = holding(&[typed(T, &said)]);
    assert_eq!(
        hook(&mut f, None, &submitted(&said)),
        Some(recorded("rq3", AT))
    );
    let p = applied_params(&f, "record_request");
    assert_eq!(
        (&p["words"], &p["truncated"], &p["words_verified"]),
        (&json!("x".repeat(3_999)), &json!(true), &json!(true))
    );
}
/// The line Claude Code writes for the slash command `name` with `args` (none: no `<command-args>`).
fn commanded(t: &str, name: &str, args: Option<&str>) -> Value {
    let args = args.map_or(String::new(), |a| {
        format!("\n<command-args>{a}</command-args>")
    });
    let short = name.trim_start_matches('/');
    typed(
        t,
        &format!(
            "<command-message>{short}</command-message>\n<command-name>{name}</command-name>{args}"
        ),
    )
}
/// The hook reading, with the command's name for the words of a command.
fn hook_reading(command: Option<&str>) -> String {
    let base = "Recorded by the hook of the CLI; kind and reading are not yet an agent's.";
    command.map_or(base.to_owned(), |c| format!("{base} Command: {c}."))
}
/// A fixed UTC wall time for the fake host port.
fn wall_at(at: &str) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(ap::watch::epoch(at).unwrap())
}
/// The message of an Antigravity `PreInvocation` answer.
fn injected(f: &mut F, record: &str, said: &str) -> String {
    let pre = json!({"hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": said, "transcriptPath": record, "cwd": "/w/work/walk-topic"});
    let v: Value = serde_json::from_str(&hook(f, None, &pre).unwrap()).unwrap();
    v["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}
fn agy_record() -> String {
    let home = F::new().home.unwrap();
    format!(
        "{}/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript.jsonl",
        home.to_str().unwrap()
    )
}
fn agy_history_path(record: &str) -> String {
    let (before, _) = record.split_once("/brain/").unwrap();
    format!("{before}/history.jsonl")
}
fn agy_conv_of(record: &str) -> &str {
    let (_, rest) = record.split_once("/brain/").unwrap();
    rest.split('/').next().unwrap()
}
fn agy_full_path(record: &str) -> String {
    let (dir, _) = record.rsplit_once('/').unwrap();
    format!("{dir}/transcript_full.jsonl")
}
fn agy_history_entry(conv: &str, display: &str, at: &str, as_string: bool) -> Value {
    let stamp = if at.len() == 19 {
        format!("{at}Z")
    } else {
        at.to_owned()
    };
    let ms = ap::watch::epoch(&stamp).unwrap() * 1000;
    let ts = if as_string {
        json!(ms.to_string())
    } else {
        json!(ms)
    };
    json!({"display": display, "timestamp": ts, "workspace": "/w/work", "conversationId": conv})
}
fn push_agy_history(f: &mut F, record: &str, display: &str, at: &str) {
    let path = agy_history_path(record);
    let conv = agy_conv_of(record).to_owned();
    let mut line = serde_json::to_vec(&agy_history_entry(&conv, display, at, true)).unwrap();
    line.push(b'\n');
    f.files.entry(path).or_default().extend(line);
}
// spec: specs/ap/request.md#R33
// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn r33_the_words_after_a_command_are_recorded_and_verified_at_stop() {
    let said = "review the <b>plan</b> & the \"proof\"\nthen report";
    let prompt = format!("/claude-print  {said} \n");
    // Before the record holds the line: unverified, the whole prompt, and no command in the reading.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted(&prompt)),
        Some(unverified("rq3"))
    );
    let row = f.request("rq3").clone();
    assert_eq!(row["words"], prompt);
    assert_eq!(row["reading"], hook_reading(None));
    assert_eq!(
        (&row["kind"], &row["words_verified"]),
        (&json!("order"), &json!(false))
    );
    // `Stop` finds the line of the command, also after a queued copy, which stands as it was typed.
    let queued = json!({"type": "queue-operation", "operation": "enqueue", "timestamp": T, "content": prompt});
    let new = at_stop(
        &mut f,
        &[
            queued,
            commanded(T, "/claude-print", Some(said)),
            answer(NOW),
        ],
    );
    assert_eq!(f.request("rq3")["status"], "superseded");
    assert_eq!(
        (&new["words"], &new["words_verified"]),
        (&json!(said), &json!(true))
    );
    assert_eq!(new["reading"], hook_reading(Some("/claude-print")));
    // The record holds the line already: verified at once; a line break ends the name too.
    let mut f = holding(&[commanded(T, "/plugin:cmd", Some("go on"))]);
    assert_eq!(
        hook(&mut f, None, &submitted("/plugin:cmd\ngo on")),
        Some(recorded("rq3", AT))
    );
    assert_eq!(f.request("rq3")["words"], "go on");
    // The same words typed without the command, or after another one, are another message.
    for other in [typed(T, "go on"), commanded(T, "/lead", Some("go on"))] {
        let mut f = holding(&[other]);
        assert_eq!(
            hook(&mut f, None, &submitted("/plugin:cmd go on")),
            Some(unverified("rq3"))
        );
    }
    // The name is masked and cut as it goes into the reading.
    let token = format!("ghp_{}", invented_run(36));
    let mut f = holding(&[commanded(T, &format!("/{token}"), Some("go"))]);
    hook(&mut f, None, &submitted(&format!("/{token} go"))).unwrap();
    let reading = f.request("rq3")["reading"].as_str().unwrap().to_owned();
    assert!(!reading.contains(&token), "{reading}");
    assert!(reading.contains(" Command: /"), "{reading}");
    let long = format!("/{}", "a:".repeat(900));
    let mut f = holding(&[commanded(T, &long, Some("go"))]);
    hook(&mut f, None, &submitted(&format!("{long} go"))).unwrap();
    let reading = f.request("rq3")["reading"].as_str().unwrap().to_owned();
    assert!(reading.contains(" Command: /a:"), "{reading}");
    assert!(reading.len() < 200, "{reading}");
}
/// The one current request after `Stop` of Claude Code read a record of `held`.
fn at_stop(f: &mut F, held: &[Value]) -> Value {
    f.files.insert(hooked(), lines(held));
    hook(f, None, &stopped("sess-1")).unwrap();
    current(f)
}
/// The one current request of the store.
fn current(f: &F) -> Value {
    let mut now = f.requests();
    now.retain(|(_, o)| o["status"] == "current");
    assert_eq!(now.len(), 1);
    now[0].1.clone()
}
/// The words, whether they are verified, and the reading of a request.
fn stored(o: &Value) -> (Value, Value, Value) {
    (
        o["words"].clone(),
        o["words_verified"].clone(),
        o["reading"].clone(),
    )
}
/// What `stored` gives for `words` without a command.
fn whole(words: &str, verified: bool) -> (Value, Value, Value) {
    (json!(words), json!(verified), json!(hook_reading(None)))
}
// spec: specs/ap/request.md#R33
// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn r33_a_line_not_marked_as_a_command_keeps_its_first_word() {
    for said in ["/tmp is full", "/plan build it"] {
        // The record holds the plain line: verified and whole at once.
        let mut f = holding(&[typed(T, said)]);
        assert_eq!(
            hook(&mut f, None, &submitted(said)),
            Some(recorded("rq3", AT))
        );
        assert_eq!(stored(f.request("rq3")), whole(said, true));
        // Before the record holds it: whole and unverified, then the same words verified at `Stop`.
        let mut f = F::new();
        assert_eq!(
            hook(&mut f, None, &submitted(said)),
            Some(unverified("rq3"))
        );
        assert_eq!(stored(f.request("rq3")), whole(said, false));
        let new = at_stop(&mut f, &[typed(T, said), answer(NOW)]);
        assert_eq!(stored(&new), whole(said, true));
        assert_eq!(from_record_words(&lines(&[typed(T, said)]), AT), said);
    }
}
// spec: specs/ap/request.md#R33
// spec: specs/ap/request.md#R28
#[test]
fn r28_a_line_with_only_the_same_remainder_verifies_nothing() {
    for (prompt, other) in [
        ("/tmp is full", typed(T, "is full")),
        ("/tmp is full", commanded(T, "/lead", Some("is full"))),
        ("/tmp is full", commanded(T, "/tm", Some("p is full"))),
        ("is full", commanded(T, "/lead", Some("is full"))),
        ("/tmp is full", commanded(T, "/tmp", None)),
    ] {
        let mut f = F::new();
        hook(&mut f, None, &submitted(prompt)).unwrap();
        let row = at_stop(&mut f, std::slice::from_ref(&other));
        assert_eq!(stored(&row), whole(prompt, false), "{other}");
    }
}
// spec: specs/ap/request.md#R33
// spec: specs/ap/request.md#R28
// spec: specs/ap/request.md#R11
#[test]
fn r33_the_words_of_a_long_command_are_bounded_anew_at_stop() {
    let long = "y".repeat(30_000);
    // Within the bound only without the name: the whole words are stored at `Stop`.
    let edge = "z".repeat(23_999);
    for (said, words, truncated) in [
        (&long, "y".repeat(4_000), true),
        (&edge, edge.clone(), false),
    ] {
        let prompt = format!("/plan {said}");
        let mut f = F::new();
        hook(&mut f, None, &submitted(&prompt)).unwrap();
        let row = f.request("rq3");
        assert_eq!(row["words"], prompt[..4_000]);
        assert_eq!(row["truncated"], true);
        // Another command of the same first bytes that is within the bound is another message.
        let row = at_stop(&mut f, &[commanded(T, "/plan", Some(&said[..5_000]))]);
        assert_eq!(row["words_verified"], false);
        let new = at_stop(&mut f, &[commanded(T, "/plan", Some(said))]);
        assert_eq!(new["words"], json!(words));
        assert_eq!(
            (&new["truncated"], &new["words_verified"]),
            (&json!(truncated), &json!(true))
        );
    }
}
// spec: specs/ap/request.md#R33
// spec: specs/ap/request.md#R7
#[test]
fn r33_words_from_reads_the_words_of_a_commands_line() {
    for said in ["do it", "close </command-args> inside", "two\nlines"] {
        let rec = lines(&[commanded(T, "/lead", Some(said))]);
        assert_eq!(from_record_words(&rec, AT), said);
    }
    let agy = |c: &str| json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-11-16T05:00:00Z", "content": c});
    for (content, expected, slash) in [
        (
            "<USER_REQUEST>\n/plan do it\n</USER_REQUEST>",
            "/plan do it",
            true,
        ),
        ("/tmp", "/tmp", false),
    ] {
        let mut f = F::new();
        f.files.insert(agy_record(), lines(&[agy(content)]));
        let mut entry = agy_history_entry("conv-1", expected, "2026-11-16T05:00:00Z", true);
        if slash {
            entry["type"] = json!("slash_command");
        }
        f.files
            .insert(agy_history_path(&agy_record()), lines(&[entry]));
        let q = json!({
            "op": "record", "request_id": "agy-cmd", "agent": "lead", "session": "conv-1",
            "runtime": "agy", "topic": "walk/one", "kind": "order", "reading": "the reading",
            "words_from": {"record": agy_record(), "at": AT}
        });
        run(&mut f, &q);
        assert_eq!(applied_params(&f, "record_request")["words"], expected);
    }
    // A command without words is no words of the user.
    for bare in [commanded(T, "/lead", None), commanded(T, "/lead", Some(""))] {
        let mut f = F::new();
        f.files.insert(PATH.into(), lines(&[bare]));
        assert_eq!(refusal(&mut f, &from(AT)).code, "words_not_found");
    }
}
// spec: specs/ap/request.md#R33
// spec: specs/ap/request.md#R30
#[test]
fn r33_antigravity_records_the_whole_line() {
    for said in ["/tmp is full", "/plan build it"] {
        for content in [
            said.to_owned(),
            format!("<USER_REQUEST>\n{said}\n</USER_REQUEST>"),
        ] {
            let line = |c: &str| {
                json!({"type": "USER_INPUT", "source": "USER_EXPLICIT",
                "created_at": "2026-11-16T05:00:00Z", "content": c})
            };
            let held = lines(&[line(&content)]);
            let mut f = F::new();
            f.wall = wall_at("2026-11-16T05:00:00Z");
            f.files.insert(agy_record(), held.clone());
            push_agy_history(&mut f, &agy_record(), said, "2026-11-16T05:00:00Z");
            let message = injected(&mut f, &agy_record(), said);
            assert!(message.contains("(verified, unrouted)"), "{message}");
            assert_eq!(stored(f.request("rq3")), whole(said, true));
            let q = json!({
                "op": "record", "request_id": "agy-r33", "agent": "lead", "session": "conv-1",
                "runtime": "agy", "topic": "walk/one", "kind": "order", "reading": "the reading",
                "words_from": {"record": agy_record(), "at": AT}
            });
            run(&mut f, &q);
            assert_eq!(applied_params(&f, "record_request")["words"], said);
            // Unverified first; a line of the remainder verifies nothing, the line itself does.
            let mut f = F::new();
            f.wall = wall_at("2026-11-16T05:00:00Z");
            let message = injected(&mut f, &agy_record(), said);
            assert!(message.contains("(unverified, unrouted)"), "{message}");
            push_agy_history(&mut f, &agy_record(), said, "2026-11-16T05:00:00Z");
            let (_, rest) = said.split_once(' ').unwrap();
            for (held, verified) in [(lines(&[line(rest)]), false), (held, true)] {
                f.files.insert(agy_record(), held);
                let stop = json!({"hookEventName": "Stop", "conversationId": "conv-1",
                    "transcriptPath": agy_record()});
                hook(&mut f, None, &stop).unwrap();
                assert_eq!(stored(&current(&f)), whole(said, verified));
            }
        }
    }
}
// spec: specs/ap/request.md#R34
// spec: specs/ap/request.md#R7
#[test]
fn r34_a_message_of_another_agent_session_is_never_the_users() {
    for said in [
        "<cross-session-message from=\"uds:/x.sock\" from-name=\"other\">\nstop it\n</cross-session-message>",
        "[Cross-session delivery notice] Your message to another session was held (recipient: uds:/x.sock).",
    ] {
        never_the_users(said);
    }
    // A message of the user that only quotes such a text is recorded whole.
    for said in [
        "What is this? <cross-session-message from=\"uds:/x.sock\">go</cross-session-message>",
        "I saw \"[Cross-session delivery notice] Your message was held\"; explain it",
    ] {
        let mut f = holding(&[typed(T, said)]);
        assert_eq!(
            hook(&mut f, None, &submitted(said)),
            Some(recorded("rq3", AT)),
            "{said}"
        );
        assert_eq!(f.request("rq3")["words"], said);
        let message = injected(&mut F::new(), &agy_record(), said);
        assert!(message.contains("recorded rq3 (unverified"), "{message}");
    }
}
// spec: specs/ap/request.md#R34
// spec: specs/ap/request.md#R33
#[test]
fn r34_a_command_with_a_quoted_envelope_is_the_users() {
    let said =
        "<cross-session-message from=\"uds:/x.sock\">go</cross-session-message> what does it want?";
    let prompt = format!("/claude-print {said}");
    let line = commanded(T, "/claude-print", Some(said));
    let settled = (
        json!(said),
        json!(true),
        json!(hook_reading(Some("/claude-print"))),
    );
    let mut f = holding(std::slice::from_ref(&line));
    assert_eq!(
        hook(&mut f, None, &submitted(&prompt)),
        Some(recorded("rq3", AT))
    );
    assert_eq!(stored(f.request("rq3")), settled);
    let mut f = F::new();
    hook(&mut f, None, &submitted(&prompt)).unwrap();
    assert_eq!(
        stored(&at_stop(&mut f, std::slice::from_ref(&line))),
        settled
    );
    assert_eq!(from_record_words(&lines(&[line]), AT), said);
}
/// No hook records `said`, and no form of R7 gives it (R34).
fn never_the_users(said: &str) {
    let mut f = holding(&[typed(T, said)]);
    assert_eq!(hook(&mut f, None, &submitted(said)), None);
    assert_eq!(injected(&mut f, &agy_record(), said), "");
    assert_eq!((f.reads.get(), f.calls.len()), (0, 0));
    // No form of R7 gives it, whatever its origin says.
    for line in [
        typed(T, said),
        without(typed(T, said), "origin"),
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": T, "content": said}),
        json!({"type": "attachment", "timestamp": T, "attachment": {"type": "queued_command",
            "origin": {"kind": "human"}, "prompt": said}}),
        json!({"type": "USER_INPUT", "created_at": T, "content": said}),
    ] {
        let mut f = F::new();
        f.files
            .insert(PATH.into(), lines(std::slice::from_ref(&line)));
        assert_eq!(refusal(&mut f, &from(AT)).code, "words_not_found", "{line}");
    }
}
// spec: specs/ap/request.md#R35
#[test]
fn r35_words_that_begin_with_a_stop_get_a_hint_and_keep_their_kind() {
    let hint = " Its words begin with a stop: if it is one, end the effects first and supersede it with kind stop.";
    for said in [
        "멈춰",
        "중단해줘",
        "중지!",
        " 그만하자",
        "스톱",
        "stop",
        "Stop, please",
        "HALT.",
        "stop중",
        "/lead 중단하고 보고해",
    ] {
        let mut f = F::new();
        assert_eq!(
            hook(&mut f, None, &submitted(said)),
            Some(unverified("rq3") + hint),
            "{said}"
        );
        assert_eq!(f.request("rq3")["kind"], "order", "{said}");
        let mut f = F::new();
        assert!(
            injected(&mut f, &agy_record(), said).ends_with(hint),
            "{said}"
        );
    }
    let mut f = holding(&[typed(T, "stop")]);
    assert_eq!(
        hook(&mut f, None, &submitted("stop")),
        Some(recorded("rq3", AT) + hint)
    );
    // Other words that begin so, and a stop at the end, get none.
    for said in [
        "중단원 평가를 만들어줘",
        "그만큼 더",
        "stopwatch",
        "stop-hook is broken",
        "halting",
        "작업 중단",
        "go on",
    ] {
        let mut f = F::new();
        assert_eq!(
            hook(&mut f, None, &submitted(said)),
            Some(unverified("rq3")),
            "{said}"
        );
    }
}
// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn r27_a_message_sent_while_a_turn_runs_is_recorded_and_verified_at_stop() {
    // What the record holds when Claude Code hands the message to the model and runs the hook.
    let queued = [
        typed("2026-11-16T04:59:00.000Z", "start"),
        answer("2026-11-16T04:59:01.000Z"),
        json!({"type": "queue-operation", "operation": "enqueue", "timestamp": T, "content": "and the tests"}),
        json!({"type": "attachment", "timestamp": "2026-11-16T05:00:02.000Z", "attachment": {"type": "queued_command",
            "origin": {"kind": "human"}, "prompt": "and the tests"}}),
    ];
    let mut f = holding(&queued);
    assert_eq!(
        hook(&mut f, None, &submitted("and the tests")),
        Some(unverified("rq3"))
    );
    hook(&mut f, None, &stopped("sess-1")).unwrap();
    assert_eq!(f.request("rq3")["status"], "superseded");
}
// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn r27_prompt_hook_settles_earlier_unverified_requests_without_touching_new_or_other_session() {
    let other_line = json!({"type": "queue-operation", "operation": "enqueue",
        "timestamp": "2026-11-17T11:59:56.100Z", "content": "other session msg"});
    let first_line = json!({"type": "queue-operation", "operation": "enqueue",
        "timestamp": "2026-11-17T11:59:58.100Z", "content": "first queued msg"});
    let first_human = json!({"type": "attachment", "timestamp": "2026-11-17T11:59:59.100Z",
        "attachment": {"type": "queued_command", "origin": {"kind": "human"},
            "prompt": "first queued msg"}});
    let second_line = json!({"type": "attachment", "timestamp": "2026-11-17T12:00:00.100Z",
        "attachment": {"type": "queued_command", "origin": {"kind": "human"},
            "prompt": [{"type": "text", "text": "second queued msg"}]}});
    let seed = || {
        let mut f = F::new();
        // Another session's unverified hook request at NOW - 4s.
        f.wall -= std::time::Duration::from_secs(4);
        let mut other_q = submitted("other session msg");
        other_q["session_id"] = json!("sess-2");
        assert_eq!(hook(&mut f, None, &other_q), Some(unverified("rq3")));
        // First message of sess-1 at NOW - 2s, routed to intent `open`.
        f.wall += std::time::Duration::from_secs(2);
        assert_eq!(
            hook(&mut f, None, &submitted("first queued msg")),
            Some(unverified("rq4"))
        );
        let first_said_at = f.request("rq4")["said_at"].as_str().unwrap().to_owned();
        let first_topic = f.request("rq4")["topic"].as_str().unwrap().to_owned();
        run(
            &mut f,
            &json!({"op": "route", "request_id": "rt-1", "agent": "lead", "session": "sess-1",
                "request": "rq4", "intent": "open"}),
        );
        // Back to NOW; record now holds both queued lines (plus sess-2's line).
        f.wall += std::time::Duration::from_secs(2);
        f.files.insert(
            hooked(),
            lines(&[
                typed("2026-11-17T11:59:55.000Z", "start"),
                answer("2026-11-17T11:59:55.500Z"),
                other_line.clone(),
                first_line.clone(),
                first_human.clone(),
                second_line.clone(),
            ]),
        );
        (f, first_said_at, first_topic)
    };

    // Main case: second prompt hook supersedes first with verified copy (same said_at, topic, route),
    // leaves second as recorded (current, unverified), and does not touch sess-2's request.
    let (mut f, first_said_at, first_topic) = seed();
    assert_eq!(
        hook(&mut f, None, &submitted("second queued msg")),
        Some(format!(
            "{}\nap request: settled rq4 -> rq6.",
            unverified("rq5")
        ))
    );
    assert_eq!(f.request("rq4")["status"], "superseded");
    let upgraded = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "first queued msg")
        .expect("verified copy of first message");
    assert_eq!(upgraded.1["words_verified"], true);
    assert_eq!(upgraded.1["record"], hooked());
    assert_eq!(upgraded.1["said_at"], first_said_at);
    assert_eq!(upgraded.1["topic"], first_topic);
    assert_eq!(upgraded.1["route"], "subject");
    assert_eq!(upgraded.1["subject"]["object_type"], "intent");
    assert_eq!(upgraded.1["subject"]["native_key"], "open");
    assert_eq!(upgraded.1["supersedes"]["native_key"], "rq4");
    assert_eq!(f.request("rq5")["status"], "current");
    assert_eq!(f.request("rq5")["words_verified"], false);
    assert_eq!(f.request("rq5")["words"], "second queued msg");
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);

    // Refused supersede leaves printed line and both requests' status unchanged.
    let (mut f, _, _) = seed();
    f.refuse = Some((
        "supersede_request",
        json!({"status": "refused", "code": "request_not_current"}),
    ));
    assert_eq!(
        hook(&mut f, None, &submitted("second queued msg")),
        Some(unverified("rq5"))
    );
    assert_eq!(f.request("rq4")["status"], "current");
    assert_eq!(f.request("rq4")["words_verified"], false);
    assert_eq!(f.request("rq5")["status"], "current");
    assert_eq!(f.request("rq5")["words_verified"], false);
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);

    // Failed unverified-search (2nd search; 1st is read_back) leaves printed line unchanged.
    struct FailSearch {
        inner: F,
        searches: usize,
        fail_on: usize,
    }
    impl System for FailSearch {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            if args.first().map(String::as_str) == Some("search") {
                self.searches += 1;
                if self.searches == self.fail_on {
                    return Err(Failure {
                        code: "process_failed",
                        field: "ont".into(),
                        detail: Value::Null,
                    });
                }
            }
            self.inner.call(program, args, input, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let (f, _, _) = seed();
    let mut wrapped = FailSearch {
        inner: f,
        searches: 0,
        fail_on: 3,
    };
    assert_eq!(
        hook(&mut wrapped, None, &submitted("second queued msg")),
        Some(unverified("rq5"))
    );
    assert_eq!(wrapped.searches, 3);
    assert_eq!(wrapped.inner.request("rq4")["status"], "current");
    assert_eq!(wrapped.inner.request("rq4")["words_verified"], false);
    assert_eq!(wrapped.inner.request("rq5")["status"], "current");
    assert_eq!(wrapped.inner.request("rq5")["words_verified"], false);
    assert_eq!(wrapped.inner.request("rq3")["status"], "current");
    assert_eq!(wrapped.inner.request("rq3")["words_verified"], false);
}
// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn r27_prompt_hook_settles_oldest_within_five_seconds_and_leaves_rest_for_next_prompt() {
    struct TickingClock {
        inner: F,
        clock: std::time::Instant,
        step: std::time::Duration,
    }
    impl System for TickingClock {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            if args.first().map(String::as_str) == Some("action")
                && input["action_type"] == "supersede_request"
            {
                self.clock += self.step;
            }
            self.inner.call(program, args, input, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn now(&self) -> std::time::Instant {
            self.clock
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    let seed = || {
        let mut f = F::new();
        f.wall -= std::time::Duration::from_secs(8);
        assert_eq!(
            hook(&mut f, None, &submitted("alpha early note")),
            Some(unverified("rq3"))
        );
        run(
            &mut f,
            &json!({"op": "route", "request_id": "rt-a", "agent": "lead", "session": "sess-1",
                "request": "rq3", "intent": "open"}),
        );
        f.wall += std::time::Duration::from_secs(2);
        assert_eq!(
            hook(&mut f, None, &submitted("beta early note")),
            Some(unverified("rq4"))
        );
        run(
            &mut f,
            &json!({"op": "route", "request_id": "rt-b", "agent": "lead", "session": "sess-1",
                "request": "rq4", "aside": "hold note"}),
        );
        f.wall += std::time::Duration::from_secs(2);
        assert_eq!(
            hook(&mut f, None, &submitted("gamma early note")),
            Some(unverified("rq5"))
        );
        run(
            &mut f,
            &json!({"op": "route", "request_id": "rt-c", "agent": "lead", "session": "sess-1",
                "request": "rq5", "unit": "u1"}),
        );
        let gamma_said_at = f.request("rq5")["said_at"].as_str().unwrap().to_owned();
        let gamma_topic = f.request("rq5")["topic"].as_str().unwrap().to_owned();
        f.wall += std::time::Duration::from_secs(2);
        f.files.insert(
            hooked(),
            lines(&[
                typed("2026-11-17T11:59:51.000Z", "start"),
                answer("2026-11-17T11:59:51.500Z"),
                json!({"type": "queue-operation", "operation": "enqueue",
                    "timestamp": "2026-11-17T11:59:52.100Z", "content": "alpha early note"}),
                json!({"type": "attachment", "timestamp": "2026-11-17T11:59:53.100Z",
                    "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                        "prompt": "alpha early note"}}),
                json!({"type": "queue-operation", "operation": "enqueue",
                    "timestamp": "2026-11-17T11:59:54.100Z", "content": "beta early note"}),
                json!({"type": "attachment", "timestamp": "2026-11-17T11:59:55.100Z",
                    "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                        "prompt": "beta early note"}}),
                json!({"type": "queue-operation", "operation": "enqueue",
                    "timestamp": "2026-11-17T11:59:56.100Z", "content": "gamma early note"}),
                json!({"type": "attachment", "timestamp": "2026-11-17T11:59:57.100Z",
                    "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                        "prompt": "gamma early note"}}),
            ]),
        );
        (f, gamma_said_at, gamma_topic)
    };

    // UserPromptSubmit: clock advances 3s per supersede; rq3 and rq4 settle whole with routes,
    // rq5 is not begun (6s >= 5s), printed line and rq6 stay unchanged; next prompt settles rq5.
    let (f, gamma_said_at, gamma_topic) = seed();
    let mut wrapped = TickingClock {
        inner: f,
        clock: std::time::Instant::now(),
        step: std::time::Duration::from_secs(3),
    };
    let reads_before = wrapped.inner.reads.get();
    assert_eq!(
        hook(&mut wrapped, None, &submitted("fourth prompt note")),
        Some(format!(
            "{}\nap request: settled rq3 -> rq7, rq4 -> rq8.",
            unverified("rq6")
        ))
    );
    assert_eq!(wrapped.inner.request("rq3")["status"], "superseded");
    assert_eq!(wrapped.inner.request("rq4")["status"], "superseded");
    assert_eq!(wrapped.inner.request("rq5")["status"], "current");
    assert_eq!(wrapped.inner.request("rq5")["words_verified"], false);
    assert_eq!(wrapped.inner.request("rq5")["route"], "subject");
    assert_eq!(wrapped.inner.request("rq5")["subject"]["native_key"], "u1");
    let alpha = wrapped
        .inner
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "alpha early note")
        .expect("verified copy of alpha");
    assert_eq!(alpha.1["words_verified"], true);
    assert_eq!(alpha.1["route"], "subject");
    assert_eq!(alpha.1["subject"]["object_type"], "intent");
    assert_eq!(alpha.1["subject"]["native_key"], "open");
    assert_eq!(alpha.1["supersedes"]["native_key"], "rq3");
    let beta = wrapped
        .inner
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "beta early note")
        .expect("verified copy of beta");
    assert_eq!(beta.1["words_verified"], true);
    assert_eq!(beta.1["route"], "aside");
    assert_eq!(beta.1["route_reason"], "hold note");
    assert_eq!(beta.1["supersedes"]["native_key"], "rq4");
    assert_eq!(wrapped.inner.request("rq6")["status"], "current");
    assert_eq!(wrapped.inner.request("rq6")["words_verified"], false);
    assert_eq!(wrapped.inner.reads.get(), reads_before + 1);

    // Next prompt settles rq5 with its unit route.
    wrapped.inner.wall += std::time::Duration::from_secs(2);
    assert_eq!(
        hook(&mut wrapped, None, &submitted("fifth prompt note")),
        Some(format!(
            "{}\nap request: settled rq5 -> rq10.",
            unverified("rq9")
        ))
    );
    assert_eq!(wrapped.inner.request("rq5")["status"], "superseded");
    let gamma = wrapped
        .inner
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "gamma early note")
        .expect("verified copy of gamma");
    assert_eq!(gamma.1["words_verified"], true);
    assert_eq!(gamma.1["record"], hooked());
    assert_eq!(gamma.1["said_at"], gamma_said_at);
    assert_eq!(gamma.1["topic"], gamma_topic);
    assert_eq!(gamma.1["route"], "subject");
    assert_eq!(gamma.1["subject"]["object_type"], "unit");
    assert_eq!(gamma.1["subject"]["native_key"], "u1");
    assert_eq!(gamma.1["supersedes"]["native_key"], "rq5");
    assert_eq!(wrapped.inner.request("rq6")["status"], "current");
    assert_eq!(wrapped.inner.request("rq6")["words_verified"], false);
    assert_eq!(wrapped.inner.request("rq9")["status"], "current");
    assert_eq!(wrapped.inner.request("rq9")["words_verified"], false);

    // Stop keeps no such bound: all three settle with the same ticking clock.
    let (f, _, _) = seed();
    let mut wrapped = TickingClock {
        inner: f,
        clock: std::time::Instant::now(),
        step: std::time::Duration::from_secs(3),
    };
    let reads_before = wrapped.inner.reads.get();
    hook(&mut wrapped, None, &stopped("sess-1"));
    assert_eq!(wrapped.inner.request("rq3")["status"], "superseded");
    assert_eq!(wrapped.inner.request("rq4")["status"], "superseded");
    assert_eq!(wrapped.inner.request("rq5")["status"], "superseded");
    assert_eq!(wrapped.inner.reads.get(), reads_before + 1);
}
/// A change of the fake before a call.
type Setup = Box<dyn Fn(&mut F)>;
// spec: specs/ap/request.md#R27
#[test]
fn r27_a_refusal_or_a_failure_of_the_store_is_not_recorded_with_its_code() {
    let engine = json!({"status": "refused", "code": "invalid_parameter", "parameter": "kind"});
    let criteria = json!({"status": "refused", "code": "submission_criteria", "failed": ["said_in_the_future"]});
    let cases: Vec<(&str, Setup)> = vec![
        (
            "invalid_parameter",
            Box::new(move |f: &mut F| f.refuse = Some(("record_request", engine.clone()))),
        ),
        (
            "said_in_the_future",
            Box::new(move |f: &mut F| f.refuse = Some(("record_request", criteria.clone()))),
        ),
        ("store_busy", Box::new(|f: &mut F| f.busy = 6)),
        (
            "process_failed",
            Box::new(|f: &mut F| f.cut = Some("record_request")),
        ),
        (
            "readback_differs",
            Box::new(|f: &mut F| f.alter_words = true),
        ),
        (
            "store_answer_unqualified",
            Box::new(|f: &mut F| f.unqualified = true),
        ),
    ];
    for (code, set) in cases {
        let mut f = holding(&[typed(T, "hello")]);
        set(&mut f);
        assert_eq!(
            hook(&mut f, None, &submitted("hello")),
            Some(not_recorded(code, Some(&hooked()))),
            "{code}"
        );
        assert!(
            f.calls
                .iter()
                .all(|c| c.1["action_type"] != "route_request")
        );
    }
}
/// A request of session `session` said at `at`, recorded by an agent.
fn said(f: &mut F, id: &str, session: &str, at: &str) -> String {
    let q = json!({"op": "record", "request_id": id, "agent": "lead", "session": session, "topic": "walk-topic",
        "kind": "order", "reading": "r", "words": format!("w {id}"), "said_at": at});
    run(f, &q)["request"].as_str().unwrap().to_owned()
}
fn advisory(n: usize, keys: &[&str]) -> String {
    json!({"systemMessage": format!(
        "ap request: {n} unrouted request(s) of this session: {}. Route each (op route) or set it aside.",
        keys.join(", "))}).to_string()
}
// spec: specs/ap/request.md#R28
#[test]
fn r28_stop_advises_without_blocking_when_requests_of_the_session_are_unrouted() {
    // Already continued by this hook: nothing, and no call.
    let mut f = F::new();
    said(&mut f, "a", "sess-1", "2026-11-16T01:00:00Z");
    f.calls.clear();
    assert_eq!(
        hook(
            &mut f,
            None,
            &with(stopped("sess-1"), "stop_hook_active", json!(true))
        ),
        None
    );
    assert!(f.calls.is_empty());
    // No row: runs upgrade search (status=current, words_verified=false) then unrouted search.
    let mut f = F::new();
    assert_eq!(hook(&mut f, None, &stopped("sess-1")), None);
    assert_eq!(f.names(), ["search request", "search request"]);
    assert_eq!(
        f.calls[0].1["where"]["all"],
        json!([{"eq": ["session", "sess-1"]}, {"eq": ["status", "current"]}, {"eq": ["words_verified", false]}])
    );
    assert_eq!(
        f.calls[1].1["where"]["all"],
        json!([{"eq": ["session", "sess-1"]}, {"eq": ["route", "unrouted"]}, {"eq": ["status", "current"]}])
    );
    // Rows of this and of another session, one routed: this session's unrouted ones, oldest first.
    let mut f = F::new();
    let late = said(&mut f, "a", "sess-1", "2026-11-16T03:00:00Z");
    said(&mut f, "b", "sess-2", "2026-11-16T01:00:00Z");
    let early = said(&mut f, "c", "sess-1", "2026-11-16T02:00:00Z");
    let routed = said(&mut f, "d", "sess-1", "2026-11-16T00:00:00Z");
    run(
        &mut f,
        &json!({"op": "route", "request_id": "r", "agent": "lead", "session": "sess-1", "request": routed, "aside": "done"}),
    );
    f.calls.clear();
    let line = hook(&mut f, None, &stopped("sess-1")).unwrap();
    assert_eq!(line, advisory(2, &[&early, &late]));
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v.as_object().unwrap().len(), 1);
    assert!(v.get("decision").is_none(), "Stop must advise, never block");
    assert_eq!(f.writes(), 0);
    assert_eq!(f.reads.get(), 0);
    assert_eq!(hook(&mut f, None, &stopped("sess-3")), None);
    // More than five: the count, and the first five keys.
    let mut f = F::new();
    let keys: Vec<String> = (0..7)
        .map(|i| {
            said(
                &mut f,
                &format!("k{i}"),
                "sess-1",
                &format!("2026-11-16T0{}:00:00Z", 7 - i),
            )
        })
        .collect();
    let mut oldest: Vec<&str> = keys.iter().rev().map(String::as_str).collect();
    oldest.truncate(5);
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(7, &oldest))
    );
    // Every page is read.
    let mut f = F::new();
    many(&mut f, 20, "walk-topic");
    let line = hook(&mut f, None, &stopped("s1")).unwrap();
    assert!(line.contains("ap request: 20 unrouted request(s)"));
    // An unqualified answer still advises (R28); a refusal and a failed call print nothing.
    let mut f = F::new();
    said(&mut f, "a", "sess-1", "2026-11-16T01:00:00Z");
    f.unqualified = true;
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &["rq3"]))
    );
    let mut f = F::new();
    said(&mut f, "a", "sess-1", "2026-11-16T01:00:00Z");
    f.busy = 6;
    assert_eq!(hook(&mut f, None, &stopped("sess-1")), None);
    let mut f = F::new();
    said(&mut f, "a", "sess-1", "2026-11-16T01:00:00Z");
    struct Cut;
    impl System for Cut {
        fn call(&mut self, _: &str, _: &[String], _: &Value, _: u64) -> Answer {
            Err(Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: Value::Null,
            })
        }
    }
    assert_eq!(hook(&mut Cut, None, &stopped("sess-1")), None);
}
// spec: specs/ap/request.md#R28
// spec: specs/ap/request.md#R23
#[test]
fn r28_stop_upgrades_unverified_hook_records_preserving_words_said_at_and_route() {
    // 1. Pre-flush UserPromptSubmit records two prompts unverified (one stays unrouted, one routed to intent).
    let mut f = F::new();
    let out1 = hook(&mut f, None, &submitted("first prompt")).unwrap();
    assert_eq!(out1, unverified("rq3"));
    let said_at_1 = f.request("rq3")["said_at"].as_str().unwrap().to_owned();
    // Advance wall clock by 1s for the second prompt so its hook request_id is distinct.
    f.wall -= std::time::Duration::from_secs(2);
    let out2 = hook(&mut f, None, &submitted("second routed prompt")).unwrap();
    assert_eq!(out2, unverified("rq4"));
    let said_at_2 = f.request("rq4")["said_at"].as_str().unwrap().to_owned();
    // Route rq4 to intent `open` during the turn (leaves reading == HOOK_READING and words_verified == false).
    run(
        &mut f,
        &json!({"op": "route", "request_id": "rt-4", "agent": "lead", "session": "sess-1", "request": "rq4", "intent": "open"}),
    );
    // Also record a third unverified hook record whose line is NOT in the transcript (must remain unverified),
    // and an agent-written unverified record (must not be touched by Stop upgrade).
    f.wall -= std::time::Duration::from_secs(2);
    let out3 = hook(&mut f, None, &submitted("not flushed yet")).unwrap();
    assert_eq!(out3, unverified("rq5"));
    let agent_key = said(&mut f, "ag1", "sess-1", "2026-11-16T01:00:00Z");

    // 2. Transcript flushes the two human prompts (with assistant replies following them!).
    f.files.insert(
        hooked(),
        lines(&[
            typed("2026-11-17T11:59:58.100Z", "second routed prompt"),
            answer("2026-11-17T11:59:59.000Z"),
            typed("2026-11-17T12:00:00.250Z", "first prompt"),
            answer("2026-11-17T12:00:01.000Z"),
            typed("2026-11-16T01:00:00.100Z", "w ag1"),
        ]),
    );

    // 3. Stop runs: upgrades rq3 and rq4 to verified (same words, same said_at, preserving rq4's route),
    // leaves rq5 and agent_key untouched, and advises (non-blocking) on the unrouted current requests.
    let stop_out = hook(&mut f, None, &stopped("sess-1")).unwrap();
    let sj: Value = serde_json::from_str(&stop_out).unwrap();
    assert!(sj.get("decision").is_none(), "Stop must not block: {sj}");
    let msg = sj["systemMessage"].as_str().unwrap();

    // Old rq3 and rq4 are now superseded; new verified requests exist with same words & said_at.
    assert_eq!(f.request("rq3")["status"], "superseded");
    assert_eq!(f.request("rq4")["status"], "superseded");
    assert_eq!(f.request("rq5")["status"], "current");
    assert_eq!(f.request("rq5")["words_verified"], false);
    assert_eq!(f.request(&agent_key)["status"], "current");
    assert_eq!(f.request(&agent_key)["words_verified"], false);

    let verified_first = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "first prompt")
        .unwrap();
    assert_eq!(verified_first.1["words_verified"], true);
    assert_eq!(verified_first.1["record"], hooked());
    assert_eq!(verified_first.1["said_at"], said_at_1);
    assert_eq!(verified_first.1["route"], "unrouted");
    assert_eq!(verified_first.1["supersedes"]["native_key"], "rq3");
    let vf_key = verified_first.0.clone();

    let verified_second = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "second routed prompt")
        .unwrap();
    assert_eq!(verified_second.1["words_verified"], true);
    assert_eq!(verified_second.1["record"], hooked());
    assert_eq!(verified_second.1["said_at"], said_at_2);
    assert_eq!(verified_second.1["route"], "subject");
    assert_eq!(verified_second.1["subject"]["object_type"], "intent");
    assert_eq!(verified_second.1["subject"]["native_key"], "open");
    assert_eq!(verified_second.1["supersedes"]["native_key"], "rq4");
    let vs_key = verified_second.0.clone();

    // Advisory mentions agent_key, rq5, and the upgraded unrouted vf_key — NOT the routed vs_key or superseded keys!
    assert!(msg.contains(&agent_key), "{msg}");
    assert!(msg.contains("rq5"), "{msg}");
    assert!(msg.contains(&vf_key), "{msg}");
    assert!(!msg.contains(&vs_key), "{msg}");
    assert!(!msg.contains("rq3"), "{msg}");
    assert!(!msg.contains("rq4"), "{msg}");

    // 4. Second Stop call is idempotent (no duplicate supersedes).
    let req_count_before = f.requests().len();
    let writes_before = f.writes();
    let stop_out_2 = hook(&mut f, None, &stopped("sess-1")).unwrap();
    assert_eq!(stop_out_2, stop_out);
    assert_eq!(f.requests().len(), req_count_before);
    assert_eq!(f.writes(), writes_before);

    // 5. Unadmitted transcript_path skips upgrade without reading the file.
    let mut f2 = F::new();
    f2.files
        .insert("/tmp/evil.jsonl".into(), lines(&[typed(T, "hello")]));
    assert_eq!(
        hook(&mut f2, None, &submitted("hello")),
        Some(unverified("rq3"))
    );
    let reads_before = f2.reads.get();
    let stop_bad = with(
        stopped("sess-1"),
        "transcript_path",
        json!("/tmp/evil.jsonl"),
    );
    let _ = hook(&mut f2, None, &stop_bad);
    assert_eq!(f2.reads.get(), reads_before);
    assert_eq!(f2.request("rq3")["words_verified"], false);

    // 6. Truncated (>24 KiB) unverified hook record routed `aside` upgrades preserving `truncated` and `aside` reason.
    let mut f3 = F::new();
    let long_prompt = format!("{}가", "z".repeat(3_999)) + &"q".repeat(30_000);
    assert_eq!(
        hook(&mut f3, None, &submitted(&long_prompt)),
        Some(unverified("rq3"))
    );
    let long_said_at = f3.request("rq3")["said_at"].as_str().unwrap().to_owned();
    assert_eq!(f3.request("rq3")["truncated"], true);
    run(
        &mut f3,
        &json!({
            "op": "route",
            "request_id": "rt-aside",
            "agent": "lead",
            "session": "sess-1",
            "request": "rq3",
            "aside": "question answered"
        }),
    );
    f3.files
        .insert(hooked(), lines(&[typed(T, &long_prompt), answer(NOW)]));
    assert_eq!(hook(&mut f3, None, &stopped("sess-1")), None);
    assert_eq!(f3.request("rq3")["status"], "superseded");
    let upgraded_long = f3
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current")
        .unwrap();
    assert_eq!(upgraded_long.1["words"], "z".repeat(3_999));
    assert_eq!(upgraded_long.1["truncated"], true);
    assert_eq!(upgraded_long.1["words_verified"], true);
    assert_eq!(upgraded_long.1["record"], hooked());
    assert_eq!(upgraded_long.1["said_at"], long_said_at);
    assert_eq!(upgraded_long.1["route"], "aside");
    assert_eq!(upgraded_long.1["route_reason"], "question answered");
}
// spec: specs/ap/request.md#R29
#[test]
fn r29_the_hook_form_never_refuses_and_prints_at_most_one_line() {
    let mut inputs = vec![
        submitted("hello"),
        submitted("other"),
        with(submitted("hello"), "transcript_path", json!("/tmp/x.jsonl")),
        with(submitted("hello"), "session_id", json!(1)),
        stopped("sess-1"),
        with(stopped("sess-1"), "stop_hook_active", json!(true)),
        json!({"hook_event_name": "Notification"}),
        json!({"hook_event_name": "UserPromptSubmit"}),
        json!({"hook_event_name": "Stop"}),
    ];
    inputs.push(with(
        submitted("hello"),
        "prompt",
        json!("x".repeat(30_000)),
    ));
    for q in &inputs {
        for busy in [0, 6] {
            let mut f = holding(&[typed(T, "hello")]);
            said(&mut f, "a", "sess-1", "2026-11-16T01:00:00Z");
            f.busy = busy;
            assert!(is_hook(q));
            if let Some(line) = hook(&mut f, None, q) {
                assert!(
                    !line.contains('\n') && !line.starts_with("{\"error\""),
                    "{line}"
                );
                assert!(
                    line.starts_with("ap request: ") || line.starts_with("{\"systemMessage\":"),
                    "{line}"
                );
            }
        }
    }
    // The built binary: status 0, nothing on standard error, for the cases that reach no store.
    let stdin = |v: Value| v.to_string().into_bytes();
    for (args, q, out) in [
        (
            vec![],
            json!({"hook_event_name": "SessionStart", "session_id": "s"}),
            String::new(),
        ),
        (
            vec!["--store", "/s/store"],
            json!({"hook_event_name": "Notification"}),
            String::new(),
        ),
        (
            vec![],
            with(stopped("sess-1"), "stop_hook_active", json!(true)),
            String::new(),
        ),
        (
            vec![],
            with(
                submitted("hello"),
                "transcript_path",
                json!("/tmp/hooked.jsonl"),
            ),
            format!("{}\n", not_recorded("invalid_input", None)),
        ),
        (
            vec!["--store", "/s/store"],
            with(
                with(submitted("hello"), "session_id", json!("a b")),
                "transcript_path",
                json!("/tmp/hooked.jsonl"),
            ),
            format!("{}\n", not_recorded("invalid_input", None)),
        ),
    ] {
        let (status, stdout, stderr) = ap_raw(&args, &stdin(q.clone()));
        assert_eq!(
            (status, String::from_utf8(stdout).unwrap(), stderr),
            (Some(0), out, vec![]),
            "{q}"
        );
    }
    // An object with `op` and `hook_event_name` is refused; `--text` with a hook's input is `usage`.
    let (status, out, e) = ap(&[], br#"{"op":"list","hook_event_name":"Stop"}"#);
    assert_eq!(
        (
            status,
            out.is_empty(),
            &e["error"]["code"],
            &e["error"]["field"]
        ),
        (
            Some(2),
            true,
            &json!("invalid_input"),
            &json!("hook_event_name")
        )
    );
    for args in [
        vec!["--text"],
        vec!["--store", "/s/store", "--text"],
        vec!["--bogus"],
    ] {
        let (status, out, e) = ap(&args, &stdin(json!({"hook_event_name": "Notification"})));
        assert_eq!(
            (
                status,
                out.is_empty(),
                &e["error"]["code"],
                &e["error"]["field"]
            ),
            (Some(2), true, &json!("usage"), &json!("args")),
            "{args:?}"
        );
    }
}

// spec: specs/ap/request.md#R7
// spec: specs/ap/request.md#R25
// spec: specs/ap/request.md#R26
// spec: specs/ap/request.md#R29
// spec: specs/ap/request.md#R30
#[test]
fn r30_antigravity_transcript_verified_and_dual_hooks_with_dedup() {
    let mut f = F::new();
    let home = f.home.as_ref().unwrap().to_str().unwrap().to_owned();
    let agy_record = format!(
        "{home}/.gemini/antigravity-cli/brain/conv-1/.system_generated/logs/transcript.jsonl"
    );
    let transcript = concat!(
        r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-11-16T03:04:00Z","content":"sys"}"#,
        "\n",
        r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-16T03:04:05Z","content":"ship stage 2b cleanly"}"#,
        "\n",
        r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-16T03:04:06Z","model":"gemini-4"}"#,
        "\n"
    );
    f.files
        .insert(agy_record.clone(), transcript.as_bytes().to_vec());
    push_agy_history(
        &mut f,
        &agy_record,
        "ship stage 2b cleanly",
        "2026-11-16T03:04:05Z",
    );

    // 1. R25 + R7(d): explicit hookless `ap request` reads verified words from Antigravity transcript.jsonl,
    // while refusing `.gemini/antigravity-cli/antigravity-oauth-token` and `.gemini/config/...`.
    let q = json!({
        "op": "record", "request_id": "agy-explicit-1", "agent": "lead", "session": "conv-1",
        "runtime": "agy", "topic": "ws-v4", "kind": "order", "reading": "Ship Stage 2B.",
        "words_from": {"record": agy_record, "at": "2026-11-16T03:04:05"}
    });
    let v = run(&mut f, &q);
    assert_eq!(v["words_verified"], true, "{v}");
    let key = v["request"].as_str().unwrap();
    assert_eq!(f.request(key)["words"], "ship stage 2b cleanly");
    assert_eq!(f.request(key)["said_at"], "2026-11-16T03:04:05Z");
    assert_eq!(f.request(key)["record"], agy_record);

    for bad_path in [
        format!("{home}/.gemini/antigravity-cli/antigravity-oauth-token"),
        format!("{home}/.gemini/config/hooks.json"),
        format!("{home}/.gemini/antigravity-cli/brain/../antigravity-oauth-token"),
    ] {
        let mut bad = q.clone();
        bad["request_id"] = json!("agy-bad-path");
        bad["words_from"]["record"] = json!(bad_path);
        let err = ap::request::execute(&mut f, None, &bad).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.field.as_str()),
            ("invalid_input", "words_from.record"),
            "{bad_path}"
        );
    }

    // 2. R30(a): PreInvocation returns `{}` when `words_from` already vouched for the same line.
    f.wall = wall_at("2026-11-16T03:04:05Z");
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-1",
        "lastUserInput": "ship stage 2b cleanly",
        "transcriptPath": agy_record,
        "cwd": "/work/ws-lifecycle-v4/wt/repo",
        "invocationNum": 1
    });
    assert!(ap::request::is_hook(&pre));
    assert_eq!(ap::request::hook(&mut f, None, &pre).unwrap(), "{}");

    // On a fresh store without `words_from`: PreInvocation records verified before a MODEL line
    // follows (R30), then deduplicates even after the MODEL line is written.
    let transcript_unanswered = concat!(
        r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-11-16T03:04:00Z","content":"sys"}"#,
        "\n",
        r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-16T03:04:05Z","content":"ship stage 2b cleanly"}"#,
        "\n"
    );
    let mut fp = F::new();
    fp.files.insert(
        agy_record.clone(),
        transcript_unanswered.as_bytes().to_vec(),
    );
    push_agy_history(
        &mut fp,
        &agy_record,
        "ship stage 2b cleanly",
        "2026-11-16T03:04:05Z",
    );
    fp.wall = wall_at("2026-11-16T03:04:05Z");
    let out1 = ap::request::hook(&mut fp, None, &pre).unwrap();
    let j1: Value = serde_json::from_str(&out1).unwrap();
    let msg1 = j1["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(msg1.contains("(verified, unrouted) by the hook"), "{msg1}");
    assert!(msg1.contains(&agy_record), "{msg1}");

    // Second invocation in the same turn (invocationNum: 2, same conversationId + lastUserInput,
    // now with a MODEL line following) deduplicates to `{}` with zero extra apply writes!
    fp.files
        .insert(agy_record.clone(), transcript.as_bytes().to_vec());
    let writes_before_v2 = fp.writes();
    let mut pre2 = pre.clone();
    pre2["invocationNum"] = json!(2);
    let out2 = ap::request::hook(&mut fp, None, &pre2).unwrap();
    assert_eq!(out2, "{}", "second PreInvocation must deduplicate");
    assert_eq!(
        fp.writes(),
        writes_before_v2,
        "deduplicated verified repeat must not call action apply"
    );
    assert_eq!(fp.refused_reused, 0);

    // Restore default wall clock for conv-2 below.
    f.wall = wall_at(NOW);
    // Unverified PreInvocation (no matching line in transcript): records once, deduplicates on second invocation even in later second.
    let pre_unv = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-2",
        "lastUserInput": "brand new unverified prompt",
        "transcriptPath": format!("{home}/.gemini/antigravity-cli/brain/conv-2/.system_generated/logs/transcript.jsonl"),
        "workspacePaths": ["/work/ws-v4"]
    });
    let out_u1 = ap::request::hook(&mut f, None, &pre_unv).unwrap();
    let ju1: Value = serde_json::from_str(&out_u1).unwrap();
    let msgu1 = ju1["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(
        msgu1.contains("(unverified, unrouted) by the hook"),
        "{msgu1}"
    );
    // Advance wall clock by 5s so `said_at` would differ: pre-check hits action_log, zero record_request calls and zero request_id_reused refusals!
    let writes_before_u2 = f.writes();
    f.wall += std::time::Duration::from_secs(5);
    let out_u2 = ap::request::hook(&mut f, None, &pre_unv).unwrap();
    assert_eq!(
        out_u2, "{}",
        "unverified repeat in later second must deduplicate"
    );
    assert_eq!(
        f.writes(),
        writes_before_u2,
        "unverified repeat must not issue record_request"
    );
    assert_eq!(
        f.refused_reused, 0,
        "unverified repeat must emit zero request_id_reused refusals"
    );

    // Skips: empty lastUserInput, slash command, envelope -> `{}` without calling store.
    let calls_before = f.calls.len();
    for skip_input in ["", "/plan", "<event>ping</event>"] {
        let sk = json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-3",
            "lastUserInput": skip_input,
            "cwd": "/work/ws-v4"
        });
        assert_eq!(ap::request::hook(&mut f, None, &sk).unwrap(), "{}");
    }
    assert_eq!(
        f.calls.len(),
        calls_before,
        "skipped inputs must not call store"
    );

    // 3. R30(b): Antigravity Stop hook upgrades unverified hook records when transcriptPath now holds
    // the USER_INPUT line, then advises with `{"decision":"allow","reason":...}` (never blocking) when
    // unrouted requests exist, and `{}` when continuationActive is true or no unrouted requests exist.
    let agy_record_2 = format!(
        "{home}/.gemini/antigravity-cli/brain/conv-2/.system_generated/logs/transcript.jsonl"
    );
    let transcript_2 = concat!(
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-17T12:00:00Z","content":"brand new unverified prompt"}"#,
        "\n",
        r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-17T12:00:01Z"}"#,
        "\n"
    );
    f.files
        .insert(agy_record_2.clone(), transcript_2.as_bytes().to_vec());
    push_agy_history(
        &mut f,
        &agy_record_2,
        "brand new unverified prompt",
        "2026-11-17T12:00:00Z",
    );
    let unv_key_before = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "conv-2" && o["status"] == "current")
        .unwrap()
        .0
        .clone();
    let unv_said_at_before = f.request(&unv_key_before)["said_at"]
        .as_str()
        .unwrap()
        .to_owned();
    let stop_unrouted = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-2",
        "transcriptPath": agy_record_2,
        "continuationActive": false
    });
    let sout = ap::request::hook(&mut f, None, &stop_unrouted).unwrap();
    let sj: Value = serde_json::from_str(&sout).unwrap();
    assert_eq!(sj["decision"], "allow", "{sj}");
    assert!(
        sj["reason"]
            .as_str()
            .unwrap()
            .contains("1 unrouted request(s) of this session"),
        "{sj}"
    );
    // The unverified hook record was superseded with a verified one (same words, same said_at).
    assert_eq!(f.request(&unv_key_before)["status"], "superseded");
    let upgraded_agy = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "conv-2" && o["status"] == "current")
        .unwrap();
    assert_eq!(upgraded_agy.1["words"], "brand new unverified prompt");
    assert_eq!(upgraded_agy.1["words_verified"], true);
    assert_eq!(upgraded_agy.1["record"], agy_record_2);
    assert_eq!(upgraded_agy.1["said_at"], unv_said_at_before);
    assert!(
        sj["reason"]
            .as_str()
            .unwrap()
            .contains(upgraded_agy.0.as_str()),
        "{sj}"
    );

    let stop_cont = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-2",
        "continuationActive": true
    });
    let calls_before = f.calls.len();
    assert_eq!(ap::request::hook(&mut f, None, &stop_cont).unwrap(), "{}");
    assert_eq!(
        f.calls.len(),
        calls_before,
        "continuationActive must not call store"
    );

    let stop_clean = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-none",
        "continuationActive": false
    });
    assert_eq!(ap::request::hook(&mut f, None, &stop_clean).unwrap(), "{}");

    // Unknown Antigravity event prints nothing and calls no store.
    let calls_before = f.calls.len();
    assert!(ap::request::hook(&mut f, None, &json!({"hookEventName": "SessionStart"})).is_none());
    assert_eq!(f.calls.len(), calls_before);

    // Real CLI binary accepts Antigravity hook JSON with exit 0 and empty stderr.
    let payload = serde_json::to_vec(
        &json!({"hookEventName": "Stop", "conversationId": "c", "continuationActive": true}),
    )
    .unwrap();
    let (status, stdout, stderr) = ap_raw(&[], &payload);
    assert_eq!(
        (status, String::from_utf8(stdout).unwrap(), stderr),
        (Some(0), "{}\n".to_owned(), vec![])
    );
}

// spec: specs/ap/request.md#R31
#[test]
fn r31_ap_request_skip_silently_exits_zero_in_hook_mode_only() {
    let mut f = F::new();
    f.env.push(("AP_REQUEST_SKIP".into(), "1".into()));

    let payloads = [
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "s-skip",
            "transcript_path": PATH,
            "cwd": "/w/work/edu-lessons",
            "prompt": "do not record in skipped directory"
        }),
        json!({
            "hook_event_name": "Stop",
            "session_id": "s-skip",
            "stop_hook_active": false
        }),
        json!({
            "hookEventName": "PreInvocation",
            "conversationId": "conv-skip",
            "lastUserInput": "do not record in skipped directory",
            "cwd": "/w/work/edu-lessons"
        }),
        json!({
            "hookEventName": "Stop",
            "conversationId": "conv-skip",
            "continuationActive": false
        }),
    ];
    for p in &payloads {
        assert!(is_hook(p));
        assert!(hook(&mut f, None, p).is_none(), "{p}");
    }
    assert_eq!(
        f.calls.len(),
        0,
        "AP_REQUEST_SKIP=1 must make zero store calls"
    );
    assert_eq!(
        f.reads.get(),
        0,
        "AP_REQUEST_SKIP=1 must make zero file reads"
    );

    // Explicit `op` CLI forms are unaffected by AP_REQUEST_SKIP=1.
    let v = run(&mut f, &rec());
    assert_eq!(v["record"], "applied");
    assert_eq!(f.writes(), 1);

    // Real CLI binary with AP_REQUEST_SKIP=1 exits 0 with zero stdout and zero stderr.
    use std::io::Write;
    for p in &payloads {
        let bytes = serde_json::to_vec(p).unwrap();
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
            .arg("request")
            .env("PATH", "/nonexistent")
            .env("AP_REQUEST_SKIP", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(&bytes);
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            (out.status.code(), out.stdout, out.stderr),
            (Some(0), vec![], vec![]),
            "{p}"
        );
    }
}

// spec: specs/ap/request.md#R4
#[test]
fn r4_refusal_hint_is_set_for_usage_and_invalid_input_and_absent_otherwise() {
    // `usage` hint matches the `Usage:` line of `HELP`, never the description.
    let usage_line = HELP.lines().next().unwrap();
    let (_, _, e) = ap(&["--bogus"], b"{}");
    assert_eq!(e["error"]["code"], "usage");
    assert_eq!(e["error"]["detail"], Value::Null);
    assert_eq!(e["error"]["hint"], usage_line);
    assert!(!e["error"]["hint"].as_str().unwrap().contains('\n'));

    // `invalid_input` hint names every accepted op form with its members, and preserves `detail`.
    let (_, _, e) = ap(&[], b"not json");
    assert_eq!(
        (
            &e["error"]["code"],
            &e["error"]["field"],
            &e["error"]["detail"]
        ),
        (&json!("invalid_input"), &json!("stdin"), &Value::Null)
    );
    let hint = e["error"]["hint"].as_str().unwrap();
    for expected in [
        "record",
        "supersede",
        "route",
        "list",
        "aside",
        "route: {intent|aside|unit|finding}",
        "intent|aside|unit|finding",
        "requests",
        "reason",
    ] {
        assert!(hint.contains(expected), "{expected} missing from {hint}");
    }

    let (_, _, e_long) = ap(
        &[],
        &with(rec(), "reading", json!("r".repeat(1001)))
            .to_string()
            .into_bytes(),
    );
    assert_eq!(e_long["error"]["code"], "invalid_input");
    assert_eq!(
        e_long["error"]["detail"],
        json!({"bytes": 1001, "limit": 1000})
    );
    assert_eq!(e_long["error"]["hint"], hint);

    // Every other code omits `hint` completely.
    let (_, _, e_large) = ap(&[], &vec![b' '; 1_048_577]);
    assert_eq!(e_large["error"]["code"], "input_too_large");
    assert!(e_large["error"].get("hint").is_none(), "{e_large}");

    for (q, expected_code) in [
        (with(rec(), "words", json!("")), "words_empty"),
        (
            with(rec(), "route", json!({"intent": "none-such"})),
            "unknown_intent",
        ),
        (
            with(rec(), "route", json!({"intent": "met"})),
            "intent_closed",
        ),
        (
            with(rec(), "said_at", json!("2030-01-01T00:00:00Z")),
            "said_in_the_future",
        ),
    ] {
        let mut f = F::new();
        let err = execute(&mut f, None, &q).unwrap_err();
        assert_eq!(err.code, expected_code);
        let serialized = refusal_json(&err);
        assert!(
            serialized["error"].get("hint").is_none(),
            "{expected_code}: {serialized}"
        );
    }
}

// spec: specs/ap/request.md#R2
// spec: specs/ap/request.md#R4
// spec: specs/ap/request.md#R6
#[test]
fn r2_r4_r6_bulk_aside_sets_up_to_200_requests_and_continues_on_refusal() {
    let valid_aside = |requests: Value| {
        json!({
            "op": "aside",
            "request_id": "bulk-1",
            "agent": "lead",
            "session": "s1",
            "requests": requests,
            "reason": "triaged together"
        })
    };

    // Validation errors fail `invalid_input` before any call to the store.
    let too_many: Vec<Value> = (1..=201).map(|i| json!(format!("rq-{i}"))).collect();
    let bad_cases = [
        (
            without(&valid_aside(json!(["rq3"])), "requests"),
            "requests",
        ),
        (valid_aside(json!("rq3")), "requests"),
        (valid_aside(json!([])), "requests"),
        (valid_aside(json!(too_many)), "requests"),
        (valid_aside(json!(["rq3", ""])), "requests.1"),
        (valid_aside(json!(["rq3", 5])), "requests.1"),
        (valid_aside(json!(["rq3", "x".repeat(513)])), "requests.1"),
        (without(&valid_aside(json!(["rq3"])), "reason"), "reason"),
        (
            with(valid_aside(json!(["rq3"])), "reason", json!("")),
            "reason",
        ),
        (
            with(
                valid_aside(json!(["rq3"])),
                "reason",
                json!("r".repeat(601)),
            ),
            "reason",
        ),
        (
            without(&valid_aside(json!(["rq3"])), "request_id"),
            "request_id",
        ),
        (without(&valid_aside(json!(["rq3"])), "agent"), "agent"),
        (without(&valid_aside(json!(["rq3"])), "session"), "session"),
        (
            with(valid_aside(json!(["rq3"])), "extra", json!(1)),
            "extra",
        ),
    ];
    fn without(v: &Value, k: &str) -> Value {
        let mut out = v.clone();
        out.as_object_mut().unwrap().remove(k);
        out
    }
    for (q, field) in bad_cases {
        let mut f = F::new();
        let e = execute(&mut f, None, &q).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), e.after),
            ("invalid_input", field, None),
            "{q}"
        );
        assert!(f.calls.is_empty(), "{q}");
    }

    // `--text` with `op: "aside"` is refused `usage` with the usage hint.
    let (status, out, e) = ap(
        &["--text"],
        valid_aside(json!(["rq3"])).to_string().as_bytes(),
    );
    assert_eq!(status, Some(2));
    assert!(out.is_empty());
    assert_eq!(e["error"]["code"], "usage");
    assert_eq!(
        e["error"]["hint"],
        "Usage: ap request [--store <path>] [--text] < request.json"
    );

    // 200 requests succeed with `<request_id>-1`..`<request_id>-200`, exit 0, and repeat `already_applied`.
    let mut f = F::new();
    many(&mut f, 200, "bulk");
    let keys: Vec<Value> = f.requests().into_iter().map(|(k, _)| json!(k)).collect();
    assert_eq!(keys.len(), 200);
    f.calls.clear();

    let bulk = valid_aside(json!(keys));
    let (v, status) = execute_status(&mut f, None, &bulk).ok().unwrap();
    assert_eq!(status, 0);
    let results = v["results"].as_array().unwrap();
    assert_eq!(results.len(), 200);
    for (i, row) in results.iter().enumerate() {
        assert_eq!(row["request"], keys[i]);
        assert_eq!(row["outcome"], "applied");
        assert_eq!(
            f.calls[i].1["request_id"],
            json!(format!("bulk-1-{}", i + 1))
        );
        assert_eq!(f.calls[i].1["action_type"], "set_request_aside");
        assert_eq!(f.calls[i].1["parameters"]["reason"], "triaged together");
        let stored = f.request(keys[i].as_str().unwrap());
        assert_eq!(stored["route"], "aside");
        assert_eq!(stored["route_reason"], "triaged together");
    }

    // Repeat with the same `request_id`: every key answers `already_applied` and exits 0.
    let (again, status) = execute_status(&mut f, None, &bulk).ok().unwrap();
    assert_eq!(status, 0);
    for (i, row) in again["results"].as_array().unwrap().iter().enumerate() {
        assert_eq!(
            row,
            &json!({"request": keys[i], "outcome": "already_applied"})
        );
    }

    // Partial refusal: one missing/superseded key does not stop the others, all keys are listed, and exit is 2.
    let mut f = F::new();
    let k1 = run(&mut f, &with(rec(), "request_id", json!("k1")))["request"].clone();
    let k2 = run(&mut f, &with(rec(), "request_id", json!("k2")))["request"].clone();
    // Supersede k2 so setting it aside is refused `request_not_current`.
    run(&mut f, &supersede(&k2, rec()));
    let k3 = run(&mut f, &with(rec(), "request_id", json!("k3")))["request"].clone();
    f.calls.clear();

    let mixed = valid_aside(json!([k1.clone(), k2.clone(), k3.clone()]));
    let (v, status) = execute_status(&mut f, None, &mixed).ok().unwrap();
    assert_eq!(status, 2);
    assert_eq!(
        v,
        json!({
            "results": [
                {"request": k1, "outcome": "applied"},
                {"request": k2, "outcome": "refused"},
                {"request": k3, "outcome": "applied"}
            ]
        })
    );
    assert_eq!(f.calls.len(), 3);
    assert_eq!(f.request(k1.as_str().unwrap())["route"], "aside");
    assert_eq!(f.request(k3.as_str().unwrap())["route"], "aside");

    // Real CLI binary exits 0 when all succeed and 2 when any key is refused, writing `results` on stdout.
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("ap-request-aside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fake_ont = dir.join("ont");
    std::fs::write(
        &fake_ont,
        r#"#!/bin/sh
body=$(cat)
case "$body" in
  *'"native_key":"rq-bad"'*)
    printf '{"status":"refused","code":"submission_criteria","failed":["request_not_current"]}\n'
    exit 1
    ;;
  *)
    printf '{"status":"ok","result":{"outcome":"applied","edits":[]}}\n'
    exit 0
    ;;
esac
"#,
    )
    .unwrap();
    let mut perms = std::fs::metadata(&fake_ont).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_ont, perms).unwrap();

    let path_env = format!("{}:/usr/bin:/bin", dir.display());
    let run_bin = |reqs: Value| {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["request", "--store", "/s/store"])
            .env("PATH", &path_env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(valid_aside(reqs).to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };

    let ok_out = run_bin(json!(["rq-1", "rq-2"]));
    assert_eq!(ok_out.status.code(), Some(0));
    assert!(ok_out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&ok_out.stdout).unwrap(),
        json!({"results": [{"request": "rq-1", "outcome": "applied"}, {"request": "rq-2", "outcome": "applied"}]})
    );

    let mixed_out = run_bin(json!(["rq-1", "rq-bad", "rq-3"]));
    assert_eq!(mixed_out.status.code(), Some(2));
    assert!(mixed_out.stderr.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&mixed_out.stdout).unwrap(),
        json!({"results": [{"request": "rq-1", "outcome": "applied"}, {"request": "rq-bad", "outcome": "refused"}, {"request": "rq-3", "outcome": "applied"}]})
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ap/request.md#R25
#[test]
fn r25_admits_agy_account_brain_transcripts_and_refuses_traversal() {
    let mut f = F::new();
    let home = f.home.as_ref().unwrap().to_str().unwrap().to_owned();
    let transcript = concat!(
        r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-16T03:04:05Z","content":"approve helium policy"}"#,
        "\n"
    );

    let mut q_sample = None;
    for (i, (acct, sub)) in [
        ("a", "antigravity-cli"),
        ("acct_1-2.x", "antigravity"),
        ("b", "antigravity-ide"),
    ]
    .into_iter()
    .enumerate()
    {
        let agy_record = format!(
            "{home}/.agy-accounts/{acct}/.gemini/{sub}/brain/conv-{i}/.system_generated/logs/transcript.jsonl"
        );
        f.files
            .insert(agy_record.clone(), transcript.as_bytes().to_vec());
        push_agy_history(
            &mut f,
            &agy_record,
            "approve helium policy",
            "2026-11-16T03:04:05Z",
        );
        let q = json!({
            "op": "record", "request_id": format!("agy-acct-{i}"), "agent": "lead", "session": format!("conv-{i}"),
            "runtime": "agy", "topic": "ws-wc", "kind": "order", "reading": "Approve Helium.",
            "words_from": {"record": agy_record, "at": "2026-11-16T03:04:05"}
        });
        let v = run(&mut f, &q);
        assert_eq!(v["words_verified"], true, "{agy_record}: {v}");
        let key = v["request"].as_str().unwrap();
        assert_eq!(f.request(key)["words"], "approve helium policy");
        q_sample = Some(q);
    }
    let q = q_sample.unwrap();

    for bad_path in [
        format!("{home}/.agy-accounts/../.gemini/antigravity-cli/brain/c/t.jsonl"),
        format!("{home}/.agy-accounts/./.gemini/antigravity-cli/brain/c/t.jsonl"),
        format!("{home}/.agy-accounts//.gemini/antigravity-cli/brain/c/t.jsonl"),
        format!("{home}/.agy-accounts/a b/.gemini/antigravity-cli/brain/c/t.jsonl"),
        format!("{home}/.agy-accounts/a@b/.gemini/antigravity-cli/brain/c/t.jsonl"),
        format!("{home}/.agy-accounts/a/b/.gemini/antigravity-cli/brain/c/t.jsonl"),
        format!("{home}/.agy-accounts/a/.gemini/antigravity-cli/antigravity-oauth-token"),
        format!("{home}/.agy-accounts/a/.gemini/config/hooks.json"),
        format!("{home}/.agy-accounts/a/.claude/projects/p/s.jsonl"),
        format!("{home}/.agy-accounts/a/.gemini/antigravity-cli/brain/../antigravity-oauth-token"),
    ] {
        // Insert every forbidden path so refusal proves admitted() rejected it, not a missing file.
        f.files
            .insert(bad_path.clone(), transcript.as_bytes().to_vec());
        let mut bad = q.clone();
        bad["request_id"] = json!("agy-acct-bad");
        bad["words_from"]["record"] = json!(bad_path);
        let err = ap::request::execute(&mut f, None, &bad).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.field.as_str()),
            ("invalid_input", "words_from.record"),
            "{bad_path}"
        );
    }
}

// spec: specs/ap/request.md#R30
#[test]
fn r30_preinvocation_idempotent_zero_reused_refusals_and_preserves_distinct_and_errors() {
    // Matches engine `action.md` R9 derivation verbatim (verified against live work.sqlite).
    assert_eq!(
        ap::store::request_action_id(
            "ap",
            "hook",
            "hook-4a5beb7a40ad6f9c2140959f6f1c31a4026868bc-record"
        ),
        "act-rq-4e9be365c20e1511a27a7ac278cf3178"
    );

    let mut f = F::new();
    // Start 60s before mock `NOW` so advancing wall time across tool turns stays in the past.
    f.wall -= std::time::Duration::from_secs(60);
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-idem",
        "lastUserInput": "first prompt",
        "cwd": "/work/ws-v4"
    });
    let out1 = ap::request::hook(&mut f, None, &pre).unwrap();
    assert!(
        out1.contains("(unverified, unrouted) by the hook"),
        "{out1}"
    );
    assert_eq!((f.writes(), f.refused_reused), (1, 0));

    // Repeated identical invocations across advancing wall seconds emit 0 writes and 0 refusals.
    for dt in [1u64, 7, 30] {
        f.wall += std::time::Duration::from_secs(dt);
        assert_eq!(ap::request::hook(&mut f, None, &pre).unwrap(), "{}");
    }
    assert_eq!(
        (f.writes(), f.refused_reused, f.requests().len()),
        (1, 0, 1)
    );

    // Distinct prompt in the same session is still recorded cleanly.
    let mut pre_distinct = pre.clone();
    pre_distinct["lastUserInput"] = json!("second distinct prompt");
    let out_d = ap::request::hook(&mut f, None, &pre_distinct).unwrap();
    assert!(
        out_d.contains("(unverified, unrouted) by the hook"),
        "{out_d}"
    );
    assert_eq!(
        (f.writes(), f.refused_reused, f.requests().len()),
        (2, 0, 2)
    );

    // Transient `ont log` failure falls through to `record_request`: new prompt still records,
    // and existing prompt still deduplicates via `request_id_reused`.
    f.fail_log = true;
    f.wall += std::time::Duration::from_secs(3);
    assert_eq!(ap::request::hook(&mut f, None, &pre).unwrap(), "{}");
    assert_eq!((f.writes(), f.refused_reused), (3, 1));

    let mut pre_new = pre.clone();
    pre_new["lastUserInput"] = json!("third prompt during log blip");
    let out_n = ap::request::hook(&mut f, None, &pre_new).unwrap();
    assert!(
        out_n.contains("(unverified, unrouted) by the hook"),
        "{out_n}"
    );
    assert_eq!(
        (f.writes(), f.refused_reused, f.requests().len()),
        (4, 1, 3)
    );
    f.fail_log = false;

    // Non-duplicate `record_request` refusal is never swallowed.
    let mut pre_err = pre.clone();
    pre_err["lastUserInput"] = json!("prompt hitting non-duplicate error");
    f.refuse = Some((
        "record_request",
        json!({"status": "refused", "code": "submission_criteria"}),
    ));
    let out_err = ap::request::hook(&mut f, None, &pre_err).unwrap();
    assert!(
        out_err.contains("not recorded by the hook (submission_criteria)"),
        "{out_err}"
    );
}

// spec: specs/ap/request.md#R7
// spec: specs/ap/request.md#R10
// spec: specs/ap/request.md#R30
#[test]
fn r30_antigravity_unwraps_user_request_envelope_in_preinvocation_and_stop() {
    let mut f = F::new();
    let home = f.home.as_ref().unwrap().to_str().unwrap().to_owned();
    let agy_record = format!(
        "{home}/.gemini/antigravity-cli/brain/conv-env-1/.system_generated/logs/transcript.jsonl"
    );
    let inner_words = "  keep inner whitespace\nline two  ";
    let transcript = format!(
        "{}\n",
        json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-16T03:04:05Z",
            "content": format!("<USER_REQUEST>\n{inner_words}\n</USER_REQUEST>")
        })
    );
    f.files
        .insert(agy_record.clone(), transcript.as_bytes().to_vec());
    push_agy_history(&mut f, &agy_record, inner_words, "2026-11-16T03:04:05Z");

    // (a) PreInvocation matches `<USER_REQUEST>\n...\n</USER_REQUEST>` and records verified
    // with the exact unwrapped inner words (R10: no trimming/normalization).
    f.wall = wall_at("2026-11-16T03:04:05Z");
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-env-1",
        "lastUserInput": inner_words,
        "transcriptPath": agy_record,
        "cwd": "/work/ws-work-consolidation"
    });
    let out = ap::request::hook(&mut f, None, &pre).unwrap();
    let j: Value = serde_json::from_str(&out).unwrap();
    let msg = j["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(msg.contains("(verified, unrouted) by the hook"), "{msg}");
    let rec = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "conv-env-1" && o["status"] == "current")
        .unwrap();
    assert_eq!(rec.1["words_verified"], true);
    assert_eq!(rec.1["words"], inner_words);
    assert_eq!(rec.1["record"], agy_record);
    assert_eq!(rec.1["said_at"], "2026-11-16T03:04:05Z");

    // Restore default wall clock for conv-env-2 below.
    f.wall = wall_at(NOW);
    // (b) Stop upgrades an unverified AGY hook request whose transcript.jsonl USER_INPUT line
    // is wrapped in `<USER_REQUEST>\n...\n</USER_REQUEST>` to `words_verified: true`.
    let agy_record_2 = format!(
        "{home}/.gemini/antigravity-cli/brain/conv-env-2/.system_generated/logs/transcript.jsonl"
    );
    let stop_words = "approve policy update";
    let pre_unv = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-env-2",
        "lastUserInput": stop_words,
        "transcriptPath": agy_record_2,
        "cwd": "/work/ws-work-consolidation"
    });
    let out_u = ap::request::hook(&mut f, None, &pre_unv).unwrap();
    assert!(
        out_u.contains("(unverified, unrouted) by the hook"),
        "{out_u}"
    );
    let unv_key = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "conv-env-2" && o["status"] == "current")
        .unwrap()
        .0
        .clone();
    assert_eq!(f.request(&unv_key)["words_verified"], false);

    let transcript_2 = format!(
        "{}\n",
        json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-11-17T12:00:00Z",
            "content": format!("<USER_REQUEST>\n{stop_words}\n</USER_REQUEST>")
        })
    );
    f.files
        .insert(agy_record_2.clone(), transcript_2.as_bytes().to_vec());
    push_agy_history(&mut f, &agy_record_2, stop_words, "2026-11-17T12:00:00Z");
    let stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-env-2",
        "transcriptPath": agy_record_2,
        "continuationActive": false
    });
    let sout = ap::request::hook(&mut f, None, &stop).unwrap();
    let sj: Value = serde_json::from_str(&sout).unwrap();
    assert_eq!(sj["decision"], "allow", "{sj}");
    assert_eq!(f.request(&unv_key)["status"], "superseded");
    let upgraded = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "conv-env-2" && o["status"] == "current")
        .unwrap();
    assert_eq!(upgraded.1["words_verified"], true);
    assert_eq!(upgraded.1["words"], stop_words);
    assert_eq!(upgraded.1["record"], agy_record_2);
}

/// Builds invented credential-shaped strings at run time from parts so no source line holds a form.
fn invented_run(n: usize) -> String {
    "aB3dE5".chars().cycle().take(n).collect()
}
fn invented_b64(bytes: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ABC[((n >> 18) & 63) as usize] as char);
        out.push(ABC[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ABC[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ABC[(n & 63) as usize] as char);
        }
    }
    out
}

// spec: specs/ap/request.md#R32
#[test]
fn r32_mask_secrets_masks_google_codes_redirect_urls_and_scan_forms_only() {
    use ap::request::mask_secrets;
    let gcode = ["4", "/", "0", &"Gc7Fake".repeat(4)].concat();
    let gcode_other_digit = ["1", "/", "9", &"Gx2Fake".repeat(4)].concat();
    let gcode_encoded = ["4", "%2F", "0", &"Ge5Fake".repeat(4)].concat();
    let gcode_encoded_lower = ["4", "%2f", "0", &"Gl8Fake".repeat(4)].concat();
    let grefresh = ["1", "//", "0", &"Gr4Fake".repeat(4)].concat();
    let grefresh_encoded = ["1", "%2F%2F", "0", &"Gr6Fake".repeat(4)].concat();
    let grefresh_encoded_lower = ["1", "%2f%2f", "0", &"Gr9Fake".repeat(4)].concat();
    let opaque_code = ["Oq9Code", "AbCdEfGhIjKlMnOpQr"].concat();
    let gh_classic = ["gh", "p_", &invented_run(36)].concat();
    let gh_pat = ["github", "_pat_", &invented_run(22)].concat();
    let sk_key = ["sk", "-", &invented_run(32)].concat();
    let aiza_key = ["AI", "za", &invented_run(35)].concat();
    let ts_key = ["tskey", "-", &invented_run(20)].concat();
    let assigned_val = invented_run(32);
    let pem_begin = ["-----", "BEGIN ", "RSA ", "PRIVATE KEY-----"].concat();
    let pem_end = ["-----", "END ", "RSA ", "PRIVATE KEY-----"].concat();
    let pem_block = format!("{pem_begin}\nMIIEfakeBodyLine123456\n{pem_end}");
    let enc_json = format!(
        "{{\"{}\":\"Enc9Fake\",\"expiry\":\"2026-12-31T00:00:00Z\"}}",
        "refresh_token"
    );
    let enc_tok = invented_b64(enc_json.as_bytes());

    let cases = [
        (gcode.clone(), "[removed: google sign-in code]".to_owned()),
        (
            format!("코드입니다: {gcode} 감사합니다"),
            "코드입니다: [removed: google sign-in code] 감사합니다".to_owned(),
        ),
        (
            format!("copied {gcode_encoded} done"),
            "copied [removed: google sign-in code] done".to_owned(),
        ),
        (
            format!("refresh {grefresh} ok"),
            "refresh [removed: google sign-in code] ok".to_owned(),
        ),
        (
            format!("refresh {grefresh_encoded} and {grefresh_encoded_lower}"),
            "refresh [removed: google sign-in code] and [removed: google sign-in code]".to_owned(),
        ),
        (
            format!("http://localhost:8085/?code={gcode}&scope=email"),
            "http://localhost:8085/?code=[removed: google sign-in code]&scope=email".to_owned(),
        ),
        (
            format!("http://localhost:8085/?code={gcode_other_digit}&scope=email"),
            "http://localhost:8085/?code=[removed: google sign-in code]&scope=email".to_owned(),
        ),
        (
            format!("http://localhost:8085/cb?state=s1&code={gcode_encoded}&scope=openid"),
            "http://localhost:8085/cb?state=s1&code=[removed: google sign-in code]&scope=openid"
                .to_owned(),
        ),
        (
            format!("http://localhost:8085/?code={gcode_encoded_lower}%3D&scope=email"),
            "http://localhost:8085/?code=[removed: google sign-in code]&scope=email".to_owned(),
        ),
        (
            format!("http://localhost:8085/?code={gcode}==&scope=email"),
            "http://localhost:8085/?code=[removed: google sign-in code]&scope=email".to_owned(),
        ),
        (
            format!("http://localhost:8085/cb?code={opaque_code}&state=abc"),
            "http://localhost:8085/cb?code=[removed: sign-in code]&state=abc".to_owned(),
        ),
        (
            format!("http://localhost:8085/cb?code={opaque_code}를 전달합니다"),
            "http://localhost:8085/cb?code=[removed: sign-in code]를 전달합니다".to_owned(),
        ),
        (
            format!("gh {gh_classic} and {gh_pat}"),
            "gh [removed: github token] and [removed: github token]".to_owned(),
        ),
        (
            format!("models {sk_key} / {aiza_key}"),
            "models [removed: model key] / [removed: model key]".to_owned(),
        ),
        (
            format!("net {ts_key}"),
            "net [removed: tailnet key]".to_owned(),
        ),
        (
            format!("api_key = \"{assigned_val}\""),
            "api_key = \"[removed: secret value]\"".to_owned(),
        ),
        (
            format!("token:={assigned_val}"),
            "token:=[removed: secret value]".to_owned(),
        ),
        // Specific form wins over `assigned_value` when both cover the same value.
        (
            format!("token = \"{gh_classic}\""),
            "token = \"[removed: github token]\"".to_owned(),
        ),
        (
            format!("token = \"{gcode}\""),
            "token = \"[removed: google sign-in code]\"".to_owned(),
        ),
        // Multi-line PEM private key block is removed whole, keeping text before and after.
        (
            format!("before\n{pem_block}\nafter"),
            "before\n[removed: private key]\nafter".to_owned(),
        ),
        // Unclosed private key header masks through the end of the text.
        (
            format!("before\n{pem_begin}\nMIIEunclosedBody987654"),
            "before\n[removed: private key]".to_owned(),
        ),
        // Base64-encoded JSON token object with optional trailing `==` padding.
        (
            format!("pasted {enc_tok}== end"),
            "pasted [removed: encoded token] end".to_owned(),
        ),
    ];
    for (input, want) in &cases {
        let got = mask_secrets(input);
        assert_eq!(&got, want, "input: {input}");
        // Masking is idempotent and leaves zero hits for both existing secret scans.
        assert_eq!(mask_secrets(&got), got, "not idempotent: {got}");
        for line in got.lines() {
            assert_eq!(
                ap::scan::form(line.as_bytes()),
                None,
                "scan hit after mask: {line}"
            );
            assert_eq!(
                ap::watch::record_scan::form(line.as_bytes()),
                None,
                "record_scan hit after mask: {line}"
            );
        }
    }

    // Near-misses and ordinary text are never altered.
    let short_code = ["4", "/", "0", &"aB3".repeat(6), "x"].concat();
    let keep = [
        "  keep whitespace and 가나다 \u{1}  ".to_owned(),
        format!("iVBORw0KGgoA{gcode}+AAAA=="),
        format!("https://example.com/{gcode}"),
        format!("short {short_code} end"),
        "1/some-long-english-relative-path-name".to_owned(),
        "/polkit-1/polkit-agent-helper-1".to_owned(),
        "design-review/wave-2/page-lo-w2-declare-cloud-1.json".to_owned(),
        "phase-2/1a9484a29fa58655409f76dd90a3edae0de4be9f".to_owned(),
        "phase-4/0a9484a29fa58655409f76dd90a3edae0de4be9f".to_owned(),
        "1/act-rq-0123456789abcdef0123".to_owned(),
        format!("bare other digit {gcode_other_digit} stays"),
        "4/012345678901234567890".to_owned(),
        "http://localhost:8085/?code=404&state=ok".to_owned(),
        "https://play.rust-lang.org/?code=fn%20main_12345678901234567890()".to_owned(),
        format!("token = \"{}\"", "a".repeat(32)),
    ];
    for text in &keep {
        assert_eq!(mask_secrets(text), *text, "unexpectedly masked: {text}");
    }
}

// spec: specs/ap/request.md#R32
#[test]
fn r32_ap_request_and_hooks_mask_before_writing_and_preserve_verification_and_stop_upgrade() {
    let gcode = ["4", "/", "0", &"Rq8Fake".repeat(4)].concat();
    let gh_tok = ["gh", "p_", &invented_run(36)].concat();
    let url = format!(
        "http://localhost:8085/?state=s&code={}&scope=email",
        gcode.replace('/', "%2F")
    );
    let prompt_with_code = format!("Here is the redirect {url} and {gh_tok}");
    let expected_masked = "Here is the redirect http://localhost:8085/?state=s&code=[removed: google sign-in code]&scope=email and [removed: github token]";

    // 1. Explicit `op: "record"` with `words`, `words_file`, and `words_from`, plus `supersede`.
    let mut f = F::new();
    let r_direct = run(&mut f, &with(rec(), "words", json!(prompt_with_code)));
    assert_eq!(r_direct["words_bytes"], expected_masked.len());
    assert_eq!(
        f.request(r_direct["request"].as_str().unwrap())["words"],
        expected_masked
    );

    f.files.insert(
        "/tmp/words-secret.txt".into(),
        prompt_with_code.as_bytes().to_vec(),
    );
    let q_file = with(
        with(
            without(rec(), "words"),
            "words_file",
            json!("/tmp/words-secret.txt"),
        ),
        "request_id",
        json!("m-file"),
    );
    let r_file = run(&mut f, &q_file);
    assert_eq!(
        f.request(r_file["request"].as_str().unwrap())["words"],
        expected_masked
    );

    let rec_path = format!("{DIR}secret-session.jsonl");
    let claude_line = json!({
        "type": "user",
        "origin": {"kind": "human"},
        "timestamp": "2026-11-16T03:04:05.123Z",
        "message": {"content": prompt_with_code}
    });
    f.files
        .insert(rec_path.clone(), format!("{claude_line}\n").into_bytes());
    let mut q_from = from("2026-11-16T03:04:05");
    q_from["request_id"] = json!("m-from");
    q_from["words_from"]["record"] = json!(rec_path);
    let r_from = run(&mut f, &q_from);
    assert_eq!(r_from["words_verified"], true);
    assert_eq!(
        f.request(r_from["request"].as_str().unwrap())["words"],
        expected_masked
    );

    let q_sup = json!({
        "op": "supersede",
        "request": r_direct["request"],
        "request_id": "m-sup",
        "agent": "lead",
        "session": "s1",
        "topic": "walk/one",
        "kind": "correction",
        "reading": "corrected",
        "words": format!("code: {gcode}"),
        "said_at": "2026-11-16T03:04:06Z"
    });
    let r_sup = run(&mut f, &q_sup);
    assert_eq!(
        f.request(r_sup["request"].as_str().unwrap())["words"],
        "code: [removed: google sign-in code]"
    );

    // 2. Claude Code `UserPromptSubmit` hook (verified against raw transcript) masks before writing.
    let claude_hook = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": "s-claude-mask",
        "transcript_path": rec_path,
        "cwd": "/w/work/ws-mask",
        "prompt": prompt_with_code
    });
    let out_c = hook(&mut f, None, &claude_hook).unwrap();
    assert!(
        out_c.contains("(verified, unrouted) by the hook"),
        "{out_c}"
    );
    let c_row = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "s-claude-mask" && o["status"] == "current")
        .unwrap();
    assert_eq!(c_row.1["words_verified"], true);
    assert_eq!(c_row.1["words"], expected_masked);

    // 3. Antigravity `PreInvocation` unverified -> `Stop` upgrades to verified once transcript appears.
    let home = f.home.as_ref().unwrap().to_str().unwrap().to_owned();
    let agy_rec = format!(
        "{home}/.gemini/antigravity-cli/brain/conv-mask/.system_generated/logs/transcript.jsonl"
    );
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-mask",
        "lastUserInput": prompt_with_code,
        "transcriptPath": agy_rec,
        "cwd": "/w/work/ws-mask"
    });
    let out_a = hook(&mut f, None, &pre).unwrap();
    assert!(
        out_a.contains("(unverified, unrouted) by the hook"),
        "{out_a}"
    );
    let unv_key = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "conv-mask" && o["status"] == "current")
        .unwrap()
        .0
        .clone();
    assert_eq!(f.request(&unv_key)["words"], expected_masked);

    let agy_line = json!({
        "step_index": 0,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": "2026-11-17T12:00:00Z",
        "content": format!("<USER_REQUEST>\n{prompt_with_code}\n</USER_REQUEST>")
    });
    f.files
        .insert(agy_rec.clone(), format!("{agy_line}\n").into_bytes());
    push_agy_history(&mut f, &agy_rec, &prompt_with_code, "2026-11-17T12:00:00Z");
    let stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-mask",
        "transcriptPath": agy_rec,
        "continuationActive": false
    });
    let _ = hook(&mut f, None, &stop).unwrap();
    assert_eq!(f.request(&unv_key)["status"], "superseded");
    let upgraded = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["session"] == "conv-mask" && o["status"] == "current")
        .unwrap();
    assert_eq!(upgraded.1["words_verified"], true);
    assert_eq!(upgraded.1["words"], expected_masked);

    // 4. Secret straddling the 4,000-byte truncation cut of a >24,000-byte prompt is masked first.
    let long_prompt = format!("{} {} {}", "x".repeat(3_990), gcode, "y".repeat(21_000));
    let r_long = run(
        &mut f,
        &with(
            with(rec(), "request_id", json!("m-long")),
            "words",
            json!(long_prompt),
        ),
    );
    assert_eq!(r_long["truncated"], true);
    let stored_long = f.request(r_long["request"].as_str().unwrap())["words"]
        .as_str()
        .unwrap();
    assert!(stored_long.len() <= 4_000);
    assert!(!stored_long.contains("Rq8Fake"), "{stored_long}");

    // 5. No raw secret bytes reached ANY call to `ont`.
    for (_, input) in &f.calls {
        let s = input.to_string();
        assert!(!s.contains("Rq8Fake"), "raw google code sent to store: {s}");
        assert!(!s.contains(&gh_tok), "raw github token sent to store: {s}");
    }
}

// spec: specs/ap/request.md#R7
// spec: specs/ap/request.md#R28
// spec: specs/ap/request.md#R34
#[test]
fn r7_list_form_accepted_with_human_origin_and_exclusions_refused() {
    let queued_list = |origin: Value, prompt: Value| {
        json!({"type": "attachment", "timestamp": T,
            "attachment": {"type": "queued_command", "origin": origin, "prompt": prompt}})
    };
    let user_list = |origin: Option<Value>, content: Value| {
        let mut v = json!({"type": "user", "timestamp": T, "sessionId": "sess-1",
            "message": {"role": "user", "content": content}});
        if let Some(o) = origin {
            v["origin"] = o;
        }
        v
    };
    let human = json!({"kind": "human"});
    let one_text = |s: &str| json!([{"type": "text", "text": s}]);
    let with_image = |s: &str| {
        json!([
            {"type": "image", "source": {"type": "base64", "data": "AA=="}},
            {"type": "text", "text": s}
        ])
    };

    // Accepted in R7 (c) and Stop settled(): single text, and text + image.
    for (label, prompt) in [
        ("queued text", one_text("queued list words")),
        ("queued image+text", with_image("queued list words")),
    ] {
        let line = queued_list(human.clone(), prompt);
        assert_eq!(
            from_record_words(&lines(std::slice::from_ref(&line)), AT),
            "queued list words",
            "{label}"
        );
        let mut f = F::new();
        hook(&mut f, None, &submitted("queued list words")).unwrap();
        let row = at_stop(&mut f, &[line]);
        assert_eq!(stored(&row), whole("queued list words", true), "{label}");
    }

    // Accepted in R7 (a) and Stop settled() only when origin.kind == "human".
    for (label, content) in [
        ("user text", one_text("user list words")),
        ("user image+text", with_image("user list words")),
    ] {
        let line = user_list(Some(human.clone()), content);
        assert_eq!(
            from_record_words(&lines(std::slice::from_ref(&line)), AT),
            "user list words",
            "{label}"
        );
        let mut f = F::new();
        hook(&mut f, None, &submitted("user list words")).unwrap();
        let row = at_stop(&mut f, &[line]);
        assert_eq!(stored(&row), whole("user list words", true), "{label}");
    }

    // Excluded lines: neither from_record (R7) nor Stop settled() accepts them.
    let refused_lines = [
        ("user absent origin", user_list(None, one_text("hello"))),
        (
            "user null origin",
            user_list(Some(Value::Null), one_text("hello")),
        ),
        (
            "user non-human origin",
            user_list(
                Some(json!({"kind": "task-notification"})),
                one_text("hello"),
            ),
        ),
        (
            "user rowSource harness",
            with(
                user_list(Some(human.clone()), one_text("hello")),
                "rowSource",
                json!("harness"),
            ),
        ),
        (
            "user rowSource local",
            with(
                user_list(Some(human.clone()), one_text("hello")),
                "rowSource",
                json!("local"),
            ),
        ),
        (
            "user rowSource hook",
            with(
                user_list(Some(human.clone()), one_text("hello")),
                "rowSource",
                json!("hook"),
            ),
        ),
        (
            "user isMeta",
            with(
                user_list(Some(human.clone()), one_text("hello")),
                "isMeta",
                json!(true),
            ),
        ),
        (
            "user isSidechain",
            with(
                user_list(Some(human.clone()), one_text("hello")),
                "isSidechain",
                json!(true),
            ),
        ),
        (
            "user isCompactSummary",
            with(
                user_list(Some(human.clone()), one_text("hello")),
                "isCompactSummary",
                json!(true),
            ),
        ),
        (
            "user list with tool_result",
            user_list(
                Some(human.clone()),
                json!([{"type": "text", "text": "hello"}, {"type": "tool_result", "content": "out"}]),
            ),
        ),
        (
            "user list with other type",
            user_list(
                Some(human.clone()),
                json!([{"type": "text", "text": "hello"}, {"type": "thinking", "thinking": "x"}]),
            ),
        ),
        (
            "user list with two text items",
            user_list(
                Some(human.clone()),
                json!([{"type": "text", "text": "hello"}, {"type": "text", "text": "two"}]),
            ),
        ),
        (
            "user list with only image",
            user_list(
                Some(human.clone()),
                json!([{"type": "image", "source": {"type": "base64", "data": "AA=="}}]),
            ),
        ),
        ("user empty list", user_list(Some(human.clone()), json!([]))),
        (
            "user non-string text",
            user_list(Some(human.clone()), json!([{"type": "text", "text": 42}])),
        ),
        (
            "user cross-session",
            user_list(
                Some(human.clone()),
                one_text("<cross-session-message from=\"uds:/x.sock\">go</cross-session-message>"),
            ),
        ),
        (
            "user delivery notice",
            user_list(
                Some(human.clone()),
                one_text("[Cross-session delivery notice] held"),
            ),
        ),
        (
            "queued non-human origin",
            queued_list(json!({"kind": "task-notification"}), one_text("hello")),
        ),
        (
            "queued cross-session",
            queued_list(
                human.clone(),
                one_text("<cross-session-message from=\"uds:/x.sock\">go</cross-session-message>"),
            ),
        ),
        (
            "queued delivery notice",
            queued_list(
                human.clone(),
                one_text("[Cross-session delivery notice] held"),
            ),
        ),
        (
            "queued task-notification prefix",
            queued_list(
                human.clone(),
                one_text("<task-notification>done</task-notification>"),
            ),
        ),
        (
            "queued event prefix",
            queued_list(human.clone(), one_text("<event kind=\"x\">y</event>")),
        ),
        (
            "queued list with tool_result",
            queued_list(
                human.clone(),
                json!([{"type": "text", "text": "hello"}, {"type": "tool_result", "content": "out"}]),
            ),
        ),
        (
            "queued list with two text items",
            queued_list(
                human.clone(),
                json!([{"type": "text", "text": "hello"}, {"type": "text", "text": "two"}]),
            ),
        ),
        (
            "queued list with only image",
            queued_list(
                human.clone(),
                json!([{"type": "image", "source": {"type": "base64", "data": "AA=="}}]),
            ),
        ),
        (
            "queue-operation list",
            json!({"type": "queue-operation", "timestamp": T, "operation": "enqueue", "content": one_text("hello")}),
        ),
        (
            "USER_INPUT list",
            json!({"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": T, "content": one_text("hello")}),
        ),
    ];
    for (label, line) in refused_lines {
        let mut f = F::new();
        f.files
            .insert(PATH.into(), lines(std::slice::from_ref(&line)));
        assert_eq!(
            refusal(&mut f, &from(AT)).code,
            "words_not_found",
            "{label}"
        );
        let mut f = F::new();
        hook(&mut f, None, &submitted("hello")).unwrap();
        let row = at_stop(&mut f, &[line]);
        assert_eq!(row["words_verified"], false, "{label}");
    }
}

// spec: specs/ap/request.md#R7
// spec: specs/ap/request.md#R33
#[test]
fn r7_queued_copy_of_same_command_in_same_second_is_not_ambiguous() {
    let enqueue = |c: &str| json!({"type": "queue-operation", "timestamp": T, "operation": "enqueue", "content": c});
    let queued_list = |c: &str| {
        json!({"type": "attachment", "timestamp": T,
            "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                "prompt": [{"type": "text", "text": c}]}})
    };
    let marked = commanded(T, "/claude-print", Some("do it"));

    // Queued copy (string or list, extra whitespace, either order) + marked line => "do it".
    for (label, held) in [
        (
            "enqueue then marked",
            vec![enqueue("/claude-print do it"), marked.clone()],
        ),
        (
            "marked then enqueue",
            vec![marked.clone(), enqueue("/claude-print  do it \n")],
        ),
        (
            "queued list then marked",
            vec![queued_list("/claude-print do it"), marked.clone()],
        ),
    ] {
        let rec = lines(&held);
        assert_eq!(from_record_words(&rec, AT), "do it", "{label}");
    }

    // Two different messages in one second stay words_ambiguous.
    for (label, held) in [
        (
            "other command name",
            vec![enqueue("/other do it"), marked.clone()],
        ),
        (
            "other words",
            vec![enqueue("/claude-print other"), marked.clone()],
        ),
        (
            "unmarked user copy",
            vec![typed(T, "/claude-print do it"), marked.clone()],
        ),
        (
            "plain user line not marked",
            vec![enqueue("/claude-print do it"), typed(T, "do it")],
        ),
        (
            "two different marked",
            vec![
                commanded(T, "/a", Some("one")),
                commanded(T, "/b", Some("two")),
            ],
        ),
    ] {
        let mut f = F::new();
        f.files.insert(PATH.into(), lines(&held));
        assert_eq!(
            refusal(&mut f, &from(AT)).code,
            "words_ambiguous",
            "{label}"
        );
    }
}

// spec: specs/ap/request.md#R33
#[test]
fn r33_hook_reading_cuts_command_name_to_80_bytes_on_char_boundary() {
    // "/가..." -> '/' (1 byte) + 27 * '가' (81 bytes) = 82 bytes (28 chars, well under 80 chars).
    // Stop takes the command name from `<command-name>` (not `slash_command`), so non-ASCII reaches hook_reading.
    let name = format!("/{}", "가".repeat(27));
    assert!(name.len() > 80 && name.chars().count() < 80);
    let prompt = format!("{name} go");
    let mut f = F::new();
    hook(&mut f, None, &submitted(&prompt)).unwrap();
    let row = at_stop(&mut f, &[commanded(T, &name, Some("go"))]);
    assert_eq!(row["words_verified"], true);
    let reading = row["reading"].as_str().unwrap().to_owned();
    let prefix =
        "Recorded by the hook of the CLI; kind and reading are not yet an agent's. Command: ";
    let cut = reading
        .strip_prefix(prefix)
        .and_then(|s| s.strip_suffix('.'))
        .unwrap();
    // 1 byte '/' + 26 * 3 bytes '가' = 79 bytes (27th '가' would be byte 82 > 80).
    assert_eq!(cut.len(), 79, "{reading}");
    assert_eq!(cut, format!("/{}", "가".repeat(26)));
}

fn temp_rules_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ap-standing-rules-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A text in the shape of `content/STANDING-RULES.md`; the delivered file is no input of the Rust tests.
const STANDING_RULES: &str = "---\n[STANDING RULES: apply to the request above]\n\n1. UNDERSTAND\n- First sentence: how you read my request.\n\n근거: path:line\n";

// spec: specs/ap/request.md#R36
#[test]
fn r36_standing_rules_appended_after_recorded_line_and_never_stored() {
    let rules_text = STANDING_RULES;
    let rules_body = rules_text.strip_suffix('\n').unwrap_or(rules_text);
    let dir = temp_rules_dir("append");
    let rules_file = dir.join("STANDING-RULES.md");
    std::fs::write(&rules_file, rules_text).unwrap();

    // 1. Verified UserPromptSubmit appends the rules word for word after the hook's line,
    //    and stores only the owner's prompt.
    let mut f = holding(&[typed(T, "check this please")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        rules_file.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("check this please"));
    assert_eq!(warn, None);
    assert_eq!(
        out.as_deref(),
        Some(format!("{}\n{rules_body}", recorded("rq3", AT)).as_str())
    );
    assert_eq!(f.request("rq3")["words"], "check this please");

    // 2. Unverified UserPromptSubmit also appends the rules after the hook's line.
    let mut f = F::new();
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        rules_file.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("first prompt"));
    assert_eq!(warn, None);
    assert_eq!(
        out.as_deref(),
        Some(format!("{}\n{rules_body}", unverified("rq3")).as_str())
    );
    assert_eq!(f.request("rq3")["words"], "first prompt");

    // 3. Stop hint (R35) stays on the hook's own line, with the rules right after it.
    let hint = " Its words begin with a stop: if it is one, end the effects first and supersede it with kind stop.";
    let mut f = holding(&[typed(T, "멈춰")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        rules_file.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("멈춰"));
    assert_eq!(warn, None);
    assert_eq!(
        out.as_deref(),
        Some(format!("{}{hint}\n{rules_body}", recorded("rq3", AT)).as_str())
    );
    assert_eq!(f.request("rq3")["words"], "멈춰");

    // 4. A prompt containing a bare Markdown `---` divider is NOT mistaken for the rules.
    let divider_prompt = "part one\n---\npart two";
    let mut f = holding(&[typed(T, divider_prompt)]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        rules_file.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted(divider_prompt));
    assert_eq!(warn, None);
    assert_eq!(
        out.as_deref(),
        Some(format!("{}\n{rules_body}", recorded("rq3", AT)).as_str())
    );

    // 5. A rules file without a trailing newline is appended verbatim.
    let no_nl = dir.join("NO-NL.md");
    std::fs::write(&no_nl, "[RULE]\nkeep exact").unwrap();
    let mut f = holding(&[typed(T, "hello")]);
    f.env
        .push(("AP_STANDING_RULES_FILE".into(), no_nl.display().to_string()));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(warn, None);
    assert_eq!(
        out.as_deref(),
        Some(format!("{}\n[RULE]\nkeep exact", recorded("rq3", AT)).as_str())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ap/request.md#R36
#[test]
fn r36_standing_rules_skipped_when_already_pasted_or_not_recorded() {
    let rules_text = STANDING_RULES;
    let dir = temp_rules_dir("skip");
    let rules_file = dir.join("STANDING-RULES.md");
    let missing_file = dir.join("does-not-exist.md");
    std::fs::write(&rules_file, rules_text).unwrap();

    // 1. Prompt already holding the pasted rules header (with or without leading `---`): no duplicate, no warning.
    for pasted in [
        format!("my task\n\n{rules_text}"),
        "my task\n\n[STANDING RULES: apply to the request above]\nextra".to_owned(),
    ] {
        let mut f = holding(&[typed(T, &pasted)]);
        f.env.push((
            "AP_STANDING_RULES_FILE".into(),
            rules_file.display().to_string(),
        ));
        let (out, warn) = hook_with_notice(&mut f, None, &submitted(&pasted));
        assert_eq!((out, warn), (Some(recorded("rq3", AT)), None), "{pasted}");
    }

    // 2. Non-recorded / skipped cases do not append rules AND do not warn even when the file is missing.
    let mut f = holding(&[typed(T, "<task-notification>done</task-notification>")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    assert_eq!(
        hook_with_notice(
            &mut f,
            None,
            &submitted("<task-notification>done</task-notification>")
        ),
        (None, None)
    );

    let mut f = holding(&[typed(T, "<cross-session-message from=\"a\">hi")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    assert_eq!(
        hook_with_notice(
            &mut f,
            None,
            &submitted("<cross-session-message from=\"a\">hi")
        ),
        (None, None)
    );

    let mut f = holding(&[typed(T, "ORCH 14:43Z: start")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    assert_eq!(
        hook_with_notice(&mut f, None, &submitted("ORCH 14:43Z: start")),
        (None, None)
    );

    // AP_REQUEST_SKIP=1: nothing printed, no warning, no store calls, no reads.
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    f.env.push(("AP_REQUEST_SKIP".into(), "1".into()));
    assert_eq!(
        hook_with_notice(&mut f, None, &submitted("hello")),
        (None, None)
    );
    assert_eq!((f.reads.get(), f.calls.len()), (0, 0));

    // Subagent (`agent_id`) and bare slash command: not recorded, no rules, no warning.
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    let mut sub = submitted("hello");
    sub["agent_id"] = json!("agent-1");
    assert_eq!(
        hook_with_notice(&mut f, None, &sub),
        (Some(not_recorded("words_not_found", Some(&hooked()))), None)
    );

    let mut f = holding(&[typed(T, "/compact")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    assert_eq!(
        hook_with_notice(&mut f, None, &submitted("/compact")),
        (Some(not_recorded("words_not_found", Some(&hooked()))), None)
    );

    // Duplicate (`already_applied` -> `words_not_found`): not recorded, no rules, no warning.
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        rules_file.display().to_string(),
    ));
    let _ = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(
        hook_with_notice(&mut f, None, &submitted("hello")),
        (Some(not_recorded("words_not_found", Some(&hooked()))), None)
    );

    // Store failure: not recorded, no rules, no warning.
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    f.cut = Some("record_request");
    assert_eq!(
        hook_with_notice(&mut f, None, &submitted("hello")),
        (Some(not_recorded("process_failed", Some(&hooked()))), None)
    );

    // Stop hook: no rules, no warning even when rules file is missing.
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    assert_eq!(
        hook_with_notice(&mut f, None, &stopped("sess-1")),
        (None, None)
    );

    // Antigravity PreInvocation: stays unchanged, no rules, no warning even when rules file is missing.
    let mut f = F::new();
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing_file.display().to_string(),
    ));
    let pre = json!({
        "hookEventName": "PreInvocation",
        "conversationId": "conv-1",
        "lastUserInput": "hello",
        "transcriptPath": agy_record(),
        "cwd": "/w/work/walk-topic"
    });
    let (out, warn) = hook_with_notice(&mut f, None, &pre);
    assert_eq!(warn, None);
    let msg = serde_json::from_str::<Value>(&out.unwrap()).unwrap()["injectSteps"][0]
        ["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!msg.contains("[STANDING RULES"), "{msg}");

    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ap/request.md#R36
#[test]
fn r36_standing_rules_bad_file_warns_on_stderr_and_records_as_today() {
    use std::os::unix::fs::symlink;
    let dir = temp_rules_dir("bad");
    let valid = dir.join("valid.md");
    std::fs::write(&valid, "[RULE]\nbody\n").unwrap();

    // Missing file
    let missing = dir.join("missing.md");
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        missing.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(out, Some(recorded("rq3", AT)));
    assert!(
        warn.as_deref()
            .is_some_and(|w| w.contains("missing") && !w.contains('\n')),
        "{warn:?}"
    );
    assert_eq!(f.request("rq3")["words"], "hello");

    // Empty and whitespace-only files
    for (name, content) in [("empty.md", ""), ("spaces.md", "  \n\t\n")] {
        let p = dir.join(name);
        std::fs::write(&p, content).unwrap();
        let mut f = holding(&[typed(T, "hello")]);
        f.env
            .push(("AP_STANDING_RULES_FILE".into(), p.display().to_string()));
        let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
        assert_eq!(out, Some(recorded("rq3", AT)), "{name}");
        assert!(
            warn.as_deref()
                .is_some_and(|w| w.contains("empty") && !w.contains('\n')),
            "{name}: {warn:?}"
        );
    }

    // Symlink to valid file and dangling symlink
    let link_valid = dir.join("link-valid.md");
    symlink(&valid, &link_valid).unwrap();
    let link_dangling = dir.join("link-dangling.md");
    symlink(dir.join("nope.md"), &link_dangling).unwrap();
    for p in [&link_valid, &link_dangling] {
        let mut f = holding(&[typed(T, "hello")]);
        f.env
            .push(("AP_STANDING_RULES_FILE".into(), p.display().to_string()));
        let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
        assert_eq!(out, Some(recorded("rq3", AT)), "{p:?}");
        assert!(
            warn.as_deref()
                .is_some_and(|w| w.contains("symlink") && !w.contains('\n')),
            "{p:?}: {warn:?}"
        );
    }

    // Directory (not a regular file)
    let subdir = dir.join("a-dir");
    std::fs::create_dir(&subdir).unwrap();
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        subdir.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(out, Some(recorded("rq3", AT)));
    assert!(
        warn.as_deref()
            .is_some_and(|w| w.contains("not_regular_file") && !w.contains('\n')),
        "{warn:?}"
    );

    // FIFO (must not block)
    let fifo = dir.join("a-fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    let mut f = holding(&[typed(T, "hello")]);
    f.env
        .push(("AP_STANDING_RULES_FILE".into(), fifo.display().to_string()));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(out, Some(recorded("rq3", AT)));
    assert!(
        warn.as_deref()
            .is_some_and(|w| w.contains("not_regular_file") && !w.contains('\n')),
        "{warn:?}"
    );

    // Over 16 KiB -> too_large; exactly 16 KiB -> accepted and appended verbatim
    let too_big = dir.join("big.md");
    std::fs::write(&too_big, vec![b'a'; 16 * 1024 + 1]).unwrap();
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        too_big.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(out, Some(recorded("rq3", AT)));
    assert!(
        warn.as_deref()
            .is_some_and(|w| w.contains("too_large") && !w.contains('\n')),
        "{warn:?}"
    );

    let exact_16k = dir.join("exact.md");
    let exact_body = "b".repeat(16 * 1024);
    std::fs::write(&exact_16k, &exact_body).unwrap();
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        exact_16k.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(warn, None);
    assert_eq!(
        out.as_deref(),
        Some(format!("{}\n{exact_body}", recorded("rq3", AT)).as_str())
    );

    // Invalid UTF-8 -> not_utf8
    let bad_utf8 = dir.join("bad-utf8.md");
    std::fs::write(&bad_utf8, [0xffu8, 0xfe, 0x00]).unwrap();
    let mut f = holding(&[typed(T, "hello")]);
    f.env.push((
        "AP_STANDING_RULES_FILE".into(),
        bad_utf8.display().to_string(),
    ));
    let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
    assert_eq!(out, Some(recorded("rq3", AT)));
    assert!(
        warn.as_deref()
            .is_some_and(|w| w.contains("not_utf8") && !w.contains('\n')),
        "{warn:?}"
    );

    // Unreadable file (skip permission assertion when running as root since CAP_DAC_OVERRIDE reads 0o000).
    let unreadable = dir.join("unreadable.md");
    std::fs::write(&unreadable, "secret rules").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
    }
    let can_read_000 = std::fs::File::open(&unreadable).is_ok();
    if !can_read_000 {
        let mut f = holding(&[typed(T, "hello")]);
        f.env.push((
            "AP_STANDING_RULES_FILE".into(),
            unreadable.display().to_string(),
        ));
        let (out, warn) = hook_with_notice(&mut f, None, &submitted("hello"));
        assert_eq!(out, Some(recorded("rq3", AT)));
        assert!(
            warn.as_deref()
                .is_some_and(|w| w.contains("unreadable") && !w.contains('\n')),
            "{warn:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// spec: specs/ap/request.md#R27
#[test]
fn r27_prompt_hook_names_settled_key_replacements_on_one_short_line() {
    let mut f = F::new();
    f.wall -= std::time::Duration::from_secs(6);
    assert_eq!(
        hook(&mut f, None, &submitted("first unverified")),
        Some(unverified("rq3"))
    );
    f.wall += std::time::Duration::from_secs(2);
    assert_eq!(
        hook(&mut f, None, &submitted("second unverified")),
        Some(unverified("rq4"))
    );
    f.wall += std::time::Duration::from_secs(2);
    f.files.insert(
        hooked(),
        lines(&[
            json!({"type": "queue-operation", "operation": "enqueue",
                "timestamp": "2026-11-17T11:59:54.100Z", "content": "first unverified"}),
            json!({"type": "attachment", "timestamp": "2026-11-17T11:59:55.100Z",
                "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                    "prompt": "first unverified"}}),
            json!({"type": "queue-operation", "operation": "enqueue",
                "timestamp": "2026-11-17T11:59:56.100Z", "content": "second unverified"}),
            json!({"type": "attachment", "timestamp": "2026-11-17T11:59:57.100Z",
                "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                    "prompt": "second unverified"}}),
        ]),
    );
    let out = hook(&mut f, None, &submitted("third prompt")).unwrap();
    assert_eq!(
        out,
        format!(
            "{}\nap request: settled rq3 -> rq6, rq4 -> rq7.",
            unverified("rq5")
        )
    );
    // When nothing is settled, no extra line is printed.
    f.wall += std::time::Duration::from_secs(2);
    assert_eq!(
        hook(&mut f, None, &submitted("fourth prompt")),
        Some(unverified("rq8"))
    );

    // When a settled request's route cannot be carried over, say so behind its pair.
    let mut f = F::new();
    f.wall -= std::time::Duration::from_secs(2);
    assert_eq!(
        hook(&mut f, None, &submitted("routed unverified")),
        Some(unverified("rq3"))
    );
    run(
        &mut f,
        &json!({"op": "route", "request_id": "rt-rq3", "agent": "a", "session": "sess-1",
            "request": "rq3", "intent": "open"}),
    );
    f.wall += std::time::Duration::from_secs(2);
    f.files.insert(
        hooked(),
        lines(&[
            json!({"type": "queue-operation", "operation": "enqueue",
                "timestamp": "2026-11-17T11:59:58.100Z", "content": "routed unverified"}),
            json!({"type": "attachment", "timestamp": "2026-11-17T11:59:59.100Z",
                "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                    "prompt": "routed unverified"}}),
        ]),
    );
    f.refuse = Some((
        "route_request",
        json!({"status": "refused", "code": "unknown_subject"}),
    ));
    assert_eq!(
        hook(&mut f, None, &submitted("next prompt")),
        Some(format!(
            "{}\nap request: settled rq3 -> rq5 (route lost: route it again).",
            unverified("rq4")
        ))
    );

    // A supersede answered as already_applied is not named on the settled line.
    struct AlreadyApplied(F);
    impl System for AlreadyApplied {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            let mut reply = self.0.call(program, args, input, ms)?;
            if args.first().map(String::as_str) == Some("action")
                && input["action_type"] == "supersede_request"
            {
                let mut v: Value = serde_json::from_slice(&reply.bytes).unwrap();
                if v["result"]["outcome"] == "applied" {
                    v["result"]["outcome"] = json!("already_applied");
                    let bytes = serde_json::to_vec(&v).unwrap();
                    reply.bytes = bytes.clone();
                    reply.stdout = bytes;
                }
            }
            Ok(reply)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.0.read(path)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.0.pause(d);
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.0.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.0.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.0.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
    }
    let mut f = F::new();
    f.wall -= std::time::Duration::from_secs(2);
    assert_eq!(
        hook(&mut f, None, &submitted("already settled msg")),
        Some(unverified("rq3"))
    );
    f.wall += std::time::Duration::from_secs(2);
    f.files.insert(
        hooked(),
        lines(&[
            json!({"type": "queue-operation", "operation": "enqueue",
                "timestamp": "2026-11-17T11:59:58.100Z", "content": "already settled msg"}),
            json!({"type": "attachment", "timestamp": "2026-11-17T11:59:59.100Z",
                "attachment": {"type": "queued_command", "origin": {"kind": "human"},
                    "prompt": "already settled msg"}}),
        ]),
    );
    let mut wrapped = AlreadyApplied(f);
    assert_eq!(
        hook(&mut wrapped, None, &submitted("later prompt")),
        Some(unverified("rq4"))
    );
    assert_eq!(wrapped.0.request("rq3")["status"], "superseded");
}

// spec: specs/ap/request.md#R28
// spec: specs/ap/request.md#R33
#[test]
fn r28_command_over_max_words_only_by_extra_whitespace_settles_to_marked_line() {
    let words = "a".repeat(23_994);
    let prompt = format!("/plan  {words}");
    assert_eq!(prompt.len(), 24_001);
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted(&prompt)),
        Some(unverified("rq3"))
    );
    let before = f.request("rq3");
    assert_eq!(before["truncated"], true);
    assert_eq!(before["words"], prompt[..4_000]);
    let queued = json!({"type": "queue-operation", "operation": "enqueue",
        "timestamp": T, "content": prompt});
    let new = at_stop(&mut f, &[queued, commanded(T, "/plan", Some(&words))]);
    assert_eq!(new["words_verified"], true);
    assert_eq!(new["truncated"], false);
    assert_eq!(new["words"], words);
    assert!(
        new["reading"]
            .as_str()
            .unwrap()
            .ends_with("Command: /plan."),
        "{}",
        new["reading"]
    );

    // Also a prompt over the bound only by trailing whitespace settles via its unmarked copy.
    let prompt_trail = format!("/plan {words} ");
    assert_eq!(prompt_trail.len(), 24_001);
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted(&prompt_trail)),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["truncated"], true);
    let queued_trail = json!({"type": "queue-operation", "operation": "enqueue",
        "timestamp": T, "content": prompt_trail});
    let queued_trail_human = json!({"type": "attachment", "timestamp": "2026-11-16T05:00:01.250Z",
        "attachment": {"type": "queued_command", "origin": {"kind": "human"},
            "prompt": prompt_trail}});
    let new = at_stop(
        &mut f,
        &[
            queued_trail,
            queued_trail_human,
            commanded(T, "/plan", Some(&words)),
        ],
    );
    assert_eq!(new["words_verified"], true);
    assert_eq!(new["truncated"], false);
    assert_eq!(new["words"], words);
    assert!(
        new["reading"]
            .as_str()
            .unwrap()
            .ends_with("Command: /plan."),
        "{}",
        new["reading"]
    );
}

// spec: specs/ap/request.md#R5
#[test]
fn r5_refusal_of_superseded_request_reports_current_key() {
    struct FailSearch(F);
    impl System for FailSearch {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            if args.first().map(String::as_str) == Some("search") {
                return Err(Failure {
                    code: "process_failed",
                    field: "ont".into(),
                    detail: Value::Null,
                });
            }
            self.0.call(program, args, input, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.0.read(path)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.0.pause(d);
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.0.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.0.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.0.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
    }

    let mut f = F::new();
    let r1 = said(&mut f, "s1", "sess-1", "2026-11-16T01:00:00Z");
    let r2 = run(
        &mut f,
        &json!({"op": "supersede", "request_id": "s2", "agent": "a", "session": "sess-1",
            "request": r1, "topic": "alpha", "kind": "order", "reading": "v2",
            "words": "w2", "said_at": "2026-11-16T01:00:00Z"}),
    )["request"]
        .as_str()
        .unwrap()
        .to_owned();
    let r3 = run(
        &mut f,
        &json!({"op": "supersede", "request_id": "s3", "agent": "a", "session": "sess-1",
            "request": r2, "topic": "alpha", "kind": "order", "reading": "v3",
            "words": "w3", "said_at": "2026-11-16T01:00:00Z"}),
    )["request"]
        .as_str()
        .unwrap()
        .to_owned();

    // op route on superseded request reports current key r3 in detail.current
    let e = refusal(
        &mut f,
        &json!({"op": "route", "request_id": "rt-old", "agent": "a", "session": "sess-1",
            "request": r1, "intent": "open"}),
    );
    assert_eq!(e.code, "request_not_current");
    assert_eq!(e.detail["current"], r3);

    // op supersede on superseded request reports current key r3 in detail.current
    let e = refusal(
        &mut f,
        &json!({"op": "supersede", "request_id": "sup-old", "agent": "a", "session": "sess-1",
            "request": r1, "topic": "alpha", "kind": "order", "reading": "v4",
            "words": "w4", "said_at": "2026-11-16T01:00:00Z"}),
    );
    assert_eq!(e.code, "request_not_current");
    assert_eq!(e.detail["current"], r3);

    // Chain longer than 5 steps does not report a superseded key as current.
    let mut prev = r3.clone();
    for i in 4..=7 {
        prev = run(
            &mut f,
            &json!({"op": "supersede", "request_id": format!("s{i}"), "agent": "a", "session": "sess-1",
                "request": prev, "topic": "alpha", "kind": "order", "reading": format!("v{i}"),
                "words": format!("w{i}"), "said_at": "2026-11-16T01:00:00Z"}),
        )["request"]
            .as_str()
            .unwrap()
            .to_owned();
    }
    let e = refusal(
        &mut f,
        &json!({"op": "route", "request_id": "rt-deep", "agent": "a", "session": "sess-1",
            "request": r1, "intent": "open"}),
    );
    assert_eq!(e.code, "request_not_current");
    assert!(e.detail.get("current").is_none(), "{:?}", e.detail);

    // A chain ending in a delegation ended by end_delegation (superseded, no successor) gives no current.
    f.objects.insert(
        "d-ended-1".into(),
        json!({"object_type": "request", "status": "superseded", "kind": "delegation",
            "route": "unrouted", "said_at": "2026-11-16T01:00:00Z"}),
    );
    f.objects.insert(
        "d-ended-2".into(),
        json!({"object_type": "request", "status": "superseded", "kind": "delegation",
            "supersedes": oid("request", "d-ended-1"),
            "route": "unrouted", "said_at": "2026-11-16T01:00:00Z"}),
    );
    let e = refusal(
        &mut f,
        &json!({"op": "route", "request_id": "rt-ended-del", "agent": "a", "session": "sess-1",
            "request": "d-ended-1", "intent": "open"}),
    );
    assert_eq!(e.code, "request_not_current");
    assert!(e.detail.get("current").is_none(), "{:?}", e.detail);

    // Failed read leaves refusal detail unchanged.
    let mut failing = FailSearch(f);
    let e = ap::request::execute(
        &mut failing,
        None,
        &json!({"op": "route", "request_id": "rt-fail", "agent": "a", "session": "sess-1",
            "request": r2, "intent": "open"}),
    )
    .expect_err("refused");
    assert_eq!(e.code, "request_not_current");
    assert!(e.detail.get("current").is_none(), "{:?}", e.detail);
}
// spec: specs/ap/request.md#R22
// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
// spec: specs/ap/request.md#R30
#[test]
fn r28_hook_searches_filter_by_session_in_fixed_calls_and_accept_unqualified() {
    let seed_others = || {
        let mut f = F::new();
        for i in 0..100 {
            f.objects.insert(
                format!("other-{i}"),
                json!({
                    "object_type": "request",
                    "status": "current",
                    "route": "unrouted",
                    "session": format!("other-sess-{}", i % 7),
                    "reading": hook_reading(None),
                    "kind": "order",
                    "topic": "other-topic",
                    "said_at": format!("2026-11-16T01:{:02}:{:02}Z", i / 60, i % 60),
                    "words": format!("other request {i}"),
                    "words_verified": false,
                    "truncated": false
                }),
            );
        }
        f
    };

    // 1. With 100 unverified requests of other sessions:
    //    Claude Stop makes 2 calls, Antigravity Stop makes 2 calls, Claude UserPromptSubmit makes 3 calls.
    let mut f = seed_others();
    f.calls.clear();
    assert_eq!(hook(&mut f, None, &stopped("sess-1")), None);
    assert_eq!(f.names(), ["search request", "search request"]);
    assert_eq!(f.calls[0].1["limit"], 1000);
    assert_eq!(f.calls[1].1["limit"], 1000);
    let stop_unverified = f.calls[0].1["where"]["all"].clone();
    let stop_unrouted = f.calls[1].1["where"]["all"].clone();
    assert_eq!(
        stop_unverified,
        json!([{"eq": ["session", "sess-1"]}, {"eq": ["status", "current"]}, {"eq": ["words_verified", false]}])
    );
    assert_eq!(
        stop_unrouted,
        json!([{"eq": ["session", "sess-1"]}, {"eq": ["route", "unrouted"]}, {"eq": ["status", "current"]}])
    );

    let agy_stop = json!({
        "hookEventName": "Stop",
        "conversationId": "conv-1",
        "transcriptPath": agy_record(),
        "continuationActive": false
    });
    f.calls.clear();
    assert_eq!(hook(&mut f, None, &agy_stop), Some("{}".to_owned()));
    assert_eq!(f.names(), ["search request", "search request"]);
    assert_eq!(f.calls[0].1["limit"], 1000);
    assert_eq!(f.calls[1].1["limit"], 1000);
    let agy_unverified = f.calls[0].1["where"]["all"].clone();
    let agy_unrouted = f.calls[1].1["where"]["all"].clone();
    assert_eq!(
        agy_unverified,
        json!([{"eq": ["session", "conv-1"]}, {"eq": ["status", "current"]}, {"eq": ["words_verified", false]}])
    );
    assert_eq!(
        agy_unrouted,
        json!([{"eq": ["session", "conv-1"]}, {"eq": ["route", "unrouted"]}, {"eq": ["status", "current"]}])
    );

    f.calls.clear();
    let first_key = format!("rq{}", f.requests().len() + 3);
    assert_eq!(
        hook(&mut f, None, &submitted("first prompt")),
        Some(unverified(&first_key))
    );
    assert_eq!(
        f.names(),
        [
            "apply record_request",
            "search request",
            "search intent",
            "search request"
        ]
    );
    assert_eq!(f.calls[3].1["limit"], 1000);
    let prompt_unverified = f.calls[3].1["where"]["all"].clone();
    assert_eq!(
        prompt_unverified,
        json!([{"eq": ["session", "sess-1"]}, {"eq": ["status", "current"]}, {"eq": ["words_verified", false]}])
    );
    let first_leaves: Vec<_> = [
        ("claude_stop_unverified", &stop_unverified),
        ("claude_stop_unrouted", &stop_unrouted),
        ("agy_stop_unverified", &agy_unverified),
        ("agy_stop_unrouted", &agy_unrouted),
        ("claude_prompt_unverified", &prompt_unverified),
    ]
    .into_iter()
    .map(|(name, all)| (name, all[0]["eq"][0].as_str()))
    .collect();
    assert_eq!(
        first_leaves,
        vec![
            ("claude_stop_unverified", Some("session")),
            ("claude_stop_unrouted", Some("session")),
            ("agy_stop_unverified", Some("session")),
            ("agy_stop_unrouted", Some("session")),
            ("claude_prompt_unverified", Some("session")),
        ]
    );

    // 2. An unqualified answer (a request lacking optional `session`, as on the engine) still settles
    //    this session's own unverified request in both UserPromptSubmit and Stop without touching others.
    let mut f = seed_others();
    f.objects.insert(
        "no-session".into(),
        json!({
            "object_type": "request",
            "status": "current",
            "route": "aside",
            "route_reason": "legacy",
            "reading": "legacy",
            "kind": "order",
            "topic": "legacy-topic",
            "said_at": "2026-11-16T00:00:00Z",
            "words": "legacy without session",
            "words_verified": false,
            "truncated": false
        }),
    );
    f.wall -= std::time::Duration::from_secs(4);
    let early_key = format!("rq{}", f.requests().len() + 3);
    assert_eq!(
        hook(&mut f, None, &submitted("early sess-1 msg")),
        Some(unverified(&early_key))
    );
    f.wall += std::time::Duration::from_secs(2);
    let second_key = format!("rq{}", f.requests().len() + 3);
    assert_eq!(
        hook(&mut f, None, &submitted("second sess-1 msg")),
        Some(unverified(&second_key))
    );
    f.wall += std::time::Duration::from_secs(2);
    f.files.insert(
        hooked(),
        lines(&[
            typed("2026-11-17T11:59:56.100Z", "early sess-1 msg"),
            answer("2026-11-17T11:59:56.500Z"),
        ]),
    );
    let third_key = format!("rq{}", f.requests().len() + 3);
    let third_out = hook(&mut f, None, &submitted("third sess-1 msg"));
    assert_eq!(f.request(&early_key)["status"], "superseded");
    let upgraded = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "early sess-1 msg")
        .expect("verified copy of early sess-1 msg");
    assert_eq!(
        third_out,
        Some(format!(
            "{}\nap request: settled {early_key} -> {}.",
            unverified(&third_key),
            upgraded.0
        ))
    );
    assert_eq!(upgraded.1["words_verified"], true);
    assert_eq!(f.request(&second_key)["status"], "current");
    assert_eq!(f.request(&second_key)["words_verified"], false);
    assert_eq!(f.request("other-0")["status"], "current");
    assert_eq!(f.request("other-0")["words_verified"], false);

    // Stop also settles and advises when `session` filter answers unqualified (due to `no-session`).
    f.files.insert(
        hooked(),
        lines(&[
            typed("2026-11-17T11:59:56.100Z", "early sess-1 msg"),
            answer("2026-11-17T11:59:56.500Z"),
            typed("2026-11-17T11:59:58.100Z", "second sess-1 msg"),
            answer("2026-11-17T11:59:58.500Z"),
        ]),
    );
    let stop_line = hook(&mut f, None, &stopped("sess-1")).unwrap();
    assert_eq!(f.request(&second_key)["status"], "superseded");
    let upgraded_second = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words"] == "second sess-1 msg")
        .expect("verified copy of second sess-1 msg");
    assert_eq!(upgraded_second.1["words_verified"], true);
    assert!(
        stop_line.contains(upgraded_second.0.as_str()),
        "{stop_line}"
    );
    assert!(!stop_line.contains("other-"), "{stop_line}");

    // 3. A failing search leaves every request untouched and each hook prints its expected line.
    struct FailSearch {
        inner: F,
        searches: usize,
        fail_on: usize,
    }
    impl System for FailSearch {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            if args.first().map(String::as_str) == Some("search") {
                self.searches += 1;
                if self.searches == self.fail_on {
                    return Err(Failure {
                        code: "process_failed",
                        field: "ont".into(),
                        detail: Value::Null,
                    });
                }
            }
            self.inner.call(program, args, input, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d);
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    let mut f = seed_others();
    f.wall -= std::time::Duration::from_secs(2);
    let pending_key = format!("rq{}", f.requests().len() + 3);
    assert_eq!(
        hook(&mut f, None, &submitted("pending msg")),
        Some(unverified(&pending_key))
    );
    f.wall += std::time::Duration::from_secs(2);
    f.files.insert(
        hooked(),
        lines(&[
            typed("2026-11-17T11:59:58.100Z", "pending msg"),
            answer("2026-11-17T11:59:58.500Z"),
        ]),
    );
    let mut failing_stop = FailSearch {
        inner: f,
        searches: 0,
        fail_on: 1,
    };
    assert_eq!(hook(&mut failing_stop, None, &stopped("sess-1")), None);
    assert_eq!(failing_stop.searches, 1);
    assert_eq!(
        failing_stop.inner.request(&pending_key)["status"],
        "current"
    );
    assert_eq!(
        failing_stop.inner.request(&pending_key)["words_verified"],
        false
    );

    let mut failing_agy = FailSearch {
        inner: failing_stop.inner,
        searches: 0,
        fail_on: 1,
    };
    assert_eq!(
        hook(&mut failing_agy, None, &agy_stop),
        Some("{}".to_owned())
    );
    assert_eq!(failing_agy.searches, 1);
    assert_eq!(failing_agy.inner.request(&pending_key)["status"], "current");

    let new_key = format!("rq{}", failing_agy.inner.requests().len() + 3);
    let mut failing_prompt = FailSearch {
        inner: failing_agy.inner,
        searches: 0,
        fail_on: 3,
    };
    assert_eq!(
        hook(&mut failing_prompt, None, &submitted("fresh msg")),
        Some(unverified(&new_key))
    );
    assert_eq!(failing_prompt.searches, 3);
    assert_eq!(
        failing_prompt.inner.request(&pending_key)["status"],
        "current"
    );
    assert_eq!(
        failing_prompt.inner.request(&pending_key)["words_verified"],
        false
    );
    assert_eq!(failing_prompt.inner.request(&new_key)["status"], "current");
    assert_eq!(
        failing_prompt.inner.request(&new_key)["words_verified"],
        false
    );
}

fn scheduled(t: &str, words: &str) -> Value {
    json!({"type": "user", "timestamp": t, "sessionId": "sess-1", "isMeta": true,
        "promptSource": "system", "turnOrigin": "scheduled",
        "message": {"role": "user", "content": words}})
}

// spec: specs/ap/request.md#R28
#[test]
fn r28_timer_prompt_set_aside_at_stop_and_prompt_with_five_second_window() {
    const REASON: &str = "a timer of the session, not the user";

    // 1. Timer line at said_at - 5s sets the request aside at Stop, keeps one session-first
    // search, suppresses the unrouted advisory, and does not rewrite on a second Stop.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("check nightly status")),
        Some(unverified("rq3"))
    );
    f.files.insert(
        hooked(),
        lines(&[
            scheduled("2026-11-17T11:59:55.100Z", "check nightly status"),
            answer("2026-11-17T11:59:56.000Z"),
        ]),
    );
    let calls_before = f.calls.len();
    assert_eq!(hook(&mut f, None, &stopped("sess-1")), None);
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);
    assert_eq!(f.request("rq3")["route"], "aside");
    assert_eq!(f.request("rq3")["route_reason"], REASON);
    let searches: Vec<&Value> = f.calls[calls_before..]
        .iter()
        .filter(|(a, _)| a[0] == "search")
        .map(|(_, b)| b)
        .collect();
    assert_eq!(searches.len(), 2);
    assert_eq!(
        searches[0]["where"]["all"][0],
        json!({"eq": ["session", "sess-1"]})
    );
    let writes_after = f.writes();
    assert_eq!(hook(&mut f, None, &stopped("sess-1")), None);
    assert_eq!(f.writes(), writes_after);

    // 2. Timer line at said_at - 6s, sidechain timer, missing turnOrigin, or non-"scheduled"
    // turnOrigin leaves the request unrouted.
    for bad_line in [
        scheduled("2026-11-17T11:59:54.999Z", "ignored timer"),
        json!({"type": "user", "timestamp": "2026-11-17T12:00:00.100Z", "isMeta": true,
            "isSidechain": true, "promptSource": "system", "turnOrigin": "scheduled",
            "message": {"role": "user", "content": "ignored timer"}}),
        json!({"type": "user", "timestamp": "2026-11-17T12:00:00.100Z", "isMeta": true,
            "promptSource": "system",
            "message": {"role": "user", "content": "ignored timer"}}),
        json!({"type": "user", "timestamp": "2026-11-17T12:00:00.100Z", "isMeta": true,
            "promptSource": "system", "turnOrigin": "system",
            "message": {"role": "user", "content": "ignored timer"}}),
        json!({"type": "user", "timestamp": "2026-11-17T12:00:00.100Z", "isMeta": true,
            "promptSource": "system", "turnOrigin": true,
            "message": {"role": "user", "content": "ignored timer"}}),
    ] {
        let mut f = F::new();
        assert_eq!(
            hook(&mut f, None, &submitted("ignored timer")),
            Some(unverified("rq3"))
        );
        f.files.insert(hooked(), lines(&[bad_line]));
        let writes_before = f.writes();
        assert_eq!(
            hook(&mut f, None, &stopped("sess-1")),
            Some(advisory(1, &["rq3"]))
        );
        assert_eq!(f.writes(), writes_before);
        assert_eq!(f.request("rq3")["route"], "unrouted");
    }

    // 3. Words cut at the R11 bound match the full timer line and set the truncated request aside.
    let mut f = F::new();
    let long_prompt = format!("{}가", "z".repeat(3_999)) + &"q".repeat(30_000);
    assert_eq!(
        hook(&mut f, None, &submitted(&long_prompt)),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["truncated"], true);
    f.files.insert(
        hooked(),
        lines(&[scheduled("2026-11-17T12:00:00.100Z", &long_prompt)]),
    );
    assert_eq!(hook(&mut f, None, &stopped("sess-1")), None);
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["truncated"], true);
    assert_eq!(f.request("rq3")["words"], "z".repeat(3_999));
    assert_eq!(f.request("rq3")["route"], "aside");
    assert_eq!(f.request("rq3")["route_reason"], REASON);

    // 4. An aside refused by the store leaves the request as it is (current, unverified, unrouted).
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("refused timer")),
        Some(unverified("rq3"))
    );
    f.files.insert(
        hooked(),
        lines(&[scheduled("2026-11-17T12:00:00.100Z", "refused timer")]),
    );
    f.refuse = Some((
        "set_request_aside",
        json!({"status": "refused", "code": "request_confirms_an_intent"}),
    ));
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &["rq3"]))
    );
    assert!(f.refuse.is_none());
    assert!(f.names().iter().any(|n| n == "apply set_request_aside"));
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);
    assert_eq!(f.request("rq3")["route"], "unrouted");
    assert!(f.request("rq3").get("route_reason").is_none());
}

// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn r27_timer_prompt_set_aside_at_next_prompt_without_settled_line() {
    let mut f = F::new();
    f.wall -= std::time::Duration::from_secs(2);
    assert_eq!(
        hook(&mut f, None, &submitted("timer ping")),
        Some(unverified("rq3"))
    );
    f.wall += std::time::Duration::from_secs(2);
    f.files.insert(
        hooked(),
        lines(&[scheduled("2026-11-17T11:59:58.100Z", "timer ping")]),
    );
    assert_eq!(
        hook(&mut f, None, &submitted("owner follow up")),
        Some(unverified("rq4"))
    );
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);
    assert_eq!(f.request("rq3")["route"], "aside");
    assert_eq!(
        f.request("rq3")["route_reason"],
        "a timer of the session, not the user"
    );
    assert_eq!(f.request("rq4")["route"], "unrouted");
}

// spec: specs/ap/request.md#R28
#[test]
fn r28_owner_line_before_or_after_timer_wins_and_peer_or_unreadable_record_changes_nothing() {
    // 1. Owner typed the same text BEFORE the timer line (even outside the 5s window).
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("same words")),
        Some(unverified("rq3"))
    );
    f.files.insert(
        hooked(),
        lines(&[
            typed("2026-11-17T11:59:40.000Z", "same words"),
            scheduled("2026-11-17T11:59:59.000Z", "same words"),
        ]),
    );
    let _ = hook(&mut f, None, &stopped("sess-1"));
    assert_eq!(f.request("rq3")["status"], "superseded");
    let verified = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current")
        .unwrap();
    assert_eq!(verified.1["words_verified"], true);
    assert_eq!(verified.1["route"], "unrouted");

    // 2. Owner typed the same text AFTER the timer line.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("same words")),
        Some(unverified("rq3"))
    );
    f.files.insert(
        hooked(),
        lines(&[
            scheduled("2026-11-17T11:59:58.000Z", "same words"),
            typed("2026-11-17T12:00:01.000Z", "same words"),
        ]),
    );
    let _ = hook(&mut f, None, &stopped("sess-1"));
    assert_eq!(f.request("rq3")["status"], "superseded");
    let verified = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current")
        .unwrap();
    assert_eq!(verified.1["words_verified"], true);
    assert_eq!(verified.1["route"], "unrouted");

    // 3. A peer's line (non-scheduled origin, or peer envelope even with turnOrigin scheduled)
    // changes nothing.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("peer status note")),
        Some(unverified("rq3"))
    );
    f.files.insert(
        hooked(),
        lines(&[
            json!({"type": "user", "timestamp": "2026-11-17T12:00:00.100Z",
            "isMeta": true, "promptSource": "peer", "turnOrigin": "peer",
            "message": {"role": "user", "content": "peer status note"}}),
        ]),
    );
    let writes_before = f.writes();
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &["rq3"]))
    );
    assert_eq!(f.writes(), writes_before);
    assert_eq!(f.request("rq3")["route"], "unrouted");

    let mut f = F::new();
    let peer_words = "<cross-session-message from=\"peer-1\">hi</cross-session-message>";
    f.objects.insert(
        "rq3".into(),
        json!({"object_type": "request", "status": "current", "route": "unrouted",
            "session": "sess-1", "topic": "walk", "kind": "order",
            "said_at": NOW, "words": peer_words, "words_verified": false,
            "truncated": false,
            "reading": "Recorded by the hook of the CLI; kind and reading are not yet an agent's."}),
    );
    f.files.insert(
        hooked(),
        lines(&[scheduled("2026-11-17T12:00:00.100Z", peer_words)]),
    );
    let writes_before = f.writes();
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &["rq3"]))
    );
    assert_eq!(f.writes(), writes_before);
    assert_eq!(f.request("rq3")["route"], "unrouted");

    // 4. An unreadable record (missing file or corrupt bytes) changes nothing.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("unreadable check")),
        Some(unverified("rq3"))
    );
    let writes_before = f.writes();
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &["rq3"]))
    );
    assert_eq!(f.writes(), writes_before);
    assert_eq!(f.request("rq3")["route"], "unrouted");

    f.files.insert(hooked(), b"{not json\n".to_vec());
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &["rq3"]))
    );
    assert_eq!(f.writes(), writes_before);
    assert_eq!(f.request("rq3")["route"], "unrouted");
}

// spec: specs/ap/request.md#R28
#[test]
fn r28_answered_owner_line_still_keeps_timer_from_setting_request_aside() {
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("same words")),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["said_at"], NOW);
    f.files.insert(
        hooked(),
        lines(&[
            typed("2026-11-17T11:59:40.000Z", "same words"),
            answer("2026-11-17T11:59:45.000Z"),
            scheduled("2026-11-17T11:59:59.000Z", "same words"),
        ]),
    );
    let writes_before = f.writes();
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &["rq3"]))
    );
    assert_eq!(f.writes(), writes_before);
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);
    assert_eq!(f.request("rq3")["route"], "unrouted");
}

// spec: specs/ap/request.md#R7
// spec: specs/ap/request.md#R28
#[test]
fn r28_owner_scheduled_settles_unmarked_scheduled_stays_unverified_and_routed_timer_keeps_route() {
    // 1. origin.kind "human" with turnOrigin "scheduled" (no isMeta) goes the owner's way and
    // supersedes rq3 as verified instead of setting it aside.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("owner with scheduled origin")),
        Some(unverified("rq3"))
    );
    let human_scheduled = with(
        typed("2026-11-17T12:00:00.100Z", "owner with scheduled origin"),
        "turnOrigin",
        json!("scheduled"),
    );
    f.files.insert(hooked(), lines(&[human_scheduled]));
    let _ = hook(&mut f, None, &stopped("sess-1"));
    assert_eq!(f.request("rq3")["status"], "superseded");
    let verified = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current")
        .unwrap();
    assert_eq!(verified.1["words_verified"], true);
    assert_eq!(verified.1["route"], "unrouted");
    assert!(verified.1.get("route_reason").is_none());

    // 2. turnOrigin "scheduled" without isMeta and without origin is neither the owner's (R7(a))
    // nor a timer line (R28): rq3 stays current, unverified, and unrouted.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("scheduled without meta or origin")),
        Some(unverified("rq3"))
    );
    f.files.insert(
        hooked(),
        lines(&[json!({
            "type": "user",
            "timestamp": "2026-11-17T12:00:00.100Z",
            "sessionId": "sess-1",
            "turnOrigin": "scheduled",
            "message": {"role": "user", "content": "scheduled without meta or origin"}
        })]),
    );
    let _ = hook(&mut f, None, &stopped("sess-1"));
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);
    assert_eq!(f.request("rq3")["route"], "unrouted");
    assert!(f.request("rq3").get("route_reason").is_none());

    // 3. A request already routed by a Lead keeps its route even when a matching timer line exists.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("routed timer prompt")),
        Some(unverified("rq3"))
    );
    run(
        &mut f,
        &json!({
            "op": "route", "request_id": "rt-timer", "agent": "lead", "session": "sess-1",
            "request": "rq3", "intent": "open"
        }),
    );
    f.files.insert(
        hooked(),
        lines(&[scheduled("2026-11-17T12:00:00.100Z", "routed timer prompt")]),
    );
    let writes_before = f.writes();
    assert_eq!(hook(&mut f, None, &stopped("sess-1")), None);
    assert_eq!(f.writes(), writes_before);
    assert_eq!(f.request("rq3")["status"], "current");
    assert_eq!(f.request("rq3")["words_verified"], false);
    assert_eq!(f.request("rq3")["route"], "subject");
    assert_eq!(f.request("rq3")["subject"], oid("intent", "open"));
    assert!(f.request("rq3").get("route_reason").is_none());
}

// spec: specs/ap/request.md#R7
// spec: specs/ap/request.md#R28
#[test]
fn r7_words_need_a_line_of_human_origin() {
    let enqueue = |t: &str, c: &str| json!({"type": "queue-operation", "timestamp": t, "operation": "enqueue", "content": c});
    let attachment = |t: &str, kind: &str, prompt: &str| {
        json!({"type": "attachment", "timestamp": t,
            "attachment": {"type": "queued_command", "origin": {"kind": kind}, "prompt": prompt}})
    };
    let marker =
        |t: &str, kind: &str, ep: &str| json!({"type": kind, "timestamp": t, "entrypoint": ep});
    let assert_refused = |record: &[Value], at: &str, code: &str, detail: Value, label: &str| {
        let mut f = F::new();
        f.files.insert(PATH.into(), lines(record));
        let e = refusal(&mut f, &from(at));
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), &e.detail),
            (code, "words_from", &detail),
            "{label}"
        );
    };

    // (i) A user line without `origin` or with null `origin` is refused.
    let no_origin = without(typed(T, "headless prompt"), "origin");
    let null_origin = with(typed(T, "headless prompt"), "origin", Value::Null);
    assert_refused(
        std::slice::from_ref(&no_origin),
        AT,
        "words_not_found",
        json!(0),
        "(i) absent origin",
    );
    assert_refused(
        &[null_origin],
        AT,
        "words_not_found",
        json!(0),
        "(i) null origin",
    );

    // (ii) A lone enqueue line is refused.
    let lone = enqueue(T, "lone queued");
    assert_refused(
        std::slice::from_ref(&lone),
        AT,
        "words_not_found",
        json!(0),
        "(ii) lone enqueue",
    );

    // (iii) An enqueue line between a `cli` line and an `sdk-cli` line is refused.
    let between = [
        marker("2026-11-16T04:59:59.000Z", "system", "cli"),
        enqueue(T, "between entrypoints"),
        marker("2026-11-16T05:00:01.000Z", "assistant", "sdk-cli"),
    ];
    assert_refused(
        &between,
        AT,
        "words_not_found",
        json!(0),
        "(iii) enqueue between cli and sdk-cli",
    );

    // (iv) An enqueue line whose words stand elsewhere only in an `isMeta` line or in an
    // attachment of origin `task-notification` is refused.
    let only_meta = [
        enqueue(T, "only meta"),
        with(
            typed("2026-11-16T05:00:01.000Z", "only meta"),
            "isMeta",
            json!(true),
        ),
    ];
    let only_task = [
        enqueue(T, "only task"),
        attachment("2026-11-16T05:00:01.000Z", "task-notification", "only task"),
    ];
    assert_refused(
        &only_meta,
        AT,
        "words_not_found",
        json!(0),
        "(iv) only isMeta",
    );
    assert_refused(
        &only_task,
        AT,
        "words_not_found",
        json!(0),
        "(iv) only task-notification",
    );

    // (v) An enqueue line with a later human attachment of the same words counts at the enqueue's second.
    let with_attachment = [
        enqueue(T, "queued with attachment"),
        attachment(
            "2026-11-16T05:00:01.000Z",
            "human",
            "queued with attachment",
        ),
    ];
    assert_eq!(
        from_record_words(&lines(&with_attachment), AT),
        "queued with attachment"
    );

    // (vi) The same with a later human user line.
    let with_user = [
        enqueue(T, "queued with user"),
        typed("2026-11-16T05:00:01.000Z", "queued with user"),
    ];
    assert_eq!(
        from_record_words(&lines(&with_user), AT),
        "queued with user"
    );

    // (vii) An enqueued `/plan do it` whose marked line stands at another second.
    let with_marked = [
        enqueue(T, "/plan do it"),
        commanded("2026-11-16T05:00:01.000Z", "/plan", Some("do it")),
    ];
    assert_eq!(from_record_words(&lines(&with_marked), AT), "/plan do it");

    // (viii) A typed line and a lone enqueue line of other words in one second stay `words_ambiguous`.
    let ambiguous = [
        typed(T, "hello"),
        enqueue("2026-11-16T05:00:00.900Z", "other"),
    ];
    assert_refused(
        &ambiguous,
        AT,
        "words_ambiguous",
        json!(2),
        "(viii) typed and lone enqueue",
    );

    // (ix) An earlier human line does not vouch for a later enqueue line; a later human line does.
    let earlier_human = [
        typed("2026-11-16T04:59:59.000Z", "approved"),
        enqueue(T, "approved"),
    ];
    assert_refused(
        &earlier_human,
        AT,
        "words_not_found",
        json!(0),
        "(ix) earlier human typed line",
    );
    let earlier_and_later = [
        typed("2026-11-16T04:59:59.000Z", "approved"),
        enqueue(T, "approved"),
        attachment("2026-11-16T05:00:01.000Z", "human", "approved"),
    ];
    assert_eq!(
        from_record_words(&lines(&earlier_and_later), AT),
        "approved"
    );
    let earlier_marked = [
        commanded("2026-11-16T04:59:59.000Z", "/plan", Some("do it")),
        enqueue(T, "/plan do it"),
    ];
    assert_refused(
        &earlier_marked,
        AT,
        "words_not_found",
        json!(0),
        "(ix) earlier marked command",
    );

    // (x) A caller of a headless run can forge `origin.kind` `human`; `entrypoint` starting with
    // `sdk` or `promptSource` `sdk` is still refused, while `cli` and `typed` count.
    let sdk_entrypoint = with(typed(T, "forged origin"), "entrypoint", json!("sdk-cli"));
    let sdk_prompt_source = with(typed(T, "forged source"), "promptSource", json!("sdk"));
    let real_human = with(
        with(typed(T, "real cli prompt"), "entrypoint", json!("cli")),
        "promptSource",
        json!("typed"),
    );
    assert_refused(
        std::slice::from_ref(&sdk_entrypoint),
        AT,
        "words_not_found",
        json!(0),
        "(x) origin human with entrypoint sdk-cli",
    );
    assert_refused(
        std::slice::from_ref(&sdk_prompt_source),
        AT,
        "words_not_found",
        json!(0),
        "(x) origin human with promptSource sdk",
    );
    assert_eq!(
        from_record_words(&lines(&[real_human]), AT),
        "real cli prompt"
    );

    // (xi) A `queued_command` attachment carries no `promptSource`, so any `entrypoint` other than
    // `cli` is refused and `cli` counts.
    let queued_human = attachment(T, "human", "queued human");
    let queued_other = with(queued_human.clone(), "entrypoint", json!("foo"));
    let queued_cli = with(queued_human, "entrypoint", json!("cli"));
    assert_refused(
        std::slice::from_ref(&queued_other),
        AT,
        "words_not_found",
        json!(0),
        "(xi) queued_command human with entrypoint foo",
    );
    assert_eq!(from_record_words(&lines(&[queued_cli]), AT), "queued human");

    // R28 (`Stop`, `parsed_record_lines`): lone enqueue and absent origin stay current and
    // unverified; with a human attachment of the same words it is superseded and verified.
    for (label, prompt, record) in [
        ("stop lone enqueue", "lone queued", vec![lone]),
        ("stop absent origin", "headless prompt", vec![no_origin]),
    ] {
        let mut f = F::new();
        assert_eq!(
            hook(&mut f, None, &submitted(prompt)),
            Some(unverified("rq3"))
        );
        let row = at_stop(&mut f, &record);
        assert_eq!(stored(&row), whole(prompt, false), "{label}");
        assert_eq!(row["status"], "current", "{label}");
    }
    // R27 (c) and R28: `UserPromptSubmit` with a forged headless line records unverified, and
    // `Stop` leaves it current and unverified.
    for (label, prompt, record) in [
        (
            "hook entrypoint sdk-cli",
            "forged origin",
            vec![sdk_entrypoint],
        ),
        (
            "hook promptSource sdk",
            "forged source",
            vec![sdk_prompt_source],
        ),
    ] {
        let mut f = holding(&record);
        assert_eq!(
            hook(&mut f, None, &submitted(prompt)),
            Some(unverified("rq3")),
            "{label}"
        );
        let row = at_stop(&mut f, &record);
        assert_eq!(stored(&row), whole(prompt, false), "{label}");
        assert_eq!(row["status"], "current", "{label}");
    }
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("queued with attachment")),
        Some(unverified("rq3"))
    );
    let row = at_stop(&mut f, &with_attachment);
    assert_eq!(f.request("rq3")["status"], "superseded");
    assert_eq!(
        stored(&row),
        whole("queued with attachment", true),
        "stop with human attachment"
    );
}
// spec: specs/ap/request.md#R28
#[test]
fn r28_an_owner_line_answered_before_said_at_does_not_settle_a_later_request() {
    // The test clock (`F::wall`) is `NOW` (`2026-11-17T12:00:00Z`), so each unverified request
    // recorded below gets `said_at = 2026-11-17T12:00:00Z`.
    let old_owner = typed("2026-11-17T11:59:50.000Z", "approved");
    // Strictly before `said_at`: settles neither (a) nor the old owner line in (b).
    let old_answer = answer("2026-11-17T11:59:55.000Z");
    // At the same second as `said_at` (not strictly earlier) and strictly after `said_at`.
    let same_second_answer = answer("2026-11-17T12:00:00.500Z");
    let later_answer = answer("2026-11-17T12:00:01.000Z");

    // (a) Owner line "approved", an earlier answer, then the prompt rerun (unverified at NOW)
    // with a `user` line without `origin` for it: after Stop it stays current and unverified.
    let rerun_no_origin = without(typed("2026-11-17T12:00:00.100Z", "approved"), "origin");
    let mut f = holding(&[old_owner.clone(), old_answer.clone()]);
    assert_eq!(
        hook(&mut f, None, &submitted("approved")),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["said_at"], NOW);
    let row = at_stop(
        &mut f,
        &[old_owner.clone(), old_answer.clone(), rerun_no_origin],
    );
    assert_eq!(row["status"], "current", "(a) stays current");
    assert_eq!(
        stored(&row),
        whole("approved", false),
        "(a) stays unverified"
    );

    // (b) Same, but with a new line of human origin "approved" after the answer: superseded and verified.
    let new_owner = typed("2026-11-17T12:00:00.100Z", "approved");
    let mut f = holding(&[old_owner.clone(), old_answer.clone()]);
    assert_eq!(
        hook(&mut f, None, &submitted("approved")),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["said_at"], NOW);
    let row = at_stop(&mut f, &[old_owner.clone(), old_answer.clone(), new_owner]);
    assert_eq!(f.request("rq3")["status"], "superseded", "(b) superseded");
    assert_eq!(stored(&row), whole("approved", true), "(b) verified");
    assert_eq!(row["supersedes"]["native_key"], "rq3");

    // (c) An owner line whose first answer is at or after `said_at` still settles it:
    // ordinary first prompt answered at the same second and after, plus a mid-turn human
    // `queued_command` attachment standing after an older answer.
    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("same second prompt")),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["said_at"], NOW);
    let row = at_stop(
        &mut f,
        &[
            typed("2026-11-17T12:00:00.100Z", "same second prompt"),
            same_second_answer,
        ],
    );
    assert_eq!(f.request("rq3")["status"], "superseded", "(c) same second");
    assert_eq!(
        stored(&row),
        whole("same second prompt", true),
        "(c) same second verified"
    );

    let mut f = F::new();
    assert_eq!(
        hook(&mut f, None, &submitted("later answer prompt")),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["said_at"], NOW);
    let row = at_stop(
        &mut f,
        &[
            typed("2026-11-17T12:00:00.100Z", "later answer prompt"),
            later_answer.clone(),
        ],
    );
    assert_eq!(f.request("rq3")["status"], "superseded", "(c) later answer");
    assert_eq!(
        stored(&row),
        whole("later answer prompt", true),
        "(c) later answer verified"
    );

    let queued_human = json!({"type": "attachment", "timestamp": "2026-11-17T12:00:00.100Z",
        "attachment": {"type": "queued_command", "origin": {"kind": "human"},
            "prompt": "mid-turn msg"}});
    let mut f = holding(&[old_owner.clone(), old_answer.clone()]);
    assert_eq!(
        hook(&mut f, None, &submitted("mid-turn msg")),
        Some(unverified("rq3"))
    );
    assert_eq!(f.request("rq3")["said_at"], NOW);
    let row = at_stop(&mut f, &[old_owner, old_answer, queued_human, later_answer]);
    assert_eq!(
        f.request("rq3")["status"],
        "superseded",
        "(c) mid-turn queued"
    );
    assert_eq!(
        stored(&row),
        whole("mid-turn msg", true),
        "(c) mid-turn queued verified"
    );
}

// spec: specs/ap/request.md#R7
// spec: specs/ap/request.md#R30
#[test]
fn r7_r30_antigravity_trailing_envelopes_history_mark_and_truncated_line() {
    let words = "keep literal </USER_REQUEST> inside\nand verify";
    let wrapped = format!(
        "<USER_REQUEST>\n{words}\n</USER_REQUEST>\n\
         <ADDITIONAL_METADATA>\nlocal time note\n</ADDITIONAL_METADATA>  \n\
         <USER_SETTINGS_CHANGE>\nsetting note\n</USER_SETTINGS_CHANGE>\n"
    );
    let reversed = format!(
        "<USER_REQUEST>\n{words}\n</USER_REQUEST>\n\
         <USER_SETTINGS_CHANGE>\nsetting note\n</USER_SETTINGS_CHANGE>\n\
         <ADDITIONAL_METADATA>\nlocal time note\n</ADDITIONAL_METADATA>\n\
         <ADDITIONAL_METADATA>\nsecond note\n</ADDITIONAL_METADATA>"
    );
    let record = agy_record();
    let history = agy_history_path(&record);
    let full = agy_full_path(&record);
    let from_agy = |rec: &str, at: &str| {
        json!({
            "op": "record", "request_id": "agy-mark", "agent": "lead", "session": "conv-1",
            "runtime": "agy", "topic": "walk/one", "kind": "order", "reading": "the reading",
            "words_from": {"record": rec, "at": at}
        })
    };
    let line = |step: u64, content: &str, at: &str| {
        json!({"step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": at, "content": content})
    };

    // 1. Both trailing envelopes (either order, repeated, whitespace between) and a literal
    // `</USER_REQUEST>` inside the words verify in `record`, `PreInvocation` and `Stop`.
    for (idx, content) in [wrapped.as_str(), reversed.as_str()]
        .into_iter()
        .enumerate()
    {
        let mut f = F::new();
        f.wall = wall_at("2026-11-16T05:00:00Z");
        f.files.insert(
            record.clone(),
            lines(&[line(idx as u64, content, "2026-11-16T05:00:00Z")]),
        );
        let mut h = lines(&[agy_history_entry(
            "conv-1",
            words,
            "2026-11-16T05:01:00Z",
            idx == 0,
        )]);
        // Prepend a broken line and exercise numeric timestamp for idx == 1 (within 60 s).
        h.splice(0..0, b"{not json\n".iter().copied());
        f.files.insert(history.clone(), h);

        let v = run(&mut f, &from_agy(&record, AT));
        assert_eq!(v["words_verified"], true);
        let key = v["request"].as_str().unwrap().to_owned();
        assert_eq!(f.request(&key)["words"], words);
        assert_eq!(injected(&mut f, &record, words), "");

        let mut fp = F::new();
        fp.wall = wall_at("2026-11-16T05:00:00Z");
        fp.files.insert(
            record.clone(),
            lines(&[line(idx as u64, content, "2026-11-16T05:00:00Z")]),
        );
        fp.files.insert(
            history.clone(),
            lines(&[agy_history_entry(
                "conv-1",
                words,
                "2026-11-16T05:01:00Z",
                idx == 0,
            )]),
        );
        let message = injected(&mut fp, &record, words);
        assert!(message.contains("(verified, unrouted)"), "{message}");
    }
    // `Stop` upgrades an unverified request once transcript + history arrive with both envelopes.
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T05:00:00Z");
    let msg = injected(&mut f, &record, words);
    assert!(msg.contains("(unverified, unrouted)"), "{msg}");
    f.files.insert(
        record.clone(),
        lines(&[line(0, &wrapped, "2026-11-16T05:00:00Z")]),
    );
    f.files.insert(
        history.clone(),
        lines(&[agy_history_entry(
            "conv-1",
            words,
            "2026-11-16T04:59:00Z",
            false,
        )]),
    );
    hook(
        &mut f,
        None,
        &json!({"hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record}),
    )
    .unwrap();
    assert_eq!(stored(&current(&f)), whole(words, true));

    // 2. Without a history line, with another conversationId, with a display that differs, and
    // 5 minutes after the line: `words_from` refuses `words_not_found`, hooks stay unverified.
    let rejects: [(&str, Option<Vec<u8>>); 4] = [
        ("missing history", None),
        (
            "other conversationId",
            Some(lines(&[agy_history_entry(
                "conv-other",
                words,
                "2026-11-16T05:00:00Z",
                true,
            )])),
        ),
        (
            "different display",
            Some(lines(&[agy_history_entry(
                "conv-1",
                "other words",
                "2026-11-16T05:00:00Z",
                true,
            )])),
        ),
        (
            "5 minutes after the line",
            Some(lines(&[agy_history_entry(
                "conv-1",
                words,
                "2026-11-16T05:05:00Z",
                true,
            )])),
        ),
    ];
    for (label, hist_bytes) in rejects {
        let mut f = F::new();
        f.files.insert(
            record.clone(),
            lines(&[line(0, &wrapped, "2026-11-16T05:00:00Z")]),
        );
        if let Some(hb) = hist_bytes {
            f.files.insert(history.clone(), hb);
        }
        assert_eq!(
            refusal(&mut f, &from_agy(&record, AT)).code,
            "words_not_found",
            "{label}"
        );
        let msg = injected(&mut f, &record, words);
        assert!(msg.contains("(unverified, unrouted)"), "{label}: {msg}");
        hook(
            &mut f,
            None,
            &json!({"hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record}),
        )
        .unwrap();
        assert_eq!(stored(&current(&f)), whole(words, false), "{label}");
    }

    // 3. Truncated `content`: verified when `transcript_full.jsonl` holds the same `step_index`,
    // not counted when `transcript_full.jsonl` is absent or lacks that `step_index`.
    let trunc = json!({
        "step_index": 7, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE",
        "created_at": "2026-11-16T05:00:00Z", "content": "<USER_REQUEST>\ncut...",
        "truncated_fields": ["content"]
    });
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T05:00:00Z");
    f.files
        .insert(record.clone(), lines(std::slice::from_ref(&trunc)));
    f.files.insert(
        full.clone(),
        lines(&[line(7, &wrapped, "2026-11-16T05:00:00Z")]),
    );
    push_agy_history(&mut f, &record, words, "2026-11-16T05:00:00Z");
    let v = run(&mut f, &from_agy(&record, AT));
    assert_eq!(v["words_verified"], true);
    let key = v["request"].as_str().unwrap().to_owned();
    assert_eq!(f.request(&key)["words"], words);
    assert_eq!(injected(&mut f, &record, words), "");
    // Exactly 1 transcript + 1 history + 1 full read during PreInvocation (never double-read).
    f.reads.set(0);
    let _ = injected(&mut f, &record, words);
    assert_eq!(f.reads.get(), 3, "sidecars read at most once per call");

    let mut fp = F::new();
    fp.wall = wall_at("2026-11-16T05:00:00Z");
    fp.files
        .insert(record.clone(), lines(std::slice::from_ref(&trunc)));
    fp.files.insert(
        full.clone(),
        lines(&[line(7, &wrapped, "2026-11-16T05:00:00Z")]),
    );
    push_agy_history(&mut fp, &record, words, "2026-11-16T05:00:00Z");
    let msg = injected(&mut fp, &record, words);
    assert!(msg.contains("(verified, unrouted)"), "{msg}");

    for (label, full_bytes) in [
        ("missing transcript_full", None),
        (
            "wrong step_index in transcript_full",
            Some(lines(&[line(8, &wrapped, "2026-11-16T05:00:00Z")])),
        ),
    ] {
        let mut f = F::new();
        f.files
            .insert(record.clone(), lines(std::slice::from_ref(&trunc)));
        if let Some(fb) = full_bytes {
            f.files.insert(full.clone(), fb);
        }
        push_agy_history(&mut f, &record, words, "2026-11-16T05:00:00Z");
        assert_eq!(
            refusal(&mut f, &from_agy(&record, AT)).code,
            "words_not_found",
            "{label}"
        );
        let msg = injected(&mut f, &record, words);
        assert!(msg.contains("(unverified, unrouted)"), "{label}: {msg}");
    }

    // 4. Unreadable history file (PermissionDenied): `words_not_found` in `record`, unverified in hooks.
    struct UnreadableHistory {
        inner: F,
        history: String,
    }
    impl System for UnreadableHistory {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            self.inner.call(program, args, input, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path == self.history {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            self.inner.read(path)
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let mut inner = F::new();
    inner.files.insert(
        record.clone(),
        lines(&[line(0, &wrapped, "2026-11-16T05:00:00Z")]),
    );
    push_agy_history(&mut inner, &record, words, "2026-11-16T05:00:00Z");
    let mut denied = UnreadableHistory {
        inner,
        history: history.clone(),
    };
    let e = execute(&mut denied, None, &from_agy(&record, AT)).expect_err("permission denied");
    assert_eq!(e.code, "words_not_found");
    let pre = json!({"hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": record, "cwd": "/w/work/walk-topic"});
    let out = hook(&mut denied, None, &pre).unwrap();
    assert!(out.contains("(unverified, unrouted)"), "{out}");
    hook(
        &mut denied,
        None,
        &json!({"hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record}),
    )
    .unwrap();
    assert_eq!(stored(&current(&denied.inner)), whole(words, false));

    // 5. Late delivery: typed at 10:00:00 and delivered at 10:20:00 is verified.
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T10:20:00Z");
    f.files.insert(
        record.clone(),
        lines(&[line(0, &wrapped, "2026-11-16T10:20:00Z")]),
    );
    f.files.insert(
        history.clone(),
        lines(&[agy_history_entry(
            "conv-1",
            words,
            "2026-11-16T10:00:00Z",
            true,
        )]),
    );
    let v = run(&mut f, &from_agy(&record, "2026-11-16T10:20:00"));
    assert_eq!(v["words_verified"], true);
    assert_eq!(injected(&mut f, &record, words), "");

    let mut fp = F::new();
    fp.wall = wall_at("2026-11-16T10:20:00Z");
    fp.files.insert(
        record.clone(),
        lines(&[line(0, &wrapped, "2026-11-16T10:20:00Z")]),
    );
    fp.files.insert(
        history.clone(),
        lines(&[agy_history_entry(
            "conv-1",
            words,
            "2026-11-16T10:00:00Z",
            true,
        )]),
    );
    let msg = injected(&mut fp, &record, words);
    assert!(msg.contains("(verified, unrouted)"), "{msg}");

    // 6. Typed once, two lines with the same words: first verified, second not; the hook
    // records an unverified request and never vouches through the older line.
    // Typed twice, both verified.
    let two_lines = lines(&[
        line(0, &wrapped, "2026-11-16T10:00:00Z"),
        line(1, &wrapped, "2026-11-16T10:20:00Z"),
    ]);
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T10:20:00Z");
    f.files.insert(record.clone(), two_lines.clone());
    f.files.insert(
        history.clone(),
        lines(&[agy_history_entry(
            "conv-1",
            words,
            "2026-11-16T10:00:00Z",
            true,
        )]),
    );
    let v = run(&mut f, &from_agy(&record, "2026-11-16T10:00:00"));
    assert_eq!(v["words_verified"], true);
    assert_eq!(
        refusal(&mut f, &from_agy(&record, "2026-11-16T10:20:00")).code,
        "words_not_found"
    );
    let msg = injected(&mut f, &record, words);
    assert!(msg.contains("(unverified, unrouted)"), "{msg}");
    assert_eq!(f.request("rq4")["words_verified"], false);
    assert_eq!(f.request("rq4")["said_at"], "2026-11-16T10:20:00Z");
    assert!(f.request("rq4").get("record").is_none());

    let mut f = F::new();
    f.wall = wall_at("2026-11-16T10:20:00Z");
    f.files.insert(record.clone(), two_lines.clone());
    f.files.insert(
        history.clone(),
        lines(&[
            agy_history_entry("conv-1", words, "2026-11-16T10:00:00Z", true),
            agy_history_entry("conv-1", words, "2026-11-16T10:15:00Z", true),
        ]),
    );
    let v1 = run(&mut f, &from_agy(&record, "2026-11-16T10:00:00"));
    assert_eq!(v1["words_verified"], true);
    let mut second = from_agy(&record, "2026-11-16T10:20:00");
    second["request_id"] = json!("agy-mark-2");
    let v2 = run(&mut f, &second);
    assert_eq!(v2["words_verified"], true);
    assert_eq!(injected(&mut f, &record, words), "");

    let mut fp = F::new();
    fp.wall = wall_at("2026-11-16T10:20:00Z");
    fp.files.insert(record.clone(), two_lines);
    fp.files.insert(
        history.clone(),
        lines(&[
            agy_history_entry("conv-1", words, "2026-11-16T10:00:00Z", true),
            agy_history_entry("conv-1", words, "2026-11-16T10:15:00Z", true),
        ]),
    );
    let msg = injected(&mut fp, &record, words);
    assert!(msg.contains("(verified, unrouted)"), "{msg}");
    assert_eq!(fp.request("rq3")["said_at"], "2026-11-16T10:20:00Z");
}

// spec: specs/ap/request.md#R28
// spec: specs/ap/request.md#R30
#[test]
fn r28_r30_antigravity_stop_ignores_owner_line_answered_before_said_at() {
    let words = "approved";
    let record = agy_record();
    let history = agy_history_path(&record);
    let typed = json!({
        "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT",
        "status": "DONE", "created_at": "2026-11-16T10:00:00Z",
        "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
    });
    let hist = lines(&[agy_history_entry(
        "conv-1",
        words,
        "2026-11-16T10:00:00Z",
        true,
    )]);
    let pre = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": record, "cwd": "/w/work/walk-topic"
    });
    let stop = json!({
        "hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record
    });
    let run_case = |said_at: &str, after: Value| {
        let mut f = F::new();
        f.wall = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(ap::watch::epoch(said_at).unwrap());
        let msg = hook(&mut f, None, &pre).unwrap();
        assert!(msg.contains("(unverified, unrouted)"), "{said_at}: {msg}");
        let old_key = f
            .requests()
            .into_iter()
            .find(|(_, o)| o["status"] == "current")
            .unwrap()
            .0
            .clone();
        assert_eq!(f.request(&old_key)["said_at"], said_at);
        f.files
            .insert(record.clone(), lines(&[typed.clone(), after]));
        f.files.insert(history.clone(), hist.clone());
        hook(&mut f, None, &stop).unwrap();
        let old_status = f.request(&old_key)["status"].clone();
        let now = current(&f);
        (old_status, now)
    };

    // Typed at 10:00:00, answered by MODEL (`PLANNER_RESPONSE` or `GENERIC`) at 10:00:05:
    // said at 10:00:01 is settled (taking the line's `said_at` 10:00:00Z); said at 10:05:00 is not.
    for kind in ["PLANNER_RESPONSE", "GENERIC"] {
        let ans = json!({
            "step_index": 1, "source": "MODEL", "type": kind,
            "created_at": "2026-11-16T10:00:05Z"
        });
        let (old_status, now) = run_case("2026-11-16T10:00:01Z", ans.clone());
        assert_eq!(old_status, "superseded", "{kind}: 10:00:01");
        assert_eq!(stored(&now), whole(words, true), "{kind}: 10:00:01");
        assert_eq!(now["said_at"], "2026-11-16T10:00:00Z", "{kind}: 10:00:01");

        let (old_status, now) = run_case("2026-11-16T10:05:00Z", ans);
        assert_eq!(old_status, "current", "{kind}: 10:05:00");
        assert_eq!(stored(&now), whole(words, false), "{kind}: 10:05:00");
        assert_eq!(now["said_at"], "2026-11-16T10:05:00Z", "{kind}: 10:05:00");
    }

    // `SYSTEM` and `SYSTEM_SDK` lines alone are not answers, so 10:05:00 still settles (taking the
    // line's `said_at` 10:00:00Z).
    for src in ["SYSTEM", "SYSTEM_SDK"] {
        let sys = json!({
            "step_index": 1, "source": src, "type": "GENERIC",
            "created_at": "2026-11-16T10:00:05Z"
        });
        let (old_status, now) = run_case("2026-11-16T10:05:00Z", sys);
        assert_eq!(old_status, "superseded", "{src}: 10:05:00");
        assert_eq!(stored(&now), whole(words, true), "{src}: 10:05:00");
        assert_eq!(now["said_at"], "2026-11-16T10:00:00Z", "{src}: 10:05:00");
    }
}

// spec: specs/ap/request.md#R30
#[test]
fn r30_antigravity_hook_freshness_dedup_and_unmarked_repeat() {
    let words = "continue";
    let record = agy_record();
    let history = agy_history_path(&record);
    let uline = |step: u64, at: &str| {
        json!({
            "step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": at,
            "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
        })
    };
    let hline = |at: &str| agy_history_entry("conv-1", words, at, true);
    let pre = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": record, "cwd": "/w/work/walk-topic"
    });
    let new_f = F::new;

    // 1. An unrecorded line of 11 minutes ago gives an unverified request.
    let mut f = new_f();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:11:00Z");
    let msg = hook(&mut f, None, &pre).unwrap();
    assert!(msg.contains("(unverified, unrouted)"), "{msg}");
    assert_eq!(f.request("rq3")["words_verified"], false);
    assert_eq!(f.request("rq3")["said_at"], "2026-11-16T10:11:00Z");
    assert!(f.request("rq3").get("record").is_none());

    // 2. An unrecorded line of 9 minutes ago gives a verified request.
    let mut f = new_f();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:09:00Z");
    let msg = hook(&mut f, None, &pre).unwrap();
    assert!(msg.contains("(verified, unrouted)"), "{msg}");
    assert_eq!(f.request("rq3")["words_verified"], true);
    assert_eq!(f.request("rq3")["said_at"], "2026-11-16T10:00:00Z");
    assert_eq!(f.request("rq3")["record"], record);

    // 3. Three calls in one turn give one request, the last of them an hour later.
    let mut f = new_f();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    let out1 = hook(&mut f, None, &pre).unwrap();
    assert!(out1.contains("(verified, unrouted)"), "{out1}");
    f.wall = wall_at("2026-11-16T10:02:00Z");
    assert_eq!(hook(&mut f, None, &pre).unwrap(), "{}");
    f.wall = wall_at("2026-11-16T11:00:05Z");
    assert_eq!(hook(&mut f, None, &pre).unwrap(), "{}");
    assert_eq!(f.requests().len(), 1);
    assert_eq!(f.request("rq3")["words_verified"], true);

    // 4. The same words typed twice by the owner give two verified requests.
    let mut f = new_f();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    let out1 = hook(&mut f, None, &pre).unwrap();
    assert!(out1.contains("(verified, unrouted)"), "{out1}");
    f.files.insert(
        record.clone(),
        lines(&[
            uline(0, "2026-11-16T10:00:00Z"),
            uline(1, "2026-11-16T10:20:00Z"),
        ]),
    );
    f.files.insert(
        history.clone(),
        lines(&[hline("2026-11-16T10:00:00Z"), hline("2026-11-16T10:15:00Z")]),
    );
    f.wall = wall_at("2026-11-16T10:20:05Z");
    let out2 = hook(&mut f, None, &pre).unwrap();
    assert!(out2.contains("(verified, unrouted)"), "{out2}");
    assert_eq!(f.requests().len(), 2);
    assert_eq!(f.request("rq3")["words_verified"], true);
    assert_eq!(f.request("rq3")["said_at"], "2026-11-16T10:00:00Z");
    assert_eq!(f.request("rq4")["words_verified"], true);
    assert_eq!(f.request("rq4")["said_at"], "2026-11-16T10:20:00Z");

    // 5. A message without a mark that repeats typed words is recorded unverified and not dropped.
    let mut f = new_f();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    let out1 = hook(&mut f, None, &pre).unwrap();
    assert!(out1.contains("(verified, unrouted)"), "{out1}");
    f.files.insert(
        record.clone(),
        lines(&[
            uline(0, "2026-11-16T10:00:00Z"),
            uline(1, "2026-11-16T10:20:00Z"),
        ]),
    );
    f.wall = wall_at("2026-11-16T10:20:05Z");
    let out2 = hook(&mut f, None, &pre).unwrap();
    assert!(out2.contains("(unverified, unrouted)"), "{out2}");
    assert_eq!(f.requests().len(), 2);
    assert_eq!(f.request("rq3")["words_verified"], true);
    assert_eq!(f.request("rq4")["words_verified"], false);
    assert_eq!(f.request("rq4")["words"], words);
    assert_eq!(f.request("rq4")["said_at"], "2026-11-16T10:20:05Z");
    assert!(f.request("rq4").get("record").is_none());
}

// spec: specs/ap/request.md#R30
#[test]
fn r30_antigravity_stop_raises_one_request_per_unrecorded_typed_line() {
    let words = "continue";
    let record = agy_record();
    let history = agy_history_path(&record);
    let uline = |step: u64, at: &str| {
        json!({
            "step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": at,
            "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
        })
    };
    let hline = |at: &str| agy_history_entry("conv-1", words, at, true);
    let pre = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": record, "cwd": "/w/work/walk-topic"
    });
    let stop = json!({
        "hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record
    });
    let seed_unv = |f: &mut F, id: &str, said_at: &str| {
        run(
            f,
            &json!({
                "op": "record", "request_id": id, "agent": "hook", "session": "conv-1",
                "runtime": "agy", "topic": "walk-topic", "kind": "order",
                "reading": hook_reading(None), "words": words, "said_at": said_at
            }),
        )["request"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let verified_count = |f: &F| {
        f.requests()
            .into_iter()
            .filter(|(_, o)| o["status"] == "current" && o["words_verified"] == true)
            .count()
    };

    // 1. A typed line with its verified request and an older unverified request of the same words:
    // after Stop there is still one verified request, and the unverified one stays unverified.
    let mut f = F::new();
    let old_unv = seed_unv(&mut f, "unv-old", "2026-11-16T09:59:50Z");
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    let out = hook(&mut f, None, &pre).unwrap();
    assert!(out.contains("(verified, unrouted)"), "{out}");
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 1);
    assert_eq!(f.request(&old_unv)["status"], "current");
    assert_eq!(f.request(&old_unv)["words_verified"], false);

    // 2. When a second typed line has no verified request yet (and the first line still has no MODEL
    // answer), Stop skips the already-recorded first line and raises the genuine unverified request.
    let mut f = F::new();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    assert!(
        hook(&mut f, None, &pre)
            .unwrap()
            .contains("(verified, unrouted)")
    );
    let unv_2 = seed_unv(&mut f, "unv-line-2", "2026-11-16T10:20:05Z");
    f.files.insert(
        record.clone(),
        lines(&[
            uline(0, "2026-11-16T10:00:00Z"),
            uline(1, "2026-11-16T10:20:00Z"),
        ]),
    );
    f.files.insert(
        history.clone(),
        lines(&[hline("2026-11-16T10:00:00Z"), hline("2026-11-16T10:15:00Z")]),
    );
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 2);
    assert_eq!(f.request(&unv_2)["status"], "superseded");

    // 3. One unrecorded line never raises two unverified requests, and a failed or unqualified
    // store line-use check raises none.
    let mut f = F::new();
    let u1 = seed_unv(&mut f, "unv-a", "2026-11-16T10:00:01Z");
    let u2 = seed_unv(&mut f, "unv-b", "2026-11-16T10:00:02Z");
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.fail_search_on_said_at = true;
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 0);
    f.fail_search_on_said_at = false;
    f.unqualified = true;
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 0);
    f.unqualified = false;
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 1);
    assert_eq!(f.request(&u1)["status"], "superseded");
    assert_eq!(f.request(&u1)["said_at"], "2026-11-16T10:00:01Z");
    assert_eq!(f.request(&u2)["status"], "current");
    assert_eq!(f.request(&u2)["words_verified"], false);
    let raised = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current" && o["words_verified"] == true)
        .unwrap()
        .1;
    assert_eq!(raised["said_at"], "2026-11-16T10:00:00Z");

    // 4. Reviewer's sequence: hook without line, line appears, Stop supersedes to verified with
    // the line's `said_at`, then hook again within ten minutes with no new line returns `{}`.
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T10:00:05Z");
    let out1 = hook(&mut f, None, &pre).unwrap();
    assert!(out1.contains("(unverified, unrouted)"), "{out1}");
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 1);
    let raised = current(&f);
    assert_eq!(raised["words_verified"], true);
    assert_eq!(raised["said_at"], "2026-11-16T10:00:00Z");
    assert_eq!(raised["record"], record);
    f.wall = wall_at("2026-11-16T10:05:00Z");
    assert_eq!(hook(&mut f, None, &pre).unwrap(), "{}");
    assert_eq!(f.requests().len(), 2);
    assert_eq!(verified_count(&f), 1);

    // 5. `words_from` first, then PreInvocation for the same line returns `{}`.
    // When `words_from` already recorded the same `(record, said_at)` with different words,
    // PreInvocation records unverified (neither verified nor lost).
    let mut f = F::new();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    let wf = json!({
        "op": "record", "request_id": "wf-1", "agent": "lead", "session": "other-s",
        "runtime": "agy", "topic": "walk-topic", "kind": "order", "reading": "r",
        "words_from": {"record": record, "at": "2026-11-16T10:00:00"}
    });
    assert_eq!(run(&mut f, &wf)["words_verified"], true);
    assert_eq!(hook(&mut f, None, &pre).unwrap(), "{}");
    assert_eq!(verified_count(&f), 1);

    let mut f = F::new();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    run(
        &mut f,
        &json!({
            "op": "record", "request_id": "wf-diff", "agent": "lead", "session": "other-s",
            "runtime": "agy", "topic": "walk-topic", "kind": "order", "reading": "r",
            "words": "other words", "said_at": "2026-11-16T10:00:00Z"
        }),
    );
    let diff_key = f.requests().into_iter().next().unwrap().0.clone();
    f.objects.get_mut(&diff_key).unwrap()["words_verified"] = json!(true);
    f.objects.get_mut(&diff_key).unwrap()["record"] = json!(record);
    let out_diff = hook(&mut f, None, &pre).unwrap();
    assert!(out_diff.contains("(unverified, unrouted)"), "{out_diff}");
    assert_eq!(verified_count(&f), 1);

    // 6. Store refuses or fails `agy_line_use` in PreInvocation: records unverified (never lost,
    // never counts as unused).
    for mode in ["fail", "unqualified"] {
        let mut f = F::new();
        f.files
            .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
        f.files
            .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
        f.wall = wall_at("2026-11-16T10:00:05Z");
        if mode == "fail" {
            f.fail_line_use = true;
        } else {
            f.unqualified_line_use = true;
        }
        let out_err = hook(&mut f, None, &pre).unwrap();
        assert!(
            out_err.contains("(unverified, unrouted)"),
            "{mode}: {out_err}"
        );
        assert_eq!(verified_count(&f), 0, "{mode}");
        assert_eq!(f.requests().len(), 1, "{mode}");
    }

    // 7. A verified request later superseded by an agent still blocks reuse of its line in both
    // PreInvocation and Stop.
    let mut f = F::new();
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f.wall = wall_at("2026-11-16T10:00:05Z");
    assert!(
        hook(&mut f, None, &pre)
            .unwrap()
            .contains("(verified, unrouted)")
    );
    let first_key = f
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current")
        .unwrap()
        .0
        .clone();
    run(
        &mut f,
        &json!({
            "op": "supersede", "request": first_key, "request_id": "agent-sup", "agent": "lead",
            "session": "conv-1", "topic": "walk-topic", "kind": "stop", "reading": "superseded",
            "words": "different", "said_at": "2026-11-16T10:00:06Z"
        }),
    );
    let unv_after = seed_unv(&mut f, "unv-after-sup", "2026-11-16T10:00:10Z");
    assert_eq!(hook(&mut f, None, &pre).unwrap(), "{}");
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(f.request(&unv_after)["status"], "current");
    assert_eq!(f.request(&unv_after)["words_verified"], false);
    assert_eq!(verified_count(&f), 0);

    // 8. A line more than 600 seconds older than the request is refused at Stop (even with no MODEL
    // answer between them).
    let mut f = F::new();
    let stale_unv = seed_unv(&mut f, "unv-stale", "2026-11-16T10:20:00Z");
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(f.request(&stale_unv)["status"], "current");
    assert_eq!(f.request(&stale_unv)["words_verified"], false);
    assert_eq!(verified_count(&f), 0);
}

// spec: specs/ap/request.md#R30
#[test]
fn r30_antigravity_line_identity_session_match_freshness_and_malformed_line() {
    let words = "approved";
    let record_a = agy_record();
    let full_a = agy_full_path(&record_a);
    let history = agy_history_path(&record_a);
    let uline = |step: u64, at: &str| {
        json!({
            "step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": at,
            "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
        })
    };
    let hline = |conv: &str, at: &str| agy_history_entry(conv, words, at, true);
    let seed_unv = |f: &mut F, id: &str, session: &str, said_at: &str| {
        run(
            f,
            &json!({
                "op": "record", "request_id": id, "agent": "hook", "session": session,
                "runtime": "agy", "topic": "walk-topic", "kind": "order",
                "reading": hook_reading(None), "words": words, "said_at": said_at
            }),
        )["request"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let verified_count = |f: &F| {
        f.requests()
            .into_iter()
            .filter(|(_, o)| o["status"] == "current" && o["words_verified"] == true)
            .count()
    };

    // 1. One typed line verified under `transcript.jsonl` cannot be verified a second time via
    // `transcript_full.jsonl` (and vice versa) in either `PreInvocation` or `Stop`.
    let mut f = F::new();
    let body = lines(&[uline(0, "2026-11-16T10:00:00Z")]);
    f.files.insert(record_a.clone(), body.clone());
    f.files.insert(full_a.clone(), body.clone());
    f.files.insert(
        history.clone(),
        lines(&[hline("conv-1", "2026-11-16T10:00:00Z")]),
    );
    f.wall = wall_at("2026-11-16T10:00:05Z");
    let pre_a = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": record_a, "cwd": "/w/work/walk-topic"
    });
    assert!(
        hook(&mut f, None, &pre_a)
            .unwrap()
            .contains("(verified, unrouted)")
    );
    let pre_full = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": full_a, "cwd": "/w/work/walk-topic"
    });
    assert_eq!(hook(&mut f, None, &pre_full).unwrap(), "{}");
    assert_eq!(f.refused_reused, 0);
    let unv_a = seed_unv(&mut f, "unv-full-stop", "conv-1", "2026-11-16T10:00:05Z");
    hook(
        &mut f,
        None,
        &json!({"hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": full_a}),
    )
    .unwrap();
    assert_eq!(f.request(&unv_a)["status"], "current");
    assert_eq!(f.request(&unv_a)["words_verified"], false);
    assert_eq!(verified_count(&f), 1);

    let mut f_rev = F::new();
    f_rev.files.insert(record_a.clone(), body.clone());
    f_rev.files.insert(full_a.clone(), body);
    f_rev.files.insert(
        history.clone(),
        lines(&[hline("conv-1", "2026-11-16T10:00:00Z")]),
    );
    f_rev.wall = wall_at("2026-11-16T10:00:05Z");
    assert_eq!(
        run(
            &mut f_rev,
            &json!({
                "op": "record", "request_id": "wf-full", "agent": "lead", "session": "other-s",
                "runtime": "agy", "topic": "walk-topic", "kind": "order", "reading": "r",
                "words_from": {"record": full_a, "at": "2026-11-16T10:00:00"}
            })
        )["words_verified"],
        true
    );
    assert_eq!(hook(&mut f_rev, None, &pre_a).unwrap(), "{}");
    let unv_rev = seed_unv(&mut f_rev, "unv-rev-stop", "conv-1", "2026-11-16T10:00:05Z");
    hook(
        &mut f_rev,
        None,
        &json!({"hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record_a}),
    )
    .unwrap();
    assert_eq!(f_rev.request(&unv_rev)["status"], "current");
    assert_eq!(f_rev.request(&unv_rev)["words_verified"], false);
    assert_eq!(verified_count(&f_rev), 1);

    // 2. A hook for `conv-B` pointing at `conv-A`'s transcript never verifies in `PreInvocation`
    // or upgrades in `Stop`.
    let mut f_cross = F::new();
    f_cross
        .files
        .insert(record_a.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f_cross.files.insert(
        history.clone(),
        lines(&[hline("conv-1", "2026-11-16T10:00:00Z")]),
    );
    f_cross.wall = wall_at("2026-11-16T10:00:05Z");
    let pre_b = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-B",
        "lastUserInput": words, "transcriptPath": record_a, "cwd": "/w/work/walk-topic"
    });
    let out_b = hook(&mut f_cross, None, &pre_b).unwrap();
    assert!(out_b.contains("(unverified, unrouted)"), "{out_b}");
    assert_eq!(verified_count(&f_cross), 0);
    let unv_b = current(&f_cross);
    let unv_b_key = f_cross
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current")
        .unwrap()
        .0
        .clone();
    assert_eq!(unv_b["session"], "conv-B");
    assert!(unv_b.get("record").is_none());
    hook(
        &mut f_cross,
        None,
        &json!({"hookEventName": "Stop", "conversationId": "conv-B", "transcriptPath": record_a}),
    )
    .unwrap();
    assert_eq!(f_cross.request(&unv_b_key)["status"], "current");
    assert_eq!(f_cross.request(&unv_b_key)["words_verified"], false);
    assert_eq!(verified_count(&f_cross), 0);

    // 3. A transcript line newer than the request's `said_at` (Stop) or newer than the port's
    // wall clock (PreInvocation) never satisfies the freshness bound.
    let mut f_future_stop = F::new();
    let old_unv = seed_unv(
        &mut f_future_stop,
        "unv-10",
        "conv-1",
        "2026-11-16T10:00:00Z",
    );
    f_future_stop
        .files
        .insert(record_a.clone(), lines(&[uline(0, "2026-11-16T13:00:00Z")]));
    f_future_stop.files.insert(
        history.clone(),
        lines(&[hline("conv-1", "2026-11-16T13:00:00Z")]),
    );
    hook(
        &mut f_future_stop,
        None,
        &json!({"hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record_a}),
    )
    .unwrap();
    assert_eq!(f_future_stop.request(&old_unv)["status"], "current");
    assert_eq!(f_future_stop.request(&old_unv)["words_verified"], false);
    assert_eq!(verified_count(&f_future_stop), 0);

    let mut f_future_pre = F::new();
    f_future_pre.wall = wall_at(NOW);
    f_future_pre
        .files
        .insert(record_a.clone(), lines(&[uline(0, "2026-11-17T12:05:00Z")]));
    f_future_pre.files.insert(
        history.clone(),
        lines(&[hline("conv-1", "2026-11-17T12:05:00Z")]),
    );
    let out_fp = hook(&mut f_future_pre, None, &pre_a).unwrap();
    assert!(out_fp.contains("(unverified, unrouted)"), "{out_fp}");
    assert_eq!(current(&f_future_pre)["said_at"], NOW);
    assert_eq!(verified_count(&f_future_pre), 0);

    // 4. A cut/malformed trailing line in `transcriptPath` prevents `PreInvocation` from
    // vouching through an earlier valid `USER_INPUT` line.
    let mut f_cut = F::new();
    let mut cut_bytes = lines(&[uline(0, "2026-11-16T10:00:00Z")]);
    cut_bytes.extend_from_slice(br#"{"type":"USER_INPUT","content":"<USER_REQUEST>\ncut"#);
    f_cut.files.insert(record_a.clone(), cut_bytes);
    f_cut.files.insert(
        history.clone(),
        lines(&[hline("conv-1", "2026-11-16T10:00:00Z")]),
    );
    f_cut.wall = wall_at("2026-11-16T10:00:05Z");
    let out_cut = hook(&mut f_cut, None, &pre_a).unwrap();
    assert!(out_cut.contains("(unverified, unrouted)"), "{out_cut}");
    assert_eq!(verified_count(&f_cut), 0);
}

// spec: specs/ap/request.md#R30
#[test]
fn r30_antigravity_pre_invocation_does_not_verify_answered_line() {
    let words = "continue";
    let record = agy_record();
    let history = agy_history_path(&record);
    let uline = |step: u64, at: &str| {
        json!({
            "step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": at,
            "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
        })
    };
    let mline = |step: u64, at: &str| {
        json!({
            "step_index": step, "source": "MODEL", "type": "GENERIC", "created_at": at
        })
    };
    let hline = |at: &str| agy_history_entry("conv-1", words, at, true);
    let pre = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": record, "cwd": "/w/work/walk-topic"
    });
    let stop = json!({
        "hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record
    });
    let verified_count = |f: &F| {
        f.requests()
            .into_iter()
            .filter(|(_, o)| o["status"] == "current" && o["words_verified"] == true)
            .count()
    };

    // Exact sequence from the review:
    // 1. 09:00 owner types "continue" before L0 is written -> unverified; Stop raises through L0.
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T09:00:00Z");
    let out1 = hook(&mut f, None, &pre).unwrap();
    assert!(out1.contains("(unverified, unrouted)"), "{out1}");
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T09:00:00Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T09:00:00Z")]));
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 1);
    assert_eq!(current(&f)["said_at"], "2026-11-16T09:00:00Z");

    // 2. 10:00 owner types "continue" again before L1 is written. Last line is still L0 (used,
    // same words): hook answers `{}`, nothing recorded. Then L1 and MODEL answer M1 are written;
    // Stop finds no current unverified request, so L1 stays unused.
    f.wall = wall_at("2026-11-16T10:00:00Z");
    assert_eq!(hook(&mut f, None, &pre).unwrap(), "{}");
    f.files.insert(
        record.clone(),
        lines(&[
            uline(0, "2026-11-16T09:00:00Z"),
            uline(1, "2026-11-16T10:00:00Z"),
            mline(2, "2026-11-16T10:00:05Z"),
        ]),
    );
    f.files.insert(
        history.clone(),
        lines(&[hline("2026-11-16T09:00:00Z"), hline("2026-11-16T10:00:00Z")]),
    );
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 1);

    // 3. 10:05 an agent hands "continue" before its line is written. L1 is unused, 5 minutes old,
    // typed, and followed by M1: PreInvocation must never make a new verified request from it.
    f.wall = wall_at("2026-11-16T10:05:00Z");
    let out3 = hook(&mut f, None, &pre).unwrap();
    assert!(!out3.contains("(verified, unrouted)"), "{out3}");
    assert_eq!(verified_count(&f), 1);

    // Variant where no prior unverified request exists in the action log: Step 3 records
    // unverified (not verified, not dropped).
    let mut f_unv = F::new();
    f_unv.files.insert(
        record.clone(),
        lines(&[
            uline(0, "2026-11-16T10:00:00Z"),
            mline(1, "2026-11-16T10:00:05Z"),
        ]),
    );
    f_unv
        .files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f_unv.wall = wall_at("2026-11-16T10:05:00Z");
    let out_unv = hook(&mut f_unv, None, &pre).unwrap();
    assert!(out_unv.contains("(unverified, unrouted)"), "{out_unv}");
    assert_eq!(verified_count(&f_unv), 0);

    // Later firing within the same turn after a MODEL line, when the line IS already used:
    // the line-use check runs first, so PreInvocation still answers `{}`.
    let mut f_used = F::new();
    f_used
        .files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:00Z")]));
    f_used
        .files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
    f_used.wall = wall_at("2026-11-16T10:00:02Z");
    assert!(
        hook(&mut f_used, None, &pre)
            .unwrap()
            .contains("(verified, unrouted)")
    );
    f_used.files.insert(
        record.clone(),
        lines(&[
            uline(0, "2026-11-16T10:00:00Z"),
            mline(1, "2026-11-16T10:00:05Z"),
        ]),
    );
    f_used.wall = wall_at("2026-11-16T10:00:10Z");
    assert_eq!(hook(&mut f_used, None, &pre).unwrap(), "{}");
    assert_eq!(verified_count(&f_used), 1);

    // SYSTEM, SYSTEM_SDK, and sidechain MODEL lines are not answers, so a fresh unused line
    // still verifies in PreInvocation.
    for other in [
        json!({"step_index": 1, "source": "SYSTEM", "type": "GENERIC", "created_at": "2026-11-16T10:00:05Z"}),
        json!({"step_index": 1, "source": "SYSTEM_SDK", "type": "GENERIC", "created_at": "2026-11-16T10:00:05Z"}),
        json!({"step_index": 1, "source": "MODEL", "type": "GENERIC", "isSidechain": true, "created_at": "2026-11-16T10:00:05Z"}),
    ] {
        let mut f_ok = F::new();
        f_ok.files.insert(
            record.clone(),
            lines(&[uline(0, "2026-11-16T10:00:00Z"), other.clone()]),
        );
        f_ok.files
            .insert(history.clone(), lines(&[hline("2026-11-16T10:00:00Z")]));
        f_ok.wall = wall_at("2026-11-16T10:09:00Z");
        let msg = hook(&mut f_ok, None, &pre).unwrap();
        assert!(msg.contains("(verified, unrouted)"), "{other}: {msg}");
    }
}

// spec: specs/ap/request.md#R30
#[test]
fn r30_antigravity_stop_accepts_line_slightly_after_hook_clock() {
    let words = "continue";
    let record = agy_record();
    let history = agy_history_path(&record);
    let uline = |step: u64, at: &str| {
        json!({
            "step_index": step, "source": "USER_EXPLICIT", "type": "USER_INPUT",
            "status": "DONE", "created_at": at,
            "content": format!("<USER_REQUEST>\n{words}\n</USER_REQUEST>")
        })
    };
    let hline = |at: &str| agy_history_entry("conv-1", words, at, true);
    let pre = json!({
        "hookEventName": "PreInvocation", "conversationId": "conv-1",
        "lastUserInput": words, "transcriptPath": record, "cwd": "/w/work/walk-topic"
    });
    let stop = json!({
        "hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": record
    });
    let verified_count = |f: &F| {
        f.requests()
            .into_iter()
            .filter(|(_, o)| o["status"] == "current" && o["words_verified"] == true)
            .count()
    };

    // Second route: hook clock is 1 second behind the line's created_at. Stop must still claim
    // the line so it is not left unused for the next copy.
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T10:00:00Z");
    let out1 = hook(&mut f, None, &pre).unwrap();
    assert!(out1.contains("(unverified, unrouted)"), "{out1}");
    f.files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:00:01Z")]));
    f.files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:00:01Z")]));
    hook(&mut f, None, &stop).unwrap();
    assert_eq!(verified_count(&f), 1);
    assert_eq!(current(&f)["said_at"], "2026-11-16T10:00:01Z");
    assert_eq!(current(&f)["record"], record);
    // Next copy at 10:05 finds the line already used and returns `{}` (even with no MODEL line).
    f.wall = wall_at("2026-11-16T10:05:00Z");
    assert_eq!(hook(&mut f, None, &pre).unwrap(), "{}");
    assert_eq!(verified_count(&f), 1);

    // A line more than 60 seconds after the request's said_at is still refused at Stop.
    let mut f_far = F::new();
    f_far.wall = wall_at("2026-11-16T10:00:00Z");
    let out_far = hook(&mut f_far, None, &pre).unwrap();
    assert!(out_far.contains("(unverified, unrouted)"), "{out_far}");
    f_far
        .files
        .insert(record.clone(), lines(&[uline(0, "2026-11-16T10:01:01Z")]));
    f_far
        .files
        .insert(history.clone(), lines(&[hline("2026-11-16T10:01:01Z")]));
    hook(&mut f_far, None, &stop).unwrap();
    assert_eq!(verified_count(&f_far), 0);
    assert_eq!(current(&f_far)["words_verified"], false);
}

// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
// spec: specs/ap/request.md#R30
#[test]
fn route_by_lead_routes_single_open_intent_and_skips_unsafe_cases() {
    let lead = |f: &mut F, key: &str, status: &str, session: &str| {
        f.objects.insert(
            key.into(),
            json!({"object_type": "intent", "status": status, "lead_session": session}),
        );
    };
    let routed_msg = "routed to i1; route it again only if it belongs elsewhere";

    // 1. One open intent (draft, assumed, confirmed) routes Claude hook prompt and ignores closed/retired.
    for status in ["draft", "assumed", "confirmed"] {
        let mut f = holding(&[typed(T, "hello")]);
        lead(&mut f, "i1", status, "sess-1");
        lead(&mut f, "i-met", "met", "sess-1");
        lead(&mut f, "i-ret", "retired", "sess-1");
        let line = hook(&mut f, None, &submitted("hello")).unwrap();
        assert!(line.contains(routed_msg), "{status}: {line}");
        assert!(!line.contains("op route, request rq3"), "{status}: {line}");
        let r = f.request("rq3");
        assert_eq!(
            (&r["route"], &r["subject"]),
            (&json!("subject"), &oid("intent", "i1"))
        );
        assert_eq!(r["words_verified"], true);
        let apply = f
            .calls
            .iter()
            .find(|(_, b)| b["action_type"] == "route_request")
            .unwrap();
        assert_eq!(
            apply.1["request_id"],
            "hook-r-cf5184dac80235d4f1db99f7e806f2ea"
        );
    }

    // 2. Closed/retired only, none, or two open intents leave the request unrouted.
    for intents in [
        vec![("i-met", "met"), ("i-ret", "retired")],
        vec![],
        vec![("i1", "draft"), ("i2", "confirmed")],
    ] {
        let mut f = holding(&[typed(T, "hello")]);
        for (k, st) in &intents {
            lead(&mut f, k, st, "sess-1");
        }
        let line = hook(&mut f, None, &submitted("hello")).unwrap();
        assert_eq!(line, recorded("rq3", AT), "{intents:?}");
        assert_eq!(f.request("rq3")["route"], "unrouted", "{intents:?}");
    }

    // 3. Antigravity PreInvocation routes to the single open intent and prints the notice.
    let mut f = F::new();
    f.wall = wall_at("2026-11-16T05:00:00Z");
    lead(&mut f, "i1", "confirmed", "conv-1");
    let msg = injected(&mut f, &agy_record(), "hello agy");
    assert!(msg.contains(routed_msg), "{msg}");
    assert_eq!(f.request("rq3")["subject"], oid("intent", "i1"));

    // 4. Failed or unqualified intent search leaves the recorded request unrouted quietly.
    struct MockIntent {
        inner: F,
        busy: bool,
        unqualified: bool,
    }
    impl System for MockIntent {
        fn call(&mut self, p: &str, a: &[String], b: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("search") && b["object_type"] == "intent" {
                assert!(
                    ms <= 5_000,
                    "route_by_lead search timeout not bounded: {ms}"
                );
                if self.busy {
                    return refused("store_busy");
                }
                if self.unqualified {
                    self.inner.unqualified = true;
                    let r = self.inner.call(p, a, b, ms);
                    self.inner.unqualified = false;
                    return r;
                }
            }
            self.inner.call(p, a, b, ms)
        }
        fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(p)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d)
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    for (busy, unqualified) in [(false, true), (true, false)] {
        let mut w = MockIntent {
            inner: holding(&[typed(T, "hello")]),
            busy,
            unqualified,
        };
        lead(&mut w.inner, "i1", "draft", "sess-1");
        assert_eq!(
            hook(&mut w, None, &submitted("hello")),
            Some(recorded("rq3", AT))
        );
        assert_eq!(w.inner.request("rq3")["route"], "unrouted");
        assert_eq!(w.inner.pauses, 0, "route_by_lead must not retry");
    }

    // 5. Stop routes unrouted hook requests, skips already-routed and non-hook (words_from/agent)
    //    requests, and advises only on requests still unrouted; second firing writes nothing more.
    let log_creator = |f: &mut F, key: &str, action_type: &str, agent: &str| {
        f.applied_log.insert(
            key.to_owned(),
            json!({
                "action_id": key,
                "action_type": action_type,
                "actor": {"agent": agent, "session": "sess-1", "role": "lead"},
                "outcome": "applied",
                "edits": [],
            }),
        );
    };
    let mut f = F::new();
    let hook_r = f.create(&json!({"words": "w1", "words_verified": false, "reading": "Recorded by the hook of the CLI; kind and reading are not yet an agent's.", "kind": "order", "topic": "t", "said_at": "2026-11-16T01:00:00Z", "session": "sess-1"}));
    log_creator(&mut f, &hook_r, "record_request", "hook");
    let done_r = f.create(&json!({"words": "w2", "words_verified": true, "reading": "Recorded by the hook of the CLI; kind and reading are not yet an agent's.", "kind": "order", "topic": "t", "said_at": "2026-11-16T01:01:00Z", "session": "sess-1"}));
    log_creator(&mut f, &done_r, "record_request", "hook");
    run(
        &mut f,
        &json!({"op": "route", "request_id": "m0", "agent": "lead", "session": "sess-1", "request": done_r, "aside": "manual"}),
    );
    let agent_r = said(&mut f, "ag", "sess-1", "2026-11-16T01:02:00Z");
    log_creator(&mut f, &agent_r, "record_request", "lead");
    lead(&mut f, "i1", "confirmed", "sess-1");
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &[&agent_r]))
    );
    assert_eq!(f.request(&hook_r)["subject"], oid("intent", "i1"));
    assert_eq!(f.request(&done_r)["route"], "aside");
    assert_eq!(f.request(&agent_r)["route"], "unrouted");
    let writes = f.writes();
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &[&agent_r]))
    );
    assert_eq!(f.writes(), writes);

    // 6. Antigravity Stop returns `{}` when the only unrouted hook request was routed by lead.
    let mut f = F::new();
    let agy_r = f.create(&json!({"words": "a1", "words_verified": false, "reading": "Recorded by the hook of the CLI; kind and reading are not yet an agent's.", "kind": "order", "topic": "t", "said_at": "2026-11-16T01:00:00Z", "session": "conv-1"}));
    log_creator(&mut f, &agy_r, "record_request", "hook");
    lead(&mut f, "i1", "confirmed", "conv-1");
    let stop = json!({"hookEventName": "Stop", "conversationId": "conv-1", "transcriptPath": agy_record()});
    assert_eq!(hook(&mut f, None, &stop), Some("{}".to_owned()));
    assert_eq!(f.request(&agy_r)["subject"], oid("intent", "i1"));
}

// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn route_by_lead_checks_creator_log_and_continuation_and_command_reading() {
    let hook_reading = "Recorded by the hook of the CLI; kind and reading are not yet an agent's.";
    let lead = |f: &mut F, key: &str, status: &str, session: &str| {
        f.objects.insert(
            key.into(),
            json!({"object_type": "intent", "status": status, "lead_session": session}),
        );
    };
    let log_creator = |f: &mut F, key: &str, action_type: &str, agent: &str| {
        f.applied_log.insert(
            key.to_owned(),
            json!({
                "action_id": key,
                "action_type": action_type,
                "actor": {"agent": agent, "session": "sess-1", "role": "lead"},
                "outcome": "applied",
                "edits": [],
            }),
        );
    };

    // 1. Agent-recorded and agent-superseded requests keeping HOOK_READING stay unrouted on Stop;
    //    missing log row also fails closed; hook-created command prompt routes on Stop.
    let mut f = F::new();
    let rec_agent = f.create(&json!({"words": "a", "words_verified": false, "reading": hook_reading, "kind": "order", "topic": "t", "said_at": "2026-11-16T01:00:00Z", "session": "sess-1"}));
    log_creator(&mut f, &rec_agent, "record_request", "lead");
    let sup_agent = f.create(&json!({"words": "b", "words_verified": true, "reading": hook_reading, "kind": "decision", "topic": "t", "said_at": "2026-11-16T01:01:00Z", "session": "sess-1"}));
    log_creator(&mut f, &sup_agent, "supersede_request", "lead");
    let no_log = f.create(&json!({"words": "c", "words_verified": false, "reading": hook_reading, "kind": "order", "topic": "t", "said_at": "2026-11-16T01:02:00Z", "session": "sess-1"}));
    let cmd_hook = f.create(&json!({"words": "d", "words_verified": true, "reading": format!("{hook_reading} Command: /plan."), "kind": "order", "topic": "t", "said_at": "2026-11-16T01:03:00Z", "session": "sess-1"}));
    log_creator(&mut f, &cmd_hook, "supersede_request", "hook");
    lead(&mut f, "i1", "confirmed", "sess-1");
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(3, &[&rec_agent, &sup_agent, &no_log]))
    );
    assert_eq!(f.request(&rec_agent)["route"], "unrouted");
    assert_eq!(f.request(&sup_agent)["route"], "unrouted");
    assert_eq!(f.request(&no_log)["route"], "unrouted");
    assert_eq!(f.request(&cmd_hook)["subject"], oid("intent", "i1"));

    // 2. Failed ont log fails closed (nothing routed).
    let mut f = F::new();
    f.fail_log = true;
    let hook_r = f.create(&json!({"words": "x", "words_verified": false, "reading": hook_reading, "kind": "order", "topic": "t", "said_at": "2026-11-16T01:00:00Z", "session": "sess-1"}));
    log_creator(&mut f, &hook_r, "record_request", "hook");
    lead(&mut f, "i1", "confirmed", "sess-1");
    assert_eq!(
        hook(&mut f, None, &stopped("sess-1")),
        Some(advisory(1, &[&hook_r]))
    );
    assert_eq!(f.request(&hook_r)["route"], "unrouted");

    // 3. Multi-page intent search: two open across pages, closed on page 2, missing continuation, looping continuation.
    struct PagedIntent {
        inner: F,
        pages: Vec<Value>,
        page: usize,
    }
    impl System for PagedIntent {
        fn call(&mut self, p: &str, a: &[String], b: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("search") && b["object_type"] == "intent" {
                let res = self.pages[self.page].clone();
                self.page += 1;
                return ok(res);
            }
            self.inner.call(p, a, b, ms)
        }
        fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(p)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d)
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let intent_obj = |k: &str, status: &str| {
        json!({"id": oid("intent", k), "head": {"fields": {
            "status": {"kind": "value", "value": status},
            "lead_session": {"kind": "value", "value": "sess-1"}
        }}})
    };
    let two_pages_two_open = vec![
        json!({"basis": {"qualified": true}, "objects": [intent_obj("i1", "draft")], "continuation": "p2"}),
        json!({"basis": {"qualified": true}, "objects": [intent_obj("i2", "confirmed")], "continuation": null}),
    ];
    let two_pages_one_open = vec![
        json!({"basis": {"qualified": true}, "objects": [intent_obj("i1", "draft")], "continuation": "p2"}),
        json!({"basis": {"qualified": true}, "objects": [intent_obj("i2", "met")], "continuation": null}),
    ];
    let missing_cont =
        vec![json!({"basis": {"qualified": true}, "objects": [intent_obj("i1", "draft")]})];
    let looping_cont = vec![
        json!({"basis": {"qualified": true}, "objects": [intent_obj("i1", "draft")], "continuation": "loop"}),
        json!({"basis": {"qualified": true}, "objects": [], "continuation": "loop"}),
    ];
    for (pages, expected_route, expected_pages) in [
        (two_pages_two_open, "unrouted", 2),
        (two_pages_one_open, "subject", 2),
        (missing_cont, "unrouted", 1),
        (looping_cont, "unrouted", 2),
    ] {
        let mut w = PagedIntent {
            inner: holding(&[typed(T, "hello")]),
            pages,
            page: 0,
        };
        lead(&mut w.inner, "i1", "draft", "sess-1");
        let line = hook(&mut w, None, &submitted("hello")).unwrap();
        assert_eq!(w.page, expected_pages);
        assert_eq!(w.inner.request("rq3")["route"], expected_route);
        if expected_route == "subject" {
            assert!(line.contains("routed to i1"), "{line}");
        } else {
            assert_eq!(line, recorded("rq3", AT));
        }
    }

    // 4. Stop with partial failure across multiple requests: error stays advised, already_applied and applied drop.
    struct PartialRoute {
        inner: F,
        fail_key: String,
        already_key: String,
    }
    impl System for PartialRoute {
        fn call(&mut self, p: &str, a: &[String], b: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("action")
                && b["action_type"] == "route_request"
            {
                let key = b["parameters"]["request"]["native_key"]
                    .as_str()
                    .unwrap_or_default();
                if key == self.fail_key {
                    return refused("store_busy");
                }
                if key == self.already_key {
                    return ok(json!({"outcome": "already_applied", "edits": []}));
                }
            }
            self.inner.call(p, a, b, ms)
        }
        fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(p)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d)
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let mut f = F::new();
    let r_ok = f.create(&json!({"words": "ok", "words_verified": false, "reading": hook_reading, "kind": "order", "topic": "t", "said_at": "2026-11-16T01:00:00Z", "session": "sess-1"}));
    let r_already = f.create(&json!({"words": "al", "words_verified": false, "reading": hook_reading, "kind": "order", "topic": "t", "said_at": "2026-11-16T01:01:00Z", "session": "sess-1"}));
    let r_fail = f.create(&json!({"words": "fl", "words_verified": false, "reading": hook_reading, "kind": "order", "topic": "t", "said_at": "2026-11-16T01:02:00Z", "session": "sess-1"}));
    for k in [&r_ok, &r_already, &r_fail] {
        log_creator(&mut f, k, "record_request", "hook");
    }
    lead(&mut f, "i1", "confirmed", "sess-1");
    let mut w = PartialRoute {
        inner: f,
        fail_key: r_fail.clone(),
        already_key: r_already.clone(),
    };
    assert_eq!(
        hook(&mut w, None, &stopped("sess-1")),
        Some(advisory(1, &[&r_fail]))
    );
    assert_eq!(w.inner.request(&r_ok)["subject"], oid("intent", "i1"));
    assert_eq!(w.inner.request(&r_fail)["route"], "unrouted");

    // 5. Stop skips a route_lost request produced by settling during the same Stop call (even when
    //    its action log confirms `actor.agent == "hook"`).
    struct FailCarryRoute {
        inner: F,
        routed_to_i1: usize,
    }
    impl System for FailCarryRoute {
        fn call(&mut self, p: &str, a: &[String], b: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("action")
                && b["action_type"] == "route_request"
            {
                if b["parameters"]["subject"] == oid("intent", "old-i") {
                    return refused("unknown_subject");
                }
                if b["parameters"]["subject"] == oid("intent", "i1") {
                    self.routed_to_i1 += 1;
                }
            }
            let out = self.inner.call(p, a, b, ms);
            if a.first().map(String::as_str) == Some("action")
                && b["action_type"] == "supersede_request"
                && let Ok(ref reply) = out
                && let Ok(v) = serde_json::from_slice::<Value>(&reply.bytes)
                && let Some(new_key) = v["result"]["edits"]
                    .as_array()
                    .and_then(|es| es.iter().find(|e| e["change"] == "initial"))
                    .and_then(|e| e["id"]["native_key"].as_str())
            {
                self.inner.applied_log.insert(
                    new_key.to_owned(),
                    json!({
                        "action_id": new_key,
                        "action_type": "supersede_request",
                        "actor": {"agent": "hook", "session": "sess-1", "role": "lead"},
                        "outcome": "applied",
                        "edits": [],
                    }),
                );
            }
            out
        }
        fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(p)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d)
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let mut f = holding(&[typed(T, "carry me")]);
    let old_r = f.create(&json!({"words": "carry me", "words_verified": false, "reading": hook_reading, "kind": "order", "topic": "t", "said_at": format!("{AT}Z"), "session": "sess-1"}));
    f.objects.get_mut(&old_r).unwrap()["route"] = json!("subject");
    f.objects.get_mut(&old_r).unwrap()["subject"] = oid("intent", "old-i");
    lead(&mut f, "i1", "confirmed", "sess-1");
    let mut w = FailCarryRoute {
        inner: f,
        routed_to_i1: 0,
    };
    let msg = hook(&mut w, None, &stopped("sess-1")).unwrap();
    let new_r = w
        .inner
        .requests()
        .into_iter()
        .find(|(_, o)| o["status"] == "current")
        .unwrap()
        .0;
    assert_eq!(msg, advisory(1, &[new_r]));
    assert_eq!(w.inner.request(new_r)["route"], "unrouted");
    assert_eq!(w.routed_to_i1, 0);
}

// spec: specs/ap/request.md#R27
// spec: specs/ap/request.md#R28
#[test]
fn route_by_lead_and_settle_respect_hook_budget_and_door_min_ms() {
    struct ClockHook {
        inner: F,
        clock: std::time::Instant,
        advance_after_readback: std::time::Duration,
        advance_after_intent: std::time::Duration,
        intent_ms: Vec<u64>,
        settle_search_ms: Vec<u64>,
        route_calls: usize,
        readback_done: bool,
    }
    impl System for ClockHook {
        fn call(&mut self, p: &str, a: &[String], b: &Value, ms: u64) -> Answer {
            let cmd = a.first().map(String::as_str);
            if cmd == Some("search") && b["object_type"] == "intent" {
                self.intent_ms.push(ms);
                let out = self.inner.call(p, a, b, ms);
                self.clock += self.advance_after_intent;
                return out;
            }
            if cmd == Some("search") && b["object_type"] == "request" {
                let is_unverified = b["where"]["all"]
                    .as_array()
                    .is_some_and(|xs| xs.iter().any(|c| c["eq"][0] == "words_verified"));
                if is_unverified {
                    self.settle_search_ms.push(ms);
                } else {
                    self.readback_done = true;
                }
                let out = self.inner.call(p, a, b, ms);
                if self.readback_done && !is_unverified {
                    self.clock += self.advance_after_readback;
                }
                return out;
            }
            if cmd == Some("action") && b["action_type"] == "route_request" {
                self.route_calls += 1;
            }
            self.inner.call(p, a, b, ms)
        }
        fn now(&self) -> std::time::Instant {
            self.clock
        }
        fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(p)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d)
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }

    // 1. Less than 1,000 ms left after read-back skips route_by_lead (door CLIENT_MIN_MS floor) and settling.
    let mut f = holding(&[typed(T, "hello")]);
    f.objects.insert(
        "i1".into(),
        json!({"object_type": "intent", "status": "confirmed", "lead_session": "sess-1"}),
    );
    let mut w = ClockHook {
        inner: f,
        clock: std::time::Instant::now(),
        advance_after_readback: std::time::Duration::from_millis(24_500),
        advance_after_intent: std::time::Duration::ZERO,
        intent_ms: vec![],
        settle_search_ms: vec![],
        route_calls: 0,
        readback_done: false,
    };
    assert_eq!(
        hook(&mut w, None, &submitted("hello")),
        Some(recorded("rq3", AT))
    );
    assert!(
        w.intent_ms.is_empty(),
        "must skip search below 1,000 ms: {:?}",
        w.intent_ms
    );
    assert_eq!(w.route_calls, 0);
    assert!(
        w.settle_search_ms.is_empty(),
        "must skip settling when budget spent"
    );

    // 2. route_by_lead leaving only 3 s (< PROMPT_SETTLE_BUDGET) skips settling and still prints recorded.
    let mut f = holding(&[typed(T, "hello")]);
    f.objects.insert(
        "i1".into(),
        json!({"object_type": "intent", "status": "confirmed", "lead_session": "sess-1"}),
    );
    let mut w = ClockHook {
        inner: f,
        clock: std::time::Instant::now(),
        advance_after_readback: std::time::Duration::from_secs(2),
        advance_after_intent: std::time::Duration::from_secs(20),
        intent_ms: vec![],
        settle_search_ms: vec![],
        route_calls: 0,
        readback_done: false,
    };
    let line = hook(&mut w, None, &submitted("hello")).unwrap();
    assert!(line.contains("routed to i1"), "{line}");
    assert_eq!(w.intent_ms, vec![5_000]);
    assert_eq!(w.route_calls, 1);
    assert!(
        w.settle_search_ms.is_empty(),
        "must skip settling with < 5 s left: {:?}",
        w.settle_search_ms
    );

    // 3. Stop caps settling's hook_search timeout and the follow-up unrouted search to the
    //    remaining hook budget, and skips the follow-up search below 1,000 ms.
    let f = holding(&[typed(T, "hello")]);
    let mut w = ClockHook {
        inner: f,
        clock: std::time::Instant::now(),
        advance_after_readback: std::time::Duration::ZERO,
        advance_after_intent: std::time::Duration::ZERO,
        intent_ms: vec![],
        settle_search_ms: vec![],
        route_calls: 0,
        readback_done: false,
    };
    assert_eq!(hook(&mut w, None, &stopped("sess-1")), None);
    assert_eq!(w.settle_search_ms, vec![5_000]);

    struct StopBudgetHook {
        inner: F,
        clock: std::time::Instant,
        advance_after_settle_search: std::time::Duration,
        search_ms: Vec<u64>,
    }
    impl System for StopBudgetHook {
        fn call(&mut self, p: &str, a: &[String], b: &Value, ms: u64) -> Answer {
            if a.first().map(String::as_str) == Some("search") && b["object_type"] == "request" {
                self.search_ms.push(ms);
                let out = self.inner.call(p, a, b, ms);
                if self.search_ms.len() == 1 {
                    self.clock += self.advance_after_settle_search;
                }
                return out;
            }
            self.inner.call(p, a, b, ms)
        }
        fn now(&self) -> std::time::Instant {
            self.clock
        }
        fn read(&self, p: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(p)
        }
        fn pause(&mut self, d: std::time::Duration) {
            self.inner.pause(d)
        }
        fn home(&self) -> Option<std::path::PathBuf> {
            self.inner.home()
        }
        fn work_root(&self) -> std::path::PathBuf {
            self.inner.work_root()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let f = holding(&[typed(T, "hello")]);
    let mut w = StopBudgetHook {
        inner: f,
        clock: std::time::Instant::now(),
        advance_after_settle_search: std::time::Duration::from_secs(23),
        search_ms: vec![],
    };
    assert_eq!(hook(&mut w, None, &stopped("sess-1")), None);
    assert_eq!(w.search_ms, vec![5_000, 2_000]);

    let f = holding(&[typed(T, "hello")]);
    let mut w = StopBudgetHook {
        inner: f,
        clock: std::time::Instant::now(),
        advance_after_settle_search: std::time::Duration::from_millis(24_500),
        search_ms: vec![],
    };
    assert_eq!(hook(&mut w, None, &stopped("sess-1")), None);
    assert_eq!(w.search_ms, vec![5_000]);
}
