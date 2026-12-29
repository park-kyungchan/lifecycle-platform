//! `ap measure sessions` and the functions `cost`, `flow` and `share` (`specs/ap/measure.md`) against a fake host:
//! invented session records, stage records and a door record in a scratch directory of each test, and a fake `ont`
//! whose store is a map in memory (search, get, log, render and the five actions of schema version 19 the passes apply). No test
//! reads the host's accounts, stage directories, door record or store. The test with the real engine is ignored by
//! the plain `cargo test`: `./check` runs it with `--ignored` and the engine in `ONT_BIN`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Reply, System};
use ap::measure;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod roles_file;
static NEXT: AtomicU32 = AtomicU32::new(0);
const OPUS: &str = "claude-opus-5-5";

fn epoch(t: &str) -> u64 {
    ap::watch::epoch(t).unwrap()
}
fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A new empty directory under the temporary directory, removed when dropped.
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "ap-measure-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(std::fs::canonicalize(&p).unwrap())
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn path(&self, name: &str) -> String {
        self.at(name).to_str().unwrap().to_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The fake host: the port's wall clock and environment, and a store in memory.
struct Fake {
    wall: u64,
    env: Vec<(String, String)>,
    objects: BTreeMap<(String, String), Value>,
    requests: BTreeMap<String, (Value, Value)>,
    log: Vec<Value>,
    calls: Vec<(Vec<String>, Value)>,
    made: u32,
    fail_search: bool,
    refuse: Vec<String>,
    /// Searches answer as the engine pages: `limit` objects a page, after the key of `continuation`.
    paging: bool,
    /// The searches that fail as one call of `host` fails: of the kind, with a filter or not, of the limit, by the cause.
    fail: Vec<(&'static str, bool, u64, &'static str)>,
    /// The searches, of the kind with a filter or not, that answer their pages unqualified.
    unqualified: Vec<(&'static str, bool)>,
    /// The time bound of each call, in the order of `calls`.
    bounds: Vec<u64>,
    /// Optional policy file path returned by `System::policy_file`.
    policy: Option<PathBuf>,
    /// Whole-call refusal code returned by `ont read` (e.g. `store_busy`, `invalid_argument`, `not_granted`).
    read_list_refuse: Option<&'static str>,
    /// Per-item refusal `(op, code)` returned once inside `ont read` answers.
    item_refuse: Vec<(&'static str, &'static str)>,
    /// Remaining `store_busy` answers for single `ont <op>` calls (and optional `object_type` for `search`).
    single_busy: Vec<(&'static str, Option<&'static str>, usize)>,
}
/// The limits of a read from 1,000 halved down to 1.
const HALVED: [u64; 10] = [1000, 500, 250, 125, 62, 31, 15, 7, 3, 1];
const STORE: &str = "/scratch/store.sqlite";
impl Fake {
    fn new(dir: &Scratch) -> Self {
        Self {
            wall: epoch("2026-11-20T12:00:00Z"),
            env: vec![
                ("HOME".into(), dir.path("home")),
                ("AP_DOOR_LOG".into(), dir.path("door.jsonl")),
                ("AP_CHECKS_LOG".into(), dir.path("checks.jsonl")),
            ],
            objects: BTreeMap::new(),
            requests: BTreeMap::new(),
            log: vec![],
            calls: vec![],
            made: 0,
            fail_search: false,
            refuse: vec![],
            paging: false,
            fail: vec![],
            unqualified: vec![],
            bounds: vec![],
            policy: None,
            read_list_refuse: None,
            item_refuse: vec![],
            single_busy: vec![],
        }
    }
    /// The searches of `kind`, with a filter or not, fail down to the limit 3: over ap's answer bound, at 3 on the
    /// time bound.
    fn halve(&mut self, kind: &'static str, filtered: bool) {
        for limit in &HALVED[..8] {
            self.fail.push((kind, filtered, *limit, "output_too_large"));
        }
        self.fail.push((kind, filtered, 3, "timeout"));
    }
    /// The cause by which the search `b` fails, if it does.
    fn failing(&self, b: &Value) -> Option<&'static str> {
        let (kind, filtered, limit) = (
            b["object_type"].as_str()?,
            b.get("where").is_some(),
            b["limit"].as_u64()?,
        );
        (self.fail.iter())
            .find(|(k, f, l, _)| *k == kind && *f == filtered && *l == limit)
            .map(|(_, _, _, cause)| *cause)
    }
    /// The `log` handler shared by `ont log` and `ont read`.
    fn log_call(&self, input: &Value) -> Answer {
        let action = input["action_type"].clone();
        let since = input["since"].as_str();
        let until = input["until"].as_str();
        let rows: Vec<Value> = self
            .log
            .iter()
            .filter(|r| {
                r["action_type"] == action
                    && since.is_none_or(|s| r["submitted_at"].as_str().is_some_and(|t| t >= s))
                    && until.is_none_or(|u| r["submitted_at"].as_str().is_some_and(|t| t <= u))
            })
            .cloned()
            .collect();
        self.ok(json!({"rows": rows, "withheld": 0, "continuation": null}))
    }
    /// The `ont read` handler (`engine/specs/ont/read-sql.md` R48): 1 to 32 items of one domain.
    fn read_list(&mut self, input: &Value, ms: u64) -> Answer {
        if let Some(code) = self.read_list_refuse {
            return reply(&json!({"status": "refused", "code": code}));
        }
        assert_eq!(input["domain"], "work");
        let reads = input["reads"].as_array().expect("reads array");
        assert!((1..=32).contains(&reads.len()), "read list bounds");
        let mut answers = Vec::with_capacity(reads.len());
        for item in reads {
            let op = item["op"].as_str().expect("op");
            let req = &item["request"];
            if let Some(pos) = self.item_refuse.iter().position(|(o, _)| *o == op) {
                let (_, code) = self.item_refuse.remove(pos);
                let exit = if code == "store_busy" || code == "read_list_timeout" {
                    2
                } else {
                    1
                };
                answers.push(json!({"exit": exit, "answer": {"status": "refused", "code": code}}));
                continue;
            }
            let r = match op {
                "get" => self.get(req),
                "search" => match self.failing(req) {
                    Some(cause) => {
                        return Err(ap::host::Failure {
                            code: "process_failed",
                            field: "ont".into(),
                            detail: json!({"cause": cause, "ms": ms, "bound_ms": ms}),
                        });
                    }
                    None if self.fail_search => {
                        reply(&json!({"status": "refused", "code": "store_unreadable"}))
                    }
                    None => self.search(req),
                },
                "log" => self.log_call(req),
                other => panic!("ont read op {other}"),
            }?;
            let answer: Value = serde_json::from_slice(&r.bytes).unwrap();
            let exit = if answer["status"] == "ok" { 0 } else { 1 };
            answers.push(json!({"exit": exit, "answer": answer}));
        }
        reply(&json!({"status": "ok", "answers": answers}))
    }
    /// The searches of `kind` with a filter or not, each with its time bound.
    fn reads(&self, kind: &str, filtered: bool) -> Vec<(Value, u64)> {
        let mut out = vec![];
        for ((a, b), ms) in self.calls.iter().zip(&self.bounds) {
            if a[0] == "search" && b["object_type"] == kind && b.get("where").is_some() == filtered
            {
                out.push((b.clone(), *ms));
            } else if a[0] == "read" {
                for item in b["reads"].as_array().into_iter().flatten() {
                    let req = &item["request"];
                    if item["op"] == "search"
                        && req["object_type"] == kind
                        && req.get("where").is_some() == filtered
                    {
                        out.push((req.clone(), *ms));
                    }
                }
            }
        }
        out
    }
    /// The keys of the objects of `kind`, in the order a search answers them.
    fn keys(&self, kind: &str) -> Vec<String> {
        (self.objects.keys())
            .filter(|(k, _)| k == kind)
            .map(|(_, key)| key.clone())
            .collect()
    }
    fn put(&mut self, kind: &str, key: &str, fields: Value) {
        self.objects.insert((kind.into(), key.into()), fields);
    }
    fn runs(&self) -> Vec<(String, Value)> {
        self.objects
            .iter()
            .filter(|((k, _), _)| k == "run")
            .map(|((_, key), f)| (key.clone(), f.clone()))
            .collect()
    }
    fn run_of(&self, field: &str, value: &str) -> Value {
        let found: Vec<_> = self
            .runs()
            .into_iter()
            .filter(|(_, f)| f[field] == value)
            .collect();
        assert_eq!(found.len(), 1, "one run of {field} {value}: {found:?}");
        found[0].1.clone()
    }
    fn applies(&self) -> Vec<(String, String)> {
        self.calls
            .iter()
            .filter(|(a, _)| a[0] == "action")
            .map(|(_, b)| {
                (
                    b["action_type"].as_str().unwrap().to_owned(),
                    b["request_id"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }
    fn ok(&self, result: Value) -> Answer {
        let v = json!({"status": "ok", "now": self.wall, "schema": {"work": {"version": 19}}, "result": result});
        reply(&v)
    }
    fn stamp(&self) -> String {
        ap::watch::utc(self.wall)
    }
    fn search(&self, b: &Value) -> Answer {
        let kind = b["object_type"].as_str().unwrap();
        let filter = b.get("where");
        let after = b["continuation"].as_str();
        let select: Option<Vec<&str>> = b
            .get("select")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect());
        let mut found: Vec<(String, Value)> = self
            .objects
            .iter()
            .filter(|((k, key), f)| {
                k == kind
                    && after.is_none_or(|a| key.as_str() > a)
                    && filter.is_none_or(|w| matches_filter(f, w))
            })
            .map(|((k, key), f)| {
                let fields: serde_json::Map<String, Value> = f
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(n, _)| select.as_ref().is_none_or(|sel| sel.contains(&n.as_str())))
                    .map(|(n, v)| {
                        let entry = match v.as_object() {
                            Some(m)
                                if m.len() == 1
                                    && m.get("kind").is_some_and(|k| {
                                        matches!(
                                            k.as_str(),
                                            Some(
                                                "missing"
                                                    | "null"
                                                    | "blank"
                                                    | "unknown"
                                                    | "not_performed"
                                            )
                                        )
                                    }) =>
                            {
                                v.clone()
                            }
                            _ => json!({"kind": "value", "value": v}),
                        };
                        (n.clone(), entry)
                    })
                    .collect();
                (
                    key.clone(),
                    json!({"id": oid(k, key), "head": {"fields": fields}}),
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
        let qualified = !(self.unqualified).contains(&(kind, b.get("where").is_some()));
        self.ok(
            json!({"basis": {"qualified": qualified}, "objects": objects, "continuation": continuation}),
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
        let fields: serde_json::Map<String, Value> = f
            .as_object()
            .unwrap()
            .iter()
            .map(|(n, v)| (n.clone(), json!({"kind": "value", "value": v})))
            .collect();
        self.ok(json!({"objects": [{"id": id, "head": "r1", "observations": [{"revision": "r1", "fields": fields}]}]}))
    }
    fn apply(&mut self, b: &Value) -> Answer {
        let (action, rid, p) = (
            b["action_type"].as_str().unwrap().to_owned(),
            b["request_id"].as_str().unwrap().to_owned(),
            b["parameters"].clone(),
        );
        assert_eq!(b["agent"], "ap-measure");
        // `ap measure sessions` and `routing` claim `measure` (specs/ap/roles.md R3).
        assert_eq!(b["role"], "measure", "{b}");
        assert!(rid.len() <= 64, "{rid}");
        if let Some((before, edits)) = self.requests.get(&rid) {
            if *before != p {
                return reply(&json!({"status": "refused", "code": "request_id_reused"}));
            }
            let edits = edits.clone();
            return self.ok(json!({"outcome": "already_applied", "edits": edits}));
        }
        let now = self.stamp();
        let key = match action.as_str() {
            "record_session" => {
                assert!(p["started_at"].as_str() <= p["ended_at"].as_str());
                if let Some(es) = p.get("end_state") {
                    let s = es.as_str().expect("end_state string");
                    assert!(s.len() <= 40, "end_state max_bytes: {s}");
                }
                if let Some(ds) = p.get("duration_seconds") {
                    assert!(ds.as_i64().is_some(), "duration_seconds int: {ds}");
                }
                self.made += 1;
                let key = format!("act-made-{}", self.made);
                let mut f = p.clone();
                f["status"] = json!("closed");
                f["state"] = json!("session");
                f["measured_at"] = json!(now);
                self.put("run", &key, f);
                key
            }
            "extend_session" | "measure_run" => {
                let key = p["run"]["native_key"].as_str().unwrap().to_owned();
                let f = self.objects.get_mut(&("run".into(), key.clone())).unwrap();
                if action == "extend_session" {
                    assert_eq!(f["state"], "session");
                }
                for (n, v) in p.as_object().unwrap() {
                    if n != "run" {
                        f[n] = v.clone();
                    }
                }
                if action == "measure_run" {
                    f["measured_at"] = json!(now);
                }
                key
            }
            "record_measurement" => {
                let kpi = p["kpi"]["native_key"].as_str().unwrap().to_owned();
                if self.refuse.contains(&kpi) {
                    return reply(&json!({"status": "refused", "code": "invalid_parameter"}));
                }
                let latest = self
                    .objects
                    .iter()
                    .filter(|((k, _), f)| {
                        k == "measurement" && f["kpi"]["native_key"] == kpi.as_str()
                    })
                    .filter_map(|(_, f)| f["observed_at"].as_str().map(str::to_owned))
                    .max();
                if latest.is_some_and(|l| l.as_str() > p["observed_at"].as_str().unwrap()) {
                    return reply(&json!({"status": "refused", "code": "older_measurement"}));
                }
                self.made += 1;
                let key = format!("act-measurement-{}", self.made);
                let mut f = p.clone();
                f["recorded_at"] = json!(now);
                self.put("measurement", &key, f);
                let current = self.objects.get_mut(&("kpi".into(), kpi.clone())).unwrap();
                for m in ["value", "observed_at", "evidence"] {
                    current[m] = p[m].clone();
                }
                key
            }
            "open_finding" => {
                let key = p["finding"]["native_key"].as_str().unwrap().to_owned();
                for (m, most) in [("detector", 60), ("summary", 600), ("evidence", 2000)] {
                    assert!(p[m].as_str().unwrap().len() <= most, "{m}: {p}");
                }
                if self.objects.contains_key(&("finding".into(), key.clone())) {
                    return reply(&json!({"status": "refused", "code": "revision_conflict"}));
                }
                let mut f = p.clone();
                f["state"] = json!("open");
                f["first_seen_at"] = json!(now);
                f["last_seen_at"] = json!(now);
                self.put("finding", &key, f);
                key
            }
            other => panic!("action {other}"),
        };
        let kind = match action.as_str() {
            "record_measurement" => "measurement",
            "open_finding" => "finding",
            _ => "run",
        };
        let edits = json!([{"change": if matches!(action.as_str(), "record_session" | "record_measurement" | "open_finding") { "initial" } else { "update" }, "id": oid(kind, &key)}]);
        self.requests.insert(rid, (p, edits.clone()));
        self.ok(json!({"outcome": "applied", "edits": edits}))
    }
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
impl System for Fake {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        assert_eq!(program, "ont");
        self.calls.push((args.to_vec(), input.clone()));
        self.bounds.push(ms);
        if let Some(pos) = self.single_busy.iter().position(|(op, kind, left)| {
            *op == args[0]
                && *left > 0
                && kind.is_none_or(|k| input["object_type"].as_str() == Some(k))
        }) {
            self.single_busy[pos].2 -= 1;
            return reply(&json!({"status": "refused", "code": "store_busy"}));
        }
        let failing = (args[0] == "search").then(|| self.failing(input)).flatten();
        match args[0].as_str() {
            "search" if failing.is_some() => Err(ap::host::Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: json!({"cause": failing, "ms": ms, "bound_ms": ms}),
            }),
            "search" if self.fail_search => {
                reply(&json!({"status": "refused", "code": "store_unreadable"}))
            }
            "search" => self.search(input),
            "get" => self.get(input),
            "action" => self.apply(input),
            "log" => self.log_call(input),
            "read" => self.read_list(input, ms),
            "render" => {
                let unit = input["args"]["unit"].as_str().unwrap_or_default();
                let kind = match input["view"].as_str() {
                    Some("reviews_of_unit") => "review",
                    _ => "run",
                };
                let keys: Vec<&String> = self
                    .objects
                    .iter()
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
        self.env.clone()
    }
    fn wall(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.wall)
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    fn pause(&mut self, _: Duration) {}
}

/// Evaluates a store `where` filter against an object's fields in the test fake.
fn matches_filter(f: &Value, c: &Value) -> bool {
    if let Some(arr) = c.get("all").and_then(Value::as_array) {
        return arr.iter().all(|sub| matches_filter(f, sub));
    }
    if let Some(arr) = c.get("any").and_then(Value::as_array) {
        return arr.iter().any(|sub| matches_filter(f, sub));
    }
    if let Some(prop) = c.get("unresolved").and_then(Value::as_str) {
        return f.get(prop).is_none_or(|v| {
            v.is_null()
                || v.as_object().is_some_and(|m| {
                    m.len() == 1
                        && m.get("kind").is_some_and(|k| {
                            matches!(
                                k.as_str(),
                                Some("missing" | "null" | "blank" | "unknown" | "not_performed")
                            )
                        })
                })
        });
    }
    if let Some(e) = c.get("eq") {
        return f[e[0].as_str().unwrap()] == e[1];
    }
    if let Some(i) = c.get("in") {
        return i[1]
            .as_array()
            .unwrap()
            .contains(&f[i[0].as_str().unwrap()]);
    }
    for (op, cmp) in [
        ("lt", std::cmp::Ordering::Less),
        ("gt", std::cmp::Ordering::Greater),
    ] {
        if let Some(pair) = c.get(op) {
            let (Some(a), Some(b)) = (f[pair[0].as_str().unwrap()].as_str(), pair[1].as_str())
            else {
                return false;
            };
            return a.cmp(b) == cmp;
        }
    }
    if let Some(pair) = c.get("ge") {
        let (Some(a), Some(b)) = (f[pair[0].as_str().unwrap()].as_str(), pair[1].as_str()) else {
            return false;
        };
        return a >= b;
    }
    if let Some(pair) = c.get("le") {
        let (Some(a), Some(b)) = (f[pair[0].as_str().unwrap()].as_str(), pair[1].as_str()) else {
            return false;
        };
        return a <= b;
    }
    panic!("filter {c}")
}

/// The scratch layout of a pass: two accounts, the roots, the stage directories, and the records written there.
struct Bed {
    dir: Scratch,
}
impl Bed {
    fn new() -> Self {
        let dir = Scratch::new();
        for d in [
            "accounts/claude-a/projects",
            "accounts/claude-b/projects",
            "work/task-a/wt/lifecycle-platform",
            "platforms/lifecycle-platform",
            "units",
            "reviews",
            "home",
            "elsewhere",
        ] {
            std::fs::create_dir_all(dir.at(d)).unwrap();
        }
        Self { dir }
    }
    fn work(&self, sub: &str) -> String {
        self.dir.path(&format!("work/{sub}"))
    }
    /// A session file of `lines` at `rel` under the scratch directory, modified at `modified`.
    fn file(&self, rel: &str, lines: &[Value], modified: &str) -> PathBuf {
        let path = self.dir.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&path, text).unwrap();
        touch(&path, modified);
        path
    }
    fn stage(&self, rel: &str, role: &str, session: &str, start: &str) -> String {
        let path = self.dir.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let record = json!({"role": role, "model": OPUS, "session": session, "start": start, "state": "ok",
            "cwd": self.dir.path("elsewhere"), "tokens": {}, "resumes": null});
        std::fs::write(&path, record.to_string()).unwrap();
        path.to_str().unwrap().to_owned()
    }
    fn args(&self, since: &str) -> Vec<OsString> {
        [
            "sessions",
            "--since",
            since,
            "--accounts",
            &self.dir.path("accounts/claude-a"),
            "--accounts",
            &self.dir.path("accounts/claude-b"),
            "--work-root",
            &self.dir.path("work"),
            "--platforms-root",
            &self.dir.path("platforms"),
            "--stage-dir",
            &self.dir.path("units"),
            "--stage-dir",
            &self.dir.path("reviews"),
        ]
        .iter()
        .map(OsString::from)
        .collect()
    }
    fn pass(&self, f: &mut Fake, since: &str) -> Value {
        let (line, status) = measure::run(f, &self.args(since)).unwrap();
        assert_eq!(status, 0, "{line}");
        line
    }
}
fn touch(path: &Path, at: &str) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(epoch(at)))
        .unwrap();
}
fn assistant(
    sid: &str,
    ts: &str,
    cwd: &str,
    mid: &str,
    model: &str,
    input: u64,
    content: Value,
) -> Value {
    json!({"type": "assistant", "sessionId": sid, "timestamp": ts, "cwd": cwd,
        "message": {"id": mid, "model": model, "role": "assistant", "content": content,
            "usage": {"input_tokens": input, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}})
}
fn msg(sid: &str, ts: &str, cwd: &str, mid: &str) -> Value {
    assistant(
        sid,
        ts,
        cwd,
        mid,
        OPUS,
        1000,
        json!([{"type": "text", "text": "SECRET-TEXT"}]),
    )
}
/// A `<synthetic>` line of a code-mode script: one call, no usage.
fn synthetic(sid: &str, ts: &str, cwd: &str, use_id: &str, name: &str, input: Value) -> Value {
    json!({"type": "assistant", "sessionId": sid, "timestamp": ts, "cwd": cwd,
        "message": {"model": "<synthetic>", "role": "assistant",
            "content": [{"type": "tool_use", "id": use_id, "name": name, "input": input}]}})
}
fn result(sid: &str, ts: &str, cwd: &str, use_id: &str, text: &str) -> Value {
    json!({"type": "user", "sessionId": sid, "timestamp": ts, "cwd": cwd,
        "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": use_id, "content": text}]}})
}
fn days(run: &Value) -> Vec<(String, u64)> {
    run["days"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["day"].as_str().unwrap().to_owned(),
                d["messages"].as_u64().unwrap(),
            )
        })
        .collect()
}
fn day<'a>(run: &'a Value, d: &str) -> &'a Value {
    run["days"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["day"] == d)
        .unwrap()
}

// spec: specs/ap/measure.md#R1
#[test]
fn r1_the_verb_names_its_pass_and_refuses_another() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    for args in [&[][..], &["kpi"][..], &["--since"][..]] {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let e = measure::run(&mut f, &argv).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{args:?}");
        assert_eq!(measure::exit_of(&e), 2);
    }
    assert!(f.calls.is_empty());
    let help = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["measure", "--help"])
        .env("AP_CALLS_LOG", "")
        .output()
        .unwrap();
    assert_eq!(help.status.code(), Some(0));
    let usage = String::from_utf8(help.stdout).unwrap();
    assert!(usage.contains("Usage: ap measure sessions [--since <YYYY-MM-DD>]"));
    assert!(!usage.contains("kpis"));
    let none = Command::new(env!("CARGO_BIN_EXE_ap"))
        .arg("measure")
        .env("AP_CALLS_LOG", "")
        .env_remove("ONT_FN_NAME")
        .output()
        .unwrap();
    assert_eq!(none.status.code(), Some(2));
    let e: Value = serde_json::from_slice(&none.stderr).unwrap();
    assert_eq!(e["error"]["code"], "usage");
    assert!(none.stdout.is_empty());
}

// spec: specs/ap/measure.md#R2
#[test]
fn r2_a_malformed_argument_list_is_refused_before_any_effect() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let bad_prices = bed.dir.at("prices.tsv");
    std::fs::write(&bad_prices, "claude-x\tinput\n").unwrap();
    let cases: [(&[&str], &str, &str); 9] = [
        (&["sessions", "--unknown", "x"], "usage", "args"),
        (&["sessions", "--since"], "usage", "args"),
        (
            &["sessions", "--since", "2026-11-01", "--since", "2026-11-02"],
            "usage",
            "args",
        ),
        (
            &["sessions", "--since", "2026-11-31"],
            "invalid_input",
            "since",
        ),
        (
            &["sessions", "--since", "20261101"],
            "invalid_input",
            "since",
        ),
        (
            &["sessions", "--accounts", "relative/dir"],
            "invalid_input",
            "accounts",
        ),
        (
            &["sessions", "--stage-dir", "relative"],
            "invalid_input",
            "stage-dir",
        ),
        (
            &["sessions", "--store", "store.sqlite"],
            "invalid_input",
            "store",
        ),
        (
            &["sessions", "--prices", bad_prices.to_str().unwrap()],
            "invalid_input",
            "prices",
        ),
    ];
    for (args, code, field) in cases {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let e = measure::run(&mut f, &argv).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), (code, field), "{args:?}");
        assert_eq!(measure::exit_of(&e), 2);
    }
    assert!(f.calls.is_empty(), "no store call before a refusal");
}

// spec: specs/ap/measure.md#R2
#[test]
fn r2_the_defaults_are_two_days_back_and_the_accounts_of_home() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let account = bed.dir.at("home/.claude-x");
    std::fs::create_dir_all(account.join("projects/p")).unwrap();
    let cwd = bed.work("task-a");
    std::fs::write(
        account.join("projects/p/s-default.jsonl"),
        format!(
            "{}\n",
            msg("s-default", "2026-11-18T10:00:00Z", &cwd, "m-default")
        ),
    )
    .unwrap();
    // Only the accounts and the roots are given by default here; the stage directories are the test's.
    let argv: Vec<OsString> = [
        "sessions",
        "--work-root",
        &bed.dir.path("work"),
        "--platforms-root",
        &bed.dir.path("platforms"),
        "--stage-dir",
        &bed.dir.path("units"),
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let (line, _) = measure::run(&mut f, &argv).unwrap();
    assert_eq!(line["since"], "2026-11-18");
    let run = f.run_of("session", "s-default");
    assert_eq!(
        (run["account"].as_str(), run["role"].as_str()),
        (Some(".claude-x"), Some("lead"))
    );
}

// spec: specs/ap/measure.md#R3
#[test]
fn r3_the_academy_is_skipped_by_its_names() {
    assert!(measure::academy("edu-lessons", false));
    assert!(measure::academy("edu-lessons", true));
    assert!(measure::academy("-home-palantirkc-work-edu-lessons", true));
    assert!(measure::academy(
        "-home-palantirkc-platforms-education-platform",
        true
    ));
    assert!(measure::academy("academy-platform", false));
    assert!(measure::academy(
        "-home-palantirkc-platforms-academy-platform",
        true
    ));
    assert!(
        !measure::academy("-home-palantirkc-work-edu-lessons", false),
        "the substring rule is a project directory's"
    );
    assert!(
        !measure::academy("-home-palantirkc-platforms-academy-platform", false),
        "the substring rule is a project directory's"
    );
    assert!(!measure::academy("academy", true));
    assert!(!measure::academy("-home-palantirkc-work-task-a", true));
    assert!(!measure::academy("education", true));
    assert!(!measure::academy("reduce-x", false));
}

// spec: specs/ap/measure.md#R3
#[test]
fn r3_a_project_directory_of_the_academy_is_not_read() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let cwd = bed.work("task-a");
    bed.file(
        "accounts/claude-a/projects/-scratch-work-edu-x/s-skip.jsonl",
        &[msg("s-skip", "2026-11-18T10:00:00Z", &cwd, "m-skip")],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/-home-palantirkc-platforms-academy-platform/s-skip-academy.jsonl",
        &[msg("s-skip-academy", "2026-11-18T10:00:00Z", &cwd, "m-skip-academy")],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/-scratch-work-task-a/s-kept.jsonl",
        &[msg("s-kept", "2026-11-18T10:00:00Z", &cwd, "m-kept")],
        "2026-11-18T10:00:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["files"]["skipped_academy"], 2);
    assert_eq!(line["files"]["read"], 1);
    assert_eq!(f.runs().len(), 1);
    f.run_of("session", "s-kept");
}

// spec: specs/ap/measure.md#R3
#[test]
fn r3_include_academy_env_measures_numeric_telemetry_without_skip() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.env
        .push(("AP_MEASURE_INCLUDE_ACADEMY".into(), "1".into()));
    let cwd = bed.work("academy-task");
    bed.file(
        "accounts/claude-a/projects/-root-workspace-platforms-academy-platform/s-academy.jsonl",
        &[msg("s-academy", "2026-11-18T10:00:00Z", &cwd, "m-acad")],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/-scratch-work-task-a/s-kept.jsonl",
        &[msg("s-kept", "2026-11-18T10:00:00Z", &cwd, "m-kept")],
        "2026-11-18T10:00:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["files"]["skipped_academy"], 0);
    assert_eq!(line["files"]["read"], 2);
    assert_eq!(f.runs().len(), 2);
    f.run_of("session", "s-academy");
    f.run_of("session", "s-kept");
}

// spec: specs/ap/measure.md#R3
// spec: specs/ap/measure.md#R5
#[test]
fn r3_a_stage_session_in_an_account_home_is_measured_on_its_records_run() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let record = bed.stage(
        "reviews/act-rq-1.md.run.json",
        "reviewer",
        "s-home",
        "2026-11-18T09:00:00Z",
    );
    f.put(
        "run",
        "act-stage-1",
        json!({"role": "reviewer", "runtime": "claude", "model": OPUS, "status": "closed", "state": "ok",
            "started_at": "2026-11-18T09:00:00Z", "ended_at": "2026-11-18T09:30:00Z", "record": record,
            "session": "s-home", "input_tokens": 7, "output_tokens": 8}),
    );
    let elsewhere = bed.dir.path("elsewhere");
    bed.file(
        "accounts/claude-b/homes/s-home/projects/-scratch-elsewhere/s-home.jsonl",
        &[msg("s-home", "2026-11-18T09:10:00Z", &elsewhere, "m-home")],
        "2026-11-18T09:10:01Z",
    );
    // A second stage under a home, whose run `ap run` did not make: recorded with the account's last component.
    let other = bed.stage(
        "units/u1/1.implementer.md.run.json",
        "implementer",
        "s-home-2",
        "2026-11-18T09:00:00Z",
    );
    bed.file(
        "accounts/claude-b/homes/s-home-2/projects/-scratch-elsewhere/s-home-2.jsonl",
        &[msg(
            "s-home-2",
            "2026-11-18T09:20:00Z",
            &elsewhere,
            "m-home-2",
        )],
        "2026-11-18T09:20:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["runs"]["recorded"], 1);
    let stage = f.run_of("record", &record);
    assert_eq!(days(&stage), [("2026-11-18".to_owned(), 1)]);
    assert_eq!(day(&stage, "2026-11-18")["usd_micros"], 4000);
    for (k, v) in [
        ("role", json!("reviewer")),
        ("state", json!("ok")),
        ("ended_at", json!("2026-11-18T09:30:00Z")),
        ("input_tokens", json!(7)),
    ] {
        assert_eq!(stage[k], v, "{k} stays as start_run and close_run wrote it");
    }
    let made = f.run_of("record", &other);
    assert_eq!(made["account"], "claude-b");
    assert_eq!(made["uses"], oid("account", "claude-b"));
    assert_eq!(made["host"], oid("host", "local"));
    assert_eq!(made["role"], "implementer");
    assert_eq!(made["session"], "s-home-2");
}

/// A transcript line of one `agy` model call, with members the pass must never keep.
fn agy_line(at: &str, model: &str, [input, read, output]: [u64; 3]) -> Value {
    json!({"step_index": 3, "type": "PLANNER_RESPONSE", "created_at": at, "model": model,
        "input_tokens": input, "cache_read_tokens": read, "output_tokens": output,
        "content": "SECRET-TEXT", "tool_calls": [{"name": "view_file", "input": {"path": "/secret/file"}}]})
}
/// The transcript of conversation `conversation` under the `agy` account `account` of the scratch directory.
fn agy_transcript(account: &str, conversation: &str) -> String {
    format!(
        "agy/{account}/.gemini/antigravity-cli/brain/{conversation}/.system_generated/logs/transcript_full.jsonl"
    )
}
/// A policy whose `agy` routes name the accounts `agy/a` and `agy/b` of the scratch directory, and other routes
/// accounts that are not read for a Lead.
fn agy_policy(bed: &Bed, f: &mut Fake) {
    let (a, b) = (bed.dir.path("agy/a"), bed.dir.path("agy/b"));
    let policy = json!({"accounts": {"agy": [&a], "agy/implementer": [&a, &b],
        "codex": [bed.dir.path("codex/a")], "claude/opus": [bed.dir.path("accounts/claude-a")]}});
    let path = bed.dir.at("policy.json");
    std::fs::write(&path, policy.to_string()).unwrap();
    f.policy = Some(path);
}

// spec: specs/ap/measure.md#R3
// spec: specs/ap/measure.md#R5
// spec: specs/ap/measure.md#R6
#[test]
fn r3_an_agy_lead_conversation_is_a_lead_run() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    agy_policy(&bed, &mut f);
    f.put(
        "intent",
        "credit-pool-use",
        json!({"lead_session": "conv-lead", "status": "confirmed"}),
    );
    f.put(
        "intent",
        "staged",
        json!({"lead_session": "conv-staged", "status": "confirmed"}),
    );
    f.put(
        "intent",
        "broken",
        json!({"lead_session": "conv-bad", "status": "confirmed"}),
    );
    let neon = "gemini-4-neon-high";
    let lead = bed.file(
        &agy_transcript("b", "conv-lead"),
        &[
            json!({"step_index": 0, "type": "USER_INPUT", "created_at": "2026-11-18T05:18:00Z", "content": "SECRET-TEXT"}),
            agy_line("2026-11-18T05:18:59.250Z", neon, [1000, 4000, 100]),
            agy_line("2026-11-18T06:00:00Z", "gemini-9-unpriced", [10, 0, 5]),
            agy_line("2026-11-19T07:43:56Z", neon, [500, 6000, 200]),
        ],
        "2026-11-19T07:44:00Z",
    );
    // A conversation a stage record names is measured by its record, not as a Lead's.
    let record = bed.dir.at("units/u-agy/1.implementer.md.run.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(
        &record,
        json!({"role": "implementer", "runtime": "agy", "model": neon, "session": "conv-staged",
            "account": bed.dir.path("agy/a"), "cwd": bed.dir.path("elsewhere"),
            "start": "2026-11-18T08:00:00Z", "end": "2026-11-18T08:30:00Z", "state": "ok", "turns": 1,
            "tokens": {"input": 7, "output": 7, "cache_read": 7, "cache_creation": 0}})
        .to_string(),
    )
    .unwrap();
    bed.file(
        &agy_transcript("a", "conv-staged"),
        &[agy_line("2026-11-18T08:10:00Z", neon, [99, 99, 99])],
        "2026-11-18T08:30:00Z",
    );
    // A transcript with a line that cannot be parsed is counted, never fatal; its calls still count.
    let bad = bed.dir.at(&agy_transcript("a", "conv-bad"));
    std::fs::create_dir_all(bad.parent().unwrap()).unwrap();
    std::fs::write(
        &bad,
        format!(
            "not json\n{}\n",
            agy_line("2026-11-18T09:00:00Z", neon, [1, 0, 1])
        ),
    )
    .unwrap();
    touch(&bad, "2026-11-18T09:00:01Z");

    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["files"]["agy_read"], 2, "{line}");
    assert_eq!(line["files"]["agy_unreadable"], 1, "{line}");
    assert_eq!(line["files"]["unreadable_lines"], 1, "{line}");
    assert_eq!(
        line["unpriced_models"],
        json!({"gemini-9-unpriced": 1}),
        "{line}"
    );
    assert_eq!(line["failed"], json!({}));
    let run = f.run_of("session", "conv-lead");
    for (field, want) in [
        ("runtime", json!("agy")),
        ("role", json!("lead")),
        ("state", json!("session")),
        ("intent", oid("intent", "credit-pool-use")),
        ("account", json!("b")),
        ("uses", oid("account", "b")),
        ("host", oid("host", "local")),
        ("model", json!(neon)),
        ("started_at", json!("2026-11-18T05:18:59Z")),
        ("ended_at", json!("2026-11-19T07:43:56Z")),
        ("input_tokens", json!(1510)),
        ("cache_read_tokens", json!(10_000)),
        ("output_tokens", json!(305)),
    ] {
        assert_eq!(run[field], want, "{field}: {run}");
    }
    assert!(run.get("cache_write_tokens").is_none(), "{run}");
    assert!(run.get("record").is_none(), "{run}");
    assert_eq!(
        days(&run),
        [("2026-11-18".to_owned(), 2), ("2026-11-19".to_owned(), 1)]
    );
    // List price by the rows of `evals/prices.tsv`; a model without a row prices 0.
    assert_eq!(
        day(&run, "2026-11-18")["usd_micros"],
        1000 * 5 / 2 + 4000 / 4 + 100 * 15
    );
    assert_eq!(
        day(&run, "2026-11-19")["usd_micros"],
        500 * 5 / 2 + 6000 / 4 + 200 * 15
    );
    let base = &hex("agy:conv-lead:")[..32];
    assert!(
        f.applies()
            .contains(&("record_session".to_owned(), format!("measure-{base}"))),
        "{:?}",
        f.applies()
    );
    let staged: Vec<_> = (f.runs().into_iter())
        .filter(|(_, r)| r["session"] == "conv-staged")
        .collect();
    assert_eq!(staged.len(), 1, "{staged:?}");
    assert_eq!(staged[0].1["role"], "implementer");
    assert_eq!(staged[0].1["input_tokens"], 7);
    assert_eq!(f.run_of("session", "conv-bad")["role"], "lead");
    let sent =
        serde_json::to_string(&(f.calls.iter().map(|(_, b)| b).collect::<Vec<_>>())).unwrap();
    assert!(
        !sent.contains("SECRET-TEXT") && !sent.contains("/secret/"),
        "{sent}"
    );

    // A pass that finds nothing new applies nothing new.
    let again = bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        (
            &again["runs"]["recorded"],
            &again["runs"]["extended"],
            &again["runs"]["measured"]
        ),
        (&json!(0), &json!(0), &json!(0)),
        "{again}"
    );

    // A conversation that grew extends its run, as a Claude session's does.
    let mut text = std::fs::read_to_string(&lead).unwrap();
    text += &format!("{}\n", agy_line("2026-11-19T09:00:00Z", neon, [100, 0, 10]));
    std::fs::write(&lead, text).unwrap();
    touch(&lead, "2026-11-19T09:00:01Z");
    let grew = bed.pass(&mut f, "2026-11-19");
    assert_eq!(
        (&grew["runs"]["extended"], &grew["runs"]["measured"]),
        (&json!(1), &json!(1)),
        "{grew}"
    );
    let after = f.run_of("session", "conv-lead");
    assert_eq!(after["ended_at"], "2026-11-19T09:00:00Z");
    assert_eq!(after["input_tokens"], 1610);
    assert_eq!(after["output_tokens"], 315);
    assert_eq!(after["started_at"], run["started_at"]);
    assert_eq!(
        days(&after),
        [("2026-11-18".to_owned(), 2), ("2026-11-19".to_owned(), 2)]
    );
    assert!(
        f.applies()
            .iter()
            .any(|(a, r)| a == "extend_session" && r.starts_with(&format!("measure-{base}-x-")))
    );
}

// spec: specs/ap/measure.md#R3
#[test]
fn r3_an_agy_conversation_that_is_no_lead_is_not_read() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    agy_policy(&bed, &mut f);
    f.put(
        "intent",
        "by-claude",
        json!({"lead_session": "s-claude", "status": "confirmed"}),
    );
    f.put(
        "intent",
        "absent",
        json!({"lead_session": "conv-absent", "status": "confirmed"}),
    );
    f.put(
        "intent",
        "old",
        json!({"lead_session": "conv-old", "status": "confirmed"}),
    );
    let neon = "gemini-4-neon-high";
    // A conversation that is no Lead's, and one whose transcript would be counted unreadable if it were opened.
    bed.file(
        &agy_transcript("a", "conv-other"),
        &[agy_line("2026-11-18T10:00:00Z", neon, [5, 5, 5])],
        "2026-11-18T10:00:01Z",
    );
    let junk = bed.dir.at(&agy_transcript("b", "conv-junk"));
    std::fs::create_dir_all(junk.parent().unwrap()).unwrap();
    std::fs::write(&junk, "not json\n").unwrap();
    // A Lead's transcript under an account of a route that is not `agy`, and one modified before `--since`.
    let codex = bed
        .dir
        .at(&agy_transcript("a", "s-claude").replacen("agy/", "codex/", 1));
    std::fs::create_dir_all(codex.parent().unwrap()).unwrap();
    std::fs::write(&codex, "not json\n").unwrap();
    bed.file(
        &agy_transcript("a", "conv-old"),
        &[agy_line("2026-11-10T10:00:00Z", neon, [5, 5, 5])],
        "2026-11-10T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-claude.jsonl",
        &[msg(
            "s-claude",
            "2026-11-18T10:00:00Z",
            &bed.dir.path("platforms/lifecycle-platform"),
            "c1",
        )],
        "2026-11-18T10:00:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["files"]["agy_read"], 0, "{line}");
    assert_eq!(line["files"]["agy_unreadable"], 0, "{line}");
    assert_eq!(line["files"]["unreadable_lines"], 0, "{line}");
    let runs = f.runs();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let claude = f.run_of("session", "s-claude");
    assert_eq!(claude["runtime"], "claude");
    assert_eq!(claude["intent"], oid("intent", "by-claude"));
}

fn agy_subagent_response(at: &str, conversation: &str) -> Value {
    json!({
        "step_index": 4,
        "type": "GENERIC",
        "source": "MODEL",
        "created_at": at,
        "content": format!(
            "Created At: {at}\nCompleted At: {at}\nCreated the following subagent:\n{{\n  \"conversationId\": \"{conversation}\",\n  \"logAbsoluteUri\": \"file:///secret/{conversation}/log\"\n}}"
        )
    })
}

// spec: specs/ap/measure.md#R3
// spec: specs/ap/measure.md#R8
#[test]
fn agy_subagents_are_discovered_deduplicated_and_linked_to_parent_intent() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    agy_policy(&bed, &mut f);
    f.put(
        "intent",
        "parent-intent",
        json!({"lead_session": "conv-lead", "status": "confirmed"}),
    );
    let helium = "gemini-helium-high";
    // Lead spawns sub-1 twice (dedup), sub-missing (absent log), sub-staged (stage owns it),
    // and emits a shell output line with exit_code referencing sub-shell (ignored).
    bed.file(
        &agy_transcript("b", "conv-lead"),
        &[
            agy_line("2026-11-18T05:00:00Z", helium, [1000, 0, 200]),
            agy_subagent_response("2026-11-18T05:01:00Z", "sub-1"),
            agy_subagent_response("2026-11-18T05:02:00Z", "sub-1"),
            agy_subagent_response("2026-11-18T05:03:00Z", "sub-missing"),
            agy_subagent_response("2026-11-18T05:04:00Z", "sub-staged"),
            json!({
                "step_index": 5,
                "type": "GENERIC",
                "source": "MODEL",
                "exit_code": 0,
                "created_at": "2026-11-18T05:05:00Z",
                "content": "Created the following subagent:\n{\"conversationId\": \"sub-shell\"}"
            }),
        ],
        "2026-11-18T05:06:00Z",
    );
    // sub-1 uses gemini-helium-high + an unpriced model, spawns nested sub-2, and references conv-lead (cycle guard).
    bed.file(
        &agy_transcript("a", "sub-1"),
        &[
            agy_line("2026-11-18T05:10:00Z", helium, [2000, 1000, 400]),
            agy_line("2026-11-18T05:11:00Z", "gemini-9-sub-unpriced", [50, 0, 10]),
            agy_subagent_response("2026-11-18T05:12:00Z", "sub-2"),
            agy_subagent_response("2026-11-18T05:13:00Z", "conv-lead"),
        ],
        "2026-11-18T05:14:00Z",
    );
    // Nested sub-2.
    bed.file(
        &agy_transcript("b", "sub-2"),
        &[agy_line("2026-11-18T05:20:00Z", helium, [1000, 0, 100])],
        "2026-11-18T05:21:00Z",
    );
    // False-positive transcript from shell output line must never be opened (unparseable if read).
    let shell_log = bed.dir.at(&agy_transcript("a", "sub-shell"));
    std::fs::create_dir_all(shell_log.parent().unwrap()).unwrap();
    std::fs::write(&shell_log, "not json\n").unwrap();
    touch(&shell_log, "2026-11-18T05:05:01Z");
    // Stage-owned subagent must remain measured by its stage record.
    let record = bed.dir.at("units/u-sub/1.implementer.md.run.json");
    std::fs::create_dir_all(record.parent().unwrap()).unwrap();
    std::fs::write(
        &record,
        json!({"role": "implementer", "runtime": "agy", "model": helium, "session": "sub-staged",
            "account": bed.dir.path("agy/a"), "cwd": bed.dir.path("elsewhere"),
            "start": "2026-11-18T06:00:00Z", "end": "2026-11-18T06:10:00Z", "state": "ok", "turns": 1,
            "tokens": {"input": 100, "output": 20, "cache_read": 0, "cache_creation": 0}})
        .to_string(),
    )
    .unwrap();
    bed.file(
        &agy_transcript("a", "sub-staged"),
        &[agy_line("2026-11-18T06:05:00Z", helium, [999, 0, 999])],
        "2026-11-18T06:10:00Z",
    );

    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["files"]["agy_read"], 3, "{line}");
    assert_eq!(line["files"]["agy_missing"], 1, "{line}");
    assert_eq!(line["files"]["agy_unreadable"], 0, "{line}");
    assert_eq!(
        line["unpriced_models"],
        json!({"gemini-9-sub-unpriced": 1}),
        "{line}"
    );
    assert_eq!(line["failed"], json!({}));

    let lead = f.run_of("session", "conv-lead");
    assert_eq!(lead["role"], "lead");
    assert_eq!(lead["intent"], oid("intent", "parent-intent"));
    // gemini-helium-high: input 1.5, output 7.5, cache_read 0.15 USD per MTok.
    assert_eq!(day(&lead, "2026-11-18")["usd_micros"], 1500 + 1500);

    let sub1 = f.run_of("session", "sub-1");
    assert_eq!(sub1["runtime"], "agy");
    assert_eq!(sub1["role"], "subagent");
    assert_eq!(sub1["intent"], oid("intent", "parent-intent"));
    assert_eq!(sub1["account"], "a");
    assert_eq!(sub1["input_tokens"], 2050);
    assert_eq!(sub1["cache_read_tokens"], 1000);
    assert_eq!(sub1["output_tokens"], 410);
    assert_eq!(
        day(&sub1, "2026-11-18")["usd_micros"],
        (2000.0 * 1.5 + 1000.0 * 0.15 + 400.0 * 7.5) as i64
    );

    let sub2 = f.run_of("session", "sub-2");
    assert_eq!(sub2["runtime"], "agy");
    assert_eq!(sub2["role"], "subagent");
    assert_eq!(sub2["intent"], oid("intent", "parent-intent"));
    assert_eq!(day(&sub2, "2026-11-18")["usd_micros"], 1500 + 750);

    let staged = f.run_of("session", "sub-staged");
    assert_eq!(staged["role"], "implementer");
    assert_eq!(staged["input_tokens"], 100);

    let sent =
        serde_json::to_string(&(f.calls.iter().map(|(_, b)| b).collect::<Vec<_>>())).unwrap();
    assert!(
        !sent.contains("logAbsoluteUri") && !sent.contains("/secret/"),
        "{sent}"
    );

    // Second pass is idempotent and does not double-count.
    let again = bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        (
            &again["runs"]["recorded"],
            &again["runs"]["extended"],
            &again["runs"]["measured"]
        ),
        (&json!(0), &json!(0), &json!(0)),
        "{again}"
    );
}

// spec: specs/ap/measure.md#R3
// spec: specs/ap/measure.md#R8
#[test]
fn unpriced_models_and_helium_stage_pricing_are_reported() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let rec_dir = bed.dir.at("units/u-price");
    std::fs::create_dir_all(&rec_dir).unwrap();
    std::fs::write(
        rec_dir.join("1.implementer.md.run.json"),
        json!({"role": "implementer", "runtime": "agy", "model": "gemini-helium-medium",
            "session": "s-helium", "account": "a", "cwd": bed.dir.path("work/t"),
            "start": "2026-11-18T08:00:00Z", "end": "2026-11-18T08:10:00Z", "state": "ok", "turns": 2,
            "tokens": {"input": 1000, "output": 200, "cache_read": 4000, "cache_creation": 0}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        rec_dir.join("2.reviewer.md.run.json"),
        json!({"role": "reviewer", "runtime": "codex", "model": "gpt-6-luna",
            "session": "s-luna", "account": "a", "cwd": bed.dir.path("work/t"),
            "start": "2026-11-18T09:00:00Z", "end": "2026-11-18T09:10:00Z", "state": "ok", "turns": 1,
            "tokens": {"input": 500, "output": 100, "cache_read": 0, "cache_creation": 0}})
        .to_string(),
    )
    .unwrap();

    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["failed"], json!({}));
    assert_eq!(line["unpriced_models"], json!({"gpt-6-luna": 1}), "{line}");
    let helium_run = f.run_of("session", "s-helium");
    // gemini-helium-medium: input 1.5, output 7.5, cache_read 0.15 USD per MTok.
    assert_eq!(
        day(&helium_run, "2026-11-18")["usd_micros"],
        (1000.0 * 1.5 + 200.0 * 7.5 + 4000.0 * 0.15) as i64
    );
    let luna_run = f.run_of("session", "s-luna");
    assert_eq!(day(&luna_run, "2026-11-18")["usd_micros"], 0);
}

// spec: specs/ap/measure.md#R2
#[test]
fn effort_suffixed_claude_aliases_and_hydrogen_match_base_rates() {
    let table: Vec<(String, String, String)> = include_str!("../../../evals/prices.tsv")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let mut cols = l.split('\t');
            (
                cols.next().unwrap().to_owned(),
                cols.next().unwrap().to_owned(),
                cols.next().unwrap().trim().to_owned(),
            )
        })
        .collect();
    let rows_of = |model: &str| -> std::collections::BTreeMap<String, String> {
        table
            .iter()
            .filter(|(m, _, _)| m == model)
            .map(|(_, k, v)| (k.clone(), v.clone()))
            .collect()
    };
    for (alias, base) in [
        ("claude-opus-5-5-high", "claude-opus-5-5"),
        ("claude-opus-5-5-low", "claude-opus-5-5"),
        ("claude-sonnet-5-5-medium", "claude-sonnet-5-5"),
        ("gemini-4-hydrogen-high", "gemini-helium-high"),
        ("gemini-4-hydrogen-medium", "gemini-helium-medium"),
        ("gemini-4-hydrogen-low", "gemini-helium-low"),
    ] {
        let a = rows_of(alias);
        let b = rows_of(base);
        assert!(!a.is_empty(), "missing rows for {alias}");
        assert_eq!(a, b, "{alias} should match {base}");
    }
}

// spec: specs/ap/measure.md#R4
#[test]
fn r4_a_fork_repeats_messages_and_a_later_pass_counts_no_day_twice() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let cwd = bed.work("task-a");
    let first = [
        msg("s-a", "2026-11-16T10:00:00Z", &cwd, "m1"),
        msg("s-a", "2026-11-17T10:00:00Z", &cwd, "m2"),
    ];
    bed.file(
        "accounts/claude-a/projects/p1/s-a.jsonl",
        &first,
        "2026-11-17T10:00:01Z",
    );
    // The fork's file repeats the first session's lines under its own id, then goes on.
    let fork: Vec<Value> = first
        .iter()
        .map(|l| {
            let mut l = l.clone();
            l["sessionId"] = json!("s-b");
            l
        })
        .chain([msg("s-b", "2026-11-18T10:00:00Z", &cwd, "m3")])
        .collect();
    bed.file(
        "accounts/claude-a/projects/p1/s-b.jsonl",
        &fork,
        "2026-11-18T10:00:01Z",
    );
    bed.pass(&mut f, "2026-11-16");
    let a = f.run_of("session", "s-a");
    let b = f.run_of("session", "s-b");
    assert_eq!(
        days(&a),
        [("2026-11-16".to_owned(), 1), ("2026-11-17".to_owned(), 1)]
    );
    assert_eq!(days(&b), [("2026-11-18".to_owned(), 1)]);
    // A later pass leaves the first session's file unread: its days stay, the fork takes none of its messages.
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        line["files"]["read"], 2,
        "the older file is still read for its starts"
    );
    assert_eq!(f.run_of("session", "s-a"), a);
    assert_eq!(
        days(&f.run_of("session", "s-b")),
        [("2026-11-18".to_owned(), 1)]
    );
    let total: u64 = f
        .runs()
        .iter()
        .flat_map(|(_, r)| days(r))
        .map(|(_, n)| n)
        .sum();
    assert_eq!(total, 3);
}

// spec: specs/ap/measure.md#R4
#[test]
fn r4_a_long_haiku_prompt_takes_the_long_rate() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let cwd = bed.work("task-a");
    let haiku = "claude-haiku-5-5";
    bed.file(
        "accounts/claude-a/projects/p/s-h.jsonl",
        &[
            assistant(
                "s-h",
                "2026-11-18T10:00:00Z",
                &cwd,
                "h-long",
                haiku,
                200_000,
                json!([]),
            ),
            assistant(
                "s-h",
                "2026-11-19T10:00:00Z",
                &cwd,
                "h-short",
                haiku,
                50_000,
                json!([]),
            ),
        ],
        "2026-11-19T10:00:01Z",
    );
    bed.pass(&mut f, "2026-11-18");
    let run = f.run_of("session", "s-h");
    // 200,000 input tokens over the 100,000 threshold at 0.5 USD a million; 50,000 at 0.1.
    assert_eq!(day(&run, "2026-11-18")["usd_micros"], 100_000);
    assert_eq!(day(&run, "2026-11-19")["usd_micros"], 5_000);
    assert_eq!(run["model"], haiku);
    assert_eq!(run["input_tokens"], 250_000);
}

// spec: specs/ap/measure.md#R5
#[test]
fn r5_a_session_with_two_stage_records_is_two_runs() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let first = bed.stage(
        "units/u1/1.implementer.md.run.json",
        "implementer",
        "s-two",
        "2026-11-18T10:00:00Z",
    );
    let second = bed.stage(
        "units/u1/3.fixer.md.run.json",
        "fixer",
        "s-two",
        "2026-11-18T12:00:00Z",
    );
    let elsewhere = bed.dir.path("elsewhere");
    bed.file(
        "accounts/claude-a/projects/p/s-two.jsonl",
        &[
            msg("s-two", "2026-11-18T09:00:00Z", &elsewhere, "t0"),
            msg("s-two", "2026-11-18T11:00:00Z", &elsewhere, "t1"),
            msg("s-two", "2026-11-18T13:00:00Z", &elsewhere, "t2"),
        ],
        "2026-11-18T13:00:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["runs"]["recorded"], 2);
    let a = f.run_of("record", &first);
    let b = f.run_of("record", &second);
    assert_eq!(
        (a["role"].as_str(), b["role"].as_str()),
        (Some("implementer"), Some("fixer"))
    );
    assert_eq!(
        days(&a),
        [("2026-11-18".to_owned(), 2)],
        "a message before the first record is the first's"
    );
    assert_eq!(days(&b), [("2026-11-18".to_owned(), 1)]);
    assert_eq!(
        (a["started_at"].as_str(), a["ended_at"].as_str()),
        (Some("2026-11-18T09:00:00Z"), Some("2026-11-18T11:00:00Z"))
    );
}

// spec: specs/ap/measure.md#R5
#[test]
fn r5_a_session_of_a_temporary_or_other_directory_is_not_recorded() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    bed.file(
        "accounts/claude-a/projects/p/s-tmp.jsonl",
        &[msg(
            "s-tmp",
            "2026-11-18T10:00:00Z",
            "/tmp/eval-suite-x",
            "x1",
        )],
        "2026-11-18T10:00:01Z",
    );
    let elsewhere = bed.dir.path("elsewhere");
    bed.file(
        "accounts/claude-a/projects/p/s-other.jsonl",
        &[msg("s-other", "2026-11-18T10:00:00Z", &elsewhere, "x2")],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-worker.jsonl",
        &[msg(
            "s-worker",
            "2026-11-18T10:00:00Z",
            &bed.work("task-a/wt/lifecycle-platform"),
            "x3",
        )],
        "2026-11-18T10:00:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["skipped_route"], 2);
    assert_eq!(f.runs().len(), 1);
    assert_eq!(f.run_of("session", "s-worker")["role"], "worker, no record");
}

// spec: specs/ap/measure.md#R5
#[test]
fn r5_sdk_cli_entrypoint_under_work_is_adhoc_no_record() {
    let bed = Bed::new();
    let with_entrypoint = |mut line: Value, ep: &str| {
        line["entrypoint"] = json!(ep);
        line
    };
    let work_dir = bed.work("task-a");
    let wt_dir = bed.work("task-a/wt/lifecycle-platform");
    let lesson_dir = bed.work("edu-lessons/sample");

    bed.file(
        "accounts/claude-a/projects/p/s-cli.jsonl",
        &[with_entrypoint(
            msg("s-cli", "2026-11-18T10:00:00Z", &work_dir, "ep1"),
            "cli",
        )],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-sdk.jsonl",
        &[with_entrypoint(
            msg("s-sdk", "2026-11-18T10:00:00Z", &work_dir, "ep2"),
            "sdk-cli",
        )],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-none.jsonl",
        &[msg("s-none", "2026-11-18T10:00:00Z", &work_dir, "ep3")],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-wt-sdk.jsonl",
        &[with_entrypoint(
            msg("s-wt-sdk", "2026-11-18T10:00:00Z", &wt_dir, "ep4"),
            "sdk-cli",
        )],
        "2026-11-18T10:00:01Z",
    );
    // Old transcript line carries `entrypoint: "sdk-cli"`; newer continuation omits it.
    bed.file(
        "accounts/claude-a/projects/p/s-old-sdk-a.jsonl",
        &[with_entrypoint(
            msg("s-old-sdk", "2026-11-17T09:00:00Z", &work_dir, "ep5a"),
            "sdk-cli",
        )],
        "2026-11-17T09:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-old-sdk-b.jsonl",
        &[msg("s-old-sdk", "2026-11-18T10:00:00Z", &work_dir, "ep5b")],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p-lesson/s-lesson-sdk.jsonl",
        &[with_entrypoint(
            msg("s-lesson-sdk", "2026-11-18T10:00:00Z", &lesson_dir, "ep6"),
            "sdk-cli",
        )],
        "2026-11-18T10:00:01Z",
    );

    let mut f = Fake::new(&bed.dir);
    let cache = bed.dir.path("sessions-cache.json");
    // Seed a stale version-3 cache to prove the version bump invalidates it.
    std::fs::write(&cache, json!({"version": 3, "files": {}}).to_string()).unwrap();
    f.env.push(("AP_SESSIONS_CACHE".into(), cache.clone()));
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["skipped_route"], 1);
    assert_eq!(f.runs().len(), 5);
    assert_eq!(f.run_of("session", "s-cli")["role"], "lead");
    assert_eq!(f.run_of("session", "s-sdk")["role"], "adhoc, no record");
    assert_eq!(f.run_of("session", "s-none")["role"], "lead");
    assert_eq!(f.run_of("session", "s-wt-sdk")["role"], "worker, no record");
    assert_eq!(f.run_of("session", "s-old-sdk")["role"], "adhoc, no record");
    let saved: Value = serde_json::from_slice(&std::fs::read(&cache).unwrap()).unwrap();
    assert_eq!(saved["version"], 4);

    // Warm cache pass keeps the old-line entrypoint classification and includes lesson when opted in.
    let mut f_warm = Fake::new(&bed.dir);
    f_warm.env.push(("AP_SESSIONS_CACHE".into(), cache));
    f_warm
        .env
        .push(("AP_MEASURE_INCLUDE_ACADEMY".into(), "1".into()));
    let line_warm = bed.pass(&mut f_warm, "2026-11-18");
    assert_eq!(line_warm["skipped_route"], 0);
    assert_eq!(line_warm["files"]["cached"], 7);
    assert_eq!(f_warm.runs().len(), 6);
    assert_eq!(f_warm.run_of("session", "s-cli")["role"], "lead");
    assert_eq!(
        f_warm.run_of("session", "s-sdk")["role"],
        "adhoc, no record"
    );
    assert_eq!(f_warm.run_of("session", "s-none")["role"], "lead");
    assert_eq!(
        f_warm.run_of("session", "s-wt-sdk")["role"],
        "worker, no record"
    );
    assert_eq!(
        f_warm.run_of("session", "s-old-sdk")["role"],
        "adhoc, no record"
    );
    assert_eq!(f_warm.run_of("session", "s-lesson-sdk")["role"], "lesson");
}

// spec: specs/ap/measure.md#R5
#[test]
fn r5_a_session_run_takes_the_intent_of_its_directory_or_its_lead() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put(
        "intent",
        "by-dir",
        json!({"directory": bed.work("task-a"), "status": "confirmed"}),
    );
    f.put(
        "intent",
        "by-parent",
        json!({"directory": bed.dir.path("work"), "status": "confirmed"}),
    );
    f.put(
        "intent",
        "by-lead",
        json!({"lead_session": "s-led", "status": "confirmed"}),
    );
    let deep = bed.work("task-a/notes");
    bed.file(
        "accounts/claude-a/projects/p/s-dir.jsonl",
        &[msg("s-dir", "2026-11-18T10:00:00Z", &deep, "i1")],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-led.jsonl",
        &[msg(
            "s-led",
            "2026-11-18T10:00:00Z",
            &bed.dir.path("platforms/lifecycle-platform"),
            "i2",
        )],
        "2026-11-18T10:00:01Z",
    );
    bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        f.run_of("session", "s-dir")["intent"],
        oid("intent", "by-dir")
    );
    assert_eq!(
        f.run_of("session", "s-led")["intent"],
        oid("intent", "by-lead")
    );
}

// spec: specs/ap/measure.md#R5
#[test]
fn r5_a_runs_model_is_not_synthetic_while_it_has_another() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let e = bed.dir.path("platforms/lifecycle-platform");
    // A code-mode line as the session records it: a message id and a usage of zero tokens, the model `<synthetic>`.
    let code = |sid: &str, ts: &str, mid: &str| {
        json!({"type": "assistant", "sessionId": sid, "timestamp": ts, "cwd": e,
            "message": {"id": mid, "model": "<synthetic>", "role": "assistant",
                "content": [{"type": "tool_use", "id": format!("u-{mid}"), "name": "Read", "input": {"file_path": "/x"}}],
                "usage": {"input_tokens": 0, "output_tokens": 0, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}})
    };
    bed.file(
        "accounts/claude-a/projects/p/s-code.jsonl",
        &[
            msg("s-code", "2026-11-18T10:00:00Z", &e, "c0"),
            code("s-code", "2026-11-18T10:00:01Z", "c1"),
            code("s-code", "2026-11-18T10:00:02Z", "c2"),
            code("s-code", "2026-11-18T10:00:03Z", "c3"),
        ],
        "2026-11-18T10:00:04Z",
    );
    bed.file(
        "accounts/claude-a/projects/p/s-only.jsonl",
        &[code("s-only", "2026-11-18T11:00:00Z", "o1")],
        "2026-11-18T11:00:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["runs"]["recorded"], 2);
    let run = f.run_of("session", "s-code");
    assert_eq!(
        days(&run),
        [("2026-11-18".to_owned(), 4)],
        "the code-mode lines are messages"
    );
    assert_eq!(
        run["model"], OPUS,
        "the model of most messages but <synthetic>"
    );
    assert_eq!(
        f.run_of("session", "s-only")["model"],
        "<synthetic>",
        "a run with no other model"
    );
}

// spec: specs/ap/measure.md#R6
#[test]
fn r6_a_second_pass_applies_nothing_new_and_a_run_it_reads_nothing_of_is_unchanged() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let kept = json!({"role": "lead", "runtime": "claude", "model": OPUS, "status": "closed", "state": "session",
        "session": "s-gone", "started_at": "2026-11-10T10:00:00Z", "ended_at": "2026-11-10T11:00:00Z",
        "days": [{"day": "2026-11-10", "messages": 4, "usd_micros": 9, "refusals": 0, "file_reads": 0,
            "file_writes": 0, "store_reads": 0, "store_writes": 0}], "refusals": 0, "measured_at": "2026-11-11T00:00:00Z"});
    f.put("run", "act-gone", kept.clone());
    // A Codex stage's run has no session and another runtime; a Lead's run of start_run has no record.
    f.put("run", "act-codex", json!({"role": "implementer", "runtime": "codex", "model": "gpt-6.1-sol", "status": "closed", "started_at": "2026-11-18T10:00:00Z"}));
    f.put("run", "act-no-record", json!({"role": "lead", "runtime": "claude", "model": OPUS, "status": "running", "started_at": "2026-11-18T10:00:00Z", "intent": oid("intent", "x")}));
    let cwd = bed.work("task-a");
    bed.file(
        "accounts/claude-a/projects/p/s-new.jsonl",
        &[
            msg("s-new", "2026-11-18T10:00:00Z", &cwd, "n1"),
            msg("s-new", "2026-11-19T10:00:00Z", &cwd, "n2"),
        ],
        "2026-11-19T10:00:01Z",
    );
    let first = bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        first["runs"],
        json!({"recorded": 1, "extended": 0, "measured": 1, "unchanged": 3})
    );
    let made = f.run_of("session", "s-new");
    let base = &hex("claude:s-new:")[..32];
    let applies = f.applies();
    assert_eq!(
        applies[0],
        ("record_session".to_owned(), format!("measure-{base}"))
    );
    assert_eq!(applies[1].0, "measure_run");
    let p = json!({"run": oid("run", "act-made-1"), "days": made["days"], "refusals": 0});
    assert_eq!(
        applies[1].1,
        format!("measure-{base}-{}", &hex(&p.to_string())[..16])
    );
    assert_eq!(f.objects[&("run".to_owned(), "act-gone".to_owned())], kept);
    let before = f.objects.clone();
    let second = bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        second["runs"],
        json!({"recorded": 0, "extended": 0, "measured": 0, "unchanged": 4})
    );
    assert_eq!(f.objects, before);
    assert!(
        f.applies()[2..].iter().all(|(a, _)| a == "measure_run"),
        "only the same measure, already applied"
    );
    let searches: Vec<_> = f
        .calls
        .iter()
        .filter(|(a, b)| a[0] == "search" && b["object_type"] == "run")
        .collect();
    assert_eq!(searches.len(), 2, "one search of run a pass");
    assert_eq!(
        searches[0].1["where"],
        json!({"all": [{"in": ["runtime", ["claude", "agy", "codex"]]}]})
    );
}

// spec: specs/ap/measure.md#R6
#[test]
fn r6_a_session_that_grew_is_extended_and_keeps_its_earlier_days() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let cwd = bed.work("task-a");
    let path = bed.file(
        "accounts/claude-a/projects/p/s-grow.jsonl",
        &[
            msg("s-grow", "2026-11-17T10:00:00Z", &cwd, "g1"),
            msg("s-grow", "2026-11-18T10:00:00Z", &cwd, "g2"),
        ],
        "2026-11-18T10:00:01Z",
    );
    bed.pass(&mut f, "2026-11-17");
    let before = f.run_of("session", "s-grow");
    assert_eq!(before["input_tokens"], 2000);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text += &format!("{}\n", msg("s-grow", "2026-11-19T10:00:00Z", &cwd, "g3"));
    std::fs::write(&path, text).unwrap();
    touch(&path, "2026-11-19T10:00:01Z");
    let line = bed.pass(&mut f, "2026-11-19");
    assert_eq!(
        (
            line["runs"]["extended"].as_u64(),
            line["runs"]["measured"].as_u64()
        ),
        (Some(1), Some(1))
    );
    let after = f.run_of("session", "s-grow");
    assert_eq!(after["ended_at"], "2026-11-19T10:00:00Z");
    assert_eq!(after["input_tokens"], 3000);
    assert_eq!(after["started_at"], before["started_at"]);
    assert_eq!(
        days(&after),
        [
            ("2026-11-17".to_owned(), 1),
            ("2026-11-18".to_owned(), 1),
            ("2026-11-19".to_owned(), 1)
        ]
    );
    assert!(
        f.applies()
            .iter()
            .any(|(a, r)| a == "extend_session" && r.contains("-x-"))
    );
}

// spec: specs/ap/measure.md#R6
#[test]
fn r6_a_run_across_midnight_has_two_days() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let cwd = bed.work("task-a");
    bed.file(
        "accounts/claude-a/projects/p/s-night.jsonl",
        &[
            msg("s-night", "2026-11-18T23:59:00.500Z", &cwd, "d1"),
            msg("s-night", "2026-11-19T00:01:00Z", &cwd, "d2"),
        ],
        "2026-11-19T00:01:01Z",
    );
    bed.pass(&mut f, "2026-11-18");
    let run = f.run_of("session", "s-night");
    assert_eq!(
        days(&run),
        [("2026-11-18".to_owned(), 1), ("2026-11-19".to_owned(), 1)]
    );
    assert_eq!(
        (run["started_at"].as_str(), run["ended_at"].as_str()),
        (Some("2026-11-18T23:59:00Z"), Some("2026-11-19T00:01:00Z"))
    );
}

// spec: specs/ap/measure.md#R7
#[test]
fn r7_the_calls_of_a_code_mode_script_and_the_doors_lines_count_on_their_days() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let record = bed.stage(
        "units/u7/1.implementer.md.run.json",
        "implementer",
        "s-code",
        "2026-11-18T09:00:00Z",
    );
    let elsewhere = bed.dir.path("elsewhere");
    let e = elsewhere.as_str();
    let bash = |c: &str| json!({"command": c});
    bed.file(
        "accounts/claude-a/projects/p/s-code.jsonl",
        &[
            assistant("s-code", "2026-11-18T10:00:00Z", e, "c0", OPUS, 1000,
                json!([{"type": "tool_use", "id": "repl-1", "name": "REPL", "input": {"code": "SECRET"}}])),
            synthetic("s-code", "2026-11-18T10:00:01Z", e, "u-read", "Read", json!({"file_path": "/x"})),
            synthetic("s-code", "2026-11-18T10:00:01Z", e, "u-edit", "Edit", json!({"file_path": "/x"})),
            synthetic("s-code", "2026-11-18T10:00:02Z", e, "u-apply", "mcp__ont__ont_action_apply", json!({})),
            synthetic("s-code", "2026-11-18T10:00:02Z", e, "u-search", "mcp__ont__ont_search", json!({})),
            synthetic("s-code", "2026-11-18T10:00:02Z", e, "u-index", "mcp__ont__ont_index", json!({})),
            synthetic("s-code", "2026-11-18T10:00:03Z", e, "u-bash",  "Bash",
                bash("cd /x && git -C /x show HEAD:a && cat a > /dev/null; echo hi > out.txt | tee x\nap intent draft < r.json 2>&1 | tail -3")),
            synthetic("s-code", "2026-11-18T10:00:04Z", e, "u-bash-2", "Bash",
                bash("ont --store /s get < q.json; ap status --brief i; time ap request < r.json; sed -i s/a/b/ f; A=1 grep x y")),
            synthetic("s-code", "2026-11-18T10:00:05Z", e, "u-poll", "Poll", json!({})),
        ],
        "2026-11-18T10:00:06Z",
    );
    let door = |at: &str, run: &str, verb: &str, exit: Option<i32>| json!({"at": at, "run": run, "role": "implementer", "verb": verb, "name": "route", "ms": 5, "exit": exit, "reason": null});
    let lines = [
        door("2026-11-19T08:00:00Z", &record, "fn", Some(0)),
        door("2026-11-19T08:00:01Z", &record, "fn", None),
        door("2026-11-19T08:00:02Z", &record, "check", Some(0)),
        door(
            "2026-11-19T08:00:03Z",
            "/nowhere/other.run.json",
            "fn",
            Some(0),
        ),
        door("2026-11-17T08:00:00Z", &record, "fn", Some(0)),
    ];
    std::fs::write(
        bed.dir.at("door.jsonl"),
        lines.iter().map(|l| format!("{l}\n")).collect::<String>(),
    )
    .unwrap();
    bed.pass(&mut f, "2026-11-18");
    let run = f.run_of("record", &record);
    let d18 = day(&run, "2026-11-18");
    // Read, git show, cat, tail, grep; Edit, the redirect to out.txt, tee, sed -i; the apply, ap intent draft, ap request;
    // the search, ont get, ap status.
    assert_eq!(
        (
            d18["file_reads"].as_u64(),
            d18["file_writes"].as_u64(),
            d18["store_writes"].as_u64(),
            d18["store_reads"].as_u64()
        ),
        (Some(5), Some(4), Some(3), Some(3)),
        "{d18}"
    );
    assert_eq!(d18["messages"], 1);
    let d19 = day(&run, "2026-11-19");
    assert_eq!(
        (d19["store_reads"].as_u64(), d19["messages"].as_u64()),
        (Some(1), Some(0))
    );
    assert_eq!(
        days(&run).len(),
        2,
        "the door's line before --since counts on no day"
    );
    let again = bed.pass(&mut f, "2026-11-18");
    assert_eq!(again["runs"]["measured"], 0);
    assert_eq!(f.run_of("record", &record)["days"], run["days"]);
}

// spec: specs/ap/measure.md#R7
#[test]
fn r7_the_counts_of_one_call() {
    let c = measure::of_bash(
        "FOO=1 cd /a && /usr/local/bin/ap measure sessions | jq . >> /tmp/out ; echo x 2>&1 >/dev/null",
    );
    assert_eq!((c.store_writes, c.file_reads, c.file_writes), (1, 1, 1));
    let c = measure::of_bash("python3 -c 'print(1 > 2)'; git commit -m 'a; b' && git -c x=y log");
    assert_eq!(
        (c.file_writes, c.file_reads),
        (1, 1),
        "a `>` or `;` inside quotes is no redirect and no split"
    );
    let c = measure::of_bash(
        "ont action apply < x.json; ont fn route; ap intent show; ap policy check",
    );
    assert_eq!((c.store_writes, c.store_reads), (2, 1));
    assert_eq!(
        measure::of_tool("mcp__ont__ont_index", &json!({})),
        measure::Counts::default()
    );
    assert_eq!(
        measure::of_tool("REPL", &json!({"code": "x"})),
        measure::Counts::default()
    );
    assert_eq!(measure::of_tool("Glob", &json!({})).file_reads, 1);
    assert_eq!(
        measure::of_tool("mcp__ont__ont_action_validate", &json!({})).store_reads,
        1
    );
}

// spec: specs/ap/measure.md#R7
#[test]
fn r7_a_refusal_counts_once_in_its_call_and_its_carrier_and_in_a_fork() {
    let found = measure::refusals(
        "x {\"error\":{\"code\":\"usage\",\"field\":\"args\",\"detail\":null}} y {\"code\":\"submission_criteria\",\"status\":\"refused\"}",
    );
    assert_eq!(found.len(), 2);
    let escaped =
        measure::refusals(r#"{"output": "{\"error\":{\"code\":\"usage\",\"field\":\"args\"}}"}"#);
    assert_eq!(
        escaped.get(&("usage".to_owned(), "args".to_owned())),
        Some(&1)
    );
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let cwd = bed.work("task-a");
    let refusal = r#"{"error":{"code":"unknown_intent","field":"intent","detail":null}}"#;
    let ont = r#"{"status":"refused","code":"submission_criteria","result":{"failed":["x"]}}"#;
    let lines = [
        assistant(
            "s-r",
            "2026-11-18T10:00:00Z",
            &cwd,
            "r0",
            OPUS,
            1000,
            json!([{"type": "tool_use", "id": "repl-r", "name": "REPL", "input": {}}]),
        ),
        synthetic(
            "s-r",
            "2026-11-18T10:00:01Z",
            &cwd,
            "call-r",
            "Bash",
            json!({"command": "ap status x"}),
        ),
        result(
            "s-r",
            "2026-11-18T10:00:05.100Z",
            &cwd,
            "call-r",
            &format!("{refusal}\n{ont}"),
        ),
        result(
            "s-r",
            "2026-11-18T10:00:05.900Z",
            &cwd,
            "repl-r",
            &json!({"stderr": refusal}).to_string(),
        ),
    ];
    bed.file(
        "accounts/claude-a/projects/p/s-r.jsonl",
        &lines,
        "2026-11-18T10:00:06Z",
    );
    // A fork copies the results with their ids.
    let fork: Vec<Value> = lines
        .iter()
        .map(|l| {
            let mut l = l.clone();
            l["sessionId"] = json!("s-r2");
            l
        })
        .collect();
    bed.file(
        "accounts/claude-a/projects/p/s-r2.jsonl",
        &fork,
        "2026-11-18T10:00:07Z",
    );
    bed.pass(&mut f, "2026-11-18");
    let run = f.run_of("session", "s-r");
    assert_eq!(run["refusals"], 2);
    assert_eq!(day(&run, "2026-11-18")["refusals"], 2);
    assert!(
        f.runs().iter().all(|(_, r)| r["session"] != "s-r2"),
        "the fork owns nothing"
    );
}

// spec: specs/ap/measure.md#R8
#[test]
fn r8_the_line_holds_no_path_or_text_and_nothing_is_written() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let cwd = bed.work("task-a");
    bed.file(
        "accounts/claude-a/projects/p/s-p.jsonl",
        &[
            msg("s-p", "2026-11-18T10:00:00Z", &cwd, "p1"),
            json!("not an object"),
        ],
        "2026-11-18T10:00:01Z",
    );
    std::fs::write(bed.dir.at("accounts/claude-a/.credentials.json"), "{}").unwrap();
    std::fs::set_permissions(
        bed.dir.at("accounts/claude-a/.credentials.json"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let tree = |d: &Path| {
        let mut out = vec![];
        let mut stack = vec![d.to_path_buf()];
        while let Some(p) = stack.pop() {
            for e in std::fs::read_dir(&p).unwrap().flatten() {
                let m = e.metadata().unwrap();
                if m.is_dir() {
                    stack.push(e.path());
                } else {
                    out.push((e.path(), m.len(), m.modified().unwrap()));
                }
            }
        }
        out.sort();
        out
    };
    let before = tree(&bed.dir.0);
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(tree(&bed.dir.0), before);
    let text = line.to_string();
    assert!(
        !text.contains(bed.dir.0.to_str().unwrap()) && !text.contains("SECRET"),
        "{text}"
    );
    assert_eq!(line["files"]["unreadable_lines"], 1);
    assert_eq!(line["at"], "2026-11-20T12:00:00Z");
    let made = f.run_of("session", "s-p");
    assert!(!made.to_string().contains(&cwd), "no cwd in a store value");
    // A failed search is an error of the pass's own, exit 3, with nothing applied.
    let mut broken = Fake::new(&bed.dir);
    broken.fail_search = true;
    let e = measure::run(&mut broken, &bed.args("2026-11-18")).unwrap_err();
    assert_eq!(measure::exit_of(&e), 3);
    assert!(broken.applies().is_empty());
}

#[test]
fn sessions_mtime_size_cache_skips_unchanged_and_invalidates_on_change() {
    let bed = Bed::new();
    let cache = bed.dir.at("cache/sessions-cache.json");
    let mut f = Fake::new(&bed.dir);
    f.env.push((
        "AP_SESSIONS_CACHE".into(),
        cache.to_string_lossy().into_owned(),
    ));
    let cwd = bed.work("task-a");
    let old_path = bed.file(
        "accounts/claude-a/projects/p/s-old.jsonl",
        &[msg("s-old", "2026-11-15T10:00:00Z", &cwd, "m-old")],
        "2026-11-15T10:00:01Z",
    );
    let rec_path = bed.file(
        "accounts/claude-a/projects/p/s-rec.jsonl",
        &[msg("s-rec", "2026-11-18T10:00:00Z", &cwd, "m-rec-1")],
        "2026-11-18T10:00:01Z",
    );
    // First pass: cold cache populates both old and recent files.
    let first = bed.pass(&mut f, "2026-11-18");
    assert_eq!(first["files"]["read"], 2);
    assert_eq!(first["files"]["cached"], 0);
    assert_eq!(first["files"]["unreadable_lines"], 0);
    assert!(cache.is_file(), "cache file written");
    let mode = std::fs::metadata(&cache).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "cache file is 0600");
    let before = f.run_of("session", "s-rec");

    // Overwrite recent file with same-length invalid JSON and restore its exact mtime:
    // proves the second pass skips opening/parsing when (mtime, size) is unchanged.
    let orig_bytes = std::fs::read(&rec_path).unwrap();
    let orig_mtime = std::fs::metadata(&rec_path).unwrap().modified().unwrap();
    let garbage = vec![b'X'; orig_bytes.len()];
    std::fs::write(&rec_path, &garbage).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&rec_path)
        .unwrap()
        .set_modified(orig_mtime)
        .unwrap();

    let second = bed.pass(&mut f, "2026-11-18");
    assert_eq!(second["files"]["read"], 2);
    assert_eq!(second["files"]["cached"], 2);
    assert_eq!(second["files"]["unreadable_lines"], 0);
    assert_eq!(f.run_of("session", "s-rec"), before);

    // Restoring valid JSON + appending a new message changes size and mtime -> cache miss for recent, hit for old.
    let mut grown = String::from_utf8(orig_bytes).unwrap();
    grown += &format!(
        "{}\n",
        msg("s-rec", "2026-11-19T10:00:00Z", &cwd, "m-rec-2")
    );
    std::fs::write(&rec_path, grown).unwrap();
    touch(&rec_path, "2026-11-19T10:00:01Z");
    let third = bed.pass(&mut f, "2026-11-18");
    assert_eq!(third["files"]["read"], 2);
    assert_eq!(third["files"]["cached"], 1, "old file stays cached");
    assert_eq!(third["runs"]["extended"], 1);
    assert_eq!(
        days(&f.run_of("session", "s-rec")),
        [("2026-11-18".to_owned(), 1), ("2026-11-19".to_owned(), 1)]
    );

    // Corrupt cache recovers cleanly without failing the pass.
    std::fs::write(&cache, "{not valid json").unwrap();
    let fourth = bed.pass(&mut f, "2026-11-18");
    assert_eq!(fourth["files"]["read"], 2);
    assert_eq!(fourth["files"]["cached"], 0);
    assert!(old_path.is_file());
    // Cache was rebuilt cleanly so the next pass hits again.
    let fifth = bed.pass(&mut f, "2026-11-18");
    assert_eq!(fifth["files"]["cached"], 2);
}

// The function `cost`: runs of every role, two merged units, a batch run and an intent.
// spec: specs/ap/measure.md#R3
#[test]
fn r3_an_agy_session_of_a_request_is_read_unless_its_topic_bars_it() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    agy_policy(&bed, &mut f);
    let request = |session: &str, runtime: &str, topic: &str| json!({"session": session, "runtime": runtime, "topic": topic});
    f.put(
        "request",
        "q1",
        request("conv-asked", "agy", "reduce the schedule"),
    );
    f.put("request", "q2", request("conv-none", "claude", "meter"));
    // The topic `work` alone does not say that the session is engineering work.
    f.put("request", "q3", request("conv-unnamed", "agy", "work"));
    let barred = ["Edu memory", "academy-ops", "lesson day", "smartphone"];
    for (n, topic) in barred.iter().enumerate() {
        let session = format!("conv-barred-{n}");
        f.put(
            "request",
            &format!("b{n}"),
            request(&session, "agy", "meter"),
        );
        // One request of the session with such a topic bars it, whatever the others say.
        f.put(
            "request",
            &format!("c{n}"),
            request(&session, "claude", topic),
        );
        // Opening it would count an unreadable transcript.
        let path = bed.dir.at(&agy_transcript("a", &session));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not json\n").unwrap();
    }
    let neon = "gemini-4-neon-high";
    for conversation in ["conv-asked", "conv-sub", "conv-none", "conv-unnamed"] {
        let mut lines = vec![agy_line("2026-11-18T10:00:00Z", neon, [5, 5, 5])];
        if conversation == "conv-asked" {
            lines.push(agy_subagent_response("2026-11-18T10:00:01Z", "conv-sub"));
        }
        bed.file(
            &agy_transcript("a", conversation),
            &lines,
            "2026-11-18T10:00:02Z",
        );
    }
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["files"]["agy_read"], 2, "{line}");
    assert_eq!(line["files"]["agy_unreadable"], 0, "{line}");
    assert_eq!(line["files"]["skipped_academy"], 4, "{line}");
    assert_eq!(f.runs().len(), 2, "{:?}", f.runs());
    let asked = f.run_of("session", "conv-asked");
    assert_eq!(asked["role"], "lead");
    assert!(asked.get("intent").is_none(), "{asked}");
    assert_eq!(f.run_of("session", "conv-sub")["role"], "subagent");
}

// spec: specs/ap/measure.md#R10
#[test]
fn r10_cost_per_landed_pull_request() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);
    let mut lead = f.objects[&("run".to_owned(), "r-lead".to_owned())].clone();
    lead["input_tokens"] = json!(100);
    lead["cache_read_tokens"] = json!(1900);
    f.put("run", "r-lead", lead);
    for (key, outcome, unit, at) in [
        ("m1", "landed", Some("u1"), "2026-11-16T10:00:00Z"),
        ("m2", "landed", None, "2026-11-16T11:00:00Z"),
        ("m3", "failed", None, "2026-11-16T12:00:00Z"),
        ("m4", "landed", None, "2026-11-17T00:00:00Z"),
    ] {
        let mut m = json!({"outcome": outcome, "closed_at": at});
        if let Some(u) = unit {
            m["unit"] = oid("unit", u);
        }
        f.put("merge", key, m);
    }
    // `until` is exclusive: the day 17 is out, and half of the Lead's messages are in.
    let v = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-17"}),
    );
    assert_eq!(v["landed"], 2, "{v}");
    assert_eq!(v["total_usd"], 7.0);
    assert_eq!(v["usd_a_landed_pr"], 3.5);
    assert_eq!(v["lead_context_tokens_a_landed_pr"], 500.0);
    let of = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-18", "intent": "gadget"}),
    );
    assert_eq!(of["landed"], 1, "the merge of the intent's unit: {of}");
}

// spec: specs/ap/measure.md#R10
#[test]
fn r10_a_long_run_without_tokens_is_unmeasured() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    for (key, ended, duration) in [
        ("long", "2026-11-16T10:00:05Z", Some(11)),
        ("long-by-times", "2026-11-16T10:00:11Z", None),
        ("short", "2026-11-16T10:00:10Z", Some(10)),
    ] {
        let mut r = json!({"role": "reviewer", "runtime": "codex", "model": OPUS, "status": "closed",
            "started_at": "2026-11-16T10:00:00Z", "ended_at": ended, "measured_at": "2026-11-16T11:00:00Z",
            "input_tokens": 0, "output_tokens": 0, "days": []});
        if let Some(d) = duration {
            r["duration_seconds"] = json!(d);
        }
        f.put("run", key, r);
    }
    let v = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-17"}),
    );
    assert_eq!(v["unmeasured"], 2, "{v}");
}

// spec: specs/ap/review.md#R23
#[test]
fn cost_excludes_author_session_marker_from_unmeasured() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put(
        "run",
        "author-marker",
        json!({
            "role": "lead",
            "runtime": "claude",
            "model": "opus",
            "effort": "high",
            "session": "lead-install-2",
            "status": "closed",
            "state": "ok",
            "trace_id": "branch:owner/repo#feat/lead-wrote",
            "started_at": "2026-11-16T10:00:00Z",
            "ended_at": "2026-11-16T10:00:01Z",
            "days": [],
        }),
    );
    let v = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-17"}),
    );
    assert_eq!(v["unmeasured"], 0, "{v}");
}

fn cost_store(bed: &Bed) -> Fake {
    let mut f = Fake::new(&bed.dir);
    let d = |day: &str, micros: i64, refusals: u64| {
        json!({"day": day, "messages": 2, "usd_micros": micros, "refusals": refusals, "file_reads": 0,
            "file_writes": 0, "store_reads": 0, "store_writes": 0})
    };
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    f.put(
        "unit",
        "u1",
        json!({"state": "merged", "intent": oid("intent", "gadget"), "class": "plain"}),
    );
    f.put("unit", "u2", json!({"state": "merged", "class": "plain"}));
    let run = |role: &str,
               unit: Option<&str>,
               intent: Option<&str>,
               days: Value,
               measured: bool| {
        let mut r = json!({"role": role, "runtime": "claude", "model": OPUS, "status": "closed", "started_at": "2026-11-16T10:00:00Z", "ended_at": "2026-11-16T10:00:05Z", "days": days});
        if let Some(u) = unit {
            r["unit"] = oid("unit", u);
        }
        if let Some(i) = intent {
            r["intent"] = oid("intent", i);
        }
        if measured {
            r["measured_at"] = json!("2026-11-20T00:00:00Z");
        }
        r
    };
    f.put(
        "run",
        "r-impl",
        run(
            "implementer",
            Some("u1"),
            None,
            json!([d("2026-11-16", 3_000_000, 0), d("2026-11-25", 9_000_000, 0)]),
            true,
        ),
    );
    f.put(
        "run",
        "r-ver",
        run(
            "verifier",
            Some("u2"),
            None,
            json!([d("2026-11-17", 1_000_000, 1)]),
            true,
        ),
    );
    f.put(
        "run",
        "r-lead",
        run(
            "lead",
            None,
            Some("gadget"),
            json!([d("2026-11-16", 4_000_004, 2), d("2026-11-17", 1_000_000, 1)]),
            true,
        ),
    );
    f.put(
        "run",
        "r-writer",
        run(
            "writer",
            None,
            None,
            json!([d("2026-11-17", 1_000_000, 0)]),
            true,
        ),
    );
    f.put(
        "run",
        "r-cold",
        run("implementer", None, None, json!([]), false),
    );
    f.put("run", "r-batch", json!({"role": "batch", "runtime": "api", "model": OPUS, "status": "closed", "started_at": "2026-11-17T01:00:00Z", "ended_at": "2026-11-17T01:05:00Z", "settled_usd_micros": 1_500_000, "reserved_usd_micros": 4_000_000}));
    f.put("run", "r-batch-open", json!({"role": "batch", "runtime": "api", "model": OPUS, "status": "running", "started_at": "2026-11-17T02:00:00Z", "reserved_usd_micros": 250_000}));
    for (unit, at) in [
        ("u1", "2026-11-17T10:00:00Z"),
        ("u2", "2026-11-30T10:00:00Z"),
    ] {
        f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-15T10:00:00Z", "parameters": {"unit": oid("unit", unit)}}));
        f.log.push(json!({"action_type": "merge_unit", "submitted_at": at, "parameters": {"unit": oid("unit", unit)}}));
    }
    f
}
fn cost(f: &mut Fake, p: Value) -> Value {
    measure::answer(f, "cost", "/scratch/store.sqlite", &p).unwrap()
}

// spec: specs/ap/measure.md#R9
#[test]
fn r9_the_parameters_are_refused_by_member() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);
    let cases = [
        (json!({"until": "2026-11-20"}), "invalid_input", "since"),
        (
            json!({"since": "2026-11-20", "until": "2026-11-19"}),
            "invalid_input",
            "until",
        ),
        (
            json!({"since": "2026-08-01", "until": "2026-11-02"}),
            "invalid_input",
            "until",
        ),
        (
            json!({"since": "2026-11-1", "until": "2026-11-20"}),
            "invalid_input",
            "since",
        ),
        (
            json!({"since": "2026-11-01", "until": "2026-11-20", "by": "model"}),
            "invalid_input",
            "by",
        ),
        (
            json!({"since": "2026-11-01", "until": "2026-11-20", "extra": 1}),
            "invalid_input",
            "extra",
        ),
        (
            json!({"since": "2026-11-01", "until": "2026-11-20", "intent": 3}),
            "invalid_input",
            "intent",
        ),
        (
            json!({"since": "2026-11-01", "until": "2026-11-20", "intent": "absent"}),
            "unknown_intent",
            "intent",
        ),
        (json!([1]), "invalid_input", "stdin"),
    ];
    for (p, code, field) in cases {
        let e = measure::answer(&mut f, "cost", "/scratch/store.sqlite", &p).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), (code, field), "{p}");
        assert_eq!(measure::exit_of(&e), 2);
    }
    assert!(f.applies().is_empty());
    // 92 days are a window; the refusals above came before any search.
    assert!(
        measure::answer(
            &mut f,
            "cost",
            "/scratch/store.sqlite",
            &json!({"since": "2026-08-20", "until": "2026-11-19"})
        )
        .is_ok()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_ap"))
        .env("ONT_FN_NAME", "cost")
        .env("ONT_FN_STORE", bed.dir.path("no-store.sqlite"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut c| {
            use std::io::Write;
            c.stdin
                .take()
                .unwrap()
                .write_all(br#"{"since":"2026-11-02","until":"2026-11-01"}"#)?;
            c.wait_with_output()
        })
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (e["error"]["code"].as_str(), e["error"]["field"].as_str()),
        (Some("invalid_input"), Some("until"))
    );
}

// spec: specs/ap/measure.md#R10
#[test]
fn r10_cost_by_role_per_merged_unit_and_the_leads_share() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);
    let v = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22"}),
    );
    assert_eq!(v["by"], "role");
    let groups: Vec<(Value, Value, Value)> = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["key"].clone(), g["usd"].clone(), g["runs"].clone()))
        .collect();
    assert_eq!(
        groups,
        [
            (json!("implementer"), json!(3.0), json!(1)),
            (json!("lead"), json!(5.0), json!(1)),
            (json!("verifier"), json!(1.0), json!(1)),
            (json!("writer"), json!(1.0), json!(1)),
        ]
    );
    assert_eq!(v["total_usd"], 10.0);
    assert_eq!(v["merged"], 1, "u2 merged after the window");
    assert_eq!(v["usd_a_pr"], 10.0);
    assert_eq!(v["usd_stages_a_pr"], 4.0);
    assert_eq!(v["usd_lead_a_pr"], 5.0);
    assert_eq!(v["usd_writer_a_pr"], 1.0);
    assert_eq!(v["usd_subagent_a_pr"], 0.0);
    assert_eq!(v["lead_share"], 50.0);
    assert_eq!(v["lead_refusals_a_pr"], 3.0);
    assert_eq!(v["api"], json!({"settled_usd": 1.5, "reserved_usd": 0.25}));
    // r-cold and the two batch runs: a run of the credit is never measured by a pass.
    assert_eq!(v["unmeasured"], 3);
    assert_eq!(f.applies().len(), 0, "a function applies nothing");
    let none = cost(
        &mut f,
        json!({"since": "2026-11-01", "until": "2026-11-02"}),
    );
    assert_eq!(
        (
            none["merged"].as_u64(),
            &none["usd_a_pr"],
            &none["lead_share"]
        ),
        (Some(0), &Value::Null, &Value::Null)
    );
}

// spec: specs/ap/measure.md#R10
#[test]
fn r10_cost_separates_subagent_from_lead_share_and_stages() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);
    f.put(
        "run",
        "r-subagent",
        json!({"role": "subagent", "runtime": "agy", "model": "gemini-helium-high",
            "status": "closed", "state": "session", "session": "sub-1",
            "started_at": "2026-11-18T10:00:00Z", "ended_at": "2026-11-18T10:05:00Z", "measured_at": "2026-11-18T11:00:00Z",
            "days": [{"day": "2026-11-18", "messages": 2, "usd_micros": 2_000_000}]}),
    );
    let v = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22"}),
    );
    assert_eq!(v["total_usd"], 12.0);
    assert_eq!(v["usd_a_pr"], 12.0);
    assert_eq!(v["usd_stages_a_pr"], 4.0);
    assert_eq!(v["usd_lead_a_pr"], 5.0);
    assert_eq!(v["usd_subagent_a_pr"], 2.0);
    // subagent spend is excluded from the lead_share denominator (5 / (12 - 2) = 50.0%).
    assert_eq!(v["lead_share"], 50.0);
    let sub_group = v["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["key"] == "subagent")
        .unwrap();
    assert_eq!(sub_group["usd"], 2.0);
    assert_eq!(sub_group["runs"], 1);
}

// spec: specs/ap/measure.md#R10
#[test]
fn r10_cost_by_intent_unit_and_day_and_of_one_intent() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);
    let window = |by: &str| json!({"since": "2026-11-16", "until": "2026-11-22", "by": by});
    let keys = |v: &Value| -> Vec<(Value, Value)> {
        v["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (g["key"].clone(), g["usd"].clone()))
            .collect()
    };
    let by_intent = cost(&mut f, window("intent"));
    assert_eq!(
        keys(&by_intent),
        [(json!("gadget"), json!(8.0)), (Value::Null, json!(2.0))],
        "u1's run counts in its unit's intent"
    );
    let by_unit = cost(&mut f, window("unit"));
    assert_eq!(
        keys(&by_unit),
        [
            (json!("u1"), json!(3.0)),
            (json!("u2"), json!(1.0)),
            (Value::Null, json!(6.0))
        ]
    );
    let by_day = cost(&mut f, window("day"));
    assert_eq!(
        keys(&by_day),
        [
            (json!("2026-11-16"), json!(7.0)),
            (json!("2026-11-17"), json!(3.0))
        ]
    );
    assert_eq!(by_day["groups"][1]["runs"], 3);
    let one = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"}),
    );
    assert_eq!(
        keys(&one),
        [
            (json!("implementer"), json!(3.0)),
            (json!("lead"), json!(5.0))
        ]
    );
    assert_eq!(
        (
            one["intent"].as_str(),
            one["merged"].as_u64(),
            one["unmeasured"].as_u64()
        ),
        (Some("gadget"), Some(1), Some(0))
    );
}

// spec: specs/ap/measure.md#R10
#[test]
fn cost_counts_a_token_run_without_spend_as_unmeasured() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let spend = |day: &str, micros: i64| {
        json!({"day": day, "messages": 1, "usd_micros": micros, "refusals": 0, "file_reads": 0,
            "file_writes": 0, "store_reads": 0, "store_writes": 0})
    };
    let run = |started: &str, tokens: u64, days: Value, measured: bool| {
        let mut r = json!({"role": "verifier", "runtime": "claude", "model": "opus", "status": "closed",
            "started_at": started, "ended_at": started, "input_tokens": tokens, "days": days});
        if measured {
            r["measured_at"] = json!("2026-12-12T00:00:00Z");
        }
        r
    };
    let inside = "2026-12-11T10:00:00Z";
    // Priced: a token run with spend in the window keeps it and is not counted.
    f.put(
        "run",
        "priced",
        run(inside, 5, json!([spend("2026-12-11", 2_000_000)]), true),
    );
    // Measured, tokens, days without spend (a model without a price row): counted.
    f.put(
        "run",
        "zero-spend",
        run(inside, 5, json!([spend("2026-12-11", 0)]), true),
    );
    // Measured, tokens, no days at all: counted.
    f.put("run", "no-days", run(inside, 5, json!([]), true));
    // The edge: spend booked on the end day after the window (the direct `.run.json` path): counted in this window.
    f.put(
        "run",
        "end-day-after",
        run(
            "2026-12-11T23:59:00Z",
            5,
            json!([spend("2026-12-12", 3_000_000)]),
            true,
        ),
    );
    // No `measured_at` and no tokens: counted once by the first rule.
    f.put("run", "cold", run(inside, 0, json!([]), false));
    // No `measured_at`, tokens and no spend: the union counts it once.
    f.put("run", "cold-tokens", run(inside, 5, json!([]), false));
    // Measured without tokens or spend: not counted.
    f.put("run", "no-tokens", run(inside, 0, json!([]), true));
    // Started outside the window: not counted.
    f.put(
        "run",
        "other-day",
        run("2026-12-10T10:00:00Z", 5, json!([]), true),
    );
    let v = cost(
        &mut f,
        json!({"since": "2026-12-11", "until": "2026-12-12"}),
    );
    assert_eq!(
        v["unmeasured"], 5,
        "zero-spend, no-days, end-day-after, cold and cold-tokens (once): {v}"
    );
    assert_eq!(v["total_usd"], 2.0, "a run already priced keeps its spend");
}

// spec: specs/ap/measure.md#R2
// spec: specs/ap/measure.md#R10
#[test]
fn a_short_model_name_is_priced_by_its_alias_row() {
    // Every row of an alias equals the row of its id (the `+long` rows too): 21 rows in all.
    let table: Vec<(String, String, String)> = include_str!("../../../evals/prices.tsv")
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c[0].to_owned(), c[1].to_owned(), c[2].to_owned())
        })
        .collect();
    let mut aliased = 0;
    for (alias, id) in [
        ("opus", "claude-opus-5-5"),
        ("sonnet", "claude-sonnet-5-5"),
        ("haiku", "claude-haiku-5-5"),
    ] {
        let rows = |name: &str| -> Vec<(String, String)> {
            table
                .iter()
                .filter(|(m, _, _)| m == name || *m == format!("{name}+long"))
                .map(|(m, k, v)| (m.replacen(name, "", 1), format!("{k}={v}")))
                .collect()
        };
        assert!(!rows(id).is_empty());
        assert_eq!(rows(alias), rows(id), "{alias} equals {id}");
        aliased += rows(alias).len();
    }
    assert_eq!(aliased, 21);

    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let e = bed.dir.path("platforms/lifecycle-platform");
    // The transcript path: 1M input tokens of `opus` is 1M * 4 USD, of `sonnet` 1M * 2 USD, and a `haiku` prompt past
    // 100k tokens takes the `+long` rate: 200k * 0.5 USD.
    for (sid, model, input) in [
        ("s-opus", "opus", 1_000_000),
        ("s-sonnet", "sonnet", 1_000_000),
        ("s-haiku", "haiku", 200_000),
        ("s-none", "mystery", 1_000_000),
    ] {
        bed.file(
            &format!("accounts/claude-a/projects/p/{sid}.jsonl"),
            &[assistant(
                sid,
                "2026-11-18T10:00:00Z",
                &e,
                &format!("m-{sid}"),
                model,
                input,
                json!([]),
            )],
            "2026-11-18T10:00:01Z",
        );
    }
    // The direct path: a stage record without a transcript.
    let direct = |rel: &str, model: &str, session: &str, input: u64| {
        let path = bed.dir.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            json!({"role": "implementer", "runtime": "claude", "model": model, "account": "/root/.claude-a",
                "session": session, "cwd": bed.dir.path("elsewhere"), "start": "2026-11-18T12:00:00Z",
                "end": "2026-11-18T12:10:00Z", "state": "ok", "turns": 1,
                "tokens": {"input": input, "output": 0, "cache_read": 0, "cache_creation": 0}})
            .to_string(),
        )
        .unwrap();
    };
    direct(
        "units/u1/1.implementer.md.run.json",
        "sonnet",
        "d-sonnet",
        1_000_000,
    );
    direct(
        "units/u2/1.implementer.md.run.json",
        "haiku",
        "d-haiku",
        200_000,
    );
    bed.pass(&mut f, "2026-11-18");
    let priced =
        |session: &str| day(&f.run_of("session", session), "2026-11-18")["usd_micros"].clone();
    assert_eq!(priced("s-opus"), 4_000_000);
    assert_eq!(priced("s-sonnet"), 2_000_000);
    assert_eq!(priced("s-haiku"), 100_000);
    assert_eq!(priced("s-none"), 0, "a model without a row still prices 0");
    assert_eq!(priced("d-sonnet"), 2_000_000);
    assert_eq!(priced("d-haiku"), 100_000);
}

// spec: specs/ap/measure.md#R10
#[test]
fn r10_cost_of_an_intent_counts_the_run_of_its_lead_session() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);
    // One Lead session leads two intents; its run was recorded under `gadget` only.
    let mut lead = f.objects[&("run".to_owned(), "r-lead".to_owned())].clone();
    lead["session"] = json!("s-lead");
    f.put("run", "r-lead", lead);
    let mut stage = f.objects[&("run".to_owned(), "r-impl".to_owned())].clone();
    stage["session"] = json!("s-lead");
    f.put("run", "r-impl", stage);
    f.put(
        "intent",
        "other",
        json!({"status": "confirmed", "lead_session": "s-lead"}),
    );
    let mut gadget = f.objects[&("intent".to_owned(), "gadget".to_owned())].clone();
    gadget["lead_session"] = json!("s-lead");
    f.put("intent", "gadget", gadget);
    let keys = |v: &Value| -> Vec<(Value, Value, Value)> {
        v["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (g["key"].clone(), g["usd"].clone(), g["runs"].clone()))
            .collect()
    };
    let window = |intent: &str, by: &str| json!({"since": "2026-11-16", "until": "2026-11-22", "intent": intent, "by": by});
    let other = cost(&mut f, window("other", "role"));
    assert_eq!(
        keys(&other),
        [(json!("lead"), json!(5.0), json!(1))],
        "the Lead's run counts; a run with a unit of that session does not"
    );
    assert_eq!(other["lead_share"], 100.0);
    assert_eq!(
        keys(&cost(&mut f, window("other", "intent"))),
        [(json!("other"), json!(5.0), json!(1))],
        "grouped under the given intent"
    );
    assert_eq!(
        keys(&cost(&mut f, window("gadget", "role"))),
        [
            (json!("implementer"), json!(3.0), json!(1)),
            (json!("lead"), json!(5.0), json!(1))
        ],
        "a run of its intent and of its lead session counts once"
    );
    let all = json!({"since": "2026-11-16", "until": "2026-11-22", "by": "intent"});
    assert_eq!(
        keys(&cost(&mut f, all)),
        [
            (json!("gadget"), json!(8.0), json!(2)),
            (Value::Null, json!(2.0), json!(2))
        ],
        "without intent the grouping is as before"
    );
}

// spec: specs/ap/measure.md#R10
#[test]
fn r10_cost_by_runtime_and_account() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let day_entry = |day: &str, messages: u64, micros: i64| {
        json!({"day": day, "messages": messages, "usd_micros": micros, "refusals": 0,
            "file_reads": 0, "file_writes": 0, "store_reads": 0, "store_writes": 0})
    };
    f.put(
        "run",
        "r-c1",
        json!({
            "role": "implementer",
            "runtime": "claude",
            "account": ".claude-a",
            "model": OPUS,
            "status": "closed",
            "started_at": "2026-11-16T10:00:00Z",
            "ended_at": "2026-11-25T10:00:00Z",
            "measured_at": "2026-11-20T00:00:00Z",
            "days": [
                day_entry("2026-11-16", 2, 2_500_000),
                day_entry("2026-11-17", 3, 1_500_000),
                day_entry("2026-11-25", 5, 9_000_000)
            ]
        }),
    );
    f.put(
        "run",
        "r-c2",
        json!({
            "role": "lead",
            "runtime": "claude",
            "account": ".claude-a",
            "model": OPUS,
            "status": "closed",
            "started_at": "2026-11-17T10:00:00Z",
            "ended_at": "2026-11-17T10:05:00Z",
            "measured_at": "2026-11-20T00:00:00Z",
            "days": [day_entry("2026-11-17", 1, 1_000_000)]
        }),
    );
    f.put(
        "run",
        "r-agy-1",
        json!({
            "role": "implementer",
            "runtime": "agy",
            "account": ".agy-b",
            "model": OPUS,
            "status": "closed",
            "started_at": "2026-11-18T10:00:00Z",
            "ended_at": "2026-11-18T10:05:00Z",
            "measured_at": "2026-11-20T00:00:00Z",
            "days": [day_entry("2026-11-18", 4, 2_250_000)]
        }),
    );
    f.put(
        "run",
        "r-agy-no-acct",
        json!({
            "role": "verifier",
            "runtime": "agy",
            "model": OPUS,
            "status": "closed",
            "started_at": "2026-11-19T10:00:00Z",
            "ended_at": "2026-11-19T10:05:00Z",
            "measured_at": "2026-11-20T00:00:00Z",
            "days": [day_entry("2026-11-19", 2, 750_000)]
        }),
    );
    f.put(
        "run",
        "r-non-str",
        json!({
            "role": "reviewer",
            "account": 42,
            "model": OPUS,
            "status": "closed",
            "started_at": "2026-11-19T11:00:00Z",
            "ended_at": "2026-11-19T11:05:00Z",
            "measured_at": "2026-11-20T00:00:00Z",
            "days": [day_entry("2026-11-19", 1, 500_000)]
        }),
    );
    let rows = |v: &Value| -> Vec<(Value, Value, Value, Value)> {
        v["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| {
                (
                    g["key"].clone(),
                    g["usd"].clone(),
                    g["messages"].clone(),
                    g["runs"].clone(),
                )
            })
            .collect()
    };
    let by_runtime = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22", "by": "runtime"}),
    );
    assert_eq!(by_runtime["by"], "runtime");
    assert_eq!(by_runtime["total_usd"], 8.5);
    assert_eq!(
        rows(&by_runtime),
        [
            (json!("agy"), json!(3.0), json!(6), json!(2)),
            (json!("claude"), json!(5.0), json!(6), json!(2)),
            (Value::Null, json!(0.5), json!(1), json!(1)),
        ]
    );
    let by_account = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22", "by": "account"}),
    );
    assert_eq!(by_account["by"], "account");
    assert_eq!(by_account["total_usd"], 8.5);
    assert_eq!(
        rows(&by_account),
        [
            (json!(".agy-b"), json!(2.25), json!(4), json!(1)),
            (json!(".claude-a"), json!(5.0), json!(6), json!(2)),
            (Value::Null, json!(1.25), json!(3), json!(2)),
        ]
    );
    let err = measure::answer(
        &mut f,
        "cost",
        "/scratch/store.sqlite",
        &json!({"since": "2026-11-16", "until": "2026-11-22", "by": "host"}),
    )
    .unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("invalid_input", "by"));
}

// The functions `flow` and `share` and the pass `kpis`: one store of an intent with merged units, their reviews, runs
// of every role with counts, and the KPIs of the table.
fn d(day: &str, usd: i64, refusals: u64, [fr, sr, fw, sw]: [u64; 4]) -> Value {
    json!({"day": day, "messages": 1, "usd_micros": usd, "refusals": refusals, "file_reads": fr,
        "store_reads": sr, "file_writes": fw, "store_writes": sw})
}
fn flow_store(f: &mut Fake) {
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    f.put("intent", "old", json!({"status": "met"}));
    f.put("intent", "other-intent", json!({"status": "confirmed"}));
    let unit = |intent: &str| json!({"state": "merged", "intent": oid("intent", intent), "class": "plain"});
    for (u, intent) in [
        ("u1", "gadget"),
        ("u2", "gadget"),
        ("u3", "gadget"),
        ("u4", "gadget"),
        ("u5", "other-intent"),
    ] {
        f.put("unit", u, unit(intent));
    }
    // (unit, start, merge, causes of its stops)
    for (u, start, merge, stops) in [
        (
            "u1",
            "2026-11-17T08:00:00Z",
            "2026-11-17T10:00:00Z",
            &[][..],
        ),
        (
            "u2",
            "2026-11-18T11:00:00Z",
            "2026-11-18T12:00:00Z",
            &["ci_failed", "page_cannot_hold"][..],
        ),
        (
            "u3",
            "2026-11-19T10:00:00Z",
            "2026-11-19T10:30:00Z",
            &["ci_failed"][..],
        ),
        (
            "u4",
            "2026-11-29T10:00:00Z",
            "2026-11-30T10:00:00Z",
            &["outside"][..],
        ),
        (
            "u5",
            "2026-11-17T08:00:00Z",
            "2026-11-17T09:00:00Z",
            &["elsewhere"][..],
        ),
    ] {
        f.log.push(json!({"action_type": "start_unit", "submitted_at": start, "parameters": {"unit": oid("unit", u)}}));
        f.log.push(json!({"action_type": "merge_unit", "submitted_at": merge, "parameters": {"unit": oid("unit", u)}}));
        for c in stops {
            f.log.push(json!({"action_type": "stop_unit", "submitted_at": start, "parameters": {"unit": oid("unit", u), "cause": c}}));
        }
    }
    // (key, unit, kind, status, verdict, closed_at)
    for (k, u, kind, status, verdict, at) in [
        (
            "p1a",
            "u1",
            "page",
            "closed",
            "repair",
            "2026-11-16T10:00:00Z",
        ),
        (
            "p1b",
            "u1",
            "page",
            "closed",
            "accept",
            "2026-11-16T12:00:00Z",
        ),
        (
            "p1c",
            "u1",
            "page",
            "closed",
            "accept",
            "2026-11-16T13:00:00Z",
        ),
        (
            "k1",
            "u1",
            "packet",
            "closed",
            "accept",
            "2026-11-17T09:00:00Z",
        ),
        (
            "p2a",
            "u2",
            "page",
            "closed",
            "accept",
            "2026-11-17T10:00:00Z",
        ),
        (
            "p2b",
            "u2",
            "page",
            "revoked",
            "accept",
            "2026-11-17T11:00:00Z",
        ),
        (
            "k2a",
            "u2",
            "packet",
            "closed",
            "repair",
            "2026-11-18T09:00:00Z",
        ),
        (
            "k2b",
            "u2",
            "packet",
            "closed",
            "accept",
            "2026-11-18T10:00:00Z",
        ),
        (
            "p3a",
            "u3",
            "page",
            "closed",
            "accept",
            "2026-11-18T10:00:00Z",
        ),
        (
            "p3b",
            "u3",
            "page",
            "closed",
            "accept",
            "2026-11-18T11:00:00Z",
        ),
        (
            "p4",
            "u4",
            "page",
            "closed",
            "accept",
            "2026-11-29T11:00:00Z",
        ),
        (
            "p5",
            "u5",
            "page",
            "closed",
            "repair",
            "2026-11-17T08:30:00Z",
        ),
    ] {
        f.put("review", k, json!({"unit": oid("unit", u), "kind": kind, "status": status, "verdict": verdict, "closed_at": at}));
    }
    // The runs: the Lead (a day before the window, a day in it), the stages of u1 and u2, a page writer, a session of
    // no intent, a verifier with no step, and a run of the API credit with a day (no group counts it).
    let run = |role: &str, days: Value| json!({"role": role, "runtime": "claude", "model": OPUS, "status": "closed", "started_at": "2026-11-15T10:00:00Z", "ended_at": "2026-11-18T10:05:00Z", "measured_at": "2026-11-20T00:00:00Z", "days": days});
    let with = |mut r: Value, k: &str, v: Value| {
        r[k] = v;
        r
    };
    f.put(
        "run",
        "r-lead",
        with(
            run(
                "lead",
                json!([
                    d("2026-11-15", 9_000_000, 9, [100, 100, 100, 100]),
                    d("2026-11-17", 4_000_000, 2, [6, 2, 3, 1])
                ]),
            ),
            "intent",
            oid("intent", "gadget"),
        ),
    );
    f.put(
        "run",
        "r-writer",
        with(
            run(
                "writer",
                json!([d("2026-11-17", 1_000_000, 0, [0, 4, 0, 5])]),
            ),
            "intent",
            oid("intent", "gadget"),
        ),
    );
    f.put(
        "run",
        "r-impl",
        with(
            run(
                "implementer",
                json!([d("2026-11-17", 3_000_000, 0, [5, 0, 7, 0])]),
            ),
            "unit",
            oid("unit", "u1"),
        ),
    );
    f.put(
        "run",
        "r-ver",
        with(
            run(
                "verifier",
                json!([d("2026-11-18", 1_000_000, 0, [0, 0, 0, 0])]),
            ),
            "unit",
            oid("unit", "u2"),
        ),
    );
    f.put(
        "run",
        "r-inter",
        run(
            "interactive",
            json!([d("2026-11-18", 500_000, 0, [10, 10, 0, 0])]),
        ),
    );
    f.put("run", "r-batch", json!({"role": "batch", "runtime": "api", "model": OPUS, "status": "closed", "started_at": "2026-11-17T01:00:00Z", "ended_at": "2026-11-17T01:05:00Z", "settled_usd_micros": 1_500_000, "reserved_usd_micros": 4_000_000, "days": [d("2026-11-17", 0, 0, [1, 1, 1, 1])]}));
}
fn flow(f: &mut Fake, p: Value) -> Value {
    measure::answer(f, "flow", "/scratch/store.sqlite", &p).unwrap()
}
fn share(f: &mut Fake, p: Value) -> Value {
    measure::answer(f, "share", "/scratch/store.sqlite", &p).unwrap()
}
fn window(intent: &str) -> Value {
    json!({"intent": intent, "since": "2026-11-16", "until": "2026-11-22"})
}

// spec: specs/ap/measure.md#R11
#[test]
fn r11_flow_answers_the_merged_units_of_the_window() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    flow_store(&mut f);
    let a = flow(&mut f, window("gadget"));
    // u1, u2 and u3 merged in the window; u4 merged after it and u5 belongs to another intent.
    assert_eq!(
        a,
        json!({"intent": "gadget", "since": "2026-11-16", "until": "2026-11-22", "merged": 3,
            "merged_a_day": 0.43, "median_minutes": 60, "packet_first_accept": 0.5, "units_stopped": 2,
            "stops": {"ci_failed": 2, "page_cannot_hold": 1},
            // u1 three looks, u2 one (its revoked look is none), u3 two accepts
            "page_looks": 2.0, "looks_after_accept": 0.67, "first_accept": 0.667, "log_cut": false,
            "late_lead_rejected_rounds": 0, "verifier_accepted_rounds": 2, "late_lead_reject_rate": 0.0,
            "recall": null, "tp": null, "fn": null, "fp": null, "recurring_defect_classes": []})
    );
    // A window that holds no merged unit.
    let none = flow(
        &mut f,
        json!({"intent": "gadget", "since": "2026-12-01", "until": "2026-12-07"}),
    );
    assert_eq!(none["merged"], 0);
    assert_eq!(none["merged_a_day"], 0.0);
    assert_eq!(none["stops"], json!({}));
    assert_eq!(none["units_stopped"], 0);
    assert_eq!(none["late_lead_rejected_rounds"], 0);
    assert_eq!(none["verifier_accepted_rounds"], 0);
    assert_eq!(none["recurring_defect_classes"], json!([]));
    for m in [
        "median_minutes",
        "packet_first_accept",
        "page_looks",
        "looks_after_accept",
        "first_accept",
        "late_lead_reject_rate",
        "recall",
        "tp",
        "fn",
        "fp",
    ] {
        assert!(none[m].is_null(), "{m}");
    }
    // One day is a window of its own: u1's day alone.
    let day = flow(
        &mut f,
        json!({"intent": "gadget", "since": "2026-11-17", "until": "2026-11-17"}),
    );
    assert_eq!(
        (
            day["merged"].as_u64(),
            day["merged_a_day"].as_f64(),
            day["median_minutes"].as_u64()
        ),
        (Some(1), Some(1.0), Some(120))
    );
    assert_eq!(
        (
            day["page_looks"].as_f64(),
            day["looks_after_accept"].as_f64(),
            day["first_accept"].as_f64()
        ),
        (Some(3.0), Some(1.0), Some(0.0))
    );
}

// spec: specs/ap/measure.md#R11
#[test]
fn r11_flow_counts_unitless_landed_merges_and_nulls_unknown_unit_metrics() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put("intent", "lc-one-work-form", json!({"status": "confirmed"}));
    f.put("intent", "other", json!({"status": "confirmed"}));
    // Three landed merges for the intent with no unit in [2026-12-24, 2026-12-26] (inclusive).
    for (k, at) in [
        ("m1", "2026-12-24T01:00:00Z"),
        ("m2", "2026-12-25T12:00:00Z"),
        ("m3", "2026-12-26T23:59:59Z"),
    ] {
        f.put(
            "merge",
            k,
            json!({"outcome": "landed", "intent": oid("intent", "lc-one-work-form"), "closed_at": at}),
        );
    }
    // Excluded: outside window (before/after), wrong intent, non-landed outcome.
    f.put(
        "merge",
        "m-before",
        json!({"outcome": "landed", "intent": oid("intent", "lc-one-work-form"), "closed_at": "2026-12-23T23:59:59Z"}),
    );
    f.put(
        "merge",
        "m-after",
        json!({"outcome": "landed", "intent": oid("intent", "lc-one-work-form"), "closed_at": "2026-12-27T00:00:00Z"}),
    );
    f.put(
        "merge",
        "m-other",
        json!({"outcome": "landed", "intent": oid("intent", "other"), "closed_at": "2026-12-25T12:00:00Z"}),
    );
    f.put(
        "merge",
        "m-conflict",
        json!({"outcome": "conflict", "intent": oid("intent", "lc-one-work-form"), "closed_at": "2026-12-25T12:00:00Z"}),
    );

    let a = flow(
        &mut f,
        json!({"intent": "lc-one-work-form", "since": "2026-12-24", "until": "2026-12-26"}),
    );
    assert_eq!(a["merged"], 3);
    assert_eq!(a["merged_a_day"], 1.0);
    assert_eq!(a["log_cut"], false);
    for m in [
        "median_minutes",
        "packet_first_accept",
        "units_stopped",
        "stops",
        "page_looks",
        "looks_after_accept",
        "first_accept",
        "late_lead_rejected_rounds",
        "verifier_accepted_rounds",
        "late_lead_reject_rate",
        "recall",
        "tp",
        "fn",
        "fp",
        "recurring_defect_classes",
    ] {
        assert!(a[m].is_null(), "expected null for {m}, got {}", a[m]);
    }

    // Mixed store: a landed merge whose unit is already counted in indicators is not double-counted;
    // unit-based ratios divide by the unit-backed merged count (1), not total merged (4).
    f.put(
        "unit",
        "u1",
        json!({"state": "merged", "intent": oid("intent", "lc-one-work-form"), "class": "plain"}),
    );
    f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-12-25T08:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-12-25T09:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    f.put(
        "review",
        "p1",
        json!({"unit": oid("unit", "u1"), "kind": "page", "status": "closed", "verdict": "accept", "closed_at": "2026-12-25T08:30:00Z"}),
    );
    f.put(
        "merge",
        "m-u1",
        json!({"outcome": "landed", "intent": oid("intent", "lc-one-work-form"), "unit": oid("unit", "u1"), "closed_at": "2026-12-25T09:00:00Z"}),
    );
    let mixed = flow(
        &mut f,
        json!({"intent": "lc-one-work-form", "since": "2026-12-24", "until": "2026-12-26"}),
    );
    assert_eq!(mixed["merged"], 4);
    assert_eq!(mixed["merged_a_day"], 1.33);
    assert_eq!(mixed["page_looks"], 1.0);
    assert_eq!(mixed["first_accept"], 1.0);
    assert_eq!(mixed["looks_after_accept"], 0.0);
    assert_eq!(mixed["units_stopped"], 0);
    assert_eq!(mixed["stops"], json!({}));
}

// spec: specs/ap/measure.md#R11
#[test]
fn r11_flow_late_lead_rejects_merged_and_stopped_dedup_null_recall() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    // Merged unit m1: accept round 1, then two duplicate lead_rejected stops -> counts once.
    f.put(
        "unit",
        "m1",
        json!({"state": "merged", "intent": oid("intent", "gadget"), "class": "plain"}),
    );
    f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T08:00:00Z", "parameters": {"unit": oid("unit", "m1")}}));
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T12:00:00Z", "parameters": {"unit": oid("unit", "m1")}}));
    f.put(
        "review",
        "m1-r1",
        json!({"unit": oid("unit", "m1"), "kind": "packet", "status": "closed", "head": "h1", "round": 1, "verdict": "accept", "closed_at": "2026-11-17T09:00:00Z"}),
    );
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T09:30:00Z", "parameters": {"unit": oid("unit", "m1"), "cause": "lead_rejected", "detail": "plain text"}}));
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T10:00:00Z", "parameters": {"unit": oid("unit", "m1"), "cause": "lead_rejected", "detail": "repeated stop"}}));
    // Stopped unit s1 in window: accept round 1 (clean), accept round 2 (later lead_rejected).
    f.put(
        "unit",
        "s1",
        json!({"state": "stopped", "intent": oid("intent", "gadget"), "class": "plain", "ended_at": "2026-11-18T11:00:00Z"}),
    );
    f.put(
        "review",
        "s1-r1",
        json!({"unit": oid("unit", "s1"), "kind": "packet", "status": "closed", "head": "hs1", "round": 1, "verdict": "accept", "closed_at": "2026-11-18T08:00:00Z"}),
    );
    f.put(
        "review",
        "s1-r2",
        json!({"unit": oid("unit", "s1"), "kind": "packet", "status": "closed", "head": "hs2", "round": 2, "verdict": "accept", "closed_at": "2026-11-18T10:00:00Z"}),
    );
    // Stop strictly prior to s1-r1 is unpaired and must not count as late_lead_rejected.
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-18T07:00:00Z", "parameters": {"unit": oid("unit", "s1"), "cause": "lead_rejected"}}));
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-18T11:00:00Z", "parameters": {"unit": oid("unit", "s1"), "cause": "lead_rejected"}}));
    // Out-of-window stopped unit s-out must not be counted.
    f.put(
        "unit",
        "s-out",
        json!({"state": "stopped", "intent": oid("intent", "gadget"), "class": "plain", "ended_at": "2026-12-01T11:00:00Z"}),
    );
    f.put(
        "review",
        "s-out-r1",
        json!({"unit": oid("unit", "s-out"), "kind": "packet", "status": "closed", "head": "ho1", "round": 1, "verdict": "accept", "closed_at": "2026-12-01T09:00:00Z"}),
    );
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-12-01T10:00:00Z", "parameters": {"unit": oid("unit", "s-out"), "cause": "lead_rejected"}}));

    let a = flow(&mut f, window("gadget"));
    // Existing R11 merged count still counts only merged unit m1.
    assert_eq!(a["merged"], 1);
    // Accepted rounds: m1-r1, s1-r1, s1-r2 = 3. Late rejected rounds: m1-r1 (deduped), s1-r2 = 2.
    assert_eq!(a["verifier_accepted_rounds"], 3);
    assert_eq!(a["late_lead_rejected_rounds"], 2);
    assert_eq!(a["late_lead_reject_rate"], 0.667);
    assert!(a["recall"].is_null());
    assert!(a["tp"].is_null());
    assert!(a["fn"].is_null());
    assert!(a["fp"].is_null());
    assert_eq!(a["recurring_defect_classes"], json!([]));
    assert!(f.applies().is_empty());
}

// spec: specs/ap/measure.md#R11
#[test]
fn r11_flow_computes_labeled_recall_and_recurring_defect_classes() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    f.put(
        "unit",
        "u1",
        json!({"state": "merged", "intent": oid("intent", "gadget"), "class": "plain"}),
    );
    f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T08:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T12:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    // TP: verifier said repair on a true defect (class missing_guard).
    f.put(
        "review",
        "u1-r1",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "round": 1, "verdict": "repair", "closed_at": "2026-11-17T09:00:00Z", "ground_truth_defect": true, "defect_class": "missing_guard"}),
    );
    // FP: verifier said repair on a clean head.
    f.put(
        "review",
        "u1-r2",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h2", "round": 2, "verdict": "repair", "closed_at": "2026-11-17T10:00:00Z", "ground_truth_defect": false}),
    );
    // FN: verifier accepted, then two duplicate lead_rejected stops report missing_guard (counts once).
    f.put(
        "review",
        "u1-r3",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h3", "round": 3, "verdict": "accept", "closed_at": "2026-11-17T11:00:00Z"}),
    );
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T11:10:00Z", "parameters": {"unit": oid("unit", "u1"), "cause": "lead_rejected", "detail": json!({"defect_class": "missing_guard"}).to_string()}}));
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T11:20:00Z", "parameters": {"unit": oid("unit", "u1"), "cause": "lead_rejected", "detail": json!({"defect_class": "missing_guard"}).to_string()}}));

    // Stopped unit s1: verifier accepted, late stop reports a single-occurrence class (not recurring).
    f.put(
        "unit",
        "s1",
        json!({"state": "stopped", "intent": oid("intent", "gadget"), "class": "plain", "ended_at": "2026-11-18T10:00:00Z"}),
    );
    f.put(
        "review",
        "s1-r1",
        json!({"unit": oid("unit", "s1"), "kind": "packet", "status": "closed", "head": "hs1", "round": 1, "verdict": "accept", "closed_at": "2026-11-18T09:00:00Z"}),
    );
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-18T10:00:00Z", "parameters": {"unit": oid("unit", "s1"), "cause": "lead_rejected", "detail": json!({"defect_class": "one_off_typo"}).to_string()}}));

    let a = flow(&mut f, window("gadget"));
    // TP=1 (u1-r1), FN=2 (u1-r3, s1-r1), FP=1 (u1-r2) -> recall = 1/3 = 0.333.
    assert_eq!(a["tp"], 1);
    assert_eq!(a["fn"], 2);
    assert_eq!(a["fp"], 1);
    assert_eq!(a["recall"], 0.333);
    assert_eq!(a["verifier_accepted_rounds"], 2);
    assert_eq!(a["late_lead_rejected_rounds"], 2);
    assert_eq!(a["late_lead_reject_rate"], 1.0);
    // Only missing_guard has count >= 2 (u1-r1 + deduplicated u1-r3); one_off_typo (count 1) is excluded.
    assert_eq!(
        a["recurring_defect_classes"],
        json!([{"defect_class": "missing_guard", "count": 2, "promotion_candidate": true}])
    );
    assert!(f.applies().is_empty());
}

// spec: specs/ap/measure.md#R11
#[test]
fn r11_flow_round_zero_and_one_and_missing_round_stay_distinct() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    f.put(
        "unit",
        "u1",
        json!({"state": "merged", "intent": oid("intent", "gadget"), "class": "plain"}),
    );
    f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T07:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T12:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    // Missing round at chronological index 0 -> (false, 1), distinct from explicit round: 1 -> (true, 1).
    f.put(
        "review",
        "u1-rmiss",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "verdict": "accept", "closed_at": "2026-11-17T08:00:00Z"}),
    );
    // Explicit round: 0 -> (true, 0) must not be overwritten to 1 or collide with round: 1 -> (true, 1).
    f.put(
        "review",
        "u1-r0",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "round": 0, "verdict": "accept", "closed_at": "2026-11-17T09:00:00Z"}),
    );
    f.put(
        "review",
        "u1-r1",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "round": 1, "verdict": "accept", "closed_at": "2026-11-17T10:00:00Z"}),
    );
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T09:30:00Z", "parameters": {"unit": oid("unit", "u1"), "cause": "lead_rejected"}}));
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T10:30:00Z", "parameters": {"unit": oid("unit", "u1"), "cause": "lead_rejected"}}));

    let a = flow(&mut f, window("gadget"));
    assert_eq!(a["verifier_accepted_rounds"], 3);
    assert_eq!(a["late_lead_rejected_rounds"], 2);
    assert_eq!(a["late_lead_reject_rate"], 0.667);
    assert!(a["recall"].is_null());
    assert!(f.applies().is_empty());
}

// spec: specs/ap/measure.md#R11
#[test]
fn r11_flow_accept_supersedes_earlier_repair_on_same_round_key() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    f.put(
        "unit",
        "u1",
        json!({"state": "merged", "intent": oid("intent", "gadget"), "class": "plain"}),
    );
    f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T08:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T12:00:00Z", "parameters": {"unit": oid("unit", "u1")}}));
    // Earlier repair followed by accept on the same (unit, head, round=1) -> effective verdict is accept (FN).
    f.put(
        "review",
        "u1-r1-a",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "round": 1, "verdict": "repair", "closed_at": "2026-11-17T09:00:00Z", "ground_truth_defect": true, "defect_class": "missed_edge"}),
    );
    f.put(
        "review",
        "u1-r1-b",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "round": 1, "verdict": "accept", "closed_at": "2026-11-17T10:00:00Z"}),
    );
    // Earlier accept followed by repair on the same (unit, head, round=2) -> accepted_rounds keeps it as accept (FN).
    f.put(
        "review",
        "u1-r2-a",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "round": 2, "verdict": "accept", "closed_at": "2026-11-17T10:30:00Z", "ground_truth_defect": true}),
    );
    f.put(
        "review",
        "u1-r2-b",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h1", "round": 2, "verdict": "repair", "closed_at": "2026-11-17T10:45:00Z"}),
    );
    // Separate true positive round: repair on a labeled defect with no accept.
    f.put(
        "review",
        "u1-r3",
        json!({"unit": oid("unit", "u1"), "kind": "packet", "status": "closed", "head": "h2", "round": 3, "verdict": "repair", "closed_at": "2026-11-17T11:00:00Z", "ground_truth_defect": true}),
    );

    let a = flow(&mut f, window("gadget"));
    assert_eq!(a["verifier_accepted_rounds"], 2);
    assert_eq!(a["late_lead_rejected_rounds"], 0);
    assert_eq!(a["late_lead_reject_rate"], 0.0);
    assert_eq!(a["tp"], 1);
    assert_eq!(a["fn"], 2);
    assert_eq!(a["fp"], 0);
    assert_eq!(a["recall"], 0.333);
    assert!(f.applies().is_empty());
}

// spec: specs/ap/measure.md#R11
#[test]
fn r11_a_log_the_store_cut_marks_the_answer() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    flow_store(&mut f);
    f.log.retain(|r| {
        !(r["action_type"] == "start_unit" && r["parameters"]["unit"]["native_key"] == "u3")
    });
    let a = flow(&mut f, window("gadget"));
    assert_eq!(
        (
            a["merged"].as_u64(),
            a["log_cut"].as_bool(),
            a["median_minutes"].as_u64()
        ),
        (Some(3), Some(true), Some(90))
    );
}

// spec: specs/ap/measure.md#R11
// spec: specs/ap/measure.md#R9
#[test]
fn r11_flow_refuses_its_parameters_by_member_and_reads_nothing_of_the_host() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    flow_store(&mut f);
    let ok = window("gadget");
    let with = |m: &str, v: Value| {
        let mut p = ok.clone();
        p[m] = v;
        p
    };
    for (p, field) in [
        (
            json!({"since": "2026-11-16", "until": "2026-11-22"}),
            "intent",
        ),
        (with("intent", json!("")), "intent"),
        (with("intent", json!(7)), "intent"),
        (with("since", json!("2026-11-23")), "until"),
        (with("since", json!("2026-02-30")), "since"),
        (with("until", json!("2027-03-01")), "until"),
        (with("by", json!("day")), "by"),
        (json!([]), "stdin"),
    ] {
        let e = measure::answer(&mut f, "flow", "/scratch/store.sqlite", &p).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("invalid_input", field), "{p}");
        assert_eq!(measure::exit_of(&e), 2);
    }
    let e =
        measure::answer(&mut f, "flow", "/scratch/store.sqlite", &window("absent")).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("unknown_intent", "intent"));
    assert_eq!(measure::exit_of(&e), 2);
    assert!(f.applies().is_empty());
    let out = Command::new(env!("CARGO_BIN_EXE_ap"))
        .env("ONT_FN_NAME", "flow")
        .env("ONT_FN_STORE", bed.dir.path("no-store.sqlite"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(e["error"]["code"], "invalid_input");
    assert!(out.stdout.is_empty());
}

/// One unit of `tier_store`: its key, kind, implementer run (runtime, model, messages), packet verdicts, stop causes and fixers.
type TierUnit = (
    &'static str,
    Option<&'static str>,
    Option<(&'static str, &'static str, u64)>,
    &'static [&'static str],
    &'static [&'static str],
    u32,
);
/// A store of merged units that different implementers ran, for `flow` by tier: each row is the unit, its kind, the
/// implementer's run (runtime, model, messages) or none, the verdicts of its packet reviews, its stops and its fixers.
fn tier_store(f: &mut Fake) {
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    let rows: [TierUnit; 7] = [
        (
            "t1",
            Some("rust"),
            Some(("claude", OPUS, 30)),
            &["accept"],
            &[],
            0,
        ),
        (
            "t2",
            Some("rust"),
            Some(("claude", OPUS, 30)),
            &["repair", "accept"],
            &[],
            1,
        ),
        (
            "t3",
            Some("rust"),
            Some(("claude", OPUS, 30)),
            &["accept"],
            &["ci_failed"],
            0,
        ),
        (
            "t4",
            Some("script"),
            Some(("agy", "agy-model", 4)),
            &["accept"],
            &[],
            0,
        ),
        ("t5", None, Some(("claude", OPUS, 9)), &["accept"], &[], 2),
        ("t6", Some("rust"), None, &["repair", "accept"], &[], 0),
        (
            "t7",
            Some("rust"),
            Some(("claude", OPUS, 1)),
            &[],
            &["a", "b"],
            1,
        ),
    ];
    for (u, kind, ran, verdicts, stops, fixers) in rows {
        let mut unit =
            json!({"state": "merged", "intent": oid("intent", "gadget"), "class": "plain"});
        if let Some(k) = kind {
            unit["kind"] = json!(k);
        }
        f.put("unit", u, unit);
        f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T08:00:00Z", "parameters": {"unit": oid("unit", u)}}));
        f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T09:00:00Z", "parameters": {"unit": oid("unit", u)}}));
        for c in stops {
            f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T08:30:00Z", "parameters": {"unit": oid("unit", u), "cause": c}}));
        }
        for (i, v) in verdicts.iter().enumerate() {
            f.put("review", &format!("{u}-k{i}"), json!({"unit": oid("unit", u), "kind": "packet", "status": "closed", "verdict": v, "closed_at": format!("2026-11-17T08:{:02}:00Z", 10 + i)}));
        }
        let run = |role: &str, runtime: &str, model: &str, messages: u64| json!({"role": role, "runtime": runtime, "model": model, "status": "closed", "started_at": "2026-11-17T08:00:00Z", "unit": oid("unit", u), "days": [{"day": "2026-11-17", "messages": messages}]});
        if let Some((runtime, model, messages)) = ran {
            f.put(
                "run",
                &format!("{u}-impl"),
                run("implementer", runtime, model, messages),
            );
        }
        for i in 0..fixers {
            f.put(
                "run",
                &format!("{u}-fix{i}"),
                run("fixer", "claude", OPUS, 3),
            );
        }
    }
}
fn by_tier(window: Value) -> Value {
    let mut p = window;
    p["by"] = json!("tier");
    p
}

// spec: specs/ap/measure.md#R17
#[test]
fn r17_tier_flow_groups_the_merged_units_by_implementer_and_kind() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    tier_store(&mut f);
    let base = flow(&mut f, window("gadget"));
    assert!(
        base.get("groups").is_none(),
        "without by the answer has no groups: {base}"
    );
    let a = flow(&mut f, by_tier(window("gadget")));
    // Nothing but the member `groups` is added.
    let mut without = a.clone();
    let groups = without.as_object_mut().unwrap().remove("groups").unwrap();
    assert_eq!(without, base);
    let group = |runtime: Value, model: Value, kind: Value, m: [Value; 6]| {
        let [merged, first_accept, stopped, repairs, either, rate] = m;
        json!({"runtime": runtime, "model": model, "kind": kind, "merged": merged,
            "first_accept": first_accept, "units_stopped": stopped, "repairs": repairs,
            "stopped_or_repaired": either, "stop_repair_rate": rate})
    };
    // By runtime, model, kind, a null last in its member: the claude unit with no kind (t5) after the claude units of
    // kind rust, and the unit with no implementer run (t6) after every group that has one.
    assert_eq!(
        groups,
        json!([
            group(
                json!("agy"),
                json!("agy-model"),
                json!("script"),
                [
                    json!(1),
                    json!(1.0),
                    json!(0),
                    json!(0),
                    json!(0),
                    json!(0.0)
                ]
            ),
            group(
                json!("claude"),
                json!(OPUS),
                json!("rust"),
                [
                    json!(4),
                    json!(0.5),
                    json!(2),
                    json!(2),
                    json!(3),
                    json!(0.75)
                ]
            ),
            group(
                json!("claude"),
                json!(OPUS),
                Value::Null,
                [
                    json!(1),
                    json!(1.0),
                    json!(0),
                    json!(2),
                    json!(1),
                    json!(1.0)
                ]
            ),
            group(
                Value::Null,
                Value::Null,
                json!("rust"),
                [
                    json!(1),
                    json!(0.0),
                    json!(0),
                    json!(0),
                    json!(0),
                    json!(0.0)
                ]
            ),
        ])
    );
    // Nothing is applied.
    assert!(f.applies().is_empty());
}

#[test]
fn tier_flow_excludes_check_not_started_from_routing_bar_stops() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put("intent", "gadget", json!({"status": "confirmed"}));
    f.put(
        "unit",
        "u-infra",
        json!({"state": "merged", "intent": oid("intent", "gadget"), "class": "plain", "kind": "rust"}),
    );
    f.log.push(json!({"action_type": "start_unit", "submitted_at": "2026-11-17T08:00:00Z", "parameters": {"unit": oid("unit", "u-infra")}}));
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-17T09:00:00Z", "parameters": {"unit": oid("unit", "u-infra")}}));
    f.log.push(json!({"action_type": "stop_unit", "submitted_at": "2026-11-17T08:30:00Z", "parameters": {"unit": oid("unit", "u-infra"), "cause": "check_not_started"}}));
    f.put(
        "review",
        "rv-infra",
        json!({"unit": oid("unit", "u-infra"), "kind": "packet", "status": "closed", "verdict": "accept", "closed_at": "2026-11-17T08:50:00Z"}),
    );
    f.put(
        "run",
        "run-infra",
        json!({"role": "implementer", "runtime": "claude", "model": OPUS, "status": "closed", "started_at": "2026-11-17T08:00:00Z", "unit": oid("unit", "u-infra"), "days": [{"day": "2026-11-17", "messages": 5}]}),
    );
    let a = flow(&mut f, by_tier(window("gadget")));
    // Overall flow still records the stop cause for visibility, but tier routing bar excludes it.
    assert_eq!(a["stops"]["check_not_started"], 1);
    assert_eq!(
        a["groups"],
        json!([{
            "runtime": "claude",
            "model": OPUS,
            "kind": "rust",
            "merged": 1,
            "first_accept": 1.0,
            "units_stopped": 0,
            "repairs": 0,
            "stopped_or_repaired": 0,
            "stop_repair_rate": 0.0
        }])
    );
}

// spec: specs/ap/measure.md#R17
#[test]
fn r17_tier_flow_has_no_group_without_a_merged_unit_and_refuses_another_by() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    tier_store(&mut f);
    let none = flow(
        &mut f,
        by_tier(json!({"intent": "gadget", "since": "2026-12-01", "until": "2026-12-02"})),
    );
    assert_eq!(none["merged"], 0);
    assert_eq!(none["groups"], json!([]));
    for by in [
        json!("role"),
        json!("day"),
        json!("Tier"),
        json!(7),
        json!(["tier"]),
    ] {
        let mut p = window("gadget");
        p["by"] = by.clone();
        let e = measure::answer(&mut f, "flow", "/scratch/store.sqlite", &p).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("invalid_input", "by"), "{by}");
    }
    // `share` has no such member.
    let mut p = json!({"since": "2026-11-16", "until": "2026-11-22"});
    p["by"] = json!("tier");
    let e = measure::answer(&mut f, "share", "/scratch/store.sqlite", &p).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("invalid_input", "by"));
}

// spec: specs/ap/measure.md#R12
#[test]
fn r12_share_by_role_and_by_group_with_the_null_shares() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    flow_store(&mut f);
    let row = |role: &str, runs: u64, c: [u64; 4], r: Value, w: Value| {
        json!({"role": role, "runs": runs, "file_reads": c[0], "store_reads": c[1], "file_writes": c[2],
            "store_writes": c[3], "read_share": r, "write_share": w})
    };
    let group = |g: &str, runs: u64, c: [u64; 4], r: Value, w: Value| {
        let mut v = row(g, runs, c, r, w);
        v["group"] = v["role"].take();
        v.as_object_mut().unwrap().remove("role");
        v
    };
    let a = share(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22"}),
    );
    assert_eq!(
        a,
        json!({"since": "2026-11-16", "until": "2026-11-22", "intent": null,
        "roles": [
            row("batch", 1, [1, 1, 1, 1], json!(50.0), json!(50.0)),
            row("implementer", 1, [5, 0, 7, 0], json!(0.0), json!(0.0)),
            row("interactive", 1, [10, 10, 0, 0], json!(50.0), Value::Null),
            row("lead", 1, [6, 2, 3, 1], json!(25.0), json!(25.0)),
            row("verifier", 1, [0, 0, 0, 0], Value::Null, Value::Null),
            row("writer", 1, [0, 4, 0, 5], json!(100.0), json!(100.0)),
        ],
        "groups": [
            group("stages", 3, [5, 4, 7, 5], json!(44.4), json!(41.7)),
            group("sessions", 2, [16, 12, 3, 1], json!(42.9), json!(25.0)),
            group("lesson", 0, [0, 0, 0, 0], Value::Null, Value::Null),
        ]})
    );
    // Of one intent: the runs of its own and of its units (the session of no intent and the batch run are out).
    let g = share(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"}),
    );
    assert_eq!(g["intent"], "gadget");
    assert_eq!(
        g["groups"][0],
        group("stages", 3, [5, 4, 7, 5], json!(44.4), json!(41.7))
    );
    assert_eq!(
        g["groups"][1],
        group("sessions", 1, [6, 2, 3, 1], json!(25.0), json!(25.0))
    );
    assert_eq!(
        g["groups"][2],
        group("lesson", 0, [0, 0, 0, 0], Value::Null, Value::Null)
    );
    // A window without a run: no role, every share null.
    let none = share(
        &mut f,
        json!({"since": "2026-12-01", "until": "2026-12-07"}),
    );
    assert_eq!(none["roles"], json!([]));
    assert_eq!(
        none["groups"][0],
        group("stages", 0, [0, 0, 0, 0], Value::Null, Value::Null)
    );
    assert_eq!(
        none["groups"][1],
        group("sessions", 0, [0, 0, 0, 0], Value::Null, Value::Null)
    );
    assert_eq!(
        none["groups"][2],
        group("lesson", 0, [0, 0, 0, 0], Value::Null, Value::Null)
    );
    let e = measure::answer(
        &mut f,
        "share",
        "/scratch/store.sqlite",
        &json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "absent"}),
    )
    .unwrap_err();
    assert_eq!(e.code, "unknown_intent");
    let e = measure::answer(
        &mut f,
        "share",
        "/scratch/store.sqlite",
        &json!({"since": "2026-11-16", "until": "2026-11-22", "by": "role"}),
    )
    .unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("invalid_input", "by"));
    assert!(f.applies().is_empty());
}

// spec: specs/ap/measure.md#R13
#[test]
fn r13_a_run_across_the_windows_edge_counts_only_its_days_inside_it() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    flow_store(&mut f);
    // The Lead's run has a day of 100 each on 2026-11-15 and a day in the window.
    let before = share(
        &mut f,
        json!({"since": "2026-11-15", "until": "2026-11-15"}),
    );
    assert_eq!(before["roles"][0]["role"], "lead");
    assert_eq!(before["roles"][0]["file_reads"], 100);
    let inside = share(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22"}),
    );
    let lead = inside["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "lead")
        .unwrap()
        .clone();
    assert_eq!(
        (
            lead["runs"].as_u64(),
            lead["file_reads"].as_u64(),
            lead["store_writes"].as_u64()
        ),
        (Some(1), Some(6), Some(1))
    );
    let both = share(
        &mut f,
        json!({"since": "2026-11-15", "until": "2026-11-22"}),
    );
    let lead = both["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "lead")
        .unwrap()
        .clone();
    assert_eq!(
        (
            lead["runs"].as_u64(),
            lead["file_reads"].as_u64(),
            lead["store_writes"].as_u64()
        ),
        (Some(1), Some(106), Some(101))
    );
    // An entry that lacks a count counts 0; the run is still counted.
    f.put("run", "r-old", json!({"role": "lead", "runtime": "claude", "status": "closed", "ended_at": "2026-11-17T10:00:00Z", "days": [{"day": "2026-11-17", "messages": 1, "usd_micros": 0, "refusals": 0}]}));
    let old = share(
        &mut f,
        json!({"since": "2026-11-17", "until": "2026-11-17"}),
    );
    let lead = old["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "lead")
        .unwrap()
        .clone();
    assert_eq!(
        (lead["runs"].as_u64(), lead["file_reads"].as_u64()),
        (Some(2), Some(6))
    );
    assert!(f.applies().is_empty());
}

#[test]
fn run_object_r16_a_stage_run_is_measured_and_a_session_run_recorded_by_the_new_actions() {
    let schema: Value =
        serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap();
    let a = &schema["action_types"];
    for new in ["days", "refusals", "measured_at"] {
        assert!(
            schema["object_types"]["run"]["properties"][new].is_object(),
            "{new}"
        );
        for old in ["start_run", "close_run"] {
            assert!(a[old]["parameters"][new].is_null(), "{old} takes no {new}");
            assert!(
                !a[old]["rules"].to_string().contains(&format!("\"{new}\"")),
                "{old} sets no {new}"
            );
        }
    }
    assert_eq!(
        a["measure_run"]["rules"],
        json!([{"modify_object": "run", "set": {"days": "$days", "refusals": "$refusals", "measured_at": "$now"}}])
    );
    let made = &a["record_session"]["rules"][0];
    assert_eq!(
        (
            made["create_object"].as_str(),
            made["set"]["state"].as_str(),
            made["set"]["status"].as_str()
        ),
        (Some("run"), Some("session"), Some("closed"))
    );
    let codes: Vec<&str> = a["extend_session"]["submission_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"not_a_session_run"));
}

// The pass and `cost` against the real engine: a scratch store with the repository's schema, whose function
// `cost` runs a copy of the built `ap`.
// spec: specs/ap/measure.md#R6
// spec: specs/ap/measure.md#R10
#[test]
#[ignore = "needs the engine in ONT_BIN as uid 0; ./check runs it"]
fn engine_a_pass_measures_a_stage_run_and_cost_answers_from_it() {
    let ont = PathBuf::from(std::env::var("ONT_BIN").expect("ONT_BIN names the engine"));
    let bed = Bed::new();
    let root = &bed.dir.0;
    let ap = root.join("ap");
    std::fs::copy(env!("CARGO_BIN_EXE_ap"), &ap).unwrap();
    std::fs::set_permissions(&ap, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut schema: Value =
        serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap();
    assert_eq!(schema["functions"]["cost"]["program"], "/usr/local/bin/ap");
    schema["functions"]["cost"]["program"] = json!(ap.to_str().unwrap());
    std::fs::write(root.join("schema.json"), schema.to_string()).unwrap();
    let store_dir = root.join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store = store_dir.to_str().unwrap().to_owned();
    let path = format!(
        "{}:{}",
        ont.parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let ont_call = |args: &[&str], input: &str| -> Value {
        let mut c = Command::new(&ont)
            .arg("--store")
            .arg(&store)
            .args(args)
            .env("PATH", &path)
            .env_remove("ONT_ROLE")
            .envs(roles_file::fn_role(args))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        }
        let out = c.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)))
    };
    let installed = ont_call(
        &[
            "schema",
            "install",
            root.join("schema.json").to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(installed["status"], "ok", "{installed}");
    roles_file::put(&store_dir, &schema);
    let record = bed.stage(
        "units/u1/1.implementer.md.run.json",
        "implementer",
        "s-engine",
        "2026-11-10T09:00:00Z",
    );
    let apply = |action: &str, rid: &str, p: Value| -> Value {
        let v = ont_call(
            &["action", "apply"],
            &json!({"action_type": action, "request_id": rid, "role": "lead", "parameters": p})
                .to_string(),
        );
        assert_eq!(v["status"], "ok", "{v}");
        v["result"].clone()
    };
    let started = apply(
        "start_run",
        "engine-start",
        json!({"role": "implementer", "runtime": "claude", "model": OPUS, "record": record, "session": "s-engine"}),
    );
    let run = started["edits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["change"] == "initial")
        .unwrap()["id"]
        .clone();
    apply(
        "close_run",
        "engine-close",
        json!({"run": run, "state": "ok", "input_tokens": 11, "output_tokens": 12}),
    );
    let get = |id: &Value| -> Value {
        let v = ont_call(&["get"], &json!({"id": id}).to_string());
        let o = &v["result"]["objects"][0];
        let fields = o["observations"].as_array().unwrap().last().unwrap()["fields"].clone();
        fields
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v["value"].clone()))
            .collect()
    };
    let closed = get(&run);
    let elsewhere = bed.dir.path("elsewhere");
    bed.file(
        "accounts/claude-a/projects/p/s-engine.jsonl",
        &[msg("s-engine", "2026-11-10T09:10:00Z", &elsewhere, "e1")],
        "2026-11-10T09:10:01Z",
    );
    let cwd = bed.work("task-a");
    bed.file(
        "accounts/claude-a/projects/p/s-lead.jsonl",
        &[
            msg("s-lead", "2026-11-10T09:20:00Z", &cwd, "e2"),
            msg("s-lead", "2026-11-10T09:30:00Z", &cwd, "e3"),
        ],
        "2026-11-10T09:30:01Z",
    );
    let pass = |extra: &[&str]| -> (Option<i32>, Value) {
        let mut args = bed.args("2026-11-10");
        args.extend(["--store", &store].iter().map(OsString::from));
        args.extend(extra.iter().map(OsString::from));
        let out = Command::new(&ap)
            .arg("measure")
            .args(&args)
            .env_clear()
            .env("PATH", &path)
            .env("HOME", bed.dir.path("home"))
            .env("AP_DOOR_LOG", bed.dir.path("door.jsonl"))
            .env("AP_CALLS_LOG", "")
            .output()
            .unwrap();
        (
            out.status.code(),
            serde_json::from_slice(&out.stdout)
                .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr))),
        )
    };
    let (code, line) = pass(&[]);
    assert_eq!(code, Some(0), "{line}");
    assert_eq!(
        (
            line["runs"]["recorded"].as_u64(),
            line["runs"]["measured"].as_u64()
        ),
        (Some(1), Some(2)),
        "{line}"
    );
    let measured = get(&run);
    for k in [
        "ended_at",
        "input_tokens",
        "output_tokens",
        "role",
        "status",
        "started_at",
    ] {
        assert_eq!(measured[k], closed[k], "{k}");
    }
    assert_eq!(measured["days"][0]["usd_micros"], 4000);
    let (code, again) = pass(&[]);
    assert_eq!(
        (
            code,
            again["runs"]["measured"].as_u64(),
            again["runs"]["recorded"].as_u64()
        ),
        (Some(0), Some(0), Some(0))
    );
    let v = ont_call(
        &["fn", "cost"],
        r#"{"parameters": {"since": "2026-11-10", "until": "2026-11-11"}}"#,
    );
    assert_eq!(v["function"], "cost", "{v}");
    let answer = &v["answer"];
    let groups: Vec<(Value, Value)> = answer["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| (g["key"].clone(), g["usd"].clone()))
        .collect();
    assert_eq!(
        groups,
        [
            (json!("implementer"), json!(0.0)),
            (json!("lead"), json!(0.01))
        ]
    );
    assert_eq!(answer["total_usd"], 0.01);
}

// The sessions pass and the functions `flow` and `share` against the real engine (`ONT_BIN`, run by `./check`):
// a scratch store with the repository's work@30 schema (its functions redirected to a copy of the built `ap`),
// a confirmed intent, a sessions pass, and the `flow` and `share` functions.
// spec: specs/ap/measure.md#R11
// spec: specs/ap/measure.md#R12
#[test]
#[ignore = "needs the engine in ONT_BIN as uid 0; ./check runs it"]
fn engine_the_kpi_pass_records_once_a_day_and_flow_and_share_answer() {
    let ont = PathBuf::from(std::env::var("ONT_BIN").expect("ONT_BIN names the engine"));
    let bed = Bed::new();
    let root = &bed.dir.0;
    let ap = root.join("ap");
    std::fs::copy(env!("CARGO_BIN_EXE_ap"), &ap).unwrap();
    std::fs::set_permissions(&ap, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut schema: Value =
        serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap();
    for f in ["cost", "flow", "share"] {
        assert_eq!(schema["functions"][f]["program"], "/usr/local/bin/ap");
        schema["functions"][f]["program"] = json!(ap.to_str().unwrap());
    }
    std::fs::write(root.join("schema.json"), schema.to_string()).unwrap();
    let store_dir = root.join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store = store_dir.to_str().unwrap().to_owned();
    let path = format!(
        "{}:{}",
        ont.parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let ont_call = |args: &[&str], input: &str| -> Value {
        let mut c = Command::new(&ont)
            .arg("--store")
            .arg(&store)
            .args(args)
            .env("PATH", &path)
            .env_remove("ONT_ROLE")
            .envs(roles_file::fn_role(args))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        }
        let out = c.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)))
    };
    let installed = ont_call(
        &[
            "schema",
            "install",
            root.join("schema.json").to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(installed["status"], "ok", "{installed}");
    roles_file::put(&store_dir, &schema);
    let apply = |action: &str, rid: &str, p: Value| -> Value {
        let v = ont_call(
            &["action", "apply"],
            &json!({"action_type": action, "request_id": rid, "role": "lead", "parameters": p})
                .to_string(),
        );
        assert_eq!(v["status"], "ok", "{action}: {v}");
        v["result"].clone()
    };
    let made = |r: &Value, kind: &str| -> Value {
        r["edits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"]["object_type"] == kind && e["change"] == "initial")
            .unwrap()["id"]
            .clone()
    };
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let request = |rid: &str, kind: &str| -> Value {
        made(
            &apply(
                "record_request",
                rid,
                json!({"words": format!("Invented words of {rid}."), "words_verified": true, "reading": format!("The user says {rid}."),
                    "kind": kind, "topic": "kpi-engine", "said_at": ap::watch::utc(now()), "session": "fixture-session", "runtime": "fixture-cli"}),
            ),
            "request",
        )
    };
    let intent = oid("intent", "widget");
    let r0 = request("r0", "order");
    apply(
        "draft_intent",
        "draft",
        json!({"intent": intent, "outcome": "The invented widget board lists every widget.", "first_user": "The fixture reader.",
            "origin": r0, "directory": bed.work("task-a")}),
    );
    apply(
        "add_criterion",
        "c1",
        json!({"intent": intent, "statement": "The board lists 3 widgets.", "check": "fixture-check --count 3", "baseline": "0 widgets"}),
    );
    // The request that confirms the intent is said after the intent's last amendment as the store
    // reads it back, and not after now: it is said one second after that time, and recorded once
    // the wall clock stands 5 s past it (a clock that steps back by up to 5 s in between still
    // leaves it not in the future). No fixed sleep orders the two.
    let amended = {
        let v = ont_call(&["get"], &json!({"id": intent}).to_string());
        let o = &v["result"]["objects"][0];
        let t =
            o["observations"].as_array().unwrap().last().unwrap()["fields"]["amended_at"]["value"]
                .as_str()
                .unwrap_or_else(|| panic!("{v}"))
                .to_owned();
        ap::watch::epoch(&t).unwrap_or_else(|| panic!("amended_at {t}"))
    };
    let said = amended + 1;
    while now() < said + 5 {
        std::thread::sleep(Duration::from_millis(100));
    }
    let r3 = made(
        &apply(
            "record_request",
            "r3",
            json!({"words": "Invented words of r3.", "words_verified": true, "reading": "The user says r3.",
                "kind": "decision", "topic": "kpi-engine", "said_at": ap::watch::utc(said), "session": "fixture-session", "runtime": "fixture-cli"}),
        ),
        "request",
    );
    apply(
        "route_request",
        "route-r3",
        json!({"request": r3, "subject": intent}),
    );
    apply(
        "confirm_intent",
        "confirmed",
        json!({"intent": intent, "by": r3}),
    );
    // A Lead session of the intent's directory: one file write and one store read on 2026-11-10.
    let cwd = bed.work("task-a");
    bed.file(
        "accounts/claude-a/projects/p/s-lead.jsonl",
        &[
            msg("s-lead", "2026-11-10T09:20:00Z", &cwd, "e2"),
            synthetic(
                "s-lead",
                "2026-11-10T09:21:00Z",
                &cwd,
                "u-edit",
                "Edit",
                json!({"file_path": "/x"}),
            ),
            synthetic(
                "s-lead",
                "2026-11-10T09:22:00Z",
                &cwd,
                "u-search",
                "mcp__ont__ont_search",
                json!({}),
            ),
        ],
        "2026-11-10T09:30:01Z",
    );
    let run = |args: &[String]| -> (Option<i32>, Value) {
        let out = Command::new(&ap)
            .arg("measure")
            .args(args)
            .env_clear()
            .env("PATH", &path)
            .env("HOME", bed.dir.path("home"))
            .env("AP_DOOR_LOG", bed.dir.path("door.jsonl"))
            .env("AP_CALLS_LOG", "")
            .output()
            .unwrap();
        (
            out.status.code(),
            serde_json::from_slice(&out.stdout)
                .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr))),
        )
    };
    let mut sessions: Vec<String> = bed
        .args("2026-11-10")
        .iter()
        .map(|a| a.to_str().unwrap().to_owned())
        .collect();
    sessions.extend(["--store".to_owned(), store.clone()]);
    let (code, line) = run(&sessions);
    assert_eq!(
        (code, line["runs"]["recorded"].as_u64()),
        (Some(0), Some(1)),
        "{line}"
    );
    // The functions as the engine runs them.
    let v = ont_call(
        &["fn", "flow"],
        r#"{"parameters": {"intent": "widget", "since": "2026-11-04", "until": "2026-11-10"}}"#,
    );
    assert_eq!(v["function"], "flow", "{v}");
    let a = &v["answer"];
    assert_eq!(
        (
            a["merged"].as_u64(),
            a["units_stopped"].as_u64(),
            a["stops"].clone(),
            a["median_minutes"].clone()
        ),
        (Some(0), Some(0), json!({}), Value::Null),
        "{v}"
    );
    let v = ont_call(
        &["fn", "share"],
        r#"{"parameters": {"since": "2026-11-10", "until": "2026-11-10", "intent": "widget"}}"#,
    );
    assert_eq!(v["function"], "share", "{v}");
    let sessions = &v["answer"]["groups"][1];
    assert_eq!(sessions["group"], "sessions");
    assert_eq!(
        (
            sessions["runs"].as_u64(),
            sessions["file_writes"].as_u64(),
            sessions["store_reads"].as_u64(),
            sessions["read_share"].as_f64(),
            sessions["write_share"].as_f64()
        ),
        (Some(1), Some(1), Some(1), Some(100.0), Some(0.0)),
        "{v}"
    );
}

// spec: specs/ap/measure.md#R1
#[test]
fn ap_workspace_root_parametrizes_measure_sessions_defaults() {
    let bed = Bed::new();
    let cache = bed.dir.at("cache/sessions-cache.json");
    let mut f = Fake::new(&bed.dir);
    f.env.push((
        "AP_WORKSPACE_ROOT".into(),
        bed.dir.0.to_string_lossy().into_owned(),
    ));
    f.env.push((
        "AP_SESSIONS_CACHE".into(),
        cache.to_string_lossy().into_owned(),
    ));
    let cwd = bed.work("task-ws");
    bed.file(
        "home/.claude/projects/p/s-ws.jsonl",
        &[msg("s-ws", "2026-11-18T10:00:00Z", &cwd, "m-ws-1")],
        "2026-11-18T10:00:01Z",
    );
    // No `--work-root` or `--platforms-root`: defaults come from `AP_WORKSPACE_ROOT`!
    // Pass `--stage-dir` so the test never reads the real host's `/var/lib/agent-platform/*`.
    let args: Vec<OsString> = [
        "sessions",
        "--since",
        "2026-11-18",
        "--stage-dir",
        &bed.dir.path("units"),
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    let (v, status) = measure::run(&mut f, &args).unwrap();
    assert_eq!(status, 0, "{v}");
    assert_eq!(v["files"]["read"], 1, "{v}");
    assert_eq!(v["runs"]["measured"], 1, "{v}");
    assert!(cache.is_file(), "cache file written for AP_WORKSPACE_ROOT");
}

// spec: specs/ap/measure.md#R19
#[test]
fn the_hourly_timer_runs_the_sessions_pass_alone() {
    let service = include_str!("../../../deploy/ap-measure-sessions.service");
    let timer = include_str!("../../../deploy/ap-measure-sessions.timer");
    let lines: Vec<&str> = service.lines().collect();
    let steps: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("ExecStart="))
        .collect();
    assert_eq!(steps, ["ExecStart=/usr/local/bin/ap measure sessions"]);
    for l in [
        "Type=oneshot",
        "TimeoutStartSec=1800",
        "Slice=lanes.slice",
        "Nice=10",
        "CPUQuota=50%",
        "MemoryMax=2600M",
        "Environment=HOME=/root",
        "Environment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin",
        "Environment=ONT_ROLE=measure",
        "ProtectSystem=full",
        "NoNewPrivileges=yes",
        "ProtectKernelModules=yes",
        "ProtectKernelLogs=yes",
        "ProtectKernelTunables=yes",
        "ProtectControlGroups=yes",
        "ProtectHostname=yes",
        "LockPersonality=yes",
        "RestrictRealtime=yes",
        "RestrictSUIDSGID=yes",
        "SystemCallArchitectures=native",
    ] {
        assert_eq!(lines.iter().filter(|x| **x == l).count(), 1, "{l}");
    }
    let timer: Vec<&str> = timer.lines().collect();
    assert_eq!(
        timer
            .iter()
            .filter(|l| l.starts_with("OnCalendar="))
            .collect::<Vec<_>>(),
        [&"OnCalendar=*-*-* 02/4:52:10 UTC"]
    );
    assert!(timer.contains(&"WantedBy=timers.target"));
    assert!(!timer.iter().any(|l| l.starts_with("Persistent=")));
    // It is the one timer of `ap measure`: no nightly pair, and no other unit file of deploy/ runs a pass.
    let deploy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    assert!(!deploy.join("ap-measure.service").exists());
    assert!(!deploy.join("ap-measure.timer").exists());
    for e in std::fs::read_dir(&deploy).unwrap() {
        let path = e.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if !(name.ends_with(".service") || name.ends_with(".timer")) {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("measure kpis"), "{name}");
        if !name.starts_with("ap-measure-sessions.") {
            assert!(!text.contains("ap measure"), "{name}");
        }
    }
}

/// The asks of `cost` and `share` whose reads the paging tests compare: by role, by intent, of one intent.
fn paged_asks() -> Vec<(&'static str, Value)> {
    let w = |extra: Value| {
        let mut p = json!({"since": "2026-11-16", "until": "2026-11-22"});
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        p
    };
    vec![
        ("cost", w(json!({}))),
        ("cost", w(json!({"by": "intent"}))),
        ("cost", w(json!({"intent": "gadget"}))),
        ("share", w(json!({}))),
        ("share", w(json!({"intent": "gadget"}))),
    ]
}
/// Whether the ask `p` of `name` reads the units: cost with an intent or by intent, share with an intent.
fn reads_units(name: &str, p: &Value) -> bool {
    p.get("intent").is_some() || (name == "cost" && p["by"] == "intent")
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
// spec: specs/ap/measure.md#R12
#[test]
fn cost_and_share_read_pages_of_a_thousand_halving() {
    let bed = Bed::new();
    let mut base = cost_store(&bed);
    let mut f = cost_store(&bed);
    f.paging = true;
    f.halve("run", true);
    f.halve("unit", false);
    let running_q = json!({"all": [{"eq": ["status", "running"]}]});
    let ended_q = json!({"all": [{"ge": ["ended_at", "2026-11-15"]}]});
    for (name, p) in paged_asks() {
        let want = measure::answer(&mut base, name, STORE, &p).unwrap();
        f.calls.clear();
        f.bounds.clear();
        assert_eq!(
            measure::answer(&mut f, name, STORE, &p).unwrap(),
            want,
            "{name} {p}"
        );
        // `cost` and `share` never scan all runs without a `where` filter.
        assert!(f.reads("run", false).is_empty(), "{name}");
        let run_reads = f.reads("run", true);
        assert!(
            run_reads
                .iter()
                .all(|(b, ms)| b.get("where").is_some() && *ms == 5_000)
        );
        for (query, want_keys) in [
            (&running_q, vec!["r-batch-open"]),
            (
                &ended_q,
                vec!["r-batch", "r-cold", "r-impl", "r-lead", "r-ver", "r-writer"],
            ),
        ] {
            let reads: Vec<&(Value, u64)> = run_reads
                .iter()
                .filter(|(b, _)| b["where"] == *query)
                .collect();
            assert_eq!(reads[0].0["object_type"], "run");
            assert_eq!(reads[0].0["limit"], 1000);
            assert!(reads[0].0["select"].is_array(), "{name} run");
            let limits: Vec<u64> = reads
                .iter()
                .map(|(b, _)| b["limit"].as_u64().unwrap())
                .collect();
            let mut want_limits = HALVED[..9].to_vec();
            want_limits.extend(std::iter::repeat_n(1, want_keys.len()));
            assert_eq!(limits, want_limits, "{name} {query}");
            let continuations: Vec<Value> = reads[9..]
                .iter()
                .map(|(b, _)| b["continuation"].clone())
                .collect();
            let mut want_continuations = vec![Value::Null];
            want_continuations.extend(want_keys[..want_keys.len() - 1].iter().map(|k| json!(k)));
            assert_eq!(continuations, want_continuations, "{name} {query}");
        }
        let unit_reads = f.reads("unit", false);
        if !reads_units(name, &p) {
            assert!(unit_reads.is_empty(), "{name} {p}");
        } else {
            let keys = f.keys("unit");
            assert!(keys.len() > 1);
            assert_eq!(unit_reads[0].0["object_type"], "unit");
            assert_eq!(unit_reads[0].0["limit"], 1000);
            assert!(unit_reads[0].0["select"].is_array(), "{name} unit");
            let limits: Vec<u64> = unit_reads
                .iter()
                .map(|(b, _)| b["limit"].as_u64().unwrap())
                .collect();
            let mut want_limits = HALVED[..9].to_vec();
            want_limits.extend(std::iter::repeat_n(1, keys.len()));
            assert_eq!(limits, want_limits, "{name} unit");
            let continuations: Vec<Value> = unit_reads[9..]
                .iter()
                .map(|(b, _)| b["continuation"].clone())
                .collect();
            let mut want_continuations = vec![Value::Null];
            want_continuations.extend(keys[..keys.len() - 1].iter().map(|k| json!(k)));
            assert_eq!(continuations, want_continuations, "{name} unit");
            assert!(
                unit_reads
                    .iter()
                    .all(|(b, ms)| b.get("where").is_none() && *ms == 5_000)
            );
        }
    }
    assert_eq!(f.applies().len(), 0, "a function applies nothing");
    // At the limit 1 the failure is returned: exit 3, run reads asked from 1000 halved down to 1.
    for cause in ["output_too_large", "timeout"] {
        for name in ["cost", "share"] {
            let mut g = cost_store(&bed);
            g.fail
                .extend(HALVED.iter().map(|l| ("run", true, *l, cause)));
            let e = measure::answer(&mut g, name, STORE, &paged_asks()[0].1).unwrap_err();
            assert_eq!(
                (e.code, e.detail["cause"].as_str(), measure::exit_of(&e)),
                ("process_failed", Some(cause), 3),
                "{name}"
            );
            let limits: Vec<u64> = (g.reads("run", true).iter())
                .map(|(b, _)| b["limit"].as_u64().unwrap())
                .collect();
            if name == "cost" {
                // Wave 1 `ont read` carries both `running` and `ended` at 1000 before falling back.
                let mut want = vec![1000];
                want.extend_from_slice(&HALVED);
                assert_eq!(limits, want, "{name} {cause}");
            } else {
                assert_eq!(limits, HALVED, "{name} {cause}");
            }
        }
    }
    // Another failure of the call is returned at once, as on the base.
    for name in ["cost", "share"] {
        let mut g = cost_store(&bed);
        g.fail.push(("run", true, 1000, "spawn"));
        let e = measure::answer(&mut g, name, STORE, &paged_asks()[0].1).unwrap_err();
        assert_eq!((e.code, measure::exit_of(&e)), ("process_failed", 3));
        if name == "cost" {
            // One `ont read` call failed immediately without retrying.
            assert_eq!(g.calls.len(), 1, "{name}");
            assert_eq!(g.calls[0].0[0], "read", "{name}");
        } else {
            assert_eq!(g.reads("run", true).len(), 1, "{name}");
        }
    }
}

// spec: specs/ap/measure.md#R9
#[test]
fn cost_and_share_count_an_unqualified_page() {
    let bed = Bed::new();
    let mut base = cost_store(&bed);
    let mut f = cost_store(&bed);
    // Every page of the runs and units is unqualified, one object a page.
    f.paging = true;
    f.unqualified = vec![("run", true), ("unit", false)];
    f.halve("run", true);
    f.halve("unit", false);
    for (name, p) in paged_asks() {
        let want = measure::answer(&mut base, name, STORE, &p).unwrap();
        f.calls.clear();
        f.bounds.clear();
        assert_eq!(
            measure::answer(&mut f, name, STORE, &p).unwrap(),
            want,
            "{name} {p}"
        );
        // Two filtered searches (running + ended_at >= floor), each halving 9 times.
        assert_eq!(f.reads("run", true).len(), 18 + f.keys("run").len());
    }
}

// Fails on origin/main because cost and share send a `where` filter with `any` and no equality
// or range leaf under `all`, so `ont search` refuses past 10,000 heads instead of paging.
// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
// spec: specs/ap/measure.md#R12
#[test]
fn cost_and_share_filter_runs_in_program_matching_old_filter() {
    let bed = Bed::new();
    let mut full = Fake::new(&bed.dir);
    let mut filtered = Fake::new(&bed.dir);
    let day = |d: &str, micros: i64, reads: u64| {
        json!({"day": d, "messages": 1, "usd_micros": micros, "refusals": 0, "file_reads": reads,
            "file_writes": 0, "store_reads": reads, "store_writes": 0})
    };
    let floor = "2026-11-15";
    let old_filter = json!({"any": [{"ge": ["ended_at", floor]}, {"ge": ["started_at", floor]}, {"unresolved": "ended_at"}]});
    let runs = [
        (
            "r-closed-before",
            json!({"role": "implementer", "runtime": "claude", "model": OPUS, "status": "closed",
                "started_at": "2026-11-10T00:00:00Z", "ended_at": "2026-11-14T23:59:59Z",
                "measured_at": "2026-11-15T00:00:00Z", "days": [day("2026-11-16", 1_000_000, 1)]}),
        ),
        (
            "r-span",
            json!({"role": "implementer", "runtime": "claude", "model": OPUS, "status": "closed",
                "started_at": "2026-11-14T23:00:00Z", "ended_at": "2026-11-15T00:00:01Z",
                "measured_at": "2026-11-15T01:00:00Z", "days": [day("2026-11-16", 2_000_000, 2)]}),
        ),
        (
            "r-after",
            json!({"role": "reviewer", "runtime": "claude", "model": OPUS, "status": "closed",
                "started_at": "2026-11-15T01:00:00Z", "ended_at": "2026-11-15T02:00:00Z",
                "measured_at": "2026-11-15T02:00:00Z", "days": [day("2026-11-16", 3_000_000, 3)]}),
        ),
        (
            "r-running-before",
            json!({"role": "verifier", "runtime": "claude", "model": OPUS, "status": "running",
                "started_at": "2026-11-10T00:00:00Z",
                "days": [day("2026-11-16", 4_000_000, 4)]}),
        ),
        (
            "r-running-after",
            json!({"role": "lead", "runtime": "claude", "model": OPUS, "status": "running",
                "started_at": "2026-11-15T03:00:00Z",
                "days": [day("2026-11-16", 5_000_000, 5)]}),
        ),
    ];
    for (key, row) in runs {
        full.put("run", key, row.clone());
        if matches_filter(&row, &old_filter) {
            filtered.put("run", key, row);
        }
    }
    // Sanity: only `r-closed-before` is excluded by the old filter.
    assert_eq!(
        filtered.keys("run"),
        vec!["r-after", "r-running-after", "r-running-before", "r-span"]
    );
    let running_q = json!({"all": [{"eq": ["status", "running"]}]});
    let ended_q = json!({"all": [{"ge": ["ended_at", floor]}]});
    let p = json!({"since": "2026-11-16", "until": "2026-11-18"});
    for name in ["cost", "share"] {
        full.calls.clear();
        let got = measure::answer(&mut full, name, STORE, &p).unwrap();
        let want = measure::answer(&mut filtered, name, STORE, &p).unwrap();
        assert_eq!(got, want, "{name}");
        assert!(full.reads("run", false).is_empty(), "{name}");
        let reads = full.reads("run", true);
        assert_eq!(reads.len(), 2, "{name}");
        assert_eq!(
            reads
                .iter()
                .filter(|(b, _)| b["where"] == running_q)
                .count(),
            1,
            "{name}"
        );
        assert_eq!(
            reads.iter().filter(|(b, _)| b["where"] == ended_q).count(),
            1,
            "{name}"
        );
        for (b, _) in &reads {
            let sel = b["select"].as_array().unwrap();
            assert!(sel.contains(&json!("started_at")), "{name}: {sel:?}");
            assert!(sel.contains(&json!("ended_at")), "{name}: {sel:?}");
        }
    }
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
// spec: specs/ap/measure.md#R12
#[test]
fn r9_cost_share_and_flow_accept_rfc3339_windows() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);

    // Midnight UTC RFC 3339 matches plain YYYY-MM-DD for cost, share, and flow.
    let cost_day = cost(
        &mut f,
        json!({"since": "2026-11-16", "until": "2026-11-22"}),
    );
    let cost_rfc = cost(
        &mut f,
        json!({"since": "2026-11-16T00:00:00Z", "until": "2026-11-22T00:00:00Z"}),
    );
    assert_eq!(cost_rfc, cost_day);

    let share_day = measure::answer(
        &mut f,
        "share",
        STORE,
        &json!({"since": "2026-11-16", "until": "2026-11-17"}),
    )
    .unwrap();
    let share_rfc = measure::answer(
        &mut f,
        "share",
        STORE,
        &json!({"since": "2026-11-16T00:00:00Z", "until": "2026-11-17T10:30:00Z"}),
    )
    .unwrap();
    assert_eq!(share_rfc, share_day);

    // Mid-day RFC 3339 until in cost advances exclusive until to the next UTC day so that day counts.
    let cost_mid = cost(
        &mut f,
        json!({"since": "2026-11-16T00:00:00Z", "until": "2026-11-17T10:30:00Z"}),
    );
    assert_eq!(cost_mid["since"], "2026-11-16");
    assert_eq!(cost_mid["until"], "2026-11-18");
    assert_eq!(cost_mid["total_usd"], 10.0);
    assert_eq!(cost_mid["merged"], 1);

    // Offset and fractional seconds normalize to UTC before day boundaries.
    let cost_offset = cost(
        &mut f,
        json!({"since": "2026-11-16T09:00:00.250+09:00", "until": "2026-11-17T19:30:00+09:00"}),
    );
    assert_eq!(cost_offset, cost_mid);

    // Same-day mid-day window includes that day in cost, while equal instants stay empty.
    let same_day = cost(
        &mut f,
        json!({"since": "2026-11-16T00:00:00Z", "until": "2026-11-16T10:30:00Z"}),
    );
    assert_eq!(
        (same_day["since"].as_str(), same_day["until"].as_str()),
        (Some("2026-11-16"), Some("2026-11-17"))
    );
    assert_eq!(same_day["total_usd"], 7.0);

    let empty = cost(
        &mut f,
        json!({"since": "2026-11-16T10:30:00Z", "until": "2026-11-16T10:30:00Z"}),
    );
    assert_eq!(
        (empty["since"].as_str(), empty["until"].as_str()),
        (Some("2026-11-16"), Some("2026-11-16"))
    );
    assert_eq!(empty["total_usd"], 0.0);

    // Flow also accepts RFC 3339 inputs.
    let flow_rfc = measure::answer(
        &mut f,
        "flow",
        STORE,
        &json!({"intent": "gadget", "since": "2026-11-16T00:00:00Z", "until": "2026-11-17T10:30:00Z"}),
    )
    .unwrap();
    assert_eq!(flow_rfc["merged"], 1);

    // Invalid RFC 3339 inputs are still refused invalid_input (exit 2).
    for (p, field) in [
        (
            json!({"since": "2026-11-16T00:00:00", "until": "2026-11-17T00:00:00Z"}),
            "since",
        ),
        (
            json!({"since": "2026-11-16T00:00:00Z", "until": "2026-11-17T25:00:00Z"}),
            "until",
        ),
        (
            json!({"since": "2026-11-17T10:30:00Z", "until": "2026-11-17T10:00:00Z"}),
            "until",
        ),
        (
            json!({"since": "2026-08-01T00:00:00Z", "until": "2026-11-01T00:00:01Z"}),
            "until",
        ),
    ] {
        let e = measure::answer(&mut f, "cost", STORE, &p).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str(), measure::exit_of(&e)),
            ("invalid_input", field, 2),
            "{p}"
        );
    }
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn cost_answer_is_byte_equal_across_all_by_values_and_intent() {
    let bed = Bed::new();
    let mut f = cost_store(&bed);
    f.put(
        "intent",
        "gadget",
        json!({"status": "confirmed", "lead_session": "lead-s1"}),
    );
    f.put(
        "run",
        "r-lead-sess",
        json!({
            "role": "lead", "runtime": "agy", "model": "gemini-4-neon-high", "account": "acct-a",
            "session": "lead-s1", "status": "closed",
            "started_at": "2026-11-16T08:00:00Z", "ended_at": "2026-11-16T09:00:00Z",
            "measured_at": "2026-11-16T10:00:00Z",
            "input_tokens": 1000, "cache_read_tokens": 5000, "cache_write_tokens": 500, "output_tokens": 200,
            "days": [{"day": "2026-11-16", "messages": 4, "usd_micros": 2_000_000, "refusals": 1,
                "file_reads": 0, "file_writes": 0, "store_reads": 0, "store_writes": 0}],
        }),
    );
    f.put(
        "run",
        "r-sub",
        json!({
            "role": "subagent", "runtime": "agy", "model": "gemini-4-neon-high", "account": "acct-b",
            "status": "closed", "intent": oid("intent", "gadget"),
            "started_at": "2026-11-16T12:00:00Z", "ended_at": "2026-11-16T12:10:00Z",
            "measured_at": "2026-11-16T13:00:00Z",
            "days": [{"day": "2026-11-16", "messages": 2, "usd_micros": 500_000, "refusals": 0,
                "file_reads": 0, "file_writes": 0, "store_reads": 0, "store_writes": 0}],
        }),
    );
    f.put(
        "merge",
        "m-landed",
        json!({"outcome": "landed", "intent": oid("intent", "gadget"), "closed_at": "2026-11-17T11:00:00Z"}),
    );
    let cases = [
        (
            "role",
            json!({"since": "2026-11-16", "until": "2026-11-22", "by": "role"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"role","groups":[{"key":"implementer","messages":2,"runs":1,"usd":3.0},{"key":"lead","messages":8,"runs":2,"usd":7.0},{"key":"subagent","messages":2,"runs":1,"usd":0.5},{"key":"verifier","messages":2,"runs":1,"usd":1.0},{"key":"writer","messages":2,"runs":1,"usd":1.0}],"intent":null,"landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":58.3,"merged":1,"since":"2026-11-16","total_usd":12.5,"unmeasured":4,"until":"2026-11-22","usd_a_landed_pr":12.5,"usd_a_pr":12.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":4.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":1.0}"#,
        ),
        (
            "intent",
            json!({"since": "2026-11-16", "until": "2026-11-22", "by": "intent"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"intent","groups":[{"key":"gadget","messages":8,"runs":3,"usd":8.5},{"key":null,"messages":8,"runs":3,"usd":4.0}],"intent":null,"landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":58.3,"merged":1,"since":"2026-11-16","total_usd":12.5,"unmeasured":4,"until":"2026-11-22","usd_a_landed_pr":12.5,"usd_a_pr":12.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":4.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":1.0}"#,
        ),
        (
            "unit",
            json!({"since": "2026-11-16", "until": "2026-11-22", "by": "unit"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"unit","groups":[{"key":"u1","messages":2,"runs":1,"usd":3.0},{"key":"u2","messages":2,"runs":1,"usd":1.0},{"key":null,"messages":12,"runs":4,"usd":8.5}],"intent":null,"landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":58.3,"merged":1,"since":"2026-11-16","total_usd":12.5,"unmeasured":4,"until":"2026-11-22","usd_a_landed_pr":12.5,"usd_a_pr":12.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":4.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":1.0}"#,
        ),
        (
            "day",
            json!({"since": "2026-11-16", "until": "2026-11-22", "by": "day"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"day","groups":[{"key":"2026-11-16","messages":10,"runs":4,"usd":9.5},{"key":"2026-11-17","messages":6,"runs":3,"usd":3.0}],"intent":null,"landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":58.3,"merged":1,"since":"2026-11-16","total_usd":12.5,"unmeasured":4,"until":"2026-11-22","usd_a_landed_pr":12.5,"usd_a_pr":12.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":4.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":1.0}"#,
        ),
        (
            "runtime",
            json!({"since": "2026-11-16", "until": "2026-11-22", "by": "runtime"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"runtime","groups":[{"key":"agy","messages":6,"runs":2,"usd":2.5},{"key":"claude","messages":10,"runs":4,"usd":10.0}],"intent":null,"landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":58.3,"merged":1,"since":"2026-11-16","total_usd":12.5,"unmeasured":4,"until":"2026-11-22","usd_a_landed_pr":12.5,"usd_a_pr":12.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":4.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":1.0}"#,
        ),
        (
            "account",
            json!({"since": "2026-11-16", "until": "2026-11-22", "by": "account"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"account","groups":[{"key":"acct-a","messages":4,"runs":1,"usd":2.0},{"key":"acct-b","messages":2,"runs":1,"usd":0.5},{"key":null,"messages":10,"runs":4,"usd":10.0}],"intent":null,"landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":58.3,"merged":1,"since":"2026-11-16","total_usd":12.5,"unmeasured":4,"until":"2026-11-22","usd_a_landed_pr":12.5,"usd_a_pr":12.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":4.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":1.0}"#,
        ),
        (
            "with_intent",
            json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"role","groups":[{"key":"implementer","messages":2,"runs":1,"usd":3.0},{"key":"lead","messages":8,"runs":2,"usd":7.0},{"key":"subagent","messages":2,"runs":1,"usd":0.5}],"intent":"gadget","landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":70.0,"merged":1,"since":"2026-11-16","total_usd":10.5,"unmeasured":1,"until":"2026-11-22","usd_a_landed_pr":10.5,"usd_a_pr":10.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":3.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":0.0}"#,
        ),
        (
            "by_intent_with_intent",
            json!({"since": "2026-11-16", "until": "2026-11-22", "by": "intent", "intent": "gadget"}),
            r#"{"api":{"reserved_usd":0.25,"settled_usd":1.5},"by":"intent","groups":[{"key":"gadget","messages":12,"runs":4,"usd":10.5}],"intent":"gadget","landed":1,"lead_context_tokens_a_landed_pr":6500.0,"lead_refusals_a_pr":4.0,"lead_share":70.0,"merged":1,"since":"2026-11-16","total_usd":10.5,"unmeasured":1,"until":"2026-11-22","usd_a_landed_pr":10.5,"usd_a_pr":10.5,"usd_lead_a_pr":7.0,"usd_stages_a_pr":3.0,"usd_subagent_a_pr":0.5,"usd_writer_a_pr":0.0}"#,
        ),
    ];
    for (label, p, want) in cases {
        f.calls.clear();
        let got = serde_json::to_string(&cost(&mut f, p)).unwrap();
        assert_eq!(got, want, "byte mismatch for {label}");
        assert_eq!(f.calls.len(), 1, "expected 1 batched ont read for {label}");
        assert_eq!(f.calls[0].0[0], "read", "expected ont read for {label}");
    }
}

fn cost_fallback_fixture(bed: &Bed) -> Fake {
    let mut f = cost_store(bed);
    f.put(
        "intent",
        "gadget",
        json!({"status": "confirmed", "lead_session": "lead-s1"}),
    );
    f.put(
        "merge",
        "m-landed",
        json!({"outcome": "landed", "intent": oid("intent", "gadget"), "closed_at": "2026-11-17T11:00:00Z"}),
    );
    f
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn cost_read_list_whole_busy_falls_back() {
    let bed = Bed::new();
    let ask = json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"});
    let good_bytes =
        serde_json::to_string(&cost(&mut cost_fallback_fixture(&bed), ask.clone())).unwrap();
    let mut f = cost_fallback_fixture(&bed);
    f.read_list_refuse = Some("store_busy");
    let got = serde_json::to_string(&cost(&mut f, ask)).unwrap();
    assert_eq!(got, good_bytes);
    assert_eq!(f.calls[0].0[0], "read");
    assert!(f.calls[1..].iter().all(|(a, _)| a[0] != "read"));
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn cost_read_list_unknown_falls_back() {
    let bed = Bed::new();
    let ask = json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"});
    let good_bytes =
        serde_json::to_string(&cost(&mut cost_fallback_fixture(&bed), ask.clone())).unwrap();
    let mut f = cost_fallback_fixture(&bed);
    f.read_list_refuse = Some("invalid_argument");
    let got = serde_json::to_string(&cost(&mut f, ask)).unwrap();
    assert_eq!(got, good_bytes);
    assert_eq!(f.calls[0].0[0], "read");
    assert!(f.calls[1..].iter().all(|(a, _)| a[0] != "read"));
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn cost_read_list_item_timeout_and_busy_fall_back() {
    let bed = Bed::new();
    let ask = json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"});
    let good_bytes =
        serde_json::to_string(&cost(&mut cost_fallback_fixture(&bed), ask.clone())).unwrap();
    for (op, code) in [("log", "read_list_timeout"), ("search", "store_busy")] {
        let mut f = cost_fallback_fixture(&bed);
        f.item_refuse.push((op, code));
        let got = serde_json::to_string(&cost(&mut f, ask.clone())).unwrap();
        assert_eq!(got, good_bytes, "item {op} {code}");
        assert!(f.calls.iter().any(|(a, _)| a[0] == op), "item {op} {code}");
    }
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn cost_single_search_retries_once_on_store_busy() {
    let bed = Bed::new();
    let ask = json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"});
    let good_bytes =
        serde_json::to_string(&cost(&mut cost_fallback_fixture(&bed), ask.clone())).unwrap();
    let mut f = cost_fallback_fixture(&bed);
    f.item_refuse.push(("search", "store_busy"));
    f.single_busy.push(("search", Some("merge"), 1));
    let got = serde_json::to_string(&cost(&mut f, ask.clone())).unwrap();
    assert_eq!(got, good_bytes, "single search busy once");
    assert_eq!(
        f.calls
            .iter()
            .filter(|(a, b)| a[0] == "search" && b["object_type"] == "merge")
            .count(),
        2
    );

    let mut f = cost_fallback_fixture(&bed);
    f.item_refuse.push(("search", "store_busy"));
    f.single_busy.push(("search", Some("merge"), 2));
    let e = measure::answer(&mut f, "cost", STORE, &ask).unwrap_err();
    assert_eq!(
        (e.code, e.detail["code"].as_str()),
        ("store_refused", Some("store_busy"))
    );
    assert_eq!(
        f.calls
            .iter()
            .filter(|(a, b)| a[0] == "search" && b["object_type"] == "merge")
            .count(),
        2
    );
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn cost_single_log_retries_twice_on_store_busy() {
    let bed = Bed::new();
    let ask = json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"});
    let good_bytes =
        serde_json::to_string(&cost(&mut cost_fallback_fixture(&bed), ask.clone())).unwrap();
    let mut f = cost_fallback_fixture(&bed);
    f.item_refuse.push(("log", "store_busy"));
    f.single_busy.push(("log", None, 2));
    let got = serde_json::to_string(&cost(&mut f, ask)).unwrap();
    assert_eq!(got, good_bytes);
    assert_eq!(f.calls.iter().filter(|(a, _)| a[0] == "log").count(), 3);
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn cost_read_list_not_granted_passes_through() {
    let bed = Bed::new();
    let ask = json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"});
    let mut f = cost_fallback_fixture(&bed);
    f.read_list_refuse = Some("not_granted");
    let e = measure::answer(&mut f, "cost", STORE, &ask).unwrap_err();
    assert_eq!(
        (e.code, e.detail["code"].as_str()),
        ("store_refused", Some("not_granted"))
    );
    assert_eq!(f.calls.len(), 1);

    let mut f = cost_fallback_fixture(&bed);
    f.item_refuse.push(("search", "not_granted"));
    let e = measure::answer(&mut f, "cost", STORE, &ask).unwrap_err();
    assert_eq!(
        (e.code, e.detail["code"].as_str()),
        ("store_refused", Some("not_granted"))
    );
    assert_eq!(f.calls.len(), 1);
}

// spec: specs/ap/measure.md#R9
// spec: specs/ap/measure.md#R10
#[test]
fn r10_cost_uses_date_filtered_queries_and_finishes_14_day_window_under_3s() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put("intent", "lc", json!({"status": "confirmed"}));
    // Seed 500 historical runs outside the 14-day window (2026-12-08..2026-12-22).
    for i in 0..500 {
        f.put(
            "run",
            &format!("old-{i:04}"),
            json!({
                "role": "implementer",
                "runtime": "claude",
                "model": OPUS,
                "status": "closed",
                "started_at": "2026-11-01T10:00:00Z",
                "ended_at": "2026-11-01T10:05:00Z",
                "measured_at": "2026-11-01T11:00:00Z",
                "days": [{"day": "2026-11-01", "messages": 2, "usd_micros": 9_000_000, "refusals": 0, "file_reads": 1, "file_writes": 0, "store_reads": 1, "store_writes": 0}],
            }),
        );
    }
    // In-window run and cross-boundary run (ended_at 1 day before since, day flushed on since).
    f.put(
        "run",
        "in-1",
        json!({
            "role": "implementer",
            "runtime": "agy",
            "model": "gemini-4-neon-high",
            "status": "closed",
            "started_at": "2026-12-10T10:00:00Z",
            "ended_at": "2026-12-10T10:15:00Z",
            "measured_at": "2026-12-10T11:00:00Z",
            "days": [{"day": "2026-12-10", "messages": 4, "usd_micros": 2_500_000, "refusals": 0, "file_reads": 1, "file_writes": 0, "store_reads": 3, "store_writes": 0}],
        }),
    );
    f.put(
        "run",
        "edge-1",
        json!({
            "role": "reviewer",
            "runtime": "claude",
            "model": OPUS,
            "status": "closed",
            "started_at": "2026-12-07T23:50:00Z",
            "ended_at": "2026-12-07T23:55:00Z",
            "measured_at": "2026-12-08T01:00:00Z",
            "days": [{"day": "2026-12-08", "messages": 1, "usd_micros": 500_000, "refusals": 0, "file_reads": 0, "file_writes": 0, "store_reads": 0, "store_writes": 0}],
        }),
    );
    // Run started after until whose days entry falls in-window (e.g., later start_run measuring an earlier transcript).
    f.put(
        "run",
        "late-start",
        json!({
            "role": "implementer",
            "runtime": "claude",
            "model": OPUS,
            "status": "closed",
            "started_at": "2026-12-25T10:00:00Z",
            "ended_at": "2026-12-25T10:05:00Z",
            "measured_at": "2026-12-25T10:06:00Z",
            "days": [{"day": "2026-12-10", "messages": 1, "usd_micros": 1_000_000, "refusals": 0, "file_reads": 0, "file_writes": 0, "store_reads": 1, "store_writes": 0}],
        }),
    );
    f.put(
        "merge",
        "m-old",
        json!({"outcome": "landed", "closed_at": "2026-11-10T10:00:00Z"}),
    );
    f.put(
        "merge",
        "m-in",
        json!({"outcome": "landed", "closed_at": "2026-12-15T12:00:00Z"}),
    );
    f.put(
        "unit",
        "u-old",
        json!({"state": "merged", "intent": oid("intent", "lc"), "class": "plain"}),
    );
    f.put(
        "unit",
        "u-in",
        json!({"state": "merged", "intent": oid("intent", "lc"), "class": "plain"}),
    );
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-11-10T10:00:00Z", "parameters": {"unit": oid("unit", "u-old")}}));
    f.log.push(json!({"action_type": "merge_unit", "submitted_at": "2026-12-15T12:00:00Z", "parameters": {"unit": oid("unit", "u-in")}}));

    let started = std::time::Instant::now();
    let v = cost(
        &mut f,
        json!({"since": "2026-12-08", "until": "2026-12-22"}),
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "14-day cost took {elapsed:?}"
    );
    assert_eq!(v["total_usd"], 4.0);
    assert_eq!(v["merged"], 1);
    assert_eq!(v["landed"], 1);

    // Verify date-filtered queries (running counted apart) and zero full-store indicators scan.
    let running_q = json!({"all": [{"eq": ["status", "running"]}]});
    let ended_q = json!({"all": [{"ge": ["ended_at", "2026-12-07"]}]});
    assert!(
        f.reads("run", false).is_empty(),
        "cost must not scan all runs"
    );
    let run_reads = f.reads("run", true);
    assert_eq!(run_reads.len(), 2);
    assert_eq!(
        run_reads
            .iter()
            .filter(|(b, _)| b["where"] == running_q)
            .count(),
        1
    );
    assert_eq!(
        run_reads
            .iter()
            .filter(|(b, _)| b["where"] == ended_q)
            .count(),
        1
    );
    assert!(
        f.reads("merge", false).is_empty(),
        "cost must not scan all merges"
    );
    assert_eq!(f.reads("merge", true).len(), 1);
    assert!(
        f.reads("review", false).is_empty() && f.reads("review", true).is_empty(),
        "cost must not invoke indicators review scan"
    );
    let mut log_calls: Vec<&Value> = vec![];
    for (a, b) in &f.calls {
        if a[0] == "log" {
            log_calls.push(b);
        } else if a[0] == "read" {
            for item in b["reads"].as_array().into_iter().flatten() {
                if item["op"] == "log" {
                    log_calls.push(&item["request"]);
                }
            }
        }
    }
    assert_eq!(
        f.calls.len(),
        1,
        "all cost first-page reads fit in 1 ont read"
    );
    assert_eq!(f.calls[0].0[0], "read");
    assert_eq!(log_calls.len(), 1);
    assert_eq!(log_calls[0]["action_type"], "merge_unit");
    assert_eq!(log_calls[0]["domain"], "work");
    assert_eq!(log_calls[0]["since"], "2026-12-08T00:00:00Z");
    assert_eq!(log_calls[0]["until"], "2026-12-22T00:00:00Z");

    // Verify share also uses date-filtered and running run queries with select projection.
    f.calls.clear();
    let sv = measure::answer(
        &mut f,
        "share",
        STORE,
        &json!({"since": "2026-12-08", "until": "2026-12-21"}),
    )
    .unwrap();
    assert_eq!(sv["groups"][0]["runs"], 3);
    assert!(
        f.reads("run", false).is_empty(),
        "share must not scan all runs"
    );
    let share_reads = f.reads("run", true);
    assert_eq!(share_reads.len(), 2);
    assert_eq!(
        share_reads
            .iter()
            .filter(|(b, _)| b["where"] == running_q)
            .count(),
        1
    );
    assert_eq!(
        share_reads
            .iter()
            .filter(|(b, _)| b["where"] == ended_q)
            .count(),
        1
    );
    assert!(share_reads.iter().all(|(b, _)| b["select"].is_array()));
}

// spec: specs/ap/measure.md#R6
#[test]
fn sessions_pass_reads_runs_by_a_thousand_halving() {
    let bed = Bed::new();
    let cwd = bed.work("task-a");
    let session = |name: &str, at: &str| {
        bed.file(
            &format!("accounts/claude-a/projects/p/{name}.jsonl"),
            &[msg(name, at, &cwd, &format!("m-{name}"))],
            "2026-11-19T10:00:01Z",
        );
    };
    let mut base = Fake::new(&bed.dir);
    let mut f = Fake::new(&bed.dir);
    for (g, cache) in [
        (&mut base, "cache/base.json"),
        (&mut f, "cache/halved.json"),
    ] {
        g.env
            .push(("AP_SESSIONS_CACHE".into(), bed.dir.path(cache)));
        g.put("run", "act-codex", json!({"role": "implementer", "runtime": "codex", "model": "gpt-6.1-sol", "status": "closed", "started_at": "2026-11-18T10:00:00Z"}));
    }
    session("s-one", "2026-11-18T10:00:00Z");
    session("s-two", "2026-11-18T11:00:00Z");
    bed.pass(&mut base, "2026-11-18");
    bed.pass(&mut f, "2026-11-18");
    session("s-three", "2026-11-19T10:00:00Z");
    let want = bed.pass(&mut base, "2026-11-18");
    f.calls.clear();
    f.bounds.clear();
    f.paging = true;
    f.halve("run", true);
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line, want);
    assert_eq!(line["failed"], json!({}));
    assert_eq!(f.runs(), base.runs());
    // The runs of the measured runtimes are read with their filter from 1,000 a page, halved down to 1.
    let reads = f.reads("run", true);
    assert_eq!(
        reads[0].0,
        json!({"object_type": "run", "where": {"all": [{"in": ["runtime", ["claude", "agy", "codex"]]}]}, "limit": 1000})
    );
    let limits: Vec<u64> = reads
        .iter()
        .map(|(b, _)| b["limit"].as_u64().unwrap())
        .collect();
    let mut want_limits = HALVED[..9].to_vec();
    want_limits.extend([1, 1, 1]);
    assert_eq!(limits, want_limits);
    // Its intents keep their page of 15.
    assert!((f.reads("intent", false).iter()).all(|(b, _)| b["limit"] == 15));
    // An unqualified page is refused as on the base: exit 3, nothing applied.
    let mut g = Fake::new(&bed.dir);
    g.env.push((
        "AP_SESSIONS_CACHE".into(),
        bed.dir.path("cache/refused.json"),
    ));
    g.unqualified = vec![("run", true)];
    let e = measure::run(&mut g, &bed.args("2026-11-18")).unwrap_err();
    assert_eq!(
        (e.code, measure::exit_of(&e)),
        ("store_answer_unqualified", 3)
    );
    assert!(g.applies().is_empty());
}

// spec: specs/ap/measure.md#R2
// spec: specs/ap/measure.md#R3
// spec: specs/ap/measure.md#R6
#[test]
fn multi_runtime_and_pages_run_json_are_measured_directly() {
    assert!(
        measure::STAGE_DIRS.contains(&"/var/lib/agent-platform/pages"),
        "default stage dirs include pages/"
    );
    let bed = Bed::new();
    std::fs::create_dir_all(bed.dir.at("pages")).unwrap();
    let mut f = Fake::new(&bed.dir);
    let elsewhere = bed.dir.path("elsewhere");

    let write_stage = |rel: &str, body: Value| -> String {
        let path = bed.dir.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body.to_string()).unwrap();
        path.to_str().unwrap().to_owned()
    };

    // 1. Existing AGY implementer run in units/ with tokens -> measured directly via .run.json.
    let agy_rec = write_stage(
        "units/u-agy/1.implementer.md.run.json",
        json!({
            "role": "implementer",
            "runtime": "agy",
            "model": "gemini-4-neon-high",
            "account": "/root/.agy-accounts/a",
            "session": "agy-conv-1",
            "cwd": elsewhere,
            "start": "2026-11-18T09:00:00Z",
            "end": "2026-11-18T09:15:00Z",
            "state": "ok",
            "turns": 4,
            "tokens": {"input": 100_000, "output": 10_000, "cache_read": 200_000, "cache_creation": 0}
        }),
    );
    f.put(
        "run",
        "run-agy-1",
        json!({
            "role": "implementer", "runtime": "agy", "model": "gemini-4-neon-high",
            "status": "closed", "state": "ok",
            "started_at": "2026-11-18T09:00:00Z", "ended_at": "2026-11-18T09:15:00Z",
            "record": agy_rec, "session": "agy-conv-1"
        }),
    );

    // 2. Existing Codex verifier run in units/ (even with null session) -> measured directly via .run.json.
    let codex_rec = write_stage(
        "units/u-codex/2.verifier.md.run.json",
        json!({
            "role": "verifier",
            "runtime": "codex",
            "model": "gpt-6.2-sol",
            "account": "/root/.codex-accounts/a",
            "session": null,
            "cwd": elsewhere,
            "start": "2026-11-18T10:00:00Z",
            "end": "2026-11-18T10:20:00Z",
            "state": "ok",
            "turns": 2,
            "tokens": {"input": 50_000, "output": 5_000, "cache_read": 100_000, "cache_creation": 20_000}
        }),
    );
    f.put(
        "run",
        "run-codex-1",
        json!({
            "role": "verifier", "runtime": "codex", "model": "gpt-6.2-sol",
            "status": "closed", "state": "ok",
            "started_at": "2026-11-18T10:00:00Z", "ended_at": "2026-11-18T10:20:00Z",
            "record": codex_rec
        }),
    );

    // 3. Unrecorded AGY writer run under pages/ -> discovered, recorded, and measured.
    let writer_rec = write_stage(
        "pages/u-page/1.amend.json.run.json",
        json!({
            "role": "writer",
            "runtime": "agy",
            "model": "gemini-4-hydrogen-medium",
            "account": "/root/.agy-accounts/b",
            "session": "agy-writer-1",
            "cwd": elsewhere,
            "start": "2026-11-18T11:00:00Z",
            "end": "2026-11-18T11:05:00Z",
            "state": "ok",
            "turns": 3,
            "tokens": {"input": 80_000, "output": 4_000, "cache_read": 0, "cache_creation": 0}
        }),
    );

    // 4. Existing Claude stage run without a local JSONL transcript -> measured via .run.json.
    let claude_no_jsonl = write_stage(
        "pages/u-claude/1.amend.json.run.json",
        json!({
            "role": "writer",
            "runtime": "claude",
            "model": OPUS,
            "account": "/root/.claude-a",
            "session": "claude-no-jsonl",
            "cwd": elsewhere,
            "start": "2026-11-18T12:00:00Z",
            "end": "2026-11-18T12:10:00Z",
            "state": "ok",
            "turns": 2,
            "tokens": {"input": 10_000, "output": 2_000, "cache_read": 0, "cache_creation": 0}
        }),
    );
    f.put(
        "run",
        "run-claude-no-jsonl",
        json!({
            "role": "writer", "runtime": "claude", "model": OPUS,
            "status": "closed", "state": "ok",
            "started_at": "2026-11-18T12:00:00Z", "ended_at": "2026-11-18T12:10:00Z",
            "record": claude_no_jsonl, "session": "claude-no-jsonl"
        }),
    );

    // 5. Still-running stage (within MAX_TIMEOUT of f.wall = 2026-11-20T12:00:00Z) and academy dir
    //    under pages/ -> neither measured nor recorded.
    write_stage(
        "pages/u-live/1.amend.json.run.json",
        json!({
            "role": "writer", "runtime": "agy", "model": "gemini-4-neon-high",
            "session": "agy-running", "cwd": elsewhere,
            "start": "2026-11-20T11:30:00Z", "end": null, "state": "running",
            "tokens": {"input": 1000, "output": 100, "cache_read": 0, "cache_creation": 0}
        }),
    );
    write_stage(
        "pages/edu-secret/1.amend.json.run.json",
        json!({
            "role": "writer", "runtime": "agy", "model": "gemini-4-neon-high",
            "session": "edu-skip", "cwd": elsewhere,
            "start": "2026-11-18T12:30:00Z", "end": "2026-11-18T12:31:00Z", "state": "ok",
            "tokens": {"input": 1000, "output": 100, "cache_read": 0, "cache_creation": 0}
        }),
    );

    let mut args = bed.args("2026-11-18");
    args.extend(["--stage-dir", &bed.dir.path("pages")].map(OsString::from));
    let (line, status) = measure::run(&mut f, &args).unwrap();
    assert_eq!(status, 0, "{line}");
    assert_eq!(line["files"]["skipped_academy"], 1);
    assert_eq!(line["runs"]["recorded"], 1);
    assert_eq!(line["runs"]["measured"], 4);

    // Verify AGY implementer cost: 100k*2.5 + 10k*15 + 200k*0.25 = 250_000 + 150_000 + 50_000 = 450_000 micros.
    let agy = f.run_of("record", &agy_rec);
    assert!(agy["measured_at"].is_string());
    assert_eq!(day(&agy, "2026-11-18")["messages"], 4);
    assert_eq!(day(&agy, "2026-11-18")["usd_micros"], 450_000);

    // Verify Codex verifier cost: 50k*2 + 5k*10 + 100k*0.1 + 20k*2.5 = 100_000 + 50_000 + 10_000 + 50_000 = 210_000 micros.
    let codex = f.run_of("record", &codex_rec);
    assert!(codex["measured_at"].is_string());
    assert_eq!(day(&codex, "2026-11-18")["messages"], 2);
    assert_eq!(day(&codex, "2026-11-18")["usd_micros"], 210_000);

    // Verify pages/ writer run recorded with runtime=agy, account=b, cost: 80k*1.5 + 4k*7.5 = 150_000 micros.
    let writer = f.run_of("record", &writer_rec);
    assert_eq!(writer["runtime"], "agy");
    assert_eq!(writer["role"], "writer");
    assert_eq!(writer["model"], "gemini-4-hydrogen-medium");
    assert_eq!(writer["account"], "b");
    assert_eq!(writer["uses"], oid("account", "b"));
    assert_eq!(writer["input_tokens"], 80_000);
    assert_eq!(writer["output_tokens"], 4_000);
    assert_eq!(writer["end_state"], "ok");
    assert_eq!(writer["duration_seconds"], 300);
    assert_eq!(day(&writer, "2026-11-18")["messages"], 3);
    assert_eq!(day(&writer, "2026-11-18")["usd_micros"], 150_000);

    // Verify Claude stage without JSONL measured directly: 10k*4 + 2k*20 = 80_000 micros.
    let claude = f.run_of("record", &claude_no_jsonl);
    assert!(claude["measured_at"].is_string());
    assert_eq!(day(&claude, "2026-11-18")["messages"], 2);
    assert_eq!(day(&claude, "2026-11-18")["usd_micros"], 80_000);

    // Verify running stage and academy dir were skipped.
    assert!(f.runs().iter().all(|(_, r)| r["session"] != "agy-running"));
    assert!(f.runs().iter().all(|(_, r)| r["session"] != "edu-skip"));

    // Idempotency: second pass applies nothing new.
    let (second, status) = measure::run(&mut f, &args).unwrap();
    assert_eq!(status, 0);
    assert_eq!(second["runs"]["recorded"], 0);
    assert_eq!(second["runs"]["measured"], 0);
}

// spec: specs/ap/measure.md#R3
// spec: specs/ap/measure.md#R5
// spec: specs/ap/measure.md#R7
// spec: specs/ap/measure.md#R8
// spec: specs/ap/measure.md#R10
// spec: specs/ap/measure.md#R12
#[test]
fn a_lesson_run_is_measured_when_the_academy_is_included() {
    let bed = Bed::new();
    let policy_path = bed.dir.at("policy.json");
    std::fs::write(
        &policy_path,
        json!({
            "measure": {
                "domain_clis": {
                    "edu-academy-memory": {
                        "reads": ["brief", "inquiry list"],
                        "writes": ["inquiry log", "day-close"]
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let lesson_cwd = bed.work("edu-lessons");
    let eng_cwd = bed.work("task-a");
    let secret = "PRIVATE_LESSON_MESSAGE_SENTINEL";
    let bash_lesson = json!({
        "type": "assistant",
        "sessionId": "s-lesson",
        "timestamp": "2026-11-18T10:00:00Z",
        "cwd": lesson_cwd,
        "message": {
            "id": "m-lesson-1",
            "model": OPUS,
            "usage": {"input_tokens": 10_000, "output_tokens": 1_000},
            "content": [
                {"type": "text", "text": secret},
                {"type": "tool_use", "id": "u-1", "name": "Bash", "input": {
                    "command": "edu-academy-memory --store /var/lib/ont/v2/academy brief s1 && edu-academy-memory inquiry log && ont --sql-store /var/lib/ont/v2/academy search"
                }},
                {"type": "tool_use", "id": "u-2", "name": "Read", "input": {"file_path": "/tmp/PRIVATE_LESSON_FILE"}}
            ]
        }
    });
    // Lesson session with a stage record (stored under work/edu-lessons): role must still be `lesson`.
    let lesson_stage_rec = bed.stage(
        "work/edu-lessons/lesson.run.json",
        "lead",
        "s-lesson-stage",
        "2026-11-18T11:00:00Z",
    );
    let stage_msg = json!({
        "type": "assistant",
        "sessionId": "s-lesson-stage",
        "timestamp": "2026-11-18T11:01:00Z",
        "cwd": lesson_cwd,
        "message": {
            "id": "m-lesson-2",
            "model": OPUS,
            "usage": {"input_tokens": 5_000, "output_tokens": 500},
            "content": [
                {"type": "tool_use", "id": "u-3", "name": "Bash", "input": {
                    "command": "edu-academy-memory day-close"
                }}
            ]
        }
    });
    bed.file(
        "accounts/claude-a/projects/p-lesson/s-lesson.jsonl",
        &[bash_lesson],
        "2026-11-18T10:00:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p-lesson/s-lesson-stage.jsonl",
        &[stage_msg],
        "2026-11-18T11:01:01Z",
    );
    bed.file(
        "accounts/claude-a/projects/p-eng/s-eng.jsonl",
        &[msg("s-eng", "2026-11-18T12:00:00Z", &eng_cwd, "m-eng")],
        "2026-11-18T12:00:01Z",
    );

    // Without AP_MEASURE_INCLUDE_ACADEMY=1: lesson sessions stay in skipped_route and are not recorded.
    let mut f_off = Fake::new(&bed.dir);
    f_off.policy = Some(policy_path.clone());
    let line_off = bed.pass(&mut f_off, "2026-11-18");
    assert_eq!(line_off["skipped_route"], 2);
    assert_eq!(f_off.runs().len(), 1);
    f_off.run_of("session", "s-eng");

    // With AP_MEASURE_INCLUDE_ACADEMY=1: both lesson runs are recorded with role `lesson`, counts only.
    let mut f = Fake::new(&bed.dir);
    f.policy = Some(policy_path);
    f.env
        .push(("AP_MEASURE_INCLUDE_ACADEMY".into(), "1".into()));
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["skipped_route"], 0);
    assert_eq!(f.runs().len(), 3);

    let r1 = f.run_of("session", "s-lesson");
    assert_eq!(r1["role"], "lesson");
    let d1 = day(&r1, "2026-11-18");
    // brief (store_read) + inquiry log (store_write) + ont --sql-store search (store_read) + Read (file_read)
    assert_eq!(d1["store_reads"], 2);
    assert_eq!(d1["store_writes"], 1);
    assert_eq!(d1["file_reads"], 1);
    assert_eq!(d1["file_writes"], 0);

    let r2 = f.run_of("record", &lesson_stage_rec);
    assert_eq!(r2["role"], "lesson");
    let d2 = day(&r2, "2026-11-18");
    assert_eq!(d2["store_writes"], 1);

    // No message text or tool input is stored or emitted.
    let serialized = json!({"line": line, "runs": f.runs()}).to_string();
    assert!(!serialized.contains(secret));
    assert!(!serialized.contains("PRIVATE_LESSON_FILE"));

    // `share` lists `lesson` in roles, includes it in `sessions`, and reports the third group `lesson`.
    let sh = share(
        &mut f,
        json!({"since": "2026-11-18", "until": "2026-11-18"}),
    );
    let lesson_role = sh["roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "lesson")
        .expect("lesson role listed");
    assert_eq!(lesson_role["runs"], 2);
    assert_eq!(lesson_role["store_reads"], 2);
    assert_eq!(lesson_role["store_writes"], 2);
    assert_eq!(lesson_role["file_reads"], 1);
    assert_eq!(sh["groups"][1]["group"], "sessions");
    assert_eq!(sh["groups"][1]["runs"], 3); // 2 lesson + 1 eng lead
    assert_eq!(sh["groups"][1]["store_writes"], 2);
    assert_eq!(sh["groups"][2]["group"], "lesson");
    assert_eq!(sh["groups"][2]["runs"], 2);
    assert_eq!(sh["groups"][2]["store_reads"], 2);
    assert_eq!(sh["groups"][2]["store_writes"], 2);
    assert_eq!(sh["groups"][2]["file_reads"], 1);

    // `cost` includes `lesson` as its own role group.
    let co = cost(
        &mut f,
        json!({"since": "2026-11-18", "until": "2026-11-19", "by": "role"}),
    );
    let lesson_cost = co["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["key"] == "lesson")
        .expect("lesson group in cost");
    assert_eq!(lesson_cost["runs"], 2);
}

// spec: specs/ap/measure.md#R7
#[test]
fn sessions_cache_invalidates_when_domain_clis_change() {
    let bed = Bed::new();
    let cache = bed.dir.at("cache/sessions-cache.json");
    let policy_path = bed.dir.at("policy.json");
    std::fs::write(&policy_path, json!({}).to_string()).unwrap();

    let cwd = bed.work("task-a");
    let line_json = json!({
        "type": "assistant",
        "sessionId": "s-cache",
        "timestamp": "2026-11-18T10:00:00Z",
        "cwd": cwd,
        "message": {
            "id": "m-cache-1",
            "model": OPUS,
            "usage": {"input_tokens": 1000, "output_tokens": 100},
            "content": [
                {"type": "tool_use", "id": "u-c1", "name": "Bash", "input": {
                    "command": "edu-academy-memory brief s1"
                }}
            ]
        }
    });
    bed.file(
        "accounts/claude-a/projects/p/s-cache.jsonl",
        &[line_json],
        "2026-11-18T10:00:01Z",
    );

    let mut f = Fake::new(&bed.dir);
    f.policy = Some(policy_path.clone());
    f.env.push((
        "AP_SESSIONS_CACHE".into(),
        cache.to_string_lossy().into_owned(),
    ));

    // Pass 1: no domain_clis -> 0 store_reads, populates cache.
    let p1 = bed.pass(&mut f, "2026-11-18");
    assert_eq!(p1["files"]["cached"], 0);
    assert_eq!(
        day(&f.run_of("session", "s-cache"), "2026-11-18")["store_reads"],
        0
    );

    // Pass 2: unchanged policy -> cache hit.
    let p2 = bed.pass(&mut f, "2026-11-18");
    assert_eq!(p2["files"]["cached"], 1);

    // Pass 3: add domain_clis to policy without touching the JSONL file -> cache miss and recount!
    std::fs::write(
        &policy_path,
        json!({
            "measure": {
                "domain_clis": {
                    "edu-academy-memory": {"reads": ["brief"], "writes": []}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let p3 = bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        p3["files"]["cached"], 0,
        "policy change must invalidate cache"
    );
    assert_eq!(
        day(&f.run_of("session", "s-cache"), "2026-11-18")["store_reads"],
        1
    );
}

// spec: specs/ap/measure.md#R8
#[test]
fn a_malformed_measure_policy_warns_on_stderr_and_continues() {
    let bed = Bed::new();
    let bad_policy = bed.dir.at("bad-policy.json");
    std::fs::write(
        &bad_policy,
        json!({"measure": {"domain_clis": "not-an-object"}}).to_string(),
    )
    .unwrap();

    // Fake `ont` script on PATH that returns empty search results so `ap measure sessions` completes.
    let bin = bed.dir.at("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ont = bin.join("ont");
    std::fs::write(
        &ont,
        "#!/bin/sh\ncat >/dev/null\nprintf '{\"status\":\"ok\",\"result\":{\"basis\":{\"qualified\":true},\"objects\":[],\"continuation\":null}}\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&ont, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args([
            "measure",
            "sessions",
            "--since",
            "2026-11-18",
            "--accounts",
            &bed.dir.path("accounts/claude-a"),
            "--work-root",
            &bed.dir.path("work"),
            "--platforms-root",
            &bed.dir.path("platforms"),
            "--stage-dir",
            &bed.dir.path("units"),
        ])
        .env("PATH", path_env)
        .env("AP_POLICY_FILE", &bad_policy)
        .env("AP_DOOR_LOG", bed.dir.path("door.jsonl"))
        .env("AP_CALLS_LOG", "")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("measure: policy_invalid: measure.domain_clis")),
        "expected stderr warning, got: {stderr:?}"
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["failed"], json!({}));
}

// spec: specs/ap/measure.md#R5
// spec: specs/ap/measure.md#R6
#[test]
fn r5_r6_stage_record_sets_end_state_and_duration_seconds() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let elsewhere = bed.dir.path("elsewhere");
    let work = bed.work("task-a");
    let write_stage = |rel: &str, body: Value| -> String {
        let path = bed.dir.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body.to_string()).unwrap();
        path.to_str().unwrap().to_owned()
    };

    // Completed stage with start and end -> end_state and duration_seconds both set.
    let timed_out = write_stage(
        "units/u-to/1.implementer.md.run.json",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "session": "s-to", "cwd": elsewhere,
            "start": "2026-11-18T10:00:00Z", "end": "2026-11-18T10:15:30Z",
            "state": "timeout", "tokens": {}
        }),
    );
    bed.file(
        "accounts/claude-a/projects/p/s-to.jsonl",
        &[msg("s-to", "2026-11-18T10:05:00Z", &elsewhere, "m-to-1")],
        "2026-11-18T10:15:31Z",
    );

    // Completed stage with no `end` -> end_state set, duration_seconds absent.
    let no_end = write_stage(
        "units/u-noend/1.fixer.md.run.json",
        json!({
            "role": "fixer", "runtime": "claude", "model": OPUS,
            "session": "s-noend", "cwd": elsewhere,
            "start": "2026-11-18T11:00:00Z", "end": null,
            "state": "killed", "tokens": {}
        }),
    );
    bed.file(
        "accounts/claude-a/projects/p/s-noend.jsonl",
        &[msg("s-noend", "2026-11-18T11:02:00Z", &elsewhere, "m-ne-1")],
        "2026-11-18T11:05:00Z",
    );

    // Plain session without a stage record -> neither end_state nor duration_seconds.
    bed.file(
        "accounts/claude-a/projects/p/s-plain.jsonl",
        &[msg("s-plain", "2026-11-18T12:00:00Z", &work, "m-pl-1")],
        "2026-11-18T12:00:01Z",
    );

    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["runs"]["recorded"], 3);

    let r_to = f.run_of("record", &timed_out);
    assert_eq!(r_to["end_state"], "timeout");
    assert_eq!(r_to["duration_seconds"], 930);

    let r_ne = f.run_of("record", &no_end);
    assert_eq!(r_ne["end_state"], "killed");
    assert!(
        r_ne.get("duration_seconds").is_none(),
        "no end -> no duration_seconds: {r_ne}"
    );

    let r_pl = f.run_of("session", "s-plain");
    assert!(
        r_pl.get("end_state").is_none() && r_pl["duration_seconds"] == 0,
        "session without stage record gets no end_state and computes duration_seconds: {r_pl}"
    );
}

// spec: specs/ap/measure.md#R3
// spec: specs/ap/measure.md#R5
// spec: specs/ap/measure.md#R6
#[test]
fn r5_r6_running_stage_held_back_until_end_or_max_timeout_bound() {
    let bed = Bed::new();
    let elsewhere = bed.dir.path("elsewhere");
    let write_stage = |rel: &str, body: Value| -> String {
        let path = bed.dir.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body.to_string()).unwrap();
        path.to_str().unwrap().to_owned()
    };

    // Part A: Running Claude stage with no store run, and messages both BEFORE and AFTER its start.
    // Neither message may be recorded or reassigned while running before MAX_TIMEOUT.
    let live_rec = write_stage(
        "units/u-live/1.implementer.md.run.json",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "session": "s-live", "cwd": elsewhere,
            "start": "2026-11-19T10:00:00Z", "end": null, "state": "running", "tokens": {}
        }),
    );
    bed.file(
        "accounts/claude-a/projects/p/s-live.jsonl",
        &[
            msg("s-live", "2026-11-19T09:55:00Z", &elsewhere, "m-before"),
            msg("s-live", "2026-11-19T10:05:00Z", &elsewhere, "m-after"),
        ],
        "2026-11-19T10:05:01Z",
    );

    // Part B: Existing store run found by its record while still running -> measured as before.
    let stored_rec = write_stage(
        "units/u-stored/1.implementer.md.run.json",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "session": "s-stored", "cwd": elsewhere,
            "start": "2026-11-19T10:00:00Z", "end": null, "state": "running", "tokens": {}
        }),
    );
    bed.file(
        "accounts/claude-a/projects/p/s-stored.jsonl",
        &[msg(
            "s-stored",
            "2026-11-19T10:02:00Z",
            &elsewhere,
            "m-st-1",
        )],
        "2026-11-19T10:02:01Z",
    );

    // Part C: Completed stage + running stage on the same session: message before running stage's
    // start goes to completed stage; message after running stage's start is held back (never
    // reassigned to completed stage or Key::Session).
    let prev_rec = write_stage(
        "units/u-pair/1.implementer.md.run.json",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "session": "s-pair", "cwd": elsewhere,
            "start": "2026-11-19T08:00:00Z", "end": "2026-11-19T08:30:00Z",
            "state": "ok", "tokens": {}
        }),
    );
    let next_rec = write_stage(
        "units/u-pair/2.fixer.md.run.json",
        json!({
            "role": "fixer", "runtime": "claude", "model": OPUS,
            "session": "s-pair", "cwd": elsewhere,
            "start": "2026-11-19T10:00:00Z", "end": null,
            "state": "running", "tokens": {}
        }),
    );
    bed.file(
        "accounts/claude-a/projects/p/s-pair.jsonl",
        &[
            msg("s-pair", "2026-11-19T08:15:00Z", &elsewhere, "m-p1"),
            msg("s-pair", "2026-11-19T10:15:00Z", &elsewhere, "m-p2"),
        ],
        "2026-11-19T10:15:01Z",
    );

    // Part D: Running stages of all runtimes (agy, codex, transcript-less claude) started at
    // 2026-11-19T10:00:00Z to test the 86,400 s (MAX_TIMEOUT) orphan bound.
    let agy_orphan = write_stage(
        "units/u-agy-orph/1.implementer.md.run.json",
        json!({
            "role": "implementer", "runtime": "agy", "model": "gemini-4-neon-high",
            "account": "/root/.agy-accounts/a", "session": "s-agy-orph", "cwd": elsewhere,
            "start": "2026-11-19T10:00:00Z", "end": null, "state": "running", "turns": 2,
            "tokens": {"input": 10_000, "output": 1_000, "cache_read": 0, "cache_creation": 0}
        }),
    );
    let codex_orphan = write_stage(
        "units/u-codex-orph/1.verifier.md.run.json",
        json!({
            "role": "verifier", "runtime": "codex", "model": "gpt-6.2-sol",
            "account": "/root/.codex-accounts/a", "session": "s-codex-orph", "cwd": elsewhere,
            "start": "2026-11-19T10:00:00Z", "end": null, "state": "running", "turns": 1,
            "tokens": {"input": 10_000, "output": 1_000, "cache_read": 0, "cache_creation": 0}
        }),
    );
    let claude_no_jsonl_orphan = write_stage(
        "units/u-cl-orph/1.writer.md.run.json",
        json!({
            "role": "writer", "runtime": "claude", "model": OPUS,
            "account": "/root/.claude-a", "session": "s-cl-orph", "cwd": elsewhere,
            "start": "2026-11-19T10:00:00Z", "end": null, "state": "running", "turns": 1,
            "tokens": {"input": 10_000, "output": 1_000, "cache_read": 0, "cache_creation": 0}
        }),
    );

    let mut f = Fake::new(&bed.dir);
    f.put(
        "run",
        "run-stored-live",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "status": "running", "started_at": "2026-11-19T10:00:00Z",
            "record": stored_rec, "session": "s-stored"
        }),
    );

    // 1 second before MAX_TIMEOUT (86,399 s after 2026-11-19T10:00:00Z): running stages without
    // a store run stay held back; the existing store run is measured; the completed stage is recorded.
    f.wall = epoch("2026-11-20T09:59:59Z");
    let p1 = bed.pass(&mut f, "2026-11-18");
    assert_eq!(p1["runs"]["recorded"], 1, "only prev_rec recorded: {p1}");
    assert_eq!(p1["runs"]["measured"], 2, "prev_rec + stored_rec: {p1}");
    assert!(
        f.runs()
            .iter()
            .all(|(_, r)| r["session"] != "s-live" && r["record"] != live_rec),
        "running stage held back, never reassigned"
    );
    assert!(f.runs().iter().all(|(_, r)| r["record"] != next_rec));
    assert!(f.runs().iter().all(|(_, r)| r["record"] != agy_orphan));
    assert!(f.runs().iter().all(|(_, r)| r["record"] != codex_orphan));
    assert!(
        f.runs()
            .iter()
            .all(|(_, r)| r["record"] != claude_no_jsonl_orphan)
    );
    let r_stored = f.run_of("record", &stored_rec);
    assert_eq!(days(&r_stored), [("2026-11-19".to_owned(), 1)]);
    let r_prev = f.run_of("record", &prev_rec);
    assert_eq!(days(&r_prev), [("2026-11-19".to_owned(), 1)]);
    assert_eq!(r_prev["end_state"], "ok");
    assert_eq!(r_prev["duration_seconds"], 1800);

    // Now live_rec finishes before the bound -> next pass records it with end_state and
    // duration_seconds and both its messages (before and after start).
    write_stage(
        "units/u-live/1.implementer.md.run.json",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "session": "s-live", "cwd": elsewhere,
            "start": "2026-11-19T10:00:00Z", "end": "2026-11-19T10:20:00Z",
            "state": "timeout", "tokens": {}
        }),
    );
    let p2 = bed.pass(&mut f, "2026-11-18");
    assert_eq!(p2["runs"]["recorded"], 1, "live_rec now recorded: {p2}");
    let r_live = f.run_of("record", &live_rec);
    assert_eq!(r_live["end_state"], "timeout");
    assert_eq!(r_live["duration_seconds"], 1200);
    assert_eq!(days(&r_live), [("2026-11-19".to_owned(), 2)]);

    // At exactly MAX_TIMEOUT (86,400 s after 2026-11-19T10:00:00Z): all four remaining running
    // stages (next_rec Claude JSONL, agy, codex, transcript-less claude) are recorded as they
    // stand, with NO end_state and NO duration_seconds, so their spend reaches cost.
    f.wall = epoch("2026-11-20T10:00:00Z");
    let p3 = bed.pass(&mut f, "2026-11-18");
    assert_eq!(
        p3["runs"]["recorded"], 4,
        "all four orphaned running stages recorded at bound: {p3}"
    );
    for rec in [
        &next_rec,
        &agy_orphan,
        &codex_orphan,
        &claude_no_jsonl_orphan,
    ] {
        let r = f.run_of("record", rec);
        assert!(
            r.get("end_state").is_none() && r.get("duration_seconds").is_none(),
            "orphan at bound has no end_state or duration_seconds: {r}"
        );
        assert!(
            !days(&r).is_empty(),
            "orphan spend reached days for cost: {r}"
        );
    }
}

// Real-engine proof of the waste of a stopped run: the stage record's `end_state` and
// `duration_seconds` reach `record_session` and are stored on `run` (`sql_waste` was retired
// with schema version 65, `specs/ap/measure.md#R20`).
// spec: specs/ap/measure.md#R6
#[test]
#[ignore = "needs the engine in ONT_BIN as uid 0; ./check runs it"]
fn engine_waste_ingest_and_sql_waste() {
    let ont = PathBuf::from(std::env::var("ONT_BIN").expect("ONT_BIN names the engine"));
    let bed = Bed::new();
    let root = &bed.dir.0;
    let ap = root.join("ap");
    std::fs::copy(env!("CARGO_BIN_EXE_ap"), &ap).unwrap();
    std::fs::set_permissions(&ap, std::fs::Permissions::from_mode(0o755)).unwrap();
    let schema: Value =
        serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap();
    std::fs::write(root.join("schema.json"), schema.to_string()).unwrap();
    let store_dir = root.join("store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let store = store_dir.to_str().unwrap().to_owned();
    let path = format!(
        "{}:{}",
        ont.parent().unwrap().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let ont_call = |args: &[&str], input: &str| -> Value {
        let mut c = Command::new(&ont)
            .arg("--store")
            .arg(&store)
            .args(args)
            .env("PATH", &path)
            .env_remove("ONT_ROLE")
            .envs(roles_file::fn_role(args))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        }
        let out = c.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)))
    };
    let installed = ont_call(
        &[
            "schema",
            "install",
            root.join("schema.json").to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(installed["status"], "ok", "{installed}");
    roles_file::put(&store_dir, &schema);

    // Completed timeout stage record without a store run (e.g. ad-hoc `ap run`).
    let elsewhere = bed.dir.path("elsewhere");
    let rec_path = bed.dir.at("units/u-waste/1.implementer.md.run.json");
    std::fs::create_dir_all(rec_path.parent().unwrap()).unwrap();
    std::fs::write(
        &rec_path,
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "session": "s-waste-to", "cwd": elsewhere,
            "start": "2026-11-10T09:00:00Z", "end": "2026-11-10T09:15:00Z",
            "state": "timeout", "tokens": {}
        })
        .to_string(),
    )
    .unwrap();
    bed.file(
        "accounts/claude-a/projects/p/s-waste-to.jsonl",
        &[msg("s-waste-to", "2026-11-10T09:05:00Z", &elsewhere, "mw1")],
        "2026-11-10T09:15:01Z",
    );

    let mut args = bed.args("2026-11-10");
    args.extend(["--store", &store].iter().map(OsString::from));
    let out = Command::new(&ap)
        .arg("measure")
        .args(&args)
        .env_clear()
        .env("PATH", &path)
        .env("HOME", bed.dir.path("home"))
        .env("AP_DOOR_LOG", bed.dir.path("door.jsonl"))
        .env("AP_CALLS_LOG", "")
        .output()
        .unwrap();
    let line: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
    assert_eq!(out.status.code(), Some(0), "{line}");
    assert_eq!(line["runs"]["recorded"], 1, "{line}");
    assert_eq!(line["failed"], json!({}), "{line}");

    // `sql_waste` was retired with schema version 65 (`specs/ap/measure.md#R20`), so read the
    // recorded `run` object directly and confirm `end_state` and `duration_seconds` landed.
    let found = ont_call(
        &["search"],
        r#"{"object_type": "run", "where": {"all": [{"eq": ["runtime", "claude"]}]}, "limit": 10}"#,
    );
    assert_eq!(found["status"], "ok", "{found}");
    assert_eq!(found["result"]["basis"]["qualified"], true, "{found}");
    let objs = found["result"]["objects"].as_array().unwrap();
    assert_eq!(objs.len(), 1, "{found}");
    let fields = &objs[0]["head"]["fields"];
    assert_eq!(fields["end_state"]["value"], "timeout", "{found}");
    assert_eq!(fields["duration_seconds"]["value"], 900, "{found}");
}

// spec: specs/ap/measure.md#R8
// spec: specs/ap/measure.md#R20
#[test]
fn r20_the_pass_copies_no_ci_run_and_no_check_log_line() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    f.put(
        "trunk",
        "o/r:main",
        json!({"repository": "o/r", "branch": "main", "tip": "a".repeat(40),
            "declared_at": "2026-11-18T00:00:00Z"}),
    );
    let check = json!({"start": "2026-11-19T10:00:00Z", "end": "2026-11-19T10:00:05Z",
        "command": ["./check"], "exit": 0, "seconds": 5});
    std::fs::write(bed.dir.at("checks.jsonl"), format!("{check}\n")).unwrap();

    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line.get("checks"), None, "{line}");
    assert_eq!(line["failed"], json!({}), "{line}");
    assert!(
        f.applies().iter().all(|(a, _)| a != "record_check_run"),
        "{:?}",
        f.applies()
    );
    for kind in ["check_run", "trunk"] {
        assert!(f.reads(kind, false).is_empty(), "{kind} is not read");
    }
}

#[test]
fn adhoc_runs_and_batch_ledgers_ingest_with_work54_fields_and_idempotency() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let adhoc_dir = bed.dir.at("adhoc");
    std::fs::create_dir_all(&adhoc_dir).unwrap();
    let log_path = bed.dir.at("adhoc-logs/run-1.jsonl");
    std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
    std::fs::write(
        &log_path,
        format!(
            "{}\n{}\n",
            json!({"event": "init", "init": {"model": "gemini-4-neon-high"}}),
            json!({"event": "result", "result": {
                "status": "SUCCESS",
                "response": "SECRET_RESPONSE_TEXT_MUST_NOT_LEAK",
                "usage": {"input_tokens": 100000, "output_tokens": 20000, "cache_read_tokens": 50000}
            }})
        ),
    )
    .unwrap();
    std::fs::write(
        adhoc_dir.join("adhoc-t1.run.json"),
        json!({
            "trace_id": "adhoc-trace-1",
            "task_class": "side_artifact",
            "lane": "side_artifact",
            "model": "gemini-4-neon-high",
            "effort": "high",
            "account": "a",
            "started_at": "2026-11-19T07:05:29Z",
            "ended_at": "2026-11-19T07:12:17Z",
            "duration_seconds": 408,
            "exit_code": 0,
            "output_path": bed.dir.path("out.html"),
            "log_path": log_path.to_string_lossy()
        })
        .to_string(),
    )
    .unwrap();

    let vertex_path = bed.dir.at("vertex-ledger.jsonl");
    std::fs::write(
        &vertex_path,
        format!(
            "{}\n{}\n{}\n{}\n",
            json!({"event": "reserve", "at": "2026-11-19T10:00:00Z", "rid": "v-rid-1", "model": "gemini-4-neon", "location": "global", "requests": 10, "usd_micros": 500000, "priced": true}),
            json!({"event": "submitted", "at": "2026-11-19T10:00:05Z", "rid": "v-rid-1", "model": "gemini-4-neon", "location": "global", "requests": 10, "usd_micros": 500000, "priced": true}),
            json!({"event": "settle", "at": "2026-11-19T10:05:00Z", "rid": "v-rid-1", "model": "gemini-4-neon", "location": "global", "requests": 10, "usd_micros": 412345, "priced": true, "tokens": {"input": 1000, "output": 500, "cache_read": 200}}),
            // Unsettled reserve must be ignored.
            json!({"event": "reserve", "at": "2026-11-19T11:00:00Z", "rid": "v-rid-open", "model": "gemini-4-neon", "location": "global", "requests": 2, "usd_micros": 100000, "priced": true})
        ),
    )
    .unwrap();

    let claude_path = bed.dir.at("claude-ledger.jsonl");
    std::fs::write(
        &claude_path,
        format!(
            "{}\n{}\n{}\n",
            json!({"batch_id": "msgbatch_1", "job": "evals", "processing_status": "in_progress", "requests": 4, "started_at": "2026-11-19T08:00:00Z", "reserved_usd": 0.5}),
            json!({"batch_id": "msgbatch_1", "processing_status": "ended", "settled_at": "2026-11-19T08:02:30Z", "settled_usd": 0.123456, "counts": {"succeeded": 4, "errored": 0, "expired": 0, "canceled": 0}}),
            // Non-ended batch must be ignored.
            json!({"batch_id": "msgbatch_open", "job": "mining", "processing_status": "in_progress", "requests": 2, "started_at": "2026-11-19T09:00:00Z", "reserved_usd": 1.0})
        ),
    )
    .unwrap();

    let mut args = bed.args("2026-11-18");
    for x in [
        "--adhoc-dir",
        &adhoc_dir.to_string_lossy(),
        "--vertex-ledger",
        &vertex_path.to_string_lossy(),
        "--claude-ledger",
        &claude_path.to_string_lossy(),
    ] {
        args.push(OsString::from(x));
    }

    let (line1, status1) = measure::run(&mut f, &args).unwrap();
    assert_eq!(status1, 0, "{line1}");
    assert_eq!(line1["runs"]["recorded"], 3, "{line1}");
    assert_eq!(line1["failed"], json!({}));

    let adhoc = f.run_of("session", "adhoc-trace-1");
    assert_eq!(adhoc["role"], "adhoc");
    assert_eq!(adhoc["effort"], "high");
    assert_eq!(adhoc["trace_id"], "adhoc-trace-1");
    assert_eq!(adhoc["duration_seconds"], 408);
    assert_eq!(adhoc["end_state"], "ok");
    assert_eq!(adhoc["input_tokens"], 100000);
    assert_eq!(adhoc["output_tokens"], 20000);
    assert_eq!(adhoc["cache_read_tokens"], 50000);
    assert!(!adhoc.to_string().contains("SECRET_RESPONSE_TEXT"));

    let vrun = f.run_of("session", "v-rid-1");
    assert_eq!(vrun["role"], "batch");
    assert_eq!(vrun["runtime"], "batch-vertex");
    assert_eq!(vrun["model"], "gemini-4-neon@global");
    assert_eq!(vrun["settled_usd_micros"], 412345);
    assert_eq!(vrun["duration_seconds"], 300);
    assert_eq!(vrun["trace_id"], "v-rid-1");
    assert_eq!(vrun["input_tokens"], 1000);
    assert_eq!(vrun["output_tokens"], 500);
    assert_eq!(vrun["cache_read_tokens"], 200);
    assert!(
        f.applies()
            .iter()
            .any(|(a, r)| a == "record_session" && r.starts_with("measure-batch-"))
    );

    let crun = f.run_of("session", "msgbatch_1");
    assert_eq!(crun["role"], "batch");
    assert_eq!(crun["runtime"], "batch-claude");
    assert_eq!(crun["settled_usd_micros"], 123456);
    assert_eq!(crun["duration_seconds"], 150);
    assert_eq!(crun["trace_id"], "msgbatch_1");
    assert_eq!(crun["end_state"], "ok");

    // Second pass is strictly idempotent.
    let (line2, status2) = measure::run(&mut f, &args).unwrap();
    assert_eq!(status2, 0, "{line2}");
    assert_eq!(line2["runs"]["recorded"], 0, "{line2}");
    assert_eq!(line2["runs"]["extended"], 0, "{line2}");
}

#[test]
fn agy_lead_counts_tool_calls_and_populates_duration_and_effort() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    agy_policy(&bed, &mut f);
    f.put(
        "intent",
        "int-1",
        json!({"directory": bed.dir.path("work/t"), "lead_session": "conv-tool-1"}),
    );
    let tp = bed.dir.at(&agy_transcript("a", "conv-tool-1"));
    std::fs::create_dir_all(tp.parent().unwrap()).unwrap();
    std::fs::write(
        &tp,
        format!(
            "{}\n{}\n{}\n",
            json!({
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-19T10:00:00Z",
                "model": "gemini-4-neon-high",
                "input_tokens": 1000,
                "output_tokens": 200,
                "cache_read_tokens": 0,
                "tool_calls": [
                    {"name": "read_file", "args": {"Path": "/a"}},
                    {"name": "write_file", "args": {"Path": "/b", "Content": "c"}},
                    {"name": "run_command", "args": {"CommandLine": "cat x && ont --sql-store /s search --type run"}},
                    {"name": "mcp__ont__ont_get", "args": {}}
                ]
            }),
            json!({
                "type": "GENERIC",
                "created_at": "2026-11-19T10:00:10Z",
                "content": "{\"status\":\"refused\",\"code\":\"invalid_request\"}"
            }),
            json!({
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-11-19T10:02:00Z",
                "model": "gemini-4-neon-high",
                "input_tokens": 500,
                "output_tokens": 100,
                "cache_read_tokens": 0
            })
        ),
    )
    .unwrap();
    touch(&tp, "2026-11-19T10:02:00Z");

    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["failed"], json!({}));
    let run = f.run_of("session", "conv-tool-1");
    assert_eq!(run["effort"], "high");
    assert_eq!(run["duration_seconds"], 120);
    let d = day(&run, "2026-11-19");
    assert_eq!(d["file_reads"], 2);
    assert_eq!(d["file_writes"], 1);
    assert_eq!(d["store_reads"], 2);
    assert_eq!(d["store_writes"], 0);
    assert_eq!(d["refusals"], 1);
}

#[test]
fn tiny_tokens_bad_timestamps_canceled_claude_and_running_adhoc_edge_cases() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let adhoc_dir = bed.dir.at("adhoc-edge");
    std::fs::create_dir_all(&adhoc_dir).unwrap();
    // 1. Valid priced model (haiku, $0.10/1M input) with 1 token rounds to 0 micro-USD,
    //    must NOT be flagged in unpriced_models.
    std::fs::write(
        adhoc_dir.join("tiny.run.json"),
        json!({
            "trace_id": "tiny-haiku",
            "model": "haiku",
            "started_at": "2026-11-19T10:00:00Z",
            "ended_at": "2026-11-19T10:00:05Z",
            "exit_code": 0,
            "tokens": {"input": 1, "output": 0, "cache_read": 0, "cache_creation": 0}
        })
        .to_string(),
    )
    .unwrap();
    // 2. Running adhoc run must be skipped.
    std::fs::write(
        adhoc_dir.join("running.run.json"),
        json!({
            "trace_id": "still-running",
            "model": "gemini-4-neon-high",
            "state": "running",
            "started_at": "2026-11-19T10:00:00Z"
        })
        .to_string(),
    )
    .unwrap();
    // 3. Non-ASCII / malformed timestamp must be safely skipped and counted unreadable (no panic).
    std::fs::write(
        adhoc_dir.join("bad-ts.run.json"),
        json!({
            "trace_id": "bad-ts",
            "model": "gemini-4-neon-high",
            "started_at": "가나다라123456",
            "ended_at": "가나다라123456",
            "exit_code": 0
        })
        .to_string(),
    )
    .unwrap();
    // 4. Corrupt JSON adhoc sidecar must increment files.unreadable_lines.
    std::fs::write(adhoc_dir.join("corrupt.run.json"), "{not json").unwrap();

    // 5. Canceled Claude batch must NOT be marked end_state "ok".
    let claude_path = bed.dir.at("claude-edge.jsonl");
    std::fs::write(
        &claude_path,
        format!(
            "{}\n{}\n",
            json!({"batch_id": "msgbatch_cancel", "job": "evals", "processing_status": "in_progress", "requests": 3, "started_at": "2026-11-19T08:00:00Z"}),
            json!({"batch_id": "msgbatch_cancel", "processing_status": "ended", "settled_at": "2026-11-19T08:01:00Z", "settled_usd": 0.01, "counts": {"succeeded": 2, "errored": 0, "expired": 0, "canceled": 1}})
        ),
    )
    .unwrap();

    let mut args = bed.args("2026-11-18");
    for x in [
        "--adhoc-dir",
        &adhoc_dir.to_string_lossy(),
        "--claude-ledger",
        &claude_path.to_string_lossy(),
    ] {
        args.push(OsString::from(x));
    }
    let (line, status) = measure::run(&mut f, &args).unwrap();
    assert_eq!(status, 0, "{line}");
    assert_eq!(line["unpriced_models"], json!({}), "{line}");
    assert_eq!(line["runs"]["recorded"], 2, "{line}");
    assert_eq!(line["files"]["unreadable_lines"], 2, "{line}");
    let crun = f.run_of("session", "msgbatch_cancel");
    assert_eq!(crun["end_state"], "partial", "{crun}");
}

// spec: specs/ap/measure.md#R10
#[test]
fn cost_read_list_intent_id_mismatch_refused() {
    struct Mismatch(Fake);
    impl System for Mismatch {
        fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
            let mut r = self.0.call(program, args, input, ms)?;
            if args.first().map(String::as_str) == Some("read") {
                let mut v: Value = serde_json::from_slice(&r.bytes).unwrap();
                if let Some(answers) = v["answers"].as_array_mut() {
                    for entry in answers {
                        if let Some(objs) = entry["answer"]["result"]["objects"].as_array_mut() {
                            for o in objs {
                                if o["id"]["object_type"] == "intent" {
                                    o["id"]["native_key"] = json!("wrong-intent");
                                }
                            }
                        }
                    }
                }
                let bytes = serde_json::to_vec(&v).unwrap();
                r.bytes = bytes.clone();
                r.stdout = bytes;
            }
            Ok(r)
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.0.environment()
        }
        fn wall(&self) -> SystemTime {
            self.0.wall()
        }
    }
    let bed = Bed::new();
    let mut f = Mismatch(cost_fallback_fixture(&bed));
    let ask = json!({"since": "2026-11-16", "until": "2026-11-22", "intent": "gadget"});
    let e = measure::answer(&mut f, "cost", STORE, &ask).unwrap_err();
    assert_eq!(e.code, "store_answer_unreadable", "{e:?}");
    assert_eq!(e.field, "intent", "{e:?}");
}

// The real engine for a store whose PostgreSQL socket does not exist, asked by `ap status`: it stands here because
// `./check` runs the ignored tests of this file as uid 0 with the engine of the tree.
// spec: specs/ap/status.md#R66
#[test]
#[ignore = "needs the engine in ONT_BIN as uid 0; ./check runs it"]
fn the_real_engine_without_its_store_is_said_to_be_down() {
    let engine = std::env::var("ONT_BIN").expect("ONT_BIN names the engine");
    let dir = Scratch::new();
    std::os::unix::fs::symlink(engine, dir.at("ont")).unwrap();
    let marker = json!({"backend": "postgresql", "socket_dir": dir.path("no-socket"), "port": 5432,
        "database": "d", "user": "u", "domains": [{"name": "work", "pg_schema": "work"}]});
    std::fs::write(dir.at("backend.json"), marker.to_string()).unwrap();
    for form in [&["status"][..], &["status", "--all"], &["status", "a-key"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(form)
            .args(["--store", &dir.path("")])
            .env("PATH", &dir.0)
            .env("AP_CALLS_LOG", "")
            .env_remove("AP_STORE_URL")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        let e: Value = serde_json::from_str(&said).unwrap();
        assert_eq!(out.status.code(), Some(2), "{form:?} {said}");
        assert_eq!(e["error"]["code"], "store_answer_unreadable", "{said}");
        assert_eq!(e["error"]["detail"], ap::host::STORE_DOWN, "{said}");
    }
}

// spec: specs/ap/run-object.md#R16
#[test]
fn lineage_open_and_closed_runs_without_intent_are_joined_not_doubled() {
    let bed = Bed::new();
    let mut f = Fake::new(&bed.dir);
    let work = bed.dir.path("work");
    let rec_open = bed.stage(
        "units/u1/open.implementer.md.run.json",
        "implementer",
        "s-open-nointent",
        "2026-11-18T09:00:00Z",
    );
    let rec_closed = bed.stage(
        "units/u1/closed.fixer.md.run.json",
        "fixer",
        "s-closed-nointent",
        "2026-11-18T09:05:00Z",
    );
    let trace_open = "branch:park-kyungchan/lifecycle-platform#feat/open";
    let trace_closed = "branch:park-kyungchan/academy-platform#feat/closed";
    f.put(
        "run",
        "run-open-1",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "status": "running", "started_at": "2026-11-18T09:00:00Z",
            "record": rec_open, "session": "s-open-nointent", "trace_id": trace_open
        }),
    );
    f.put(
        "run",
        "run-closed-1",
        json!({
            "role": "fixer", "runtime": "claude", "model": OPUS,
            "status": "closed", "state": "ok",
            "started_at": "2026-11-18T09:05:00Z", "ended_at": "2026-11-18T09:20:00Z",
            "record": rec_closed, "session": "s-closed-nointent", "trace_id": trace_closed
        }),
    );
    let rec_nostage = "/var/lib/agent-platform/missing/s3.run.json";
    f.put(
        "run",
        "run-open-nostage",
        json!({
            "role": "implementer", "runtime": "claude", "model": OPUS,
            "status": "running", "started_at": "2026-11-18T09:10:00Z",
            "record": rec_nostage, "session": "s-open-nostage",
            "trace_id": "branch:park-kyungchan/lifecycle-platform#feat/nostage"
        }),
    );
    bed.file(
        "accounts/claude-b/homes/s-open-nointent/projects/-scratch-work/s-open-nointent.jsonl",
        &[msg(
            "s-open-nointent",
            "2026-11-18T09:01:00Z",
            &work,
            "m-open",
        )],
        "2026-11-18T09:01:01Z",
    );
    bed.file(
        "accounts/claude-b/homes/s-closed-nointent/projects/-scratch-work/s-closed-nointent.jsonl",
        &[msg(
            "s-closed-nointent",
            "2026-11-18T09:06:00Z",
            &work,
            "m-closed",
        )],
        "2026-11-18T09:06:01Z",
    );
    bed.file(
        "accounts/claude-b/homes/s-open-nostage/projects/-scratch-work/s-open-nostage.jsonl",
        &[msg(
            "s-open-nostage",
            "2026-11-18T09:11:00Z",
            &work,
            "m-nostage",
        )],
        "2026-11-18T09:11:01Z",
    );
    let line = bed.pass(&mut f, "2026-11-18");
    assert_eq!(line["runs"]["recorded"], 0, "{line}");
    assert_eq!(line["runs"]["measured"], 3, "{line}");
    let record_sessions: Vec<_> = f
        .calls
        .iter()
        .filter(|(_, body)| body["action_type"] == "record_session")
        .collect();
    assert!(record_sessions.is_empty(), "{record_sessions:?}");
    let open = f.run_of("record", &rec_open);
    assert_eq!(open["trace_id"], trace_open);
    assert_eq!(open["status"], "running");
    assert_eq!(days(&open), [("2026-11-18".to_owned(), 1)]);
    let closed = f.run_of("record", &rec_closed);
    assert_eq!(closed["trace_id"], trace_closed);
    assert_eq!(closed["status"], "closed");
    assert_eq!(days(&closed), [("2026-11-18".to_owned(), 1)]);
    let nostage = f.run_of("record", rec_nostage);
    assert_eq!(nostage["status"], "running");
    assert_eq!(days(&nostage), [("2026-11-18".to_owned(), 1)]);
}

// Dead records and orphan run objects (`specs/ap/run.md` R25, `specs/ap/measure.md` R8).
// Separate from `Fake` so other tests stay strict on `systemctl` and `close_run`.
struct DeadFake {
    inner: Fake,
    ids: [Option<String>; 3], // boot_id, machine_id, pid_ns
    procs: BTreeMap<u64, Result<Option<(char, u64)>, std::io::ErrorKind>>,
    units: BTreeMap<String, Option<String>>,
    pauses: Vec<Duration>,
    on_pause: Option<Box<dyn FnMut()>>,
    closes: Vec<Value>,
    refuse: bool,
}
impl DeadFake {
    fn new(dir: &Scratch) -> Self {
        let ids = [Some("b1".into()), Some("m1".into()), Some("p1".into())];
        Self {
            inner: Fake::new(dir),
            ids,
            procs: BTreeMap::new(),
            units: BTreeMap::new(),
            pauses: vec![],
            on_pause: None,
            closes: vec![],
            refuse: false,
        }
    }
    fn run(&mut self, bed: &Bed) -> (Value, u8) {
        measure::run(self, &bed.args("2026-11-18")).unwrap()
    }
}
impl System for DeadFake {
    fn call(&mut self, prog: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        if prog == "systemctl" {
            return match self.units.get(&args[1]).expect("unexpected systemctl") {
                Some(st) => Ok(Reply {
                    success: true,
                    exit: None,
                    stdout: st.as_bytes().into(),
                    bytes: vec![],
                }),
                None => Err(ap::host::Failure {
                    code: "process_failed",
                    field: "systemctl".into(),
                    detail: Value::Null,
                }),
            };
        }
        if prog == "ont" && args[0] == "action" && input["action_type"] == "close_run" {
            assert_eq!(
                (&input["agent"], &input["role"]),
                (&json!("ap-run"), &json!("dispatch"))
            );
            let p = input["parameters"].clone();
            self.closes.push(p.clone());
            if self.refuse {
                return reply(&json!({"status":"refused","code":"invalid_state"}));
            }
            let key = p["run"]["native_key"].as_str().unwrap().to_owned();
            let obj = self.inner.objects.get_mut(&("run".into(), key)).unwrap();
            obj["status"] = json!("closed");
            for (k, v) in p.as_object().unwrap().iter().filter(|(k, _)| *k != "run") {
                obj[k] = v.clone();
            }
            return self.inner.ok(json!({"outcome":"applied","edits":[]}));
        }
        self.inner.call(prog, args, input, ms)
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.inner.environment()
    }
    fn wall(&self) -> SystemTime {
        self.inner.wall()
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.inner.policy_file()
    }
    fn boot_id(&self) -> Option<String> {
        self.ids[0].clone()
    }
    fn machine_id(&self) -> Option<String> {
        self.ids[1].clone()
    }
    fn pid_ns(&self) -> Option<String> {
        self.ids[2].clone()
    }
    fn proc_stat(&self, pid: u64) -> std::io::Result<Option<(char, u64)>> {
        match self.procs.get(&pid) {
            Some(Ok(v)) => Ok(*v),
            Some(Err(k)) => Err(std::io::Error::from(*k)),
            None => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
        }
    }
    fn pause(&mut self, d: Duration) {
        self.pauses.push(d);
        if let Some(mut cb) = self.on_pause.take() {
            cb();
        }
    }
}
fn drv(pid: u64, ticks: u64, b: &str, m: &str, ns: &str) -> Value {
    json!({"pid":pid,"start_ticks":ticks,"boot_id":b,"machine_id":m,"pid_ns":ns})
}
fn set_age(p: &Path, wall: u64, age: u64) {
    let t = UNIX_EPOCH + Duration::from_secs(wall - age);
    std::fs::File::options()
        .write(true)
        .open(p)
        .unwrap()
        .set_modified(t)
        .unwrap();
}
fn uid_s(n: u32) -> String {
    format!("ap-run-00000000-0000-0000-0000-{n:012x}.scope")
}
fn wrec(bed: &Bed, n: &str, mut v: Value, age: u64, wall: u64) -> PathBuf {
    let p = bed.dir.at(&format!("work/t/{n}.run.json"));
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    v.as_object_mut()
        .unwrap()
        .entry("cwd")
        .or_insert(json!(bed.dir.path("x")));
    std::fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
    set_age(&p, wall, age);
    p
}
fn rj(p: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
}

#[test]
fn dead_records_table_of_gone_and_dead() {
    let bed = Bed::new();
    let mut f = DeadFake::new(&bed.dir);
    let wall = f.inner.wall;
    let procs = [
        (10, Ok(Some(('S', 100)))),
        (11, Ok(Some(('S', 200)))),
        (12, Ok(Some(('Z', 300)))),
        (13, Ok(Some(('X', 400)))),
        (14, Err(std::io::ErrorKind::PermissionDenied)),
    ];
    f.procs.extend(procs);
    let d0 = drv(99, 1, "b1", "m1", "p1");
    let mut ps = vec![];
    // (name, driver, unit_state: Some(Some(s)) | Some(None=fail) | None=null, age, expect_killed)
    let mut add = |n: &str, d: Option<Value>, u: Option<Option<&str>>, age: u64, ex: bool| {
        let un = match u {
            None => Value::Null,
            Some(st) => {
                let id = uid_s(ps.len() as u32 + 1);
                f.units.insert(id.clone(), st.map(|s| format!("{s}\n")));
                json!(id)
            }
        };
        let st = if n == "ok" { "ok" } else { "running" };
        let mut r = json!({"state":st,"unit":un,"start":"2026-11-19T10:00:00Z"});
        if let Some(d) = d {
            r["driver"] = d;
        }
        ps.push((n.to_owned(), wrec(&bed, n, r, age, wall), ex));
    };
    let inact = Some(Some("inactive"));
    add(
        "living",
        Some(drv(10, 100, "b1", "m1", "p1")),
        inact,
        120,
        false,
    );
    add(
        "reused",
        Some(drv(11, 100, "b1", "m1", "p1")),
        inact,
        120,
        true,
    );
    add(
        "boot",
        Some(drv(10, 100, "b0", "m1", "p1")),
        inact,
        120,
        true,
    );
    add("z", Some(drv(12, 300, "b1", "m1", "p1")), inact, 120, true);
    add("x", Some(drv(13, 400, "b1", "m1", "p1")), inact, 120, true);
    add(
        "mach",
        Some(drv(99, 1, "b0", "m2", "p1")),
        inact,
        90_000,
        false,
    );
    add(
        "ns",
        Some(drv(99, 1, "b0", "m1", "p2")),
        inact,
        90_000,
        false,
    );
    add(
        "perr",
        Some(drv(14, 1, "b1", "m1", "p1")),
        inact,
        120,
        false,
    );
    for s in [
        "active",
        "activating",
        "deactivating",
        "reloading",
        "refreshing",
        "",
    ] {
        add(
            &format!("u_{s}"),
            Some(d0.clone()),
            Some(Some(s)),
            120,
            false,
        );
    }
    add("ufail", Some(d0.clone()), Some(None), 120, false);
    add("unull", Some(d0.clone()), None, 120, true);
    add("a59", Some(d0.clone()), None, 59, false);
    add("a61", Some(d0.clone()), None, 61, true);
    add("n23", None, inact, 23 * 3600, false);
    add("n25", None, inact, 25 * 3600, true);
    add("nnull", None, None, 25 * 3600, false);
    add("ok", Some(d0.clone()), None, 120, false);
    let s61 = bed.dir.at("work/t/a61.stream.jsonl");
    std::fs::write(&s61, b"{}\n").unwrap();
    set_age(&s61, wall, 30);
    let (line, status) = f.run(&bed);
    assert_eq!(
        (status, f.pauses),
        (0, vec![Duration::from_secs(10)]),
        "{line}"
    );
    let closed = ps.iter().filter(|(_, _, ex)| *ex).count();
    for (n, p, ex) in &ps {
        let r = rj(p);
        let want = if *ex {
            "killed"
        } else if n == "ok" {
            "ok"
        } else {
            "running"
        };
        assert_eq!(r["state"], want, "{n}: {r}");
        if *ex {
            assert_eq!(r["cause"], json!({"code":"driver_gone","at":"ours"}), "{n}");
            assert_eq!(
                std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
                0o640,
                "{n}"
            );
        }
    }
    assert_eq!(
        rj(&bed.dir.at("work/t/a61.run.json"))["end"],
        ap::watch::utc(wall - 30)
    );
    assert_eq!(line["records"], json!({"closed":closed,"left":21 - closed}));
    for i in 0..3 {
        let b2 = Bed::new();
        let mut f2 = DeadFake::new(&b2.dir);
        f2.ids[i] = None;
        let p = wrec(
            &b2,
            "m",
            json!({"state":"running","unit":null,"driver":d0}),
            120,
            f2.inner.wall,
        );
        assert_eq!(
            (f2.run(&b2).1, rj(&p)["state"].as_str()),
            (0, Some("running")),
            "{i}"
        );
    }
}

#[test]
fn dead_objects_table_and_cap() {
    let bed = Bed::new();
    let mut f = DeadFake::new(&bed.dir);
    let wall = f.inner.wall;
    f.procs.insert(10, Ok(Some(('S', 100))));
    let (gd, ld) = (drv(99, 1, "b1", "m1", "p1"), drv(10, 100, "b1", "m1", "p1"));
    let put = |f: &mut DeadFake, k: &str, p: &Path| {
        f.inner.put("run", k, json!({"role":"implementer","runtime":"claude","model":OPUS,"status":"running","started_at":"2026-11-19T10:00:00Z","record":p.to_str().unwrap()}));
    };
    for (k, v) in [
        (
            "r-first",
            json!({"state":"killed","run_object":{"key":"r-first"},"driver":gd,"session":"s1","start":"2026-11-19T10:00:00Z","end":"2026-11-19T10:01:00Z"}),
        ),
        (
            "r-null",
            json!({"state":"killed","run_object":{"key":null},"driver":gd}),
        ),
        (
            "r-other",
            json!({"state":"killed","run_object":{"key":"else"},"driver":gd}),
        ),
        (
            "r-ok",
            json!({"state":"ok","run_object":{"key":"r-ok","close":"process_failed"},"driver":gd}),
        ),
        (
            "r-live",
            json!({"state":"ok","run_object":{"key":"r-live"},"driver":ld}),
        ),
    ] {
        put(&mut f, k, &wrec(&bed, k, v, 120, wall));
    }
    for (k, b, a) in [
        ("r-e23", &b""[..], 23 * 3600),
        ("r-e25", &b""[..], 25 * 3600),
        ("r-bad", &b"[1]"[..], 25 * 3600),
    ] {
        let p = bed.dir.at(&format!("work/t/{k}.run.json"));
        std::fs::write(&p, b).unwrap();
        set_age(&p, wall, a);
        put(&mut f, k, &p);
    }
    f.refuse = true;
    let (l1, s1) = f.run(&bed);
    assert_eq!((s1, &l1["failed"]["close_run"]), (3, &json!(5)), "{l1}");
    f.refuse = false;
    f.closes.clear();
    let (l2, s2) = f.run(&bed);
    assert_eq!((s2, f.closes.len()), (0, 5), "{l2}");
    for (k, pr, ex) in [
        ("r-first", "state", "killed"),
        ("r-null", "status", "closed"),
        ("r-other", "status", "running"),
        ("r-ok", "state", "ok"),
        ("r-live", "status", "running"),
        ("r-e23", "status", "running"),
        ("r-e25", "state", "failed"),
        ("r-bad", "state", "failed"),
    ] {
        assert_eq!(f.inner.objects[&("run".into(), k.into())][pr], ex, "{k}");
    }
    f.closes.clear();
    assert_eq!((f.run(&bed).1, f.closes.len()), (0, 0));
    let bc = Bed::new();
    let mut fc = DeadFake::new(&bc.dir);
    let cw = fc.inner.wall;
    for i in 0..55 {
        let k = format!("r-cap-{i:02}");
        put(
            &mut fc,
            &k,
            &wrec(
                &bc,
                &k,
                json!({"state":"killed","run_object":{"key":k},"driver":gd}),
                120,
                cw,
            ),
        );
    }
    assert_eq!((fc.run(&bc).1, fc.closes.len()), (0, 50));
}

#[test]
fn dead_records_pause_races_leave_ok_and_keep_patch() {
    let bed = Bed::new();
    let mut f = DeadFake::new(&bed.dir);
    let wall = f.inner.wall;
    let d = drv(99, 1, "b1", "m1", "p1");
    let base = json!({"state":"running","unit":null,"driver":d});
    let (p_ok, p_pat) = (
        wrec(&bed, "r_ok", base.clone(), 120, wall),
        wrec(&bed, "r_pat", base, 120, wall),
    );
    let ok_b = serde_json::to_vec(&json!({"state":"ok","keep":1})).unwrap();
    let pat_b = serde_json::to_vec(
        &json!({"state":"running","unit":null,"driver":d,"patch":{"sha256":"a"}}),
    )
    .unwrap();
    let (p1, p2, b1, b2) = (p_ok.clone(), p_pat.clone(), ok_b.clone(), pat_b.clone());
    f.on_pause = Some(Box::new(move || {
        std::fs::write(&p1, &b1).unwrap();
        std::fs::write(&p2, &b2).unwrap();
    }));
    let (line, st) = f.run(&bed);
    assert_eq!((st, &line["records"]), (0, &json!({"closed":0,"left":2})));
    assert_eq!(
        (
            std::fs::read(&p_ok).unwrap(),
            std::fs::read(&p_pat).unwrap()
        ),
        (ok_b, pat_b)
    );
}

#[test]
fn dead_pc_record_closes_at_once_leaving_patch_and_debt() {
    let bed = Bed::new();
    let mut f = DeadFake::new(&bed.dir);
    let u = uid_s(77);
    f.units.insert(u.clone(), Some("inactive\n".into()));
    let rp = wrec(
        &bed,
        "pc",
        json!({"host":"pc","state":"running","unit":u,"patch":null,"driver":drv(99,1,"b1","m1","p1")}),
        120,
        f.inner.wall,
    );
    let (pp, dp) = (
        bed.dir.at("work/t/pc.patch"),
        bed.dir.at("pc-patches/n1.json"),
    );
    std::fs::create_dir_all(dp.parent().unwrap()).unwrap();
    let (pb, db) = (b"diff --git a/x b/x\n", format!("{{\"unit\":\"{u}\"}}"));
    std::fs::write(&pp, pb).unwrap();
    std::fs::write(&dp, &db).unwrap();
    let (line, st) = f.run(&bed);
    assert_eq!((st, &line["records"]), (0, &json!({"closed":1,"left":0})));
    let r = rj(&rp);
    assert_eq!(
        (&r["state"], &r["cause"]),
        (&json!("killed"), &json!({"code":"driver_gone","at":"ours"}))
    );
    assert_eq!(
        (
            std::fs::read(&pp).unwrap().as_slice(),
            std::fs::read_to_string(&dp).unwrap()
        ),
        (pb.as_slice(), db)
    );
}

#[test]
fn dead_driverless_refused_close_retries_next_pass() {
    let bed = Bed::new();
    let mut f = DeadFake::new(&bed.dir);
    let u = uid_s(88);
    f.units.insert(u.clone(), Some("inactive\n".into()));
    let p = wrec(
        &bed,
        "dless",
        json!({"state":"running","unit":u,"run_object":{"key":"r-dless"}}),
        25 * 3600,
        f.inner.wall,
    );
    f.inner.put("run", "r-dless", json!({"role":"implementer","runtime":"claude","model":OPUS,"status":"running","started_at":"2026-11-18T10:00:00Z","record":p.to_str().unwrap()}));
    f.refuse = true;
    let (l1, s1) = f.run(&bed);
    assert_eq!(
        (s1, &l1["records"]["closed"], &l1["failed"]["close_run"]),
        (3, &json!(1), &json!(1))
    );
    assert_eq!(rj(&p)["cause"]["code"], "driver_gone");
    f.refuse = false;
    f.closes.clear();
    assert_eq!((f.run(&bed).1, f.closes.len()), (0, 1));
    let obj = &f.inner.objects[&("run".into(), "r-dless".into())];
    assert_eq!(
        (&obj["status"], &obj["state"]),
        (&json!("closed"), &json!("killed"))
    );
}

#[test]
fn dead_request_search_failure_precedes_closes() {
    let bed = Bed::new();
    let mut f = DeadFake::new(&bed.dir);
    agy_policy(&bed, &mut f.inner);
    f.inner
        .fail
        .push(("request", false, ap::store::BULK_PAGE, "boom"));
    let d = drv(99, 1, "b1", "m1", "p1");
    let rp = wrec(
        &bed,
        "rec",
        json!({"state":"running","unit":null,"driver":d}),
        120,
        f.inner.wall,
    );
    let op = wrec(
        &bed,
        "obj",
        json!({"state":"killed","run_object":{"key":"r-obj"},"driver":d}),
        120,
        f.inner.wall,
    );
    f.inner.put("run", "r-obj", json!({"role":"implementer","runtime":"claude","model":OPUS,"status":"running","started_at":"2026-11-19T10:00:00Z","record":op.to_str().unwrap()}));
    assert!(measure::run(&mut f, &bed.args("2026-11-18")).is_err());
    assert_eq!(
        (rj(&rp)["state"].as_str(), f.closes.len()),
        (Some("running"), 0)
    );
}

#[test]
fn dead_objects_skip_academy_unless_included() {
    let bed = Bed::new();
    let mut f = DeadFake::new(&bed.dir);
    let d = drv(99, 1, "b1", "m1", "p1");
    for (k, sub) in [("r-edu", "edu-math/a"), ("r-acad", "academy-ops/b")] {
        let p = wrec(
            &bed,
            sub,
            json!({"state":"killed","run_object":{"key":k},"driver":d}),
            120,
            f.inner.wall,
        );
        f.inner.put("run", k, json!({"role":"lesson","runtime":"claude","model":OPUS,"status":"running","started_at":"2026-11-19T10:00:00Z","record":p.to_str().unwrap()}));
    }
    assert_eq!((f.run(&bed).1, f.closes.len()), (0, 0));
    f.inner
        .env
        .push(("AP_MEASURE_INCLUDE_ACADEMY".into(), "1".into()));
    assert_eq!((f.run(&bed).1, f.closes.len()), (0, 2));
}
