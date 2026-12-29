//! `ap status` (README "The status", `specs/ap/status.md`) against a fake of `ont` built from the
//! repository's own schema: which properties are required (a filter on another is answered as not
//! qualified, as the engine does), which types grant a derive, the enumerations, pages of 15 objects,
//! views with escaped cells, and an envelope with the engine's clock. Every object is invented.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::{
    host::{Answer, Failure, Reply, System},
    status::{Call, execute, parse, text_of},
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
};

const SCHEMA: &str = include_str!("../../../ontology/work.schema.json");
/// 2026-11-17T12:00:00Z.
const NOW: u64 = 1_794_916_800;

fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn reply(success: bool, v: Value) -> Answer {
    let bytes = serde_json::to_vec(&v).unwrap();
    Ok(Reply {
        success,
        exit: None,
        stdout: bytes.clone(),
        bytes,
    })
}
fn refused(v: Value) -> Answer {
    let mut v = v;
    v["status"] = json!("refused");
    reply(false, v)
}
/// The fake store: objects by type and native key (their properties as plain values), the files of
/// the host, and what the verb asked.
struct F {
    objects: BTreeMap<(String, String), Value>,
    calls: Vec<(Vec<String>, Value)>,
    stores: Vec<Option<String>>,
    files: BTreeMap<String, String>,
    reads: RefCell<Vec<String>>,
    schema: Value,
    unqualified: Option<&'static str>,
    truncated: bool,
    refuse: Option<(&'static str, Value)>,
    read_override: Option<(bool, Vec<u8>)>,
    /// A review the view lists and `get` does not know.
    ghost: Option<String>,
    /// The view states one row too many.
    skew: bool,
    /// The applied rows of the action log, oldest first (the fake answers newest first): `action_type`,
    /// `parameters` and `submitted_at`.
    log: Vec<Value>,
    /// Rows to a page of the log, the rows the engine withheld by action type, and a log that repeats its
    /// continuation.
    log_page: usize,
    withheld: BTreeMap<&'static str, u64>,
    log_loops: bool,
    /// Optional `head_seq` returned for `ont log` requests with `"head_seq": true`:
    /// `Some(Some(n))` returns `head_seq: n`; `Some(None)` returns `head_seq: null`;
    /// `None` returns `head_seq: null`.
    head_seq: Option<u64>,
    /// The working directory of the process; none cannot be read.
    cwd: Option<String>,
    work: Option<std::path::PathBuf>,
    /// Pre-canned `ont fn <name>` answers keyed by function name.
    fns: BTreeMap<String, Value>,
    /// Pre-canned `ont fn <name>` refusals keyed by function name, before `fns`.
    fn_refusals: BTreeMap<String, Value>,
    /// The path of the host's policy file, read from `files`; none by default.
    policy: Option<String>,
    /// An object a pause puts into the store: what changes while a wait sleeps.
    later: Option<(&'static str, &'static str, Value)>,
    /// When set, limits which systemd unit names `unit_installed` reports as installed.
    installed_units: Option<BTreeSet<String>>,
    /// Pairs `(clone_path, head)` where `git merge-base --is-ancestor <head> <main>` succeeds.
    git_ancestors: BTreeSet<(String, String)>,
    /// Pairs `(clone_path, pr)` where `git log` finds a merge commit for `<pr>` on main.
    git_merged_prs: BTreeSet<(String, u64)>,
    /// Current wall clock in seconds since the Unix epoch.
    now: u64,
}
impl F {
    fn empty() -> Self {
        Self {
            objects: BTreeMap::new(),
            calls: vec![],
            stores: vec![],
            files: BTreeMap::new(),
            reads: RefCell::new(vec![]),
            schema: serde_json::from_str(SCHEMA).unwrap(),
            unqualified: None,
            truncated: false,
            refuse: None,
            read_override: None,
            ghost: None,
            skew: false,
            log: vec![],
            log_page: 100,
            withheld: BTreeMap::new(),
            log_loops: false,
            head_seq: None,
            cwd: None,
            work: None,
            fns: BTreeMap::new(),
            fn_refusals: BTreeMap::new(),
            policy: None,
            later: None,
            installed_units: None,
            git_ancestors: BTreeSet::new(),
            git_merged_prs: BTreeSet::new(),
            now: NOW,
        }
    }
    fn put(&mut self, kind: &str, key: &str, fields: Value) {
        self.objects.insert((kind.into(), key.into()), fields);
    }
    fn ok(&self, result: Value) -> Answer {
        // The clock moves with every answer: only the first one is the verb's `at`.
        let now = NOW + self.calls.len() as u64 - 1;
        let version = self.schema["version"].clone();
        reply(
            true,
            json!({"status":"ok","now":now,"schema":{"work":{"version":version}},"result":result}),
        )
    }
    fn names(&self) -> Vec<&str> {
        self.calls.iter().map(|c| c.0[0].as_str()).collect()
    }
    fn fields(o: &Value) -> Value {
        let mine = o.as_object().unwrap().iter();
        mine.map(|(k, v)| {
            let wrapped = if v.is_object() && v.get("kind").and_then(Value::as_str).is_some() {
                v.clone()
            } else {
                json!({"kind": "value", "value": v})
            };
            (k.clone(), wrapped)
        })
        .collect()
    }
    /// The one aggregate the verb asks: units by intent and state, with the zero groups of the enum.
    fn aggregate(&self, b: &Value) -> Answer {
        assert_eq!(b["object_type"], "unit");
        assert_eq!(b["group_by"], json!(["intent", "state"]));
        assert_eq!(b["metrics"], json!(["count"]));
        let all = b["where"]["all"].as_array().unwrap();
        let (states, intents) = (&all[0]["in"], &all[1]["in"]);
        assert_eq!(
            (&states[0], &intents[0]),
            (&json!("state"), &json!("intent"))
        );
        let mut groups = vec![];
        for i in intents[1].as_array().unwrap() {
            let of_state = |state: &str| {
                let units = self.objects.iter().filter(|((k, _), _)| k == "unit");
                let mine = units.filter(|(_, u)| u["intent"] == *i && u["state"] == state);
                let count = mine.count();
                let asked = states[1].as_array().unwrap().iter().any(|s| s == state);
                if asked { count } else { 0 }
            };
            let all = ["draft", "running", "merged", "done", "dropped"];
            if all.iter().any(|state| of_state(state) > 0) {
                groups.extend(all.iter().map(
                    |state| json!({"key": {"intent": i, "state": state}, "count": of_state(state)}),
                ));
            }
        }
        let qualified = self.unqualified != Some("unit");
        self.ok(json!({"kind": "aggregation", "groups": groups, "basis": {"qualified": qualified}}))
    }
    fn search(&self, b: &Value) -> Answer {
        self.search_with(b, false)
    }
    fn search_with(&self, b: &Value, r11: bool) -> Answer {
        let kind = b["object_type"].as_str().unwrap();
        let all = b["where"]["all"].as_array().unwrap();
        let props = &self.schema["object_types"][kind]["properties"];
        let mut qualified = self.unqualified != Some(kind);
        let prop = |c: &Value| c.as_object().unwrap().values().next().unwrap()[0].clone();
        if !r11 {
            for c in all {
                // As on the engine: a filter on an optional property is not qualified.
                qualified &= props[prop(c).as_str().unwrap()]["required"] == true;
            }
        }
        // 0 = false, 1 = unknown, 2 = true (engine/specs/ont/read-sql.md R11).
        let eval_cond = |o: &Value, c: &Value| -> u8 {
            let name = prop(c);
            let name = name.as_str().unwrap();
            let raw = o.as_object().and_then(|m| m.get(name));
            let explicit_non_val = raw.is_some_and(|v| {
                v.is_object()
                    && v.get("kind")
                        .and_then(Value::as_str)
                        .is_some_and(|k| k != "value")
            });
            if explicit_non_val {
                return 1;
            }
            if raw.is_none() {
                return if props[name]["required"] == true {
                    1
                } else {
                    0
                };
            }
            let val = raw.unwrap();
            let ok = match (c.get("eq"), c.get("in")) {
                (Some(e), _) => val == &e[1],
                (_, Some(i)) => i[1].as_array().unwrap().contains(val),
                _ => panic!("filter {c}"),
            };
            if ok { 2 } else { 0 }
        };
        let mut found: Vec<Value> = vec![];
        for ((k, key), o) in &self.objects {
            if k != kind {
                continue;
            }
            let mut verdict = 2u8;
            for c in all {
                let v = eval_cond(o, c);
                if v == 0 {
                    verdict = 0;
                    break;
                }
                if v == 1 {
                    verdict = 1;
                }
            }
            if r11 && verdict == 1 {
                qualified = false;
            }
            if verdict == 2 {
                let mut fields = Self::fields(o);
                if let Some(sel) = b.get("select").and_then(Value::as_array)
                    && let Some(map) = fields.as_object_mut()
                {
                    let keep: Vec<&str> = sel.iter().filter_map(Value::as_str).collect();
                    map.retain(|k, _| keep.contains(&k.as_str()));
                }
                found.push(json!({"id": oid(k, key), "head": {"fields": fields}}));
            }
        }
        let from: usize = b["continuation"].as_str().map_or(0, |c| c.parse().unwrap());
        let page = b["limit"].as_u64().unwrap() as usize;
        assert!((1..=1000).contains(&page), "a page of {page}");
        let to = (from + page).min(found.len());
        let next = (to < found.len()).then(|| to.to_string());
        self.ok(
            json!({"basis": {"qualified": qualified}, "objects": found[from..to], "continuation": next}),
        )
    }
    fn read_list(&self, b: &Value) -> Answer {
        if let Some((success, bytes)) = &self.read_override {
            return Ok(Reply {
                success: *success,
                exit: None,
                stdout: bytes.clone(),
                bytes: bytes.clone(),
            });
        }
        assert_eq!(b["domain"], "work");
        let reads = b["reads"].as_array().unwrap();
        let answers: Vec<Value> = reads
            .iter()
            .map(|item| {
                let ans = match item["op"].as_str().unwrap() {
                    "get" => self.get(&item["request"]),
                    "search" => self.search_with(&item["request"], true),
                    "log" => self.log(&item["request"]),
                    other => panic!("ont read item {other}"),
                }
                .unwrap();
                let body: Value = serde_json::from_slice(&ans.bytes).unwrap();
                json!({"exit": if ans.success { 0 } else { 2 }, "answer": body})
            })
            .collect();
        reply(true, json!({"status": "ok", "answers": answers}))
    }
    fn get(&self, b: &Value) -> Answer {
        let (kind, key) = (
            b["id"]["object_type"].as_str().unwrap(),
            b["id"]["native_key"].as_str().unwrap(),
        );
        let Some(o) = self.objects.get(&(kind.to_owned(), key.to_owned())) else {
            return refused(json!({"code": "unavailable"}));
        };
        let observation = json!({"revision": "r#1", "fields": Self::fields(o)});
        self.ok(
            json!({"objects": [{"id": b["id"], "head": "r#1", "observations": [{"revision": "r#0", "fields": {}}, observation]}]}),
        )
    }
    fn render(&self, b: &Value) -> Answer {
        let view = b["view"].as_str().unwrap();
        assert_eq!(
            b["args"].as_object().unwrap().len(),
            1,
            "one argument: the unit"
        );
        let unit = b["args"]["unit"].as_str().unwrap();
        let (kind, header) = match view {
            "reviews_of_unit" => (
                "review",
                "Key | Kind | Head | Round | Status | Verdict | Closed at",
            ),
            "runs_of_unit" => (
                "run",
                "Key | Role | Model | Status | State | Started at | Ended at",
            ),
            other => panic!("view {other}"),
        };
        let columns = &self.schema["views"][view]["columns"];
        let mut rows: Vec<(&String, &Value)> = (self.objects.iter())
            .filter(|((k, _), o)| k == kind && o["unit"] == oid("unit", unit))
            .map(|((_, key), o)| (key, o))
            .collect();
        rows.sort_by_key(|(k, o)| (o["started_at"].as_str().unwrap().to_owned(), (*k).clone()));
        let cell = |v: &Value| match v {
            Value::Null => "(missing)".to_owned(),
            Value::String(t) => t
                .replace('\\', "\\\\")
                .replace('|', "\\|")
                .replace('\n', " "),
            other => other.to_string(),
        };
        let mut md = format!(
            "<!-- ont:render {view} unit={unit} schema=work@11 -->\n| {header} |\n| --- | --- | --- | --- | --- | --- | --- |\n"
        );
        for (key, o) in &rows {
            let cells: Vec<String> = columns
                .as_array()
                .unwrap()
                .iter()
                .map(|c| match c["property"].as_str().unwrap() {
                    "$key" => cell(&json!(key)),
                    p => cell(&o[p]),
                })
                .collect();
            md += &format!("| {} |\n", cells.join(" | "));
        }
        let mut count = rows.len() + usize::from(self.skew);
        if let Some(ghost) = self.ghost.as_ref().filter(|_| view == "reviews_of_unit") {
            md +=
                &format!("| {ghost} | page | h | (missing) | running | (missing) | (missing) |\n");
            count += 1;
        }
        md += "<!-- /ont:render -->";
        reply(
            true,
            json!({"markdown": md, "rows": count, "schema": "work@11", "status": "ok",
                "truncated": self.truncated, "view": view}),
        )
    }
    /// `ont log`: the rows of one action type newest first, `limit` of them to a page; or
    /// `head_seq: true` lightweight check (`MF-05`).
    fn log(&self, b: &Value) -> Answer {
        assert_eq!(b["outcome"], "applied");
        if b.get("head_seq").and_then(Value::as_bool) == Some(true) {
            return self.ok(json!({
                "rows": [],
                "continuation": null,
                "scan_limited": false,
                "skipped": 0,
                "withheld": 0,
                "head_seq": self.head_seq,
            }));
        }
        assert_eq!(b["parameters"], true, "the parameters name the unit");
        assert_eq!(b["limit"], 100);
        let action = b["action_type"].as_str().unwrap();
        let newest: Vec<&Value> = (self.log.iter().rev())
            .filter(|r| r["action_type"] == action)
            .collect();
        let at = b["continuation"].as_str().filter(|_| !self.log_loops);
        let from: usize = at.map_or(0, |c| c.parse().unwrap());
        let to = (from + self.log_page).min(newest.len());
        let mut next = (to < newest.len()).then(|| to.to_string());
        if self.log_loops {
            next = Some("again".to_owned());
        }
        let withheld = self.withheld.get(action).copied().unwrap_or(0);
        self.ok(
            json!({"rows": newest[from..to], "continuation": next, "scan_limited": false,
            "skipped": 0, "withheld": withheld}),
        )
    }
}
impl System for F {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        if program == "git" {
            let strs: Vec<&str> = args.iter().map(String::as_str).collect();
            match strs.as_slice() {
                [
                    "--no-replace-objects",
                    "-C",
                    clone,
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "core.fsmonitor=false",
                    "merge-base",
                    "--is-ancestor",
                    head,
                    "origin/main" | "main",
                ] => {
                    let ok = self
                        .git_ancestors
                        .contains(&((*clone).to_owned(), (*head).to_owned()));
                    return Ok(Reply {
                        success: ok,
                        exit: Some(i32::from(!ok)),
                        bytes: vec![],
                        stdout: vec![],
                    });
                }
                [
                    "--no-replace-objects",
                    "-C",
                    clone,
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "core.fsmonitor=false",
                    "log",
                    "-n",
                    "1",
                    "--format=%H",
                    "--extended-regexp",
                    grep,
                    "origin/main" | "main",
                ] => {
                    let matched = self.git_merged_prs.iter().any(|(c, pr)| {
                        c == clone && grep.contains(&format!("Merge pull request #{pr}("))
                    });
                    let out = if matched {
                        b"deadbeef12345678\n".to_vec()
                    } else {
                        vec![]
                    };
                    return Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: out.clone(),
                        stdout: out,
                    });
                }
                other => panic!("unexpected git call: {other:?}"),
            }
        }
        assert_eq!(program, "ont", "only the store is called");
        let mut args = args.to_vec();
        let store = args.iter().position(|a| a == "--store").map(|i| {
            let s = args[i + 1].clone();
            args.truncate(i);
            s
        });
        self.stores.push(store);
        self.calls.push((args.clone(), input.clone()));
        if let Some((command, answer)) = &self.refuse
            && *command == args[0]
        {
            return refused(answer.clone());
        }
        match args[0].as_str() {
            "get" => self.get(input),
            "search" => self.search(input),
            "aggregate" => self.aggregate(input),
            "read" => self.read_list(input),
            "render" => self.render(input),
            "log" => self.log(input),
            "fn" => {
                let name = args.get(1).map_or("", String::as_str);
                if let Some(answer) = self.fn_refusals.get(name) {
                    return refused(answer.clone());
                }
                match self.fns.get(name) {
                    Some(answer) => reply(
                        true,
                        json!({"function": name, "domain": "work", "answer": answer, "elapsed_ms": 1}),
                    ),
                    None => refused(json!({"code": "unknown_function", "function": name})),
                }
            }
            other => panic!("ont {other}: the verb reads only"),
        }
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.reads.borrow_mut().push(path.to_owned());
        match self.files.get(path) {
            Some(t) => Ok(t.clone().into_bytes()),
            None => Err(std::io::ErrorKind::NotFound.into()),
        }
    }
    fn pause(&mut self, _: std::time::Duration) {
        if let Some((kind, key, fields)) = self.later.take() {
            self.put(kind, key, fields);
        }
    }
    fn policy_file(&self) -> Option<std::path::PathBuf> {
        self.policy.as_ref().map(std::path::PathBuf::from)
    }
    fn wall(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(self.now)
    }
    fn work_root(&self) -> std::path::PathBuf {
        (self.work.clone()).unwrap_or_else(|| self.workspace_root().join("work"))
    }
    fn cwd(&self) -> std::io::Result<std::path::PathBuf> {
        match &self.cwd {
            Some(d) => Ok(d.into()),
            None => Err(std::io::ErrorKind::NotFound.into()),
        }
    }
    fn unit_installed(&self, name: &str) -> bool {
        self.installed_units
            .as_ref()
            .is_none_or(|units| units.contains(name))
    }
}

fn run(f: &mut F, call: &Call) -> Value {
    f.calls.clear();
    f.stores.clear();
    match execute(f, None, call) {
        Ok(v) => v,
        Err(e) => panic!("{} {} {}", e.code, e.field, e.detail),
    }
}
fn refusal(f: &mut F, call: &Call) -> Failure {
    f.calls.clear();
    f.stores.clear();
    execute(f, None, call).expect_err("a refusal")
}
fn key(k: &str) -> Call {
    Call::Key(k.into())
}
fn column(v: &Value, member: &str) -> Vec<Value> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x[member].clone())
        .collect()
}
fn strs(v: &[Value]) -> Vec<&str> {
    v.iter().map(|x| x.as_str().unwrap_or("<null>")).collect()
}

/// Requests: `n` of them, `said` at the given times; routed and superseded ones are not unrouted.
fn request(f: &mut F, key: &str, said: &str, route: &str, status: &str) {
    f.put("request", key, json!({"topic": "walk/one", "kind": "order", "said_at": said, "status": status,
        "route": route, "words_verified": key.len().is_multiple_of(2), "words": "invented", "reading": "invented"}));
}
fn intent(f: &mut F, key: &str, status: &str, more: Value) {
    let mut o = json!({"outcome": format!("Outcome of {key}."), "first_user": "An invented reader.", "status": status,
        "origin": oid("request", "q-start"), "amended_at": "2026-11-17T09:00:00Z"});
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("intent", key, o);
}
fn criterion(f: &mut F, key: &str, intent: &str, state: &str) {
    f.put(
        "criterion",
        key,
        json!({"intent": oid("intent", intent), "statement": format!("{key} holds."),
        "check": "count", "state": state, "added_at": "2026-11-17T09:00:00Z"}),
    );
}
fn unit(f: &mut F, key: &str, state: &str, more: Value) {
    let mut o = json!({"lane": "objective", "class": "plain", "objective": "An invented state.", "state": state,
        "added_at": "2026-11-17T09:00:00Z", "amended_at": "2026-11-17T09:00:00Z", "rounds": 0, "writers": []});
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("unit", key, o);
}
fn finding(f: &mut F, key: &str, severity: &str, state: &str, seen: &str, more: Value) {
    let mut o = json!({"kind": "drift", "detector": "invented", "summary": format!("Summary of {key}."),
        "severity": severity, "state": state, "first_seen_at": "2026-11-16T00:00:00Z", "last_seen_at": seen});
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("finding", key, o);
}
fn hold(f: &mut F, key: &str, status: &str, set: &str, more: Value) {
    let mut o = json!({"task": oid("task", "invented-task"), "effect": format!("effect of {key}"), "until": "a condition",
        "status": status, "set_at": set});
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("hold", key, o);
}
fn run_object(f: &mut F, key: &str, status: &str, started: &str, more: Value) {
    let mut o = json!({"role": "implementer", "runtime": "claude", "model": "invented-model", "status": status,
        "started_at": started});
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("run", key, o);
}
const CONFIG: &str = "/etc/agent-platform/deliver.json";
const LAST: &str = "/var/lib/agent-platform/deliver/last.json";
/// An invented store, with the keys in an order the verb must not rely on.
fn fixture() -> F {
    let mut f = F::empty();
    request(
        &mut f,
        "q-start",
        "2026-11-17T08:00:00Z",
        "intent",
        "current",
    );
    request(&mut f, "q-b", "2026-11-17T10:30:00Z", "unrouted", "current");
    request(&mut f, "q-a", "2026-11-15T10:30:00Z", "unrouted", "current");
    request(
        &mut f,
        "q-recent",
        "2026-11-17T11:00:00Z",
        "unrouted",
        "current",
    );
    request(
        &mut f,
        "q-old-superseded",
        "2026-11-10T10:30:00Z",
        "unrouted",
        "superseded",
    );
    request(
        &mut f,
        "q-aside",
        "2026-11-10T10:30:00Z",
        "aside",
        "current",
    );
    let long = "\u{3042}".repeat(100);
    intent(
        &mut f,
        "beta-index",
        "confirmed",
        json!({"confirmed_delegated": true, "lead_session": "s-lead"}),
    );
    intent(&mut f, "alpha-report", "assumed", json!({"outcome": long}));
    intent(&mut f, "delta-draft", "draft", json!({}));
    intent(&mut f, "gamma-done", "met", json!({}));
    for (k, i, s) in [
        ("c1", "alpha-report", "open"),
        ("c2", "alpha-report", "pass"),
        ("c3", "alpha-report", "pass"),
        ("c4", "beta-index", "fail"),
        ("c5", "beta-index", "waived"),
        ("c6", "gamma-done", "pass"),
    ] {
        criterion(&mut f, k, i, s);
    }
    let a = || oid("intent", "alpha-report");
    unit(
        &mut f,
        "u-run",
        "running",
        json!({"intent": a(), "repository": "o/r", "pull_request": 7, "head": "abc123"}),
    );
    unit(
        &mut f,
        "u-ready",
        "ready",
        json!({"intent": a(), "class": "contract", "waits_on": "a unit; a limit", "depends_on": [oid("unit", "u-run")]}),
    );
    unit(
        &mut f,
        "u-stop",
        "stopped",
        json!({"intent": oid("intent", "beta-index"), "stop_cause": "ci_failed", "stop_detail": "x"}),
    );
    unit(
        &mut f,
        "u-acc",
        "accepted",
        json!({"intent": oid("intent", "beta-index"), "repository": "o/r", "pull_request": 9}),
    );
    unit(&mut f, "u-draft", "draft", json!({"intent": a()}));
    unit(
        &mut f,
        "u-merged",
        "merged",
        json!({"intent": a(), "ended_at": "2026-11-16T10:00:00Z", "merged_commit": "def456"}),
    );
    unit(
        &mut f,
        "u-small",
        "ready",
        json!({"lane": "small", "origin": oid("request", "q-start")}),
    );
    finding(
        &mut f,
        "f-info",
        "info",
        "open",
        "2026-11-17T11:50:00Z",
        json!({}),
    );
    finding(
        &mut f,
        "f-act-old",
        "act",
        "open",
        "2026-11-17T08:00:00Z",
        json!({}),
    );
    finding(
        &mut f,
        "f-act-new",
        "act",
        "open",
        "2026-11-17T11:00:00Z",
        json!({}),
    );
    finding(
        &mut f,
        "f-urgent",
        "urgent",
        "open",
        "2026-11-17T09:00:00Z",
        json!({}),
    );
    finding(
        &mut f,
        "f-urgent-planned",
        "urgent",
        "planned",
        "2026-11-17T10:00:00Z",
        json!({"unit": oid("unit", "u-run")}),
    );
    finding(
        &mut f,
        "f-act-planned",
        "act",
        "planned",
        "2026-11-17T10:00:00Z",
        json!({"intent": oid("intent", "beta-index")}),
    );
    finding(
        &mut f,
        "f-dismissed",
        "urgent",
        "dismissed",
        "2026-11-17T11:59:00Z",
        json!({}),
    );
    run_object(
        &mut f,
        "act-run-2",
        "running",
        "2026-11-17T11:00:00Z",
        json!({"unit": oid("unit", "u-run")}),
    );
    run_object(
        &mut f,
        "act-run-1",
        "running",
        "2026-11-17T10:00:00Z",
        json!({"intent": a(), "role": "lead"}),
    );
    run_object(
        &mut f,
        "act-run-done",
        "closed",
        "2026-11-17T09:00:00Z",
        json!({"unit": oid("unit", "u-run"), "state": "ok", "ended_at": "2026-11-17T09:30:00Z"}),
    );
    hold(
        &mut f,
        "h-user",
        "active",
        "2026-11-17T07:00:00Z",
        json!({}),
    );
    hold(
        &mut f,
        "h-unit",
        "active",
        "2026-11-17T08:00:00Z",
        json!({"subject": oid("unit", "u-run"), "scope": "one unit"}),
    );
    hold(
        &mut f,
        "h-intent",
        "active",
        "2026-11-17T06:00:00Z",
        json!({"subject": a()}),
    );
    hold(
        &mut f,
        "h-other",
        "active",
        "2026-11-17T05:00:00Z",
        json!({"subject": oid("intent", "beta-index")}),
    );
    hold(
        &mut f,
        "h-lifted",
        "lifted",
        "2026-11-17T04:00:00Z",
        json!({}),
    );
    f.files.insert(
        CONFIG.into(),
        json!({"state": "/var/lib/agent-platform/deliver"}).to_string(),
    );
    f.files.insert(LAST.into(), json!({"at": "2026-11-17T11:30:00Z", "end": "current", "tip": "0123abc", "target": "/usr/local/bin/ap", "code": null}).to_string());
    f
}

fn args(a: &[&str]) -> Result<ap::status::Args, Failure> {
    let a: Vec<OsString> = a.iter().map(OsString::from).collect();
    parse(&a)
}
fn status(args: &[&str]) -> (Option<i32>, Vec<u8>, Value) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
        .arg("status")
        .args(args)
        .env("PATH", "/nonexistent")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let err = serde_json::from_slice(&out.stderr).unwrap_or(Value::Null);
    (out.status.code(), out.stdout, err)
}

// spec: specs/ap/status.md#R1
#[test]
fn r1_arguments_are_store_text_all_and_one_key_else_usage() {
    // `PATH` names no program: none of these reaches a store.
    let long = "k".repeat(513);
    for a in [
        vec!["--bogus"],
        vec!["--store"],
        vec!["--store", "relative"],
        vec!["--store", "/a", "--store", "/b"],
        vec!["--text", "--text"],
        vec!["--all", "--all"],
        vec!["--all", "some-key"],
        vec!["--all", "--brief"],
        vec!["--all", "--requests"],
        vec!["one", "two"],
        vec!["-x"],
        vec![long.as_str()],
        vec![""],
        vec!["a\u{1}b"],
    ] {
        let (status, out, e) = status(&a);
        assert_eq!(status, Some(2), "{a:?}");
        assert!(out.is_empty());
        assert_eq!(
            e,
            json!({"error": {"code": "usage", "field": "args", "detail": null}}),
            "{a:?}"
        );
    }
    for ok in [
        vec![],
        vec!["--text"],
        vec!["u-run", "--text", "--store", "/s"],
        vec!["--all"],
        vec!["--store", "/s", "--all", "--text"],
    ] {
        assert!(args(&ok).is_ok(), "{ok:?}");
    }
    // Without a form it is the brief of the working directory; the whole answer has a flag of its own.
    for brief in [vec![], vec!["--text"], vec!["--store", "/s"]] {
        assert!(matches!(args(&brief).unwrap().call, Call::Open(None)));
    }
    assert!(matches!(args(&["--all"]).unwrap().call, Call::Overview));
    // The retired form names the command that answers its question.
    let (code, _, e) = status(&["--term", "unit"]);
    assert_eq!(
        (code, e["error"]["code"].as_str()),
        (Some(2), Some("usage"))
    );
    assert!(
        e["error"]["detail"]
            .as_str()
            .unwrap()
            .ends_with("ap explain <word>")
    );
    // The store is forwarded to every call, and the verb reads no standard input.
    let mut f = fixture();
    execute(&mut f, Some("/tmp/scratch/store.sqlite"), &Call::Overview).unwrap();
    assert!(f.stores.len() > 5);
    assert!(
        f.stores
            .iter()
            .all(|s| s.as_deref() == Some("/tmp/scratch/store.sqlite"))
    );
}

// spec: specs/ap/status.md#R2
#[test]
fn r2_the_verb_only_reads() {
    for call in [Call::Overview, key("alpha-report"), key("u-run")] {
        let mut f = fixture();
        run(&mut f, &call); // the fake panics on any command that is not a read
        let names = f.names();
        assert!(
            names
                .iter()
                .all(|n| ["get", "search", "aggregate", "read", "render"].contains(n)),
            "{names:?}"
        );
        // Only the host's two files are read, and nothing is written (the host trait has no write).
        assert!(
            f.reads.borrow().iter().all(|p| p == CONFIG || p == LAST),
            "{:?}",
            f.reads
        );
    }
}

// spec: specs/ap/status.md#R2
#[test]
fn r2_the_log_is_read_by_the_indicators_only() {
    let mut f = indicator_store();
    indicators_of(&mut f, None);
    let reads = ["get", "search", "read", "render", "log"];
    assert!(
        f.names().iter().all(|n| reads.contains(n)),
        "{:?}",
        f.names()
    );
    assert!(f.names().contains(&"log"));
    assert!(f.reads.borrow().is_empty(), "no file is read");
    for call in [Call::Overview, key("u-a"), key("vps")] {
        let mut f = indicator_store();
        f.put(
            "request",
            "q-start",
            json!({"topic": "t", "kind": "order", "said_at": "2026-11-17T08:00:00Z",
            "status": "current", "route": "intent", "words_verified": true}),
        );
        let _ = execute(&mut f, None, &call);
        assert!(!f.names().contains(&"log"), "{:?}", f.names());
    }
}

// spec: specs/ap/status.md#R3
#[test]
fn r3_every_list_is_complete_qualified_and_filtered_by_required_properties() {
    let mut f = fixture();
    for i in 0..220 {
        unit(
            &mut f,
            &format!("p{i:03}"),
            "merged",
            json!({"intent": oid("intent", "alpha-report")}),
        );
        request(
            &mut f,
            &format!("q-bulk-{i:03}"),
            "2026-11-17T09:00:00Z",
            "unrouted",
            "current",
        );
        finding(
            &mut f,
            &format!("f-bulk-{i:03}"),
            "info",
            "open",
            "2026-11-17T09:00:00Z",
            json!({}),
        );
    }
    let v = run(&mut f, &Call::Overview);
    assert_eq!(v["requests_unrouted"]["count"], 223);
    assert_eq!(v["findings"].as_array().unwrap().len(), 226);
    // The closed units are counted by the engine and none is read: all 220 merged ones are counted.
    let alpha = &v["intents"].as_array().unwrap()[0];
    assert_eq!(alpha["units"]["merged"], 221);
    let of_units: Vec<&(Vec<String>, Value)> = f
        .calls
        .iter()
        .filter(|c| c.1["object_type"] == "unit")
        .collect();
    let names: Vec<&str> = of_units.iter().map(|c| c.0[0].as_str()).collect();
    assert_eq!(names, ["search", "aggregate"]);
    assert_eq!(
        of_units[0].1["where"]["all"],
        json!([{"in": ["state", ["stopped", "accepted", "running", "ready", "draft"]]}])
    );
    for (args, body) in &f.calls {
        if args[0] != "search" {
            continue;
        }
        let kind = body["object_type"].as_str().unwrap();
        for c in body["where"]["all"].as_array().unwrap() {
            let p = c.as_object().unwrap().values().next().unwrap()[0]
                .as_str()
                .unwrap();
            assert_eq!(
                f.schema["object_types"][kind]["properties"][p]["required"], true,
                "{kind}.{p}"
            );
        }
    }
    // A list that is not qualified is refused naming the list.
    for (kind, list) in [
        ("request", "requests"),
        ("intent", "intents"),
        ("unit", "units"),
        ("criterion", "criteria"),
        ("run", "runs"),
        ("finding", "findings"),
        ("hold", "holds"),
    ] {
        let mut f = fixture();
        f.unqualified = Some(kind);
        let e = refusal(&mut f, &Call::Overview);
        assert_eq!(
            (e.code, e.field.as_str()),
            ("store_answer_unqualified", list),
            "{kind}"
        );
    }
}

// spec: specs/ap/status.md#R4
#[test]
fn r4_the_time_and_the_schema_are_the_first_answers_of_the_store() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    // The fake's clock moves with every answer: the first one is the verb's `at`.
    assert_eq!(v["at"], "2026-11-17T12:00:00Z");
    assert_eq!(v["schema"], 63);
    let first_schema = v["schema"].clone();
    let members: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        members,
        [
            "at",
            "delivery",
            "findings",
            "holds",
            "intents",
            "needs_lead",
            "parked_findings",
            "requests_unrouted",
            "runs",
            "schema",
            "units"
        ]
    );
    assert_eq!(f.calls[0].1["object_type"], "request");
    // The time is not a clock of the host: another envelope, another print.
    let mut f = fixture();
    // One above the repository's schema, read when the test runs, so it holds after every later version.
    let other = serde_json::from_str::<Value>(SCHEMA).unwrap()["version"]
        .as_u64()
        .unwrap()
        + 1;
    f.schema["version"] = json!(other);
    let v = run(&mut f, &Call::Overview);
    assert_eq!(v["schema"], other);
    assert_ne!(v["schema"], first_schema);
}

// spec: specs/ap/status.md#R5
#[test]
fn r5_unrouted_requests_are_counted_and_the_oldest_twenty_listed() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    let r = &v["requests_unrouted"];
    assert_eq!(r["count"], 3);
    assert_eq!(
        strs(&column(&r["oldest"], "request")),
        ["q-a", "q-b", "q-recent"]
    );
    assert_eq!(
        r["oldest"][0],
        json!({"request": "q-a", "topic": "walk/one", "kind": "order", "said_at": "2026-11-15T10:30:00Z", "words_verified": false})
    );
    for i in 0..30 {
        request(
            &mut f,
            &format!("q-m{i:02}"),
            &format!("2026-11-16T10:{i:02}:00Z"),
            "unrouted",
            "current",
        );
    }
    let v = run(&mut f, &Call::Overview);
    assert_eq!(v["requests_unrouted"]["count"], 33);
    let oldest = column(&v["requests_unrouted"]["oldest"], "request");
    assert_eq!(oldest.len(), 20);
    assert_eq!(strs(&oldest)[..3], ["q-a", "q-m00", "q-m01"]);
}

// spec: specs/ap/status.md#R6
#[test]
fn r6_each_open_intent_is_listed_with_its_criteria_and_units() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    let intents = v["intents"].as_array().unwrap();
    assert_eq!(
        strs(&column(&v["intents"], "intent")),
        ["alpha-report", "beta-index", "delta-draft"]
    );
    let alpha = &intents[0];
    assert_eq!(alpha["status"], "assumed");
    assert_eq!(alpha["confirmed"], "no");
    assert_eq!(alpha["lead_session"], Value::Null);
    assert_eq!(
        alpha["criteria"],
        json!({"open": 1, "pass": 2, "fail": 0, "waived": 0})
    );
    assert_eq!(
        alpha["units"],
        json!({"draft": 1, "merged": 1, "ready": 1, "running": 1})
    );
    // 200 bytes cut back to a character boundary: 66 characters of three bytes.
    let outcome = alpha["outcome"].as_str().unwrap();
    assert_eq!(outcome.len(), 198);
    assert_eq!(alpha["outcome_cut"], true);
    assert!(
        f.objects[&("intent".to_owned(), "alpha-report".to_owned())]["outcome"]
            .as_str()
            .unwrap()
            .starts_with(outcome)
    );
    let beta = &intents[1];
    assert_eq!(
        (beta["confirmed"].as_str(), beta["lead_session"].as_str()),
        (Some("by delegation"), Some("s-lead"))
    );
    assert_eq!(
        beta["criteria"],
        json!({"open": 0, "pass": 0, "fail": 1, "waived": 1})
    );
    assert_eq!(
        (
            intents[2]["outcome"].as_str(),
            intents[2]["outcome_cut"].as_bool()
        ),
        (Some("Outcome of delta-draft."), Some(false))
    );
    assert_eq!(intents[2]["units"], json!({}));
}

// spec: specs/ap/status.md#R7
#[test]
fn r7_live_units_are_ordered_and_carry_what_waits_or_stopped_them() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    assert_eq!(
        strs(&column(&v["units"], "unit")),
        ["u-stop", "u-acc", "u-run", "u-ready", "u-small"]
    );
    let u = v["units"].as_array().unwrap();
    assert_eq!(
        u[0],
        json!({"unit": "u-stop", "intent": "beta-index", "lane": "objective", "class": "plain", "wave": null,
        "state": "stopped", "repository": null, "pull_request": null, "head": null, "depends_on": [], "stop_cause": "ci_failed"})
    );
    assert_eq!(
        u[2],
        json!({"unit": "u-run", "intent": "alpha-report", "lane": "objective", "class": "plain", "wave": null,
        "state": "running", "repository": "o/r", "pull_request": 7, "head": "abc123", "depends_on": []})
    );
    assert_eq!(u[3]["waits_on"], "a unit; a limit");
    assert_eq!(u[3]["depends_on"], json!(["u-run"]));
    assert!(
        u[3].get("stop_cause").is_none()
            && u[2].get("waits_on").is_none()
            && u[0].get("waits_on").is_none()
    );
    assert_eq!(
        (u[4]["intent"].clone(), u[4]["waits_on"].clone()),
        (Value::Null, Value::Null)
    );
}

// spec: specs/ap/status.md#R7
// spec: specs/ap/status.md#R17
// spec: specs/ap/status.md#R45
#[test]
fn r7_r17_r45_a_unit_with_a_wave_shows_it_after_its_class() {
    let mut f = fixture();
    f.objects
        .get_mut(&("unit".to_owned(), "u-run".to_owned()))
        .unwrap()["wave"] = json!(3);
    f.objects
        .get_mut(&("unit".to_owned(), "u-draft".to_owned()))
        .unwrap()["wave"] = json!(12);
    // R7: the member after `class`, the unit's wave or null; R14's rows have it too.
    let v = run(&mut f, &Call::Overview);
    let u = v["units"].as_array().unwrap();
    assert_eq!(
        (u[2]["unit"].clone(), u[2]["wave"].clone()),
        (json!("u-run"), json!(3))
    );
    assert_eq!(
        (u[0]["unit"].clone(), u[0]["wave"].clone()),
        (json!("u-stop"), Value::Null)
    );
    assert!(u.iter().all(|x| x.get("wave").is_some()));
    let shown = run(&mut f, &key("alpha-report"));
    let rows = shown["units"].as_array().unwrap();
    let draft = rows.iter().find(|r| r["unit"] == "u-draft").unwrap();
    assert_eq!(draft["wave"], 12);
    // R17: ` w<wave>` directly after the class; a unit without one as before.
    let text = text_of(&Call::Overview, &v);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&"u-run running plain w3 o/r#7"), "{text}");
    assert!(lines.contains(&"u-acc accepted plain o/r#9"), "{text}");
    // R45: the brief's line of a unit has no wave.
    let lines = brief(&mut f, "alpha-report");
    assert!(
        lines.iter().any(|l| l == "unit u-run running plain - min"),
        "{lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains(" w3") || l.contains(" w12"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("unit u-ready ready contract waits on")),
        "{lines:?}"
    );
}

// spec: specs/ap/status.md#R8
#[test]
fn r8_running_stages_are_listed_oldest_first() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    assert_eq!(
        v["runs"],
        json!([
        {"run": "act-run-1", "unit": null, "intent": "alpha-report", "role": "lead", "runtime": "claude", "model": "invented-model", "started_at": "2026-11-17T10:00:00Z"},
        {"run": "act-run-2", "unit": "u-run", "intent": null, "role": "implementer", "runtime": "claude", "model": "invented-model", "started_at": "2026-11-17T11:00:00Z"}])
    );
}

// spec: specs/ap/status.md#R9
#[test]
fn r9_open_and_planned_findings_come_by_severity_then_newest() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    assert_eq!(
        strs(&column(&v["findings"], "finding")),
        [
            "f-urgent-planned",
            "f-urgent",
            "f-act-new",
            "f-act-planned",
            "f-act-old",
            "f-info"
        ]
    );
    assert_eq!(
        v["findings"][1],
        json!({"finding": "f-urgent", "severity": "urgent", "kind": "drift", "state": "open",
        "summary": "Summary of f-urgent.", "last_seen_at": "2026-11-17T09:00:00Z"})
    );
}

// spec: specs/ap/status.md#R10
#[test]
fn r10_active_holds_are_listed_with_what_they_name() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    assert_eq!(
        strs(&column(&v["holds"], "hold")),
        ["h-other", "h-intent", "h-user", "h-unit"]
    );
    assert_eq!(
        v["holds"][3],
        json!({"hold": "h-unit", "effect": "effect of h-unit", "until": "a condition", "subject": {"type": "unit", "key": "u-run"}, "unit": "u-run", "intent": null, "scope": "one unit"})
    );
    assert_eq!(
        v["holds"][2],
        json!({"hold": "h-user", "effect": "effect of h-user", "until": "a condition", "subject": null, "unit": null, "intent": null, "scope": null})
    );
}

// spec: specs/ap/status.md#R10
#[test]
fn r10_a_hold_names_its_subject() {
    let mut f = fixture();
    // A hold on a host and one on a finding, a hold on a task alone, and one written before schema 24 that names
    // a unit by the property `unit`: its subject, unit and intent are null.
    hold(
        &mut f,
        "h-host",
        "active",
        "2026-11-17T09:00:00Z",
        json!({"subject": oid("host", "pc"), "scope": "the PC"}),
    );
    hold(
        &mut f,
        "h-finding",
        "active",
        "2026-11-17T09:30:00Z",
        json!({"subject": oid("finding", "f-info")}),
    );
    hold(
        &mut f,
        "h-old",
        "active",
        "2026-11-17T10:00:00Z",
        json!({"unit": oid("unit", "u-run")}),
    );
    let v = run(&mut f, &Call::Overview);
    let row = |key: &str| {
        v["holds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["hold"] == key)
            .unwrap()
            .clone()
    };
    let named = |h: Value| [h["subject"].clone(), h["unit"].clone(), h["intent"].clone()];
    assert_eq!(
        named(row("h-host")),
        [
            json!({"type": "host", "key": "pc"}),
            Value::Null,
            Value::Null
        ]
    );
    assert_eq!(
        named(row("h-finding")),
        [
            json!({"type": "finding", "key": "f-info"}),
            Value::Null,
            Value::Null
        ]
    );
    assert_eq!(
        named(row("h-unit")),
        [
            json!({"type": "unit", "key": "u-run"}),
            json!("u-run"),
            Value::Null
        ]
    );
    assert_eq!(
        named(row("h-intent")),
        [
            json!({"type": "intent", "key": "alpha-report"}),
            Value::Null,
            json!("alpha-report")
        ]
    );
    assert_eq!(named(row("h-old")), [Value::Null, Value::Null, Value::Null]);
    // The text forms print a subject of another type where a unit is printed.
    let text = text_of(&Call::Overview, &v);
    assert!(
        text.contains("effect of h-host until a condition host pc\n"),
        "{text}"
    );
    assert!(
        text.contains("effect of h-finding until a condition finding f-info\n"),
        "{text}"
    );
    assert!(
        text.contains("effect of h-unit until a condition unit u-run\n"),
        "{text}"
    );
    let lines = brief(&mut f, "alpha-report");
    assert!(
        lines
            .iter()
            .any(|l| l == "hold effect of h-host until a condition host pc scope the PC"),
        "{lines:?}"
    );
    // The unit's own page lists the holds that name it, and the host's hold is not among them.
    let unit = run(&mut f, &key("u-run"));
    assert_eq!(strs(&column(&unit["holds"], "hold")), ["h-unit"]);
}

// spec: specs/ap/status.md#R11
#[test]
fn r11_delivery_is_the_last_record_where_the_request_of_delivery_names_it() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    assert_eq!(
        v["delivery"],
        json!({"at": "2026-11-17T11:30:00Z", "end": "current", "tip": "0123abc", "target": "/usr/local/bin/ap"})
    );
    assert!(v.get("delivery_unreadable").is_none());
    // Another state directory: its last.json is read, a trailing slash is not doubled.
    f.files
        .insert(CONFIG.into(), json!({"state": "/srv/other/"}).to_string());
    f.files.insert(
        "/srv/other/last.json".into(),
        json!({"at": "T", "end": "failed", "tip": "t", "target": "x"}).to_string(),
    );
    assert_eq!(run(&mut f, &Call::Overview)["delivery"]["end"], "failed");
    // No request of delivery, or one without a state: the default directory.
    for config in [
        None,
        Some("{}"),
        Some("not json"),
        Some("{\"state\": \"relative\"}"),
    ] {
        let mut f = fixture();
        f.files.remove(CONFIG);
        config.map(|c| f.files.insert(CONFIG.into(), c.into()));
        assert_eq!(
            run(&mut f, &Call::Overview)["delivery"]["end"],
            "current",
            "{config:?}"
        );
    }
    // A record that cannot be read: null, and said so.
    for last in [None, Some("garbage"), Some("[1]")] {
        let mut f = fixture();
        f.files.remove(LAST);
        last.map(|l| f.files.insert(LAST.into(), l.into()));
        let v = run(&mut f, &Call::Overview);
        assert_eq!(
            (v["delivery"].clone(), v["delivery_unreadable"].clone()),
            (Value::Null, json!(true)),
            "{last:?}"
        );
    }
}

// spec: specs/ap/status.md#R12
#[test]
fn r12_what_the_lead_acts_on_first_comes_in_a_fixed_order() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    let need = |kind: &str, key: &str, why: &str| json!({"kind": kind, "key": key, "why": why});
    assert_eq!(
        v["needs_lead"],
        json!([
            need("finding", "f-urgent", "Summary of f-urgent."),
            need("unit", "u-stop", "ci_failed"),
            need("unit", "u-acc", "waits for the Lead's reading or merge"),
            need("finding", "f-act-new", "Summary of f-act-new."),
            need("finding", "f-act-old", "Summary of f-act-old."),
            need("request", "q-a", "unrouted since 2026-11-15T10:30:00Z")
        ])
    );
    // Exactly 86,400 seconds is not more than a day.
    request(
        &mut f,
        "q-edge",
        "2026-11-16T12:00:00Z",
        "unrouted",
        "current",
    );
    request(
        &mut f,
        "q-over",
        "2026-11-16T11:59:59Z",
        "unrouted",
        "current",
    );
    let v = run(&mut f, &Call::Overview);
    let keys = column(&v["needs_lead"], "key");
    assert!(
        keys.contains(&json!("q-over")) && !keys.contains(&json!("q-edge")),
        "{keys:?}"
    );
}

// spec: specs/ap/status.md#R13
#[test]
fn r13_a_key_is_an_intent_then_a_unit_else_unknown() {
    let mut f = fixture();
    assert_eq!(run(&mut f, &key("alpha-report"))["intent"], "alpha-report");
    assert_eq!(run(&mut f, &key("alpha-report")).get("also_unit"), None);
    assert_eq!(run(&mut f, &key("u-run"))["unit"], "u-run");
    let e = refusal(&mut f, &key("nothing"));
    assert_eq!((e.code, e.field.as_str()), ("unknown_key", "key"));
    // A key that names both prints the intent and says so.
    unit(&mut f, "alpha-report", "ready", json!({}));
    let v = run(&mut f, &key("alpha-report"));
    assert_eq!(
        (v["intent"].as_str(), v["also_unit"].as_bool()),
        (Some("alpha-report"), Some(true))
    );
    assert!(v.get("unit").is_none());
}

// spec: specs/ap/status.md#R14
#[test]
fn r14_an_intent_is_printed_in_full_with_its_units_findings_reviews_and_holds() {
    let mut f = fixture();
    f.put("request", "q-routed", json!({"topic": "walk/one", "kind": "order", "said_at": "2026-11-17T08:30:00Z", "status": "current",
        "route": "intent", "intent": oid("intent", "alpha-report"), "words_verified": true}));
    for (k, i, started) in [
        ("rv-old", "alpha-report", "2026-11-17T09:10:00Z"),
        ("rv-new", "alpha-report", "2026-11-17T09:20:00Z"),
        ("rv-other", "beta-index", "2026-11-17T09:30:00Z"),
    ] {
        f.put("review", k, json!({"kind": "plan", "intent": oid("intent", i), "head": "h", "round": 1, "status": "closed", "verdict": "accept",
            "started_at": started, "closed_at": "2026-11-17T09:40:00Z", "task": oid("task", "t")}));
    }
    f.put("review", "rv-page", json!({"kind": "page", "unit": oid("unit", "u-run"), "head": "h", "status": "closed", "started_at": "2026-11-17T09:00:00Z"}));
    let v = run(&mut f, &key("alpha-report"));
    // What `ap intent show` prints, intent properties and all.
    for m in [
        "intent",
        "outcome",
        "status",
        "criteria",
        "requests",
        "confirmed",
        "first_user",
        "amended_at",
    ] {
        assert!(v.get(m).is_some(), "{m}");
    }
    assert_eq!(strs(&column(&v["requests"], "request")), ["q-routed"]);
    assert_eq!(
        strs(&column(&v["criteria"], "criterion")),
        ["c1", "c2", "c3"]
    );
    // Units of every state, in the order of the page; the end of a merged one.
    assert_eq!(
        strs(&column(&v["units"], "unit")),
        ["u-run", "u-ready", "u-draft", "u-merged"]
    );
    assert_eq!(v["units"][3]["ended_at"], "2026-11-16T10:00:00Z");
    assert_eq!(v["units"][3]["merged_commit"], "def456");
    assert_eq!(v["units"][0]["merged_commit"], Value::Null);
    // Its own findings only (the fixture's open ones name no intent); the others of act or urgent counted.
    assert_eq!(
        strs(&column(&v["findings"], "finding")),
        ["f-urgent-planned"]
    );
    assert_eq!(v["findings_elsewhere"], 3);
    assert_eq!(
        strs(&column(&v["plan_reviews"], "review")),
        ["rv-new", "rv-old"]
    );
    assert_eq!(
        v["plan_reviews"][0],
        json!({"review": "rv-new", "head": "h", "round": 1, "status": "closed", "verdict": "accept",
        "started_at": "2026-11-17T09:20:00Z", "closed_at": "2026-11-17T09:40:00Z"})
    );
    // Every active hold; those that name the intent or one of its units first, marked.
    assert_eq!(
        strs(&column(&v["holds"], "hold")),
        ["h-intent", "h-unit", "h-other", "h-user"]
    );
    assert_eq!(
        column(&v["holds"], "here"),
        [json!(true), json!(true), json!(false), json!(false)]
    );
    // The reads of the page's review kind are by the required property `kind`.
    let search = f
        .calls
        .iter()
        .find(|c| c.1["object_type"] == "review")
        .unwrap();
    assert_eq!(
        search.1["where"],
        json!({"all": [{"eq": ["kind", "plan"]}]})
    );
    // Beta has a unit planned-into finding by intent.
    let beta = run(&mut f, &key("beta-index"));
    assert!(strs(&column(&beta["findings"], "finding")).contains(&"f-act-planned"));
    assert_eq!(strs(&column(&beta["units"], "unit")), ["u-stop", "u-acc"]);
}

// spec: specs/ap/status.md#R14
#[test]
fn intent_findings_are_its_own_and_the_others_counted() {
    let mut f = fixture();
    let about = |t: &str, k: &str| json!({"subject": oid(t, k)});
    // Of alpha: by its subject alone (no intent, no unit), the intent or a unit of any state.
    // Of beta: its unit as subject, and one by its intent.
    let (at, before) = ("2026-11-17T10:30:00Z", "2026-11-17T09:30:00Z");
    for (k, severity, state, seen, (t, of)) in [
        ("f-of-intent", "act", "open", at, ("intent", "alpha-report")),
        ("f-of-merged", "info", "open", at, ("unit", "u-merged")),
        (
            "f-of-draft",
            "urgent",
            "planned",
            before,
            ("unit", "u-draft"),
        ),
        ("f-of-beta-unit", "urgent", "open", at, ("unit", "u-stop")),
        ("f-beta-info", "info", "open", at, ("intent", "beta-index")),
    ] {
        finding(&mut f, k, severity, state, seen, about(t, of));
    }
    let v = run(&mut f, &key("alpha-report"));
    assert_eq!(
        strs(&column(&v["findings"], "finding")),
        [
            "f-urgent-planned",
            "f-of-draft",
            "f-of-intent",
            "f-of-merged"
        ]
    );
    assert_eq!(
        v["findings"][2],
        json!({"finding": "f-of-intent", "severity": "act", "kind": "drift", "state": "open",
            "summary": "Summary of f-of-intent.", "last_seen_at": at})
    );
    // The others open of act or urgent: f-urgent, f-act-new, f-act-old and beta's unit's; no info, no planned.
    assert_eq!(v["findings_elsewhere"], 4);
    let text = text_of(&key("alpha-report"), &v);
    assert!(text.contains("\nfindings_elsewhere: 4\n"), "{text}");
    let beta = run(&mut f, &key("beta-index"));
    assert_eq!(
        strs(&column(&beta["findings"], "finding")),
        ["f-of-beta-unit", "f-act-planned", "f-beta-info"]
    );
    // f-urgent, f-act-new, f-act-old and alpha's intent's; alpha's planned ones are not open.
    assert_eq!(beta["findings_elsewhere"], 4);
    // None elsewhere is 0.
    let mut g = F::empty();
    intent(&mut g, "lone", "confirmed", json!({}));
    finding(&mut g, "f-lone", "act", "open", at, about("intent", "lone"));
    finding(&mut g, "f-info-only", "info", "open", at, json!({}));
    let lone = run(&mut g, &key("lone"));
    assert_eq!(strs(&column(&lone["findings"], "finding")), ["f-lone"]);
    assert_eq!(lone["findings_elsewhere"], 0);
    // A key that is also a unit keeps the intent form with these members.
    unit(
        &mut f,
        "alpha-report",
        "ready",
        json!({"intent": oid("intent", "beta-index")}),
    );
    let both = run(&mut f, &key("alpha-report"));
    assert_eq!(both["also_unit"], true);
    assert_eq!(both["findings"], v["findings"]);
    assert_eq!(both["findings_elsewhere"], 4);
}

// spec: specs/ap/status.md#R15
#[test]
fn r15_a_unit_is_printed_with_its_page_reviews_runs_holds_and_blockers() {
    let mut f = fixture();
    f.put("unit", "u-dep", json!({"lane": "objective", "class": "plain", "state": "ready", "objective": "A page | with \\ pipes\nand two lines.",
        "interface": "line one\nline two", "depends_on": [oid("unit", "u-run"), oid("unit", "u-merged"), oid("unit", "u-gone")],
        "intent": oid("intent", "alpha-report")}));
    f.put("review", "act-rv|1\\x", json!({"kind": "packet", "unit": oid("unit", "u-dep"), "head": "h1", "round": 2, "status": "closed",
        "verdict": "repair", "started_at": "2026-11-17T09:00:00Z", "closed_at": "2026-11-17T09:10:00Z", "report": "/a/report.md"}));
    f.put("review", "rv-2", json!({"kind": "page", "unit": oid("unit", "u-dep"), "head": "h0", "status": "running", "started_at": "2026-11-17T08:00:00Z"}));
    run_object(
        &mut f,
        "act-run-9",
        "closed",
        "2026-11-17T10:00:00Z",
        json!({"unit": oid("unit", "u-dep"), "state": "ok", "ended_at": "2026-11-17T10:30:00Z",
        "input_tokens": 5, "cache_read_tokens": 6, "cache_write_tokens": 7, "output_tokens": 8}),
    );
    hold(
        &mut f,
        "h-dep",
        "active",
        "2026-11-17T03:00:00Z",
        json!({"subject": oid("unit", "u-dep")}),
    );
    let v = run(&mut f, &Call::KeyFull("u-dep".into()));
    // Every property of the page whole, unchanged.
    assert_eq!(v["objective"], "A page | with \\ pipes\nand two lines.");
    assert_eq!(v["interface"], "line one\nline two");
    assert_eq!(v["unit"], "u-dep");
    // Reviews in the order of the view (oldest first), the key unescaped, each read with `get`.
    assert_eq!(
        strs(&column(&v["reviews"], "review")),
        ["rv-2", "act-rv|1\\x"]
    );
    assert_eq!(
        v["reviews"][1],
        json!({"review": "act-rv|1\\x", "kind": "packet", "head": "h1", "round": 2, "status": "closed",
        "verdict": "repair", "closed_at": "2026-11-17T09:10:00Z", "report": "/a/report.md"})
    );
    assert_eq!(v["reviews"][0]["report"], Value::Null);
    assert_eq!(
        v["runs"],
        json!([{"run": "act-run-9", "role": "implementer", "model": "invented-model", "status": "closed", "state": "ok",
        "started_at": "2026-11-17T10:00:00Z", "ended_at": "2026-11-17T10:30:00Z", "tokens": {"input": 5, "cache_read": 6, "cache_write": 7, "output": 8}}])
    );
    assert_eq!(strs(&column(&v["holds"], "hold")), ["h-dep"]);
    // Dependencies that are not merged or done: their states; a missing unit has none.
    assert_eq!(
        v["blocked_by"],
        json!([{"unit": "u-run", "state": "running"}, {"unit": "u-gone", "state": null}])
    );
}

// spec: specs/ap/status.md#R16
#[test]
fn r16_reviews_and_runs_come_through_views_then_get_and_a_cut_view_is_unqualified() {
    let mut f = fixture();
    f.put("review", "rv-1", json!({"kind": "page", "unit": oid("unit", "u-run"), "head": "h", "status": "closed", "started_at": "2026-11-17T09:00:00Z"}));
    run(&mut f, &Call::KeyFull("u-run".into()));
    let seen: Vec<(String, String)> = f
        .calls
        .iter()
        .map(|c| {
            (
                c.0[0].clone(),
                c.1["view"]
                    .as_str()
                    .or(c.1["id"]["object_type"].as_str())
                    .unwrap_or("")
                    .to_owned(),
            )
        })
        .collect();
    assert!(
        seen.contains(&("render".into(), "reviews_of_unit".into()))
            && seen.contains(&("render".into(), "runs_of_unit".into()))
    );
    assert!(
        seen.contains(&("get".into(), "review".into()))
            && seen.contains(&("get".into(), "run".into()))
    );
    assert!(
        !f.calls.iter().any(|c| c.0[0] == "search"
            && ["review", "run"].contains(&c.1["object_type"].as_str().unwrap()))
    );
    f.truncated = true;
    let e = refusal(&mut f, &Call::KeyFull("u-run".into()));
    assert_eq!(
        (e.code, e.field.as_str()),
        ("store_answer_unqualified", "reviews_of_unit")
    );
    // A key the view lists and the store does not have is unreadable, not skipped.
    let mut f = fixture();
    f.ghost = Some("rv-ghost".into());
    let e = refusal(&mut f, &Call::KeyFull("u-run".into()));
    assert_eq!(
        (e.code, e.field.as_str()),
        ("store_answer_unreadable", "review")
    );
    // A view answer whose rows are not the count it states is unreadable too.
    let mut f = fixture();
    f.skew = true;
    for call in [Call::KeyFull("u-run".into()), Call::Key("u-run".into())] {
        assert_eq!(refusal(&mut f, &call).code, "store_answer_unreadable");
    }
    // The short answer refuses a listed review the store does not have, as the full one does.
    let mut f = fixture();
    f.ghost = Some("rv-ghost".into());
    let e = refusal(&mut f, &Call::Key("u-run".into()));
    assert_eq!(
        (e.code, e.field.as_str()),
        ("store_answer_unreadable", "review")
    );
}

// spec: specs/ap/status.md#R17
#[test]
fn r17_the_overview_text_is_one_golden_text() {
    let mut f = fixture();
    let v = run(&mut f, &Call::Overview);
    let text = text_of(&Call::Overview, &v);
    assert_eq!(text, GOLDEN, "{text}");
    assert!(text.is_ascii());
}
const GOLDEN: &str = "\
status 2026-11-17T12:00:00Z schema work@63
NEEDS THE LEAD
finding f-urgent: Summary of f-urgent.
unit u-stop: ci_failed
unit u-acc: waits for the Lead's reading or merge
finding f-act-new: Summary of f-act-new.
finding f-act-old: Summary of f-act-old.
request q-a: unrouted since 2026-11-15T10:30:00Z
INTENTS
alpha-report assumed (assumed) criteria 2/0/1 units draft=1 merged=1 ready=1 running=1
beta-index confirmed (by delegation) criteria 0/1/0 units accepted=1 stopped=1
delta-draft draft criteria 0/0/0 units none
UNITS
u-stop stopped plain - stopped: ci_failed
u-acc accepted plain o/r#9
u-run running plain o/r#7
u-ready ready contract - waits on a unit; a limit
u-small ready plain -
RUNNING
lead invented-model alpha-report since 2026-11-17T10:00:00Z (act-run-1)
implementer invented-model u-run since 2026-11-17T11:00:00Z (act-run-2)
FINDINGS
urgent drift planned f-urgent-planned: Summary of f-urgent-planned.
urgent drift open f-urgent: Summary of f-urgent.
act drift open f-act-new: Summary of f-act-new.
act drift planned f-act-planned: Summary of f-act-planned.
act drift open f-act-old: Summary of f-act-old.
info drift open f-info: Summary of f-info.
PARKED FINDINGS
none
HOLDS
effect of h-other until a condition intent beta-index
effect of h-intent until a condition intent alpha-report
effect of h-user until a condition
effect of h-unit until a condition unit u-run
REQUESTS NOT ROUTED
3 unrouted, the oldest first
2026-11-15T10:30:00Z order walk/one q-a
2026-11-17T10:30:00Z order walk/one q-b
2026-11-17T11:00:00Z order walk/one q-recent
DELIVERY
2026-11-17T11:30:00Z current tip 0123abc target /usr/local/bin/ap
";

// spec: specs/ap/status.md#R17
#[test]
fn r17_the_text_stays_within_80_lines_and_says_what_it_cut() {
    let mut f = fixture();
    for i in 0..120 {
        unit(
            &mut f,
            &format!("p{i:03}"),
            ["ready", "running", "stopped", "accepted"][i % 4],
            json!({"intent": oid("intent", "alpha-report")}),
        );
        request(
            &mut f,
            &format!("q-bulk-{i:03}"),
            "2026-11-10T09:00:00Z",
            "unrouted",
            "current",
        );
        finding(
            &mut f,
            &format!("f-bulk-{i:03}"),
            ["urgent", "act", "info"][i % 3],
            "open",
            "2026-11-17T09:00:00Z",
            json!({}),
        );
        hold(
            &mut f,
            &format!("h-bulk-{i:03}"),
            "active",
            "2026-11-17T03:00:00Z",
            json!({}),
        );
        run_object(
            &mut f,
            &format!("act-bulk-{i:03}"),
            "running",
            "2026-11-17T09:00:00Z",
            json!({}),
        );
        intent(&mut f, &format!("bulk-intent-{i:03}"), "draft", json!({}));
    }
    let v = run(&mut f, &Call::Overview);
    let text = text_of(&Call::Overview, &v);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() <= 92, "{} lines", lines.len());
    let after = |h: &str| lines.iter().position(|l| *l == h).unwrap();
    // Each section: at most nine entries, then what it cut.
    let more = |from: &str, to: &str, total: usize| {
        let body = &lines[after(from) + 1..after(to)];
        assert_eq!(body.len(), 10, "{from}: {body:?}");
        assert_eq!(body[9], format!("(+{} more)", total - 9));
    };
    more(
        "NEEDS THE LEAD",
        "INTENTS",
        v["needs_lead"].as_array().unwrap().len(),
    );
    more("INTENTS", "UNITS", 123);
    more("UNITS", "RUNNING", 5 + 120);
    more("RUNNING", "FINDINGS", 122);
    more("FINDINGS", "PARKED FINDINGS", 6 + 120);
    more("HOLDS", "REQUESTS NOT ROUTED", 4 + 120);
    let requests = &lines[after("REQUESTS NOT ROUTED") + 1..after("DELIVERY")];
    assert_eq!(requests.len(), 7, "{requests:?}");
    assert_eq!(requests[6], "(+118 more)");
    // A store without anything prints its headings and `none`.
    let mut empty = F::empty();
    let v = run(&mut empty, &Call::Overview);
    let text = text_of(&Call::Overview, &v);
    let want = [
        "NEEDS THE LEAD",
        "INTENTS",
        "UNITS",
        "RUNNING",
        "FINDINGS",
        "PARKED FINDINGS",
        "HOLDS",
        "REQUESTS NOT ROUTED",
    ];
    for h in want {
        let i = text.lines().position(|l| l == h).unwrap();
        assert_eq!(text.lines().nth(i + 1), Some("none"), "{h}");
    }
    assert!(text.ends_with("DELIVERY\nunreadable\n"), "{text}");
    assert_eq!(
        text.lines().next(),
        Some("status 2026-11-17T12:00:00Z schema work@63")
    );
}

// spec: specs/ap/status.md#R17
#[test]
fn r17_a_stored_value_with_a_line_break_or_control_character_is_one_line() {
    let mut f = fixture();
    finding(
        &mut f,
        "f-lines",
        "urgent",
        "open",
        "2026-11-17T11:59:00Z",
        json!({"summary": "two\nlines\u{1b}[31m red"}),
    );
    let v = run(&mut f, &Call::Overview);
    let text = text_of(&Call::Overview, &v);
    assert!(
        text.contains("urgent drift open f-lines: two lines [31m red\n"),
        "{text}"
    );
    assert!(!text.contains('\u{1b}'));
}

// spec: specs/ap/status.md#R18
#[test]
fn r18_the_text_of_a_key_is_every_member_with_its_texts_whole() {
    let mut f = fixture();
    f.put("unit", "u-page", json!({"lane": "objective", "class": "plain", "state": "ready", "objective": "A page | with \\ pipes\n\nand blank line.",
        "interface": "one line", "intent": oid("intent", "alpha-report"), "write_set": ["a/**", "b"], "note": "x\u{7}y"}));
    let v = run(&mut f, &Call::KeyFull("u-page".into()));
    let text = text_of(&Call::KeyFull("u-page".into()), &v);
    assert!(
        text.contains("objective:\n  A page | with \\ pipes\n  \n  and blank line.\n"),
        "{text}"
    );
    assert!(text.contains("interface: one line\n"));
    assert!(text.contains("intent: intent alpha-report\n"));
    assert!(text.contains("write_set:\n  - a/**\n  - b\n"), "{text}");
    assert!(text.contains("note: x?y\n"));
    assert!(text.contains("blocked_by: none\n") && text.contains("reviews: none\n"));
    // No bound: a text of 100,000 bytes is printed whole.
    let big = "word ".repeat(20_000);
    f.put(
        "unit",
        "u-big",
        json!({"lane": "objective", "class": "plain", "state": "ready", "objective": big}),
    );
    let v = run(&mut f, &Call::KeyFull("u-big".into()));
    assert!(text_of(&Call::KeyFull("u-big".into()), &v).contains(&format!("objective: {big}\n")));
    let v = run(&mut f, &key("alpha-report"));
    let text = text_of(&key("alpha-report"), &v);
    assert!(text.contains("c1 holds.") && text.contains("u-merged") && text.contains("h-intent"));
}

// spec: specs/ap/status.md#R22
#[test]
fn r22_every_call_to_the_store_goes_through_the_module_store() {
    let source = include_str!("../src/status.rs");
    for direct in [".call(", "\"ont\"", "Command", "std::fs"] {
        assert!(
            !source.contains(direct),
            "status.rs reaches outside store.rs: {direct}"
        );
    }
}

// spec: specs/ap/status.md#R22
#[test]
fn r22_a_refusal_of_the_store_keeps_its_code_and_names_the_step() {
    let mut f = fixture();
    f.refuse = Some(("search", json!({"code": "store_unavailable"})));
    let e = refusal(&mut f, &Call::Overview);
    assert_eq!(
        (e.code, e.field.as_str(), e.detail["code"].clone()),
        ("store_refused", "requests", json!("store_unavailable"))
    );
    assert_eq!(ap::store::code(&e), "store_unavailable");
    // An answer that is not the engine's is unreadable, never printed.
    let mut f = fixture();
    f.refuse = None;
    f.objects.remove(&("unit".to_owned(), "u-run".to_owned()));
    f.put("unit", "u-run", json!({"state": "running"}));
    assert!(execute(&mut f, None, &key("u-run")).is_ok());
}

// ---- `ap status --wait` (R23 to R33) ----
// The wait has a fake of its own around `F`: the store's objects follow a script (one step at each
// `pause`, which does not sleep), `systemctl list-units`, `units()`, the policy file and the units
// directory (under a temporary directory) and the clock are the fake's. `F` itself still refuses every
// program but `ont`.
use std::{
    cell::Cell,
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

static NEXT: AtomicU32 = AtomicU32::new(0);

/// What the next pause changes.
type Step = Box<dyn FnOnce(&mut Wt)>;

struct Wt {
    f: F,
    dir: PathBuf,
    policy: Option<PathBuf>,
    units: bool,
    env: Vec<(String, String)>,
    /// The store fails every call.
    down: bool,
    script: VecDeque<Step>,
    pauses: usize,
    /// The number of calls to the store before each reading: the reading's `at` is `NOW` plus it.
    starts: Vec<usize>,
    systemctl: usize,
    reads: std::cell::RefCell<Vec<String>>,
    base: Instant,
    clock: Cell<Duration>,
    /// Expected duration of each `pause` call (30s for default wait, 5s for `--since-seq`).
    expected_pause: Duration,
}
impl Wt {
    /// The intent `walk` and a temporary directory.
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ap-status-wait-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let mut f = F::empty();
        intent(&mut f, "walk", "confirmed", json!({}));
        Wt {
            f,
            policy: Some(dir.join("policy.json")),
            dir,
            units: true,
            env: vec![],
            down: false,
            script: VecDeque::new(),
            pauses: 0,
            starts: vec![0],
            systemctl: 0,
            reads: Default::default(),
            base: Instant::now(),
            clock: Cell::default(),
            expected_pause: Duration::from_secs(30),
        }
    }
    /// What the next pause changes.
    fn then(&mut self, step: impl FnOnce(&mut Wt) + 'static) {
        self.script.push_back(Box::new(step));
    }
    fn wait(&mut self, store: Option<&str>, timeout: u64) -> Result<Value, Failure> {
        let call = Call::Wait("walk".into(), timeout);
        execute(self, store, &call)
    }
    fn wait_since_seq(
        &mut self,
        store: Option<&str>,
        timeout: u64,
        since_seq: u64,
    ) -> Result<Value, Failure> {
        self.expected_pause = Duration::from_secs(5);
        let call = Call::WaitSinceSeq("walk".into(), timeout, since_seq);
        execute(self, store, &call)
    }
    /// The answer of a wait that must end in one.
    fn answer(&mut self, timeout: u64) -> Value {
        match self.wait(None, timeout) {
            Ok(v) => v,
            Err(e) => panic!("{} {} {}", e.code, e.field, e.detail),
        }
    }
    /// The `at` of reading `n` (counted from 0).
    fn at(&self, n: usize) -> String {
        let s = self.starts[n] as u64;
        format!("2026-11-17T12:{:02}:{:02}Z", s / 60, s % 60)
    }
}
impl Drop for Wt {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
impl System for Wt {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        let broken = |p: &str| {
            Err(Failure {
                code: "process_failed",
                field: p.into(),
                detail: Value::Null,
            })
        };
        match program {
            "ont" if self.down => broken("ont"),
            "ont" => self.f.call(program, args, input, ms),
            other => panic!("a call the wait does not make: {other}"),
        }
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        assert!(
            path.starts_with(self.dir.to_str().unwrap()),
            "a read of {path}"
        );
        self.reads.borrow_mut().push(path.to_owned());
        std::fs::read(path)
    }
    fn units(&self) -> bool {
        self.units
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn now(&self) -> Instant {
        self.base + self.clock.get()
    }
    fn pause(&mut self, d: Duration) {
        assert_eq!(d, self.expected_pause, "the pause between readings");
        self.clock.set(self.clock.get() + d);
        self.pauses += 1;
        self.starts.push(self.f.calls.len());
        if let Some(step) = self.script.pop_front() {
            step(self);
        }
    }
}

/// A unit of the intent `walk` with a repository, a head and the given members.
fn wu(f: &mut F, key: &str, state: &str, more: Value) {
    let mut o = json!({"intent": oid("intent", "walk"), "repository": "org/repo", "head": "h1"});
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    unit(f, key, state, o);
}
/// A merge of the intent `walk` with the given status, outcome and extra members.
fn wm(f: &mut F, key: &str, status: &str, outcome: &str, more: Value) {
    let mut o = json!({
        "trunk": oid("trunk", "org/repo:main"),
        "repository": "org/repo",
        "pull_request": 1,
        "head": "0123456789abcdef0123456789abcdef01234567",
        "review": oid("review", "rv-1"),
        "head_branch": "feat",
        "requested_by": "s1",
        "intent": oid("intent", "walk"),
        "status": status,
        "outcome": outcome,
        "queued_at": "2026-11-17T11:00:00Z",
    });
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("merge", key, o);
}
/// Every file under `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            all.insert(p.clone(), vec![]);
            all.extend(tree(&p));
        } else {
            all.insert(p.clone(), std::fs::read(&p).unwrap());
        }
    }
    all
}
fn timeout_at(w: &Wt, n: usize) -> Value {
    json!({"reason": "timeout", "unit": null, "finding": null, "at": w.at(n)})
}

// spec: specs/ap/status.md#R23
#[test]
fn r23_the_wait_form_is_one_intent_a_timeout_and_a_store_else_usage() {
    let wait = |a: &[&str]| match args(a).map(|a| a.call) {
        Ok(Call::Wait(i, t)) => Some((i, t)),
        _ => None,
    };
    assert_eq!(wait(&["--wait", "walk"]), Some(("walk".into(), 14_400)));
    assert_eq!(
        wait(&["--store", "/s", "--wait", "walk", "--timeout", "30"]),
        Some(("walk".into(), 30))
    );
    assert_eq!(
        wait(&["--wait", "walk", "--timeout", "86400"]).unwrap().1,
        86_400
    );
    let long = "k".repeat(513);
    for bad in [
        vec!["--wait"],
        vec!["--wait", "-x"],
        vec!["--wait", ""],
        vec!["--wait", long.as_str()],
        vec!["--wait", "a\u{1}b"],
        vec!["--wait", "a", "--text"],
        vec!["--text", "--wait", "a"],
        vec!["--wait", "a", "--term", "unit"],
        vec!["--wait", "a", "b"],
        vec!["b", "--wait", "a"],
        vec!["--wait", "a", "--wait", "b"],
        vec!["--timeout", "30"],
        vec!["--wait", "a", "--timeout"],
        vec!["--wait", "a", "--timeout", "29"],
        vec!["--wait", "a", "--timeout", "86401"],
        vec!["--wait", "a", "--timeout", "+30"],
        vec!["--wait", "a", "--timeout", "-30"],
        vec!["--wait", "a", "--timeout", "30.0"],
        vec!["--wait", "a", "--timeout", ""],
        vec!["--wait", "a", "--timeout", "30", "--timeout", "40"],
        vec!["--wait", "a", "--store", "relative"],
    ] {
        let e = args(&bad).err().unwrap_or_else(|| panic!("{bad:?} parses"));
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }
    // The binary refuses before any call: no program is on `PATH`.
    let (code, out, e) = status(&["--wait", "walk", "--text"]);
    assert_eq!(code, Some(2));
    assert!(out.is_empty());
    assert_eq!(e["error"]["code"], "usage");
}

// spec: specs/ap/status.md#R23
#[test]
fn r23_an_intent_the_store_does_not_have_is_unknown_exit_2_at_once() {
    let mut w = Wt::new();
    let call = Call::Wait("nobody".into(), 30);
    let e = execute(&mut w, None, &call).expect_err("an unknown intent");
    assert_eq!(
        (e.code, e.field.as_str()),
        ("unknown_intent", "intent"),
        "{e:?}"
    );
    assert_eq!(
        (w.pauses, w.f.calls.len(), w.systemctl),
        (0, 1, 0),
        "one get and no wait"
    );
    assert_eq!(ap::status::exit_code(true, &e), 2);
    // The same in the binary, against a store program that answers `unavailable`.
    let bin = w.dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let ont = bin.join("ont");
    let script = "#!/bin/sh\nwhile read -r line; do :; done\necho '{\"status\":\"refused\",\"code\":\"unavailable\"}'\nexit 1\n";
    std::fs::write(&ont, script).unwrap();
    std::fs::set_permissions(&ont, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["status", "--wait", "nobody"])
        .env("PATH", &bin)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(e["error"]["code"], "unknown_intent");
}

// spec: specs/ap/status.md#R33
#[test]
fn r33_an_error_of_a_wait_is_exit_3_but_an_unknown_intent_and_other_verbs_are_exit_2() {
    let failure = |code| Failure {
        code,
        field: "x".into(),
        detail: Value::Null,
    };
    for code in [
        "process_failed",
        "policy_invalid",
        "reading_failed",
        "store_refused",
    ] {
        assert_eq!(ap::status::exit_code(true, &failure(code)), 3, "{code}");
        assert_eq!(ap::status::exit_code(false, &failure(code)), 2, "{code}");
    }
    assert_eq!(ap::status::exit_code(true, &failure("unknown_intent")), 2);
}

// spec: specs/ap/status.md#R24
#[test]
fn r24_the_wait_reads_and_writes_nothing_and_applies_no_action() {
    let mut w = Wt::new();
    wu(&mut w.f, "cut", "running", json!({}));
    wu(&mut w.f, "ran", "ready", json!({}));
    let before = tree(&w.dir);
    let at = w.answer(30);
    assert_eq!(at["reason"], "timeout", "{at}");
    assert_eq!(
        tree(&w.dir),
        before,
        "a file or directory was made, changed or removed"
    );
    // Only the reads of the store; no `systemctl` and no file read.
    for name in w.f.names() {
        assert!(["get", "search"].contains(&name), "ont {name}");
    }
    assert_eq!(w.systemctl, 0);
    assert!(w.reads.borrow().is_empty());
}

// spec: specs/ap/status.md#R25
#[test]
fn r25_the_first_reading_and_then_one_every_30_seconds_end_in_one_answer() {
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "running", json!({"repository": null}));
    wu(&mut w.f, "u-2", "ready", json!({"repository": null}));
    w.then(|_| {});
    w.then(|w| {
        wu(
            &mut w.f,
            "u-1",
            "stopped",
            json!({"repository": null, "ended_at": "2026-11-17T12:00:00Z"}),
        )
    });
    let v = w.answer(300);
    assert_eq!(
        v,
        json!({"reason": "unit_stopped", "unit": "u-1", "finding": null, "at": w.at(2)})
    );
    assert_eq!(
        (w.pauses, w.starts.len()),
        (2, 3),
        "readings at 0, 30 and 60 seconds"
    );
    assert_eq!(w.clock.get(), Duration::from_secs(60));
    // The answer's `at` is the clock of the reading's first answer, not of a later one.
    assert_eq!(
        w.at(2),
        "2026-11-17T12:00:".to_owned() + &format!("{:02}Z", w.starts[2])
    );
    assert_ne!(v["at"], w.at(1));
    // The first reading is the intent's `get`, then the units and the open findings.
    let first: Vec<(&str, &str)> = w.f.calls[..4]
        .iter()
        .map(|c| (c.0[0].as_str(), c.1["object_type"].as_str().unwrap_or("")))
        .collect();
    assert_eq!(first[0].0, "get");
    assert_eq!(first[1..3], [("search", "unit"), ("search", "finding")]);
}

// spec: specs/ap/status.md#R26
#[test]
fn r26_a_contract_or_effect_unit_that_newly_waits_for_approve_ends_the_wait() {
    let mut w = Wt::new();
    w.policy = None; // the running unit is no cut run here
    // At the first reading: a plain unit, a unit whose head is approved and one that waits already.
    wu(&mut w.f, "p", "accepted", json!({"class": "plain"}));
    wu(
        &mut w.f,
        "a",
        "accepted",
        json!({"class": "effect", "approved_head": "h1"}),
    );
    wu(&mut w.f, "k", "accepted", json!({"class": "contract"}));
    wu(&mut w.f, "c", "running", json!({"class": "contract"}));
    // Reading 1: heads move of the plain unit, and of the approved one together with its approval.
    w.then(|w| {
        wu(
            &mut w.f,
            "p",
            "accepted",
            json!({"class": "plain", "head": "h9"}),
        );
        wu(
            &mut w.f,
            "a",
            "accepted",
            json!({"class": "effect", "head": "h2", "approved_head": "h2"}),
        );
    });
    // Reading 2: the running unit is accepted.
    w.then(|w| {
        wu(
            &mut w.f,
            "c",
            "accepted",
            json!({"class": "contract", "head": "h3"}),
        )
    });
    let v = w.answer(600);
    assert_eq!(
        v,
        json!({"reason": "unit_accepted", "unit": "c", "finding": null, "at": w.at(2)})
    );
    assert_eq!(w.pauses, 2);
    // The unit that waited at the first reading with another head is a reason too.
    let mut w = Wt::new();
    wu(
        &mut w.f,
        "k",
        "accepted",
        json!({"class": "contract", "head": "h1"}),
    );
    w.then(|w| {
        wu(
            &mut w.f,
            "k",
            "accepted",
            json!({"class": "contract", "head": "h2"}),
        )
    });
    assert_eq!(w.answer(600)["unit"], "k");
    assert_eq!(w.pauses, 1);
}

// spec: specs/ap/status.md#R27
#[test]
fn r27_a_unit_that_newly_stops_or_stops_again_ends_the_wait() {
    let mut w = Wt::new();
    wu(
        &mut w.f,
        "s",
        "stopped",
        json!({"ended_at": "2026-11-17T10:00:00Z"}),
    );
    w.then(|w| {
        wu(
            &mut w.f,
            "s",
            "stopped",
            json!({"ended_at": "2026-11-17T10:00:00Z"}),
        )
    });
    w.then(|w| {
        wu(
            &mut w.f,
            "s",
            "stopped",
            json!({"ended_at": "2026-11-17T11:00:00Z"}),
        )
    });
    let v = w.answer(600);
    assert_eq!(
        v,
        json!({"reason": "unit_stopped", "unit": "s", "finding": null, "at": w.at(2)})
    );
    assert_eq!(
        w.pauses, 2,
        "a unit already stopped at the first reading is no reason"
    );
    let mut w = Wt::new();
    wu(&mut w.f, "r", "running", json!({}));
    w.then(|w| {
        wu(
            &mut w.f,
            "r",
            "stopped",
            json!({"ended_at": "2026-11-17T11:00:00Z"}),
        )
    });
    assert_eq!(w.answer(600)["unit"], "r");
    assert_eq!(w.pauses, 1);
}

// spec: specs/ap/status.md#R28
#[test]
fn r28_an_open_finding_of_severity_act_or_urgent_that_is_new_ends_the_wait() {
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    let seen = "2026-11-17T11:00:00Z";
    finding(&mut w.f, "f-old", "act", "open", seen, json!({}));
    w.then(|w| {
        finding(
            &mut w.f,
            "f-info",
            "info",
            "open",
            "2026-11-17T11:00:00Z",
            json!({}),
        );
        finding(
            &mut w.f,
            "f-planned",
            "urgent",
            "planned",
            "2026-11-17T11:00:00Z",
            json!({}),
        );
        finding(
            &mut w.f,
            "f-closed",
            "act",
            "closed",
            "2026-11-17T11:00:00Z",
            json!({}),
        );
        finding(
            &mut w.f,
            "f-dismissed",
            "act",
            "dismissed",
            "2026-11-17T11:00:00Z",
            json!({}),
        );
    });
    // A finding of another intent's unit or of none counts: the open findings are the store's.
    w.then(|w| {
        finding(
            &mut w.f,
            "f-new",
            "urgent",
            "open",
            "2026-11-17T11:30:00Z",
            json!({"unit": oid("unit", "other")}),
        )
    });
    let v = w.answer(600);
    assert_eq!(
        v,
        json!({"reason": "finding", "unit": null, "finding": "f-new", "at": w.at(2)})
    );
    assert_eq!(w.pauses, 2);
}

// spec: specs/ap/status.md#R28
#[test]
fn r28_a_new_act_finding_wakes_only_when_about_the_intent_or_the_host() {
    let seen = "2026-11-17T11:30:00Z";
    // New act findings of another intent, of another intent's unit, of no subject and of a task: no reason.
    let others = |w: &mut Wt| {
        let f = &mut w.f;
        finding(
            f,
            "f-other-intent",
            "act",
            "open",
            seen,
            json!({"subject": oid("intent", "elsewhere")}),
        );
        finding(
            f,
            "f-other-unit",
            "act",
            "open",
            seen,
            json!({"subject": oid("unit", "other")}),
        );
        finding(
            f,
            "f-planned-other",
            "act",
            "open",
            seen,
            json!({"intent": oid("intent", "elsewhere")}),
        );
        finding(f, "f-none", "act", "open", seen, json!({}));
        finding(
            f,
            "f-task",
            "act",
            "open",
            seen,
            json!({"subject": oid("task", "t")}),
        );
    };
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    w.then(others);
    let v = w.answer(60);
    assert_eq!(v, timeout_at(&w, 2));
    // Each own kind wakes the wait, past the others: the intent, its unit, planned into either, the host.
    let own = [
        ("f-intent", json!({"subject": oid("intent", "walk")})),
        ("f-unit", json!({"subject": oid("unit", "u")})),
        ("f-planned-intent", json!({"intent": oid("intent", "walk")})),
        ("f-planned-unit", json!({"unit": oid("unit", "u")})),
        ("f-host", json!({"subject": oid("host", "h")})),
    ];
    for (key, more) in own {
        let mut w = Wt::new();
        wu(&mut w.f, "u", "running", json!({"repository": null}));
        w.then(others);
        w.then(move |w| finding(&mut w.f, key, "act", "open", seen, more));
        let v = w.answer(600);
        assert_eq!(
            v,
            json!({"reason": "finding", "unit": null, "finding": key, "at": w.at(2)}),
            "{key}"
        );
    }
    // A unit the intent gains later is its own: a finding about it wakes the wait.
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    w.then(|w| {
        wu(&mut w.f, "u-late", "draft", json!({"repository": null}));
        finding(
            &mut w.f,
            "f-late",
            "act",
            "open",
            seen,
            json!({"subject": oid("unit", "u-late")}),
        );
    });
    assert_eq!(w.answer(600)["finding"], "f-late");
    // An urgent finding of another intent still wakes it.
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    w.then(others);
    w.then(|w| {
        finding(
            &mut w.f,
            "f-urgent",
            "urgent",
            "open",
            seen,
            json!({"subject": oid("intent", "elsewhere")}),
        );
    });
    assert_eq!(w.answer(600)["finding"], "f-urgent");
    // A finding of the intent that was open at the first reading gives no reason again.
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    finding(
        &mut w.f,
        "f-intent",
        "act",
        "open",
        seen,
        json!({"subject": oid("intent", "walk")}),
    );
    w.then(others);
    assert_eq!(w.answer(60), timeout_at(&w, 2));
}

// spec: specs/ap/status.md#R29
#[test]
fn r29_an_intent_whose_units_all_ended_or_that_has_none_ends_the_wait_at_once() {
    let mut w = Wt::new();
    wu(&mut w.f, "m", "merged", json!({}));
    wu(&mut w.f, "d", "done", json!({}));
    wu(&mut w.f, "x", "dropped", json!({}));
    wu(
        &mut w.f,
        "other",
        "ready",
        json!({"intent": oid("intent", "elsewhere")}),
    );
    let v = w.answer(600);
    assert_eq!(
        v,
        json!({"reason": "all_ended", "unit": null, "finding": null, "at": w.at(0)})
    );
    assert_eq!(w.pauses, 0);
    let mut w = Wt::new();
    assert_eq!(w.answer(600)["reason"], "all_ended");
    assert_eq!(w.pauses, 0);
    // One unit not ended, until it is.
    let mut w = Wt::new();
    wu(&mut w.f, "m", "merged", json!({}));
    wu(&mut w.f, "d", "draft", json!({}));
    w.then(|w| wu(&mut w.f, "d", "merged", json!({})));
    assert_eq!(w.answer(600)["reason"], "all_ended");
    assert_eq!(w.pauses, 1);
}

// spec: specs/ap/status.md#R59
#[test]
fn r59_a_merge_that_closes_ends_the_wait_with_merge_and_outcome() {
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "accepted", json!({"repository": null}));
    // Already-closed merges at the first reading and merges of other intents never wake.
    wm(
        &mut w.f,
        "m-old-installed",
        "closed",
        "landed",
        json!({"closed_at": "2026-11-17T11:30:00Z", "installed_at": "2026-11-17T11:35:00Z"}),
    );
    wm(
        &mut w.f,
        "m-old-conflict",
        "closed",
        "conflict",
        json!({"closed_at": "2026-11-17T11:40:00Z"}),
    );
    wm(
        &mut w.f,
        "m-old-uninstalled",
        "closed",
        "landed",
        json!({"closed_at": "2026-11-17T11:45:00Z"}),
    );
    wm(
        &mut w.f,
        "m-1",
        "queued",
        "pending",
        json!({"unit": oid("unit", "u-1")}),
    );
    wm(
        &mut w.f,
        "m-other",
        "queued",
        "pending",
        json!({"intent": oid("intent", "elsewhere")}),
    );
    w.then(|w| {
        wm(
            &mut w.f,
            "m-other",
            "closed",
            "landed",
            json!({"intent": oid("intent", "elsewhere"), "closed_at": "2026-11-17T12:00:30Z"}),
        );
    });
    w.then(|w| {
        wm(
            &mut w.f,
            "m-1",
            "closed",
            "needs_approval",
            json!({"unit": oid("unit", "u-1"), "closed_at": "2026-11-17T12:01:00Z"}),
        );
    });
    let v = w.answer(600);
    assert_eq!(
        v,
        json!({
            "reason": "merge_closed",
            "unit": "u-1",
            "finding": null,
            "merge": "m-1",
            "outcome": "needs_approval",
            "at": w.at(2),
        })
    );
    assert_eq!(w.pauses, 2);

    // An intent-level merge without a unit closes with unit: null.
    let mut w = Wt::new();
    wm(&mut w.f, "m-2", "started", "pending", json!({}));
    w.then(|w| {
        wm(
            &mut w.f,
            "m-2",
            "closed",
            "landed",
            json!({"closed_at": "2026-11-17T12:00:30Z"}),
        );
    });
    assert_eq!(
        w.answer(600),
        json!({
            "reason": "merge_closed",
            "unit": null,
            "finding": null,
            "merge": "m-2",
            "outcome": "landed",
            "at": w.at(1),
        })
    );

    // A merge whose intent is null still matches through a unit of the intent.
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "accepted", json!({"repository": null}));
    wm(
        &mut w.f,
        "m-3",
        "queued",
        "pending",
        json!({"intent": null, "unit": oid("unit", "u-1")}),
    );
    w.then(|w| {
        wm(
            &mut w.f,
            "m-3",
            "closed",
            "conflict",
            json!({
                "intent": null,
                "unit": oid("unit", "u-1"),
                "closed_at": "2026-11-17T12:00:30Z",
            }),
        );
    });
    assert_eq!(
        w.answer(600),
        json!({
            "reason": "merge_closed",
            "unit": "u-1",
            "finding": null,
            "merge": "m-3",
            "outcome": "conflict",
            "at": w.at(1),
        })
    );
}

// spec: specs/ap/status.md#R59
#[test]
fn r59_a_merge_marked_installed_ends_the_wait_with_merge_installed() {
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "merged", json!({}));
    // Already-installed merge at the first reading does not fire; an uninstalled landed merge waits.
    wm(
        &mut w.f,
        "m-old",
        "closed",
        "landed",
        json!({"closed_at": "2026-11-17T11:30:00Z", "installed_at": "2026-11-17T11:35:00Z"}),
    );
    wm(
        &mut w.f,
        "m-1",
        "closed",
        "landed",
        json!({"unit": oid("unit", "u-1"), "closed_at": "2026-11-17T11:55:00Z"}),
    );
    w.then(|_| {});
    w.then(|w| {
        wm(
            &mut w.f,
            "m-1",
            "closed",
            "landed",
            json!({
                "unit": oid("unit", "u-1"),
                "closed_at": "2026-11-17T11:55:00Z",
                "installed_at": "2026-11-17T12:01:00Z",
            }),
        );
    });
    let v = w.answer(600);
    assert_eq!(
        v,
        json!({
            "reason": "merge_installed",
            "unit": "u-1",
            "finding": null,
            "merge": "m-1",
            "outcome": "landed",
            "at": w.at(2),
        })
    );
    assert_eq!(w.pauses, 2);

    // A merge that both lands and is marked installed within one poll interval ends merge_installed.
    let mut w = Wt::new();
    wm(&mut w.f, "m-2", "queued", "pending", json!({}));
    w.then(|w| {
        wm(
            &mut w.f,
            "m-2",
            "closed",
            "landed",
            json!({
                "closed_at": "2026-11-17T12:00:10Z",
                "installed_at": "2026-11-17T12:00:25Z",
            }),
        );
    });
    assert_eq!(
        w.answer(600),
        json!({
            "reason": "merge_installed",
            "unit": null,
            "finding": null,
            "merge": "m-2",
            "outcome": "landed",
            "at": w.at(1),
        })
    );
}

// spec: specs/ap/status.md#R29
#[test]
fn r29_all_ended_waits_for_open_and_uninstalled_landed_merges_of_the_intent() {
    // Open or uninstalled merges of OTHER intents do not block all_ended.
    let mut w = Wt::new();
    wu(&mut w.f, "m", "merged", json!({}));
    wm(
        &mut w.f,
        "m-other-q",
        "queued",
        "pending",
        json!({"intent": oid("intent", "elsewhere")}),
    );
    wm(
        &mut w.f,
        "m-other-u",
        "closed",
        "landed",
        json!({"intent": oid("intent", "elsewhere"), "closed_at": "2026-11-17T11:50:00Z"}),
    );
    assert_eq!(w.answer(600)["reason"], "all_ended");
    assert_eq!(w.pauses, 0);

    // Queued, started, and closed-landed-without-installed_at merges of the intent block all_ended.
    for (status, outcome, more) in [
        ("queued", "pending", json!({})),
        ("started", "pending", json!({})),
        (
            "closed",
            "landed",
            json!({"closed_at": "2026-11-17T11:50:00Z"}),
        ),
    ] {
        let mut w = Wt::new();
        wu(&mut w.f, "m", "merged", json!({}));
        wm(&mut w.f, "m-open", status, outcome, more);
        assert_eq!(w.answer(30)["reason"], "timeout", "{status}/{outcome}");
    }

    // Closed non-landed merges and installed landed merges allow all_ended.
    for (outcome, more) in [
        ("conflict", json!({"closed_at": "2026-11-17T11:50:00Z"})),
        (
            "landed",
            json!({"closed_at": "2026-11-17T11:50:00Z", "installed_at": "2026-11-17T11:55:00Z"}),
        ),
    ] {
        let mut w = Wt::new();
        wu(&mut w.f, "m", "merged", json!({}));
        wm(&mut w.f, "m-done", "closed", outcome, more);
        assert_eq!(w.answer(600)["reason"], "all_ended", "{outcome}");
        assert_eq!(w.pauses, 0);
    }
}

// spec: specs/ap/status.md#R32
#[test]
fn r32_the_timeout_ends_the_wait_after_the_reading_it_falls_in() {
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    let v = w.answer(30);
    assert_eq!(v, timeout_at(&w, 1));
    assert_eq!(w.starts.len(), 2, "a reading at 0 and one at 30 seconds");
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    assert_eq!(
        w.answer(100),
        timeout_at(&w, 4),
        "the readings at 0, 30, 60, 90 and 120"
    );
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    assert_eq!(w.answer(14_400)["reason"], "timeout");
    assert_eq!(w.pauses, 480, "the default is four hours");
}

// spec: specs/ap/status.md#R32
#[test]
fn r32_of_two_reasons_at_one_reading_the_first_in_the_order_is_given_and_the_smallest_key() {
    // Accepted, stopped, a finding and a unit still running at one reading: `unit_accepted`, `a-one`.
    let mut w = Wt::new();
    wu(&mut w.f, "r", "running", json!({"repository": null}));
    w.then(|w| {
        wu(&mut w.f, "b-two", "accepted", json!({"class": "contract"}));
        wu(&mut w.f, "a-one", "accepted", json!({"class": "effect"}));
        wu(&mut w.f, "a-0", "stopped", json!({}));
        finding(
            &mut w.f,
            "f-new",
            "act",
            "open",
            "2026-11-17T11:30:00Z",
            json!({"subject": oid("intent", "walk")}),
        );
    });
    let v = w.answer(600);
    assert_eq!(
        (v["reason"].as_str(), v["unit"].as_str()),
        (Some("unit_accepted"), Some("a-one"))
    );
    // Without the accepted ones: `unit_stopped`, the smallest key; then `finding`.
    let mut w = Wt::new();
    wu(&mut w.f, "r", "running", json!({"repository": null}));
    w.then(|w| {
        wu(&mut w.f, "s-two", "stopped", json!({}));
        wu(&mut w.f, "s-one", "stopped", json!({}));
        finding(
            &mut w.f,
            "f-new",
            "act",
            "open",
            "2026-11-17T11:30:00Z",
            json!({"subject": oid("intent", "walk")}),
        );
    });
    let v = w.answer(600);
    assert_eq!(
        (v["reason"].as_str(), v["unit"].as_str()),
        (Some("unit_stopped"), Some("s-one"))
    );
    // A finding before `all_ended`: every unit merged and a finding that is new.
    let mut w = Wt::new();
    wu(&mut w.f, "m", "running", json!({"repository": null}));
    w.then(|w| {
        wu(&mut w.f, "m", "merged", json!({}));
        finding(
            &mut w.f,
            "f-new",
            "urgent",
            "open",
            "2026-11-17T11:30:00Z",
            json!({}),
        );
    });
    assert_eq!(w.answer(600)["reason"], "finding");
    // `all_ended` before `timeout` when the timeout falls in the reading where the last unit merges.
    let mut w = Wt::new();
    wu(&mut w.f, "m", "running", json!({"repository": null}));
    w.then(|w| wu(&mut w.f, "m", "merged", json!({"repository": null})));
    assert_eq!(w.answer(30)["reason"], "all_ended");
}

// spec: specs/ap/status.md#R32
#[test]
fn r32_merge_reasons_follow_finding_precede_all_ended_and_pick_smallest_key() {
    // Finding beats merge_installed and merge_closed, and keeps R25's 4-field shape.
    let mut w = Wt::new();
    wm(
        &mut w.f,
        "m-1",
        "closed",
        "landed",
        json!({"closed_at": "2026-11-17T11:50:00Z"}),
    );
    wm(&mut w.f, "m-2", "queued", "pending", json!({}));
    w.then(|w| {
        wm(
            &mut w.f,
            "m-1",
            "closed",
            "landed",
            json!({"closed_at": "2026-11-17T11:50:00Z", "installed_at": "2026-11-17T12:00:30Z"}),
        );
        wm(
            &mut w.f,
            "m-2",
            "closed",
            "conflict",
            json!({"closed_at": "2026-11-17T12:00:30Z"}),
        );
        finding(
            &mut w.f,
            "f-new",
            "act",
            "open",
            "2026-11-17T12:00:30Z",
            json!({"subject": oid("intent", "walk")}),
        );
    });
    let v = w.answer(600);
    assert_eq!(
        v,
        json!({"reason": "finding", "unit": null, "finding": "f-new", "at": w.at(1)})
    );

    // merge_installed beats merge_closed, and merge_closed beats all_ended.
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "running", json!({}));
    wm(
        &mut w.f,
        "m-1",
        "closed",
        "landed",
        json!({"closed_at": "2026-11-17T11:50:00Z"}),
    );
    wm(&mut w.f, "m-2", "queued", "pending", json!({}));
    w.then(|w| {
        wm(
            &mut w.f,
            "m-1",
            "closed",
            "landed",
            json!({"closed_at": "2026-11-17T11:50:00Z", "installed_at": "2026-11-17T12:00:30Z"}),
        );
        wm(
            &mut w.f,
            "m-2",
            "closed",
            "conflict",
            json!({"closed_at": "2026-11-17T12:00:30Z"}),
        );
    });
    assert_eq!(w.answer(600)["reason"], "merge_installed");

    // merge_closed beats all_ended and picks the smallest merge key when two close together.
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "merged", json!({}));
    wm(&mut w.f, "m-b", "queued", "pending", json!({}));
    wm(&mut w.f, "m-a", "queued", "pending", json!({}));
    w.then(|w| {
        wm(
            &mut w.f,
            "m-b",
            "closed",
            "conflict",
            json!({"closed_at": "2026-11-17T12:00:30Z"}),
        );
        wm(
            &mut w.f,
            "m-a",
            "closed",
            "check_failed",
            json!({"closed_at": "2026-11-17T12:00:30Z"}),
        );
    });
    let v = w.answer(600);
    assert_eq!(
        (
            v["reason"].as_str(),
            v["merge"].as_str(),
            v["outcome"].as_str()
        ),
        (Some("merge_closed"), Some("m-a"), Some("check_failed"))
    );
}

// spec: specs/ap/status.md#R33
#[test]
fn r33_a_reading_that_fails_is_no_reason_and_the_wait_compares_with_the_first_that_succeeded() {
    // The first reading fails; the comparisons are with the second.
    let mut w = Wt::new();
    wu(&mut w.f, "k", "accepted", json!({"class": "contract"}));
    w.down = true;
    w.then(|w| w.down = false);
    assert_eq!(
        w.answer(90),
        timeout_at(&w, 3),
        "the accepted unit of the first reading that succeeded is no reason"
    );
    // A failure between two readings: the head is the same, and no reason comes of it.
    let mut w = Wt::new();
    wu(&mut w.f, "k", "accepted", json!({"class": "contract"}));
    w.then(|w| w.down = true);
    w.then(|w| w.down = false);
    assert_eq!(w.answer(90)["reason"], "timeout");
    // Failures that are not in a row never end the wait.
    let mut w = Wt::new();
    w.down = true;
    for n in 0..5 {
        w.then(move |w| w.down = n % 2 == 1);
    }
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    let v = w.answer(150);
    assert_eq!(v["reason"], "timeout");
}

// spec: specs/ap/status.md#R33
#[test]
fn r33_three_failed_readings_in_a_row_end_the_wait_with_the_last_error() {
    let mut w = Wt::new();
    w.down = true;
    let e = w.wait(None, 600).expect_err("a store that is gone");
    assert_eq!((e.code, e.field.as_str()), ("process_failed", "ont"));
    assert_eq!(w.pauses, 2, "three readings");
}

// spec: specs/ap/status.md#R33
#[test]
fn r33_a_timeout_ends_with_the_last_error_when_no_reading_succeeded() {
    let mut w = Wt::new();
    w.down = true;
    let e = w.wait(None, 30).expect_err("no reading succeeded");
    assert_eq!((e.code, w.pauses), ("process_failed", 1));
    // A reading that succeeded before the timeout gives its `at`, though the last one failed.
    let mut w = Wt::new();
    wu(&mut w.f, "u", "running", json!({"repository": null}));
    w.then(|w| w.down = true);
    assert_eq!(w.answer(30), timeout_at(&w, 0));
}

// spec: specs/ap/status.md#R23
// spec: specs/ap/status.md#R25
#[test]
fn mf05_wait_since_seq_parsing_immediate_wake_5s_poll_fallback_and_idle_cadence() {
    // 1. CLI parsing for --since-seq.
    let parsed = args(&["--wait", "walk", "--since-seq", "0"]).unwrap();
    assert!(matches!(parsed.call, Call::WaitSinceSeq(ref i, 14_400, 0) if i == "walk"));
    let parsed2 = args(&[
        "--wait",
        "walk",
        "--timeout",
        "60",
        "--since-seq",
        "42",
        "--store",
        "/s",
    ])
    .unwrap();
    assert!(matches!(parsed2.call, Call::WaitSinceSeq(ref i, 60, 42) if i == "walk"));
    for bad in [
        vec!["--since-seq", "10"],
        vec!["--wait", "walk", "--since-seq"],
        vec!["--wait", "walk", "--since-seq", ""],
        vec!["--wait", "walk", "--since-seq", "-1"],
        vec!["--wait", "walk", "--since-seq", "+1"],
        vec!["--wait", "walk", "--since-seq", "abc"],
        vec!["--wait", "walk", "--since-seq", "1", "--since-seq", "2"],
        vec!["--wait", "walk", "--since-seq", "1", "--text"],
    ] {
        let e = args(&bad).err().unwrap_or_else(|| panic!("{bad:?} parsed"));
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }

    // 2. Unknown intent still exits 2 immediately even with --since-seq and advanced head_seq.
    let mut w = Wt::new();
    w.f.head_seq = Some(99);
    w.expected_pause = Duration::from_secs(5);
    let call = Call::WaitSinceSeq("nobody".into(), 60, 10);
    let e = execute(&mut w, None, &call).expect_err("unknown intent");
    assert_eq!((e.code, e.field.as_str()), ("unknown_intent", "intent"));
    assert_eq!((w.pauses, w.f.calls.len(), w.systemctl), (0, 1, 0));
    assert_eq!(ap::status::exit_code(true, &e), 2);

    // 3. Immediate wake BEFORE first pause when head_seq > since_seq.
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "running", json!({"repository": null}));
    w.f.head_seq = Some(15);
    let v = w.wait_since_seq(None, 60, 10).unwrap();
    assert_eq!(v["reason"], "seq_advanced", "{v}");
    assert_eq!(v["seq_from"], 10);
    assert_eq!(v["seq_to"], 15);
    assert!(v["unit"].is_null() && v["finding"].is_null());
    assert_eq!(w.pauses, 0, "must wake before first pause");
    assert_eq!(w.systemctl, 0);

    // 4. 5s poll wake when head_seq advances on the next tick.
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "running", json!({"repository": null}));
    w.f.head_seq = Some(10);
    w.then(|w| w.f.head_seq = Some(11));
    let v = w.wait_since_seq(None, 60, 10).unwrap();
    assert_eq!(v["reason"], "seq_advanced", "{v}");
    assert_eq!(v["seq_from"], 10);
    assert_eq!(v["seq_to"], 11);
    assert_eq!(w.pauses, 1);
    assert_eq!(w.clock.get(), Duration::from_secs(5));

    // 5. Restricted role (head_seq: null) falls back to reading() every 5s.
    let mut w = Wt::new();
    wu(&mut w.f, "u-1", "running", json!({}));
    w.f.head_seq = None;
    w.then(|_| {});
    w.then(|w| {
        wu(
            &mut w.f,
            "u-1",
            "stopped",
            json!({"ended_at": "2026-11-17T12:00:10Z"}),
        )
    });
    let v = w.wait_since_seq(None, 120, 10).unwrap();
    assert_eq!(v["reason"], "unit_stopped", "{v}");
    assert_eq!(v["unit"], "u-1");
    assert_eq!(w.clock.get(), Duration::from_secs(10));
    assert_eq!(w.pauses, 2, "2 pauses of 5s = 10s");
    assert_eq!(w.systemctl, 0);

    // 6. 3-consecutive-error stop preserved with --since-seq (exit 3).
    let mut w = Wt::new();
    w.down = true;
    let e = w.wait_since_seq(None, 60, 10).expect_err("3 errors");
    assert_eq!((e.code, w.pauses), ("process_failed", 2));
    assert_eq!(ap::status::exit_code(true, &e), 3);
}

// The indicators (R34 to R41): a store of merged units with the log rows the engine would hold.
fn log_row(f: &mut F, action: &str, unit: &str, at: &str, more: Value) {
    let mut parameters = json!({"unit": oid("unit", unit)});
    for (k, v) in more.as_object().unwrap() {
        parameters[k] = v.clone();
    }
    f.log.push(
        json!({"action_type": action, "outcome": "applied", "parameters": parameters,
        "submitted_at": at, "actor": {"agent": "ap"}}),
    );
}
fn review(
    f: &mut F,
    key: &str,
    unit: &str,
    kind: &str,
    (status, verdict): (&str, Value),
    closed: &str,
) {
    f.put(
        "review",
        key,
        json!({"kind": kind, "unit": oid("unit", unit), "head": "h", "status": status,
        "verdict": verdict, "started_at": "2026-11-17T08:00:00Z", "closed_at": closed}),
    );
}
fn token_run(f: &mut F, key: &str, unit: &str, role: &str, tokens: [Option<u64>; 4]) {
    let [i, r, w, o] = tokens;
    run_object(
        f,
        key,
        "closed",
        "2026-11-17T09:00:00Z",
        json!({"unit": oid("unit", unit), "role": role,
        "input_tokens": i, "cache_read_tokens": r, "cache_write_tokens": w, "output_tokens": o}),
    );
}
fn indicator_store() -> F {
    let mut f = F::empty();
    intent(&mut f, "vps", "confirmed", json!({}));
    intent(&mut f, "other", "confirmed", json!({}));
    let tier = json!({"runtime": "claude", "model": "m1", "effort": "high"});
    let merged = |f: &mut F, k: &str, i: &str, more: Value| {
        let mut o = json!({"state": "merged", "intent": oid("intent", i)});
        for (m, v) in more.as_object().unwrap() {
            o[m] = v.clone();
        }
        unit(f, k, "merged", o);
    };
    merged(
        &mut f,
        "u-a",
        "vps",
        json!({"class": "contract", "implementer": tier}),
    );
    merged(&mut f, "u-b", "vps", json!({}));
    merged(&mut f, "u-e", "vps", json!({}));
    merged(&mut f, "u-c", "other", json!({}));
    unit(
        &mut f,
        "u-d",
        "running",
        json!({"intent": oid("intent", "vps")}),
    );
    // u-a: a stop and a resume, a repair, one rejected round and one accepted; the rows are put in time order.
    log_row(
        &mut f,
        "start_unit",
        "u-a",
        "2026-11-17T09:00:00Z",
        json!({}),
    );
    log_row(
        &mut f,
        "start_unit",
        "u-a",
        "2026-11-17T09:05:00Z",
        json!({}),
    );
    log_row(
        &mut f,
        "stop_unit",
        "u-a",
        "2026-11-17T09:20:00Z",
        json!({"cause": "limit"}),
    );
    log_row(
        &mut f,
        "stop_unit",
        "u-a",
        "2026-11-17T09:50:00Z",
        json!({"cause": "failed_check"}),
    );
    log_row(
        &mut f,
        "merge_unit",
        "u-a",
        "2026-11-17T10:30:30Z",
        json!({"head": "h"}),
    );
    log_row(
        &mut f,
        "start_unit",
        "u-b",
        "2026-11-17T11:00:00Z",
        json!({}),
    );
    log_row(
        &mut f,
        "merge_unit",
        "u-b",
        "2026-11-17T11:20:59Z",
        json!({}),
    );
    log_row(
        &mut f,
        "start_unit",
        "u-c",
        "2026-11-17T12:00:00Z",
        json!({}),
    );
    log_row(
        &mut f,
        "merge_unit",
        "u-c",
        "2026-11-17T12:05:00Z",
        json!({}),
    );
    log_row(
        &mut f,
        "start_unit",
        "u-d",
        "2026-11-17T12:00:00Z",
        json!({}),
    );
    // The rounds of u-a: its keys are not in time order, and only a closed packet review that said accept or repair counts.
    review(
        &mut f,
        "rv-2",
        "u-a",
        "packet",
        ("closed", json!("accept")),
        "2026-11-17T10:00:00Z",
    );
    review(
        &mut f,
        "rv-9",
        "u-a",
        "packet",
        ("closed", json!("repair")),
        "2026-11-17T09:40:00Z",
    );
    review(
        &mut f,
        "rv-3",
        "u-a",
        "page",
        ("closed", json!("accept")),
        "2026-11-17T08:30:00Z",
    );
    review(
        &mut f,
        "rv-4",
        "u-a",
        "packet",
        ("closed", json!("abandoned")),
        "2026-11-17T08:40:00Z",
    );
    review(
        &mut f,
        "rv-5",
        "u-a",
        "packet",
        ("running", Value::Null),
        "",
    );
    review(
        &mut f,
        "rv-6",
        "u-a",
        "packet",
        ("revoked", json!("accept")),
        "2026-11-17T08:50:00Z",
    );
    review(
        &mut f,
        "rv-7",
        "u-b",
        "packet",
        ("closed", json!("accept")),
        "2026-11-17T11:10:00Z",
    );
    token_run(
        &mut f,
        "run-1",
        "u-a",
        "implementer",
        [Some(10), Some(20), None, Some(40)],
    );
    token_run(
        &mut f,
        "run-2",
        "u-a",
        "implementer",
        [Some(1), None, None, Some(4)],
    );
    token_run(
        &mut f,
        "run-3",
        "u-a",
        "fixer",
        [Some(5), Some(6), Some(7), Some(8)],
    );
    token_run(&mut f, "run-4", "u-a", "verifier", [None; 4]);
    f
}
fn indicators_of(f: &mut F, intent: Option<&str>) -> Value {
    run(f, &Call::Indicators(intent.map(str::to_owned)))
}

// spec: specs/ap/status.md#R34
#[test]
fn r34_the_indicators_form_takes_an_optional_intent_a_store_and_text_else_usage() {
    for bad in [
        vec!["--indicators", "--term", "unit"],
        vec!["--indicators", "--wait", "vps"],
        vec!["--indicators", "--timeout", "30"],
        vec!["--indicators", "a", "b"],
        vec!["--indicators", "--indicators"],
        vec!["--indicators", "-x"],
        vec!["--indicators", ""],
        vec!["--indicators", "--store", "relative"],
        vec!["--indicators", "--text", "--text"],
        vec!["--wait", "vps", "--indicators"],
    ] {
        assert_eq!(args(&bad).err().map(|e| e.code), Some("usage"), "{bad:?}");
    }
    for ok in [
        vec!["--indicators"],
        vec!["--indicators", "vps"],
        vec!["vps", "--text", "--store", "/s", "--indicators"],
    ] {
        assert!(args(&ok).is_ok(), "{ok:?}");
    }
    // A refusal of the form is made before any call: no program is found.
    let (status, out, e) = status(&["--indicators", "--timeout", "30"]);
    assert_eq!((status, out.is_empty()), (Some(2), true));
    assert_eq!(e["error"]["code"], "usage");
    // An intent the store does not have: `unknown_intent`, exit 2, after one read of the intent.
    let mut f = indicator_store();
    let e = refusal(&mut f, &Call::Indicators(Some("nonesuch".into())));
    assert_eq!((e.code, e.field.as_str()), ("unknown_intent", "intent"));
    assert_eq!(ap::status::exit_code(false, &e), 2);
    assert_eq!(f.names(), ["get"]);
}

// spec: specs/ap/status.md#R35
#[test]
fn r35_one_row_for_each_merged_unit_of_the_intent_or_of_the_store() {
    let mut f = indicator_store();
    let v = indicators_of(&mut f, Some("vps"));
    assert_eq!(
        v["at"], "2026-11-17T12:00:00Z",
        "the now of the first answer"
    );
    assert_eq!(strs(&column(&v["units"], "unit")), ["u-a", "u-b", "u-e"]);
    let a = &v["units"][0];
    assert_eq!(a["intent"], "vps");
    assert_eq!(a["class"], "contract");
    assert_eq!(
        a["implementer"],
        json!({"runtime": "claude", "model": "m1", "effort": "high"})
    );
    assert_eq!(v["units"][1]["implementer"], Value::Null);
    let all = indicators_of(&mut f, None);
    assert_eq!(all["at"], "2026-11-17T12:00:00Z");
    assert_eq!(
        strs(&column(&all["units"], "unit")),
        ["u-a", "u-b", "u-c", "u-e"]
    );
    assert_eq!(all["units"][2]["intent"], "other");
    assert_eq!(
        f.names()[..2],
        ["search", "log"],
        "no read of an intent without one named"
    );
    // No merged unit: no row, and the log is not read.
    let mut none = F::empty();
    let v = indicators_of(&mut none, None);
    assert_eq!(v["units"], json!([]));
    assert_eq!(none.names(), ["search"]);
}

// spec: specs/ap/status.md#R54
#[test]
fn r54_tier_a_row_names_the_implementer_that_ran_and_the_unit_kind() {
    let mut f = indicator_store();
    let ran = |f: &mut F| indicators_of(f, Some("vps"))["units"].clone();
    let days = |n: u64| json!([{"day": "2026-11-17", "messages": n}]);
    let of = |unit: &str, more: Value| {
        let mut o = json!({"unit": oid("unit", unit)});
        for (m, v) in more.as_object().unwrap() {
            o[m] = v.clone();
        }
        o
    };
    // u-a: two implementer runs without days count 0 messages each; they tie on the start, and the smaller key wins.
    // A unit of the store holds its kind as the page recorded it; one that has none is null.
    f.objects.get_mut(&("unit".into(), "u-a".into())).unwrap()["kind"] = json!("rust");
    let rows = ran(&mut f);
    assert_eq!(
        rows[0]["ran"],
        json!({"runtime": "claude", "model": "invented-model"})
    );
    assert_eq!(rows[0]["kind"], "rust");
    // The planned tier of the page keeps its meaning beside it.
    assert_eq!(rows[0]["implementer"]["model"], "m1");
    // No implementer run: both null; no kind: null. A fixer's run is not an implementer's.
    assert_eq!(
        (rows[1]["ran"].clone(), rows[1]["kind"].clone()),
        (Value::Null, Value::Null)
    );
    run_object(
        &mut f,
        "r-fix",
        "closed",
        "2026-11-17T09:00:00Z",
        of("u-b", json!({"role": "fixer", "days": days(99)})),
    );
    assert_eq!(ran(&mut f)[1]["ran"], Value::Null);
    // The run with the most messages, the model it was served by in the place of the one asked for.
    run_object(
        &mut f,
        "r-b1",
        "closed",
        "2026-11-17T09:00:00Z",
        of("u-b", json!({"model": "m-a", "days": days(5)})),
    );
    run_object(
        &mut f,
        "r-b2",
        "closed",
        "2026-11-17T09:00:00Z",
        of(
            "u-b",
            json!({"runtime": "agy", "model": "m-b", "served_by": "m-served", "days": days(7)}),
        ),
    );
    assert_eq!(
        ran(&mut f)[1]["ran"],
        json!({"runtime": "agy", "model": "m-served"})
    );
    // Messages tie: the later start wins, and with one start the smaller key.
    run_object(
        &mut f,
        "r-e1",
        "closed",
        "2026-11-17T09:00:00Z",
        of("u-e", json!({"model": "e1", "days": days(3)})),
    );
    run_object(
        &mut f,
        "r-e2",
        "closed",
        "2026-11-17T10:00:00Z",
        of("u-e", json!({"model": "e2", "days": days(3)})),
    );
    assert_eq!(ran(&mut f)[2]["ran"]["model"], "e2");
    run_object(
        &mut f,
        "r-e0",
        "closed",
        "2026-11-17T10:00:00Z",
        of("u-e", json!({"model": "e0", "days": days(3)})),
    );
    assert_eq!(ran(&mut f)[2]["ran"]["model"], "e0");
    // The plain lines of the rows do not change.
    let text = text_of(
        &Call::Indicators(Some("vps".into())),
        &indicators_of(&mut f, Some("vps")),
    );
    assert!(
        text.lines()
            .next()
            .unwrap()
            .starts_with("u-a vps contract claude/m1/high "),
        "{text}"
    );
}

// spec: specs/ap/status.md#R36
#[test]
fn r36_the_minutes_run_from_the_first_start_to_the_merge_rounded_down() {
    let mut f = indicator_store();
    let v = indicators_of(&mut f, Some("vps"));
    let (a, b) = (&v["units"][0], &v["units"][1]);
    // The first of two `start_unit` rows (the log answers newest first), the merge's second counted away.
    assert_eq!(a["started_at"], "2026-11-17T09:00:00Z");
    assert_eq!(a["merged_at"], "2026-11-17T10:30:30Z");
    assert_eq!(a["minutes"], 90);
    assert_eq!(
        (b["minutes"].clone(), b["started_at"].clone()),
        (json!(20), json!("2026-11-17T11:00:00Z"))
    );
    // The stops, in the order they were applied.
    assert_eq!(a["stops"], json!(["limit", "failed_check"]));
    assert_eq!(b["stops"], json!([]));
    // A merge before the start gives no minutes.
    let mut g = indicator_store();
    log_row(
        &mut g,
        "merge_unit",
        "u-b",
        "2026-11-17T10:00:00Z",
        json!({}),
    );
    g.log.rotate_right(1);
    let v = indicators_of(&mut g, Some("vps"));
    assert_eq!(v["units"][1]["minutes"], Value::Null);
}

// spec: specs/ap/status.md#R37
#[test]
fn r37_rounds_repairs_the_first_verdict_and_the_tokens_by_role() {
    let mut f = indicator_store();
    let v = indicators_of(&mut f, Some("vps"));
    let a = &v["units"][0];
    // Closed packet reviews that said accept or repair: not a page, an abandoned, a running or a revoked one.
    assert_eq!(a["rounds"], 2);
    assert_eq!(a["first_verdict"], "repair", "by closed_at, not by key");
    assert_eq!(a["repairs"], 1);
    assert_eq!(
        a["tokens"],
        json!({
        "implementer": {"input": 11, "cache_read": 20, "cache_write": null, "output": 44},
        "fixer": {"input": 5, "cache_read": 6, "cache_write": 7, "output": 8},
        "verifier": {"input": null, "cache_read": null, "cache_write": null, "output": null}})
    );
    let b = &v["units"][1];
    assert_eq!(
        (
            b["rounds"].clone(),
            b["repairs"].clone(),
            b["first_verdict"].clone()
        ),
        (json!(1), json!(0), json!("accept"))
    );
    assert_eq!(b["tokens"], json!({}));
    let e = &v["units"][2];
    assert_eq!(
        (e["rounds"].clone(), e["first_verdict"].clone()),
        (json!(0), Value::Null)
    );
    // Two reviews closed at one second go by key.
    let mut g = indicator_store();
    review(
        &mut g,
        "rv-0",
        "u-b",
        "packet",
        ("closed", json!("repair")),
        "2026-11-17T11:10:00Z",
    );
    let v = indicators_of(&mut g, Some("vps"));
    assert_eq!(v["units"][1]["first_verdict"], "repair");
    assert_eq!(v["units"][1]["rounds"], 2);
}

// spec: specs/ap/status.md#R38
#[test]
fn r38_the_log_is_read_by_action_type_to_the_end_and_the_rest_through_the_unit_views() {
    let mut f = indicator_store();
    f.log_page = 1;
    let paged = indicators_of(&mut f, Some("vps"));
    let names = f.names();
    let logs: Vec<&Value> = f
        .calls
        .iter()
        .filter(|c| c.0[0] == "log")
        .map(|c| &c.1)
        .collect();
    // One read of each action type, paged by continuation to the end (a page of one row).
    let first = |a: &str| {
        logs.iter()
            .find(|b| b["action_type"] == a)
            .map(|b| (*b).clone())
            .unwrap()
    };
    assert_eq!(
        first("start_unit"),
        json!({"action_type": "start_unit", "outcome": "applied", "parameters": true, "limit": 100})
    );
    assert_eq!(
        logs.iter()
            .filter(|b| b["action_type"] == "start_unit")
            .count(),
        5
    );
    assert_eq!(
        logs.iter()
            .filter(|b| b["action_type"] == "stop_unit")
            .count(),
        2
    );
    assert_eq!(
        logs.iter()
            .filter(|b| b["action_type"] == "merge_unit")
            .count(),
        3
    );
    assert_eq!(&names[..2], ["get", "search"]);
    // Reviews and runs are read in bulk (one search each, zero per-unit view renders).
    let rendered = f.calls.iter().filter(|c| c.0[0] == "render").count();
    assert_eq!(rendered, 0, "no per-unit view renders in bulk indicators");
    let bulk_searches: Vec<&str> = f
        .calls
        .iter()
        .filter(|c| c.0[0] == "search")
        .filter_map(|c| c.1["object_type"].as_str())
        .collect();
    assert_eq!(bulk_searches, ["unit", "review", "run"]);
    f.log_page = 100;
    assert_eq!(
        indicators_of(&mut f, Some("vps")),
        paged,
        "the page size changes nothing"
    );
    // The unit of a row is read from its parameters: a row of another unit is not this unit's.
    let mut g = indicator_store();
    log_row(
        &mut g,
        "merge_unit",
        "u-zzz",
        "2026-11-17T08:00:00Z",
        json!({}),
    );
    assert_eq!(indicators_of(&mut g, Some("vps")), paged);
    // A continuation the engine repeats is unreadable, and names the log.
    let mut h = indicator_store();
    h.log_loops = true;
    let e = refusal(&mut h, &Call::Indicators(None));
    assert_eq!(
        (e.code, e.field.as_str()),
        ("store_answer_unreadable", "log")
    );
    // Nothing is written and no file is read.
    assert!(f.reads.borrow().is_empty());
}

#[test]
fn search_bulk_halves_page_limit_on_output_too_large() {
    struct Halving {
        limits: Vec<u64>,
    }
    impl System for Halving {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            assert_eq!(program, "ont");
            assert_eq!(args[0], "search");
            let limit = input["limit"].as_u64().unwrap();
            self.limits.push(limit);
            if limit > 300 {
                return Err(ap::host::Failure {
                    code: "process_failed",
                    field: "ont".into(),
                    detail: json!({"cause": "output_too_large", "stream": "stdout"}),
                });
            }
            let obj = json!({
                "id": oid("unit", "u-1"),
                "head": {"fields": {"state": {"kind": "value", "value": "merged"}}}
            });
            reply(
                true,
                json!({"status": "ok", "now": NOW, "schema": {"work": {"version": 28}},
                       "result": {"basis": {"qualified": true}, "objects": [obj], "continuation": null}}),
            )
        }
    }
    let mut s = Halving { limits: vec![] };
    let rows = ap::store::search_bulk(
        &mut s,
        None,
        "unit",
        vec![json!({"eq": ["state", "merged"]})],
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "u-1");
    assert_eq!(s.limits, [1000, 500, 250]);
}

// spec: specs/ap/status.md#R39
#[test]
fn r39_a_missing_row_or_a_withheld_log_is_null_and_marks_the_rows_cut() {
    let mut f = indicator_store();
    let v = indicators_of(&mut f, Some("vps"));
    assert!(v["units"][0].get("log_cut").is_none() && v["units"][1].get("log_cut").is_none());
    let e = &v["units"][2];
    assert_eq!(
        (
            e["started_at"].clone(),
            e["merged_at"].clone(),
            e["minutes"].clone()
        ),
        (Value::Null, Value::Null, Value::Null)
    );
    assert_eq!(e["log_cut"], true, "no start and no merge row");
    assert_eq!(e["stops"], json!([]), "no stop row is no stop");
    // A unit with a start and no merge row: the merge is null, the start stays.
    let mut g = indicator_store();
    g.log.retain(|r| {
        !(r["action_type"] == "merge_unit" && r["parameters"]["unit"]["native_key"] == "u-b")
    });
    let v = indicators_of(&mut g, Some("vps"));
    let b = &v["units"][1];
    assert_eq!(
        (
            b["started_at"].clone(),
            b["merged_at"].clone(),
            b["minutes"].clone(),
            b["log_cut"].clone()
        ),
        (
            json!("2026-11-17T11:00:00Z"),
            Value::Null,
            Value::Null,
            json!(true)
        )
    );
    // Rows the engine withheld: that action's members are null on every row, and every row is cut.
    for (action, nulls) in [
        ("start_unit", ["started_at", "minutes"]),
        ("merge_unit", ["merged_at", "minutes"]),
        ("stop_unit", ["stops", "stops"]),
    ] {
        let mut h = indicator_store();
        h.withheld.insert(action, 1);
        let v = indicators_of(&mut h, Some("vps"));
        for row in v["units"].as_array().unwrap() {
            assert_eq!(row["log_cut"], true, "{action}");
            assert!(nulls.iter().all(|m| row[*m].is_null()), "{action} {row}");
            assert!(row["rounds"].is_u64());
        }
        let others = &v["units"][0];
        let kept = ["started_at", "merged_at", "stops"]
            .iter()
            .filter(|m| !others[**m].is_null())
            .count();
        assert_eq!(kept, 2, "{action}: the other two actions are still read");
    }
}

// spec: specs/ap/status.md#R40
#[test]
fn r40_the_summary_holds_the_count_the_medians_and_the_share_of_first_accepts() {
    let mut f = indicator_store();
    let v = indicators_of(&mut f, Some("vps"));
    // Minutes of 90 and 20 (u-e has none): 55; rounds 2, 1, 0: 1; repairs 1, 0, 0: 0; first verdicts repair, accept.
    assert_eq!(
        v["summary"],
        json!({"count": 3, "median_minutes": 55, "median_rounds": 1, "median_repairs": 0,
        "first_accept_share": 0.5, "stops_outside_diff_per_unit": 0.667, "page_stops": 0, "unscoped": 0})
    );
    // An even count: the mean of the two middle values, a half where they add to an odd number.
    let mut g = indicator_store();
    g.objects.remove(&("unit".to_owned(), "u-e".to_owned()));
    log_row(
        &mut g,
        "start_unit",
        "u-b",
        "2026-11-17T08:00:00Z",
        json!({}),
    );
    g.log.rotate_right(1);
    // u-b now starts at 08:00 and ends at 11:20: 200 minutes; with u-a's 90: 145.
    let v = indicators_of(&mut g, Some("vps"));
    assert_eq!(v["summary"]["median_minutes"], 145);
    assert_eq!(v["summary"]["median_rounds"], 1.5);
    assert_eq!(v["summary"]["count"], 2);
    // No row: a count of 0 and null elsewhere.
    let mut none = F::empty();
    let v = indicators_of(&mut none, None);
    assert_eq!(
        v["summary"],
        json!({"count": 0, "median_minutes": null, "median_rounds": null,
        "median_repairs": null, "first_accept_share": null, "stops_outside_diff_per_unit": null,
        "page_stops": 0, "unscoped": 0})
    );
    // A third that is not a half rounds to three places.
    let mut h = indicator_store();
    h.objects.remove(&("unit".to_owned(), "u-e".to_owned()));
    review(
        &mut h,
        "rv-8",
        "u-c",
        "packet",
        ("closed", json!("accept")),
        "2026-11-17T12:03:00Z",
    );
    let v = indicators_of(&mut h, None);
    // u-a repair, u-b accept, u-c accept
    assert_eq!(v["summary"]["first_accept_share"], 0.667);
}

// spec: specs/ap/status.md#R41
#[test]
fn r41_the_text_is_one_line_for_each_row_and_the_summary() {
    let mut f = indicator_store();
    let v = indicators_of(&mut f, Some("vps"));
    let text = text_of(&Call::Indicators(Some("vps".into())), &v);
    let lines = [
        "u-a vps contract claude/m1/high 2026-11-17T09:00:00Z 2026-11-17T10:30:30Z 90 2 1 repair limit:platform,failed_check:platform fixer:5/6/7/8,implementer:11/20/-/44,verifier:-/-/-/-",
        "u-b vps plain - 2026-11-17T11:00:00Z 2026-11-17T11:20:59Z 20 1 0 accept none -",
        "u-e vps plain - - - - 0 0 - none - log_cut",
        "summary 3 units median minutes 55 rounds 1 repairs 0 first accepted 0.5 outside_diff=0.667 page_stops=0 unscoped=0",
    ];
    assert_eq!(text, lines.join("\n") + "\n");
    let mut none = F::empty();
    let v = indicators_of(&mut none, None);
    assert_eq!(
        text_of(&Call::Indicators(None), &v),
        "summary 0 units median minutes - rounds - repairs - first accepted - outside_diff=- page_stops=0 unscoped=0\n"
    );
}

// spec: specs/ap/status.md#R36
// spec: specs/ap/status.md#R39
// spec: specs/ap/status.md#R40
// spec: specs/ap/status.md#R41
#[test]
fn indicators_scope_each_stop_by_its_detail_or_the_table() {
    let mut f = indicator_store();
    // u-b's stops, in the order they were applied: the detail's top-level string `scope` first, else
    // the table by the cause.
    let stops = [
        (
            "check_failed",
            json!({"head": "h", "scope": "flaky", "key": "k"}),
            json!("flaky"),
        ),
        (
            "check_failed",
            json!({"head": "h", "scope": "platform"}),
            json!("platform"),
        ),
        (
            "check_failed",
            json!({"head": "h", "scope": "diff", "rerun": {"exit": 1}}),
            json!("diff"),
        ),
        (
            "check_failed",
            json!({"head": "h", "exit": 1}),
            json!("diff"),
        ),
        ("check_failed", json!("ok: not an object"), json!("diff")),
        ("check_failed", json!({"scope": 7}), json!("diff")),
        (
            "base_check_failed",
            json!({"base": "b", "scope": "base"}),
            json!("base"),
        ),
        ("base_check_failed", Value::Null, json!("base")),
        (
            "page_cannot_hold",
            json!({"point": "the rule"}),
            json!("page"),
        ),
        ("acceptance_not_runnable", Value::Null, json!("page")),
        ("merge_conflict", Value::Null, json!("base")),
        ("acceptance_failed", Value::Null, json!("diff")),
        ("secret_in_diff", Value::Null, json!("diff")),
        ("path_outside_write_set", Value::Null, json!("diff")),
        ("protected_path_changed", Value::Null, json!("diff")),
        ("repair_limit", Value::Null, json!("diff")),
        ("unresolved_threads", Value::Null, json!("diff")),
        ("lead_rejected", json!({"reason": "no"}), Value::Null),
        ("no_pull_request", json!("ok: done"), json!("platform")),
        (
            "fetch_failed",
            json!({"base": {"scope": "diff"}}),
            json!("platform"),
        ),
        (
            "stage_refused",
            json!({"code": "c", "field": "f"}),
            json!("platform"),
        ),
    ];
    for (n, (cause, detail, _)) in stops.iter().enumerate() {
        let mut more = json!({"cause": cause});
        match detail {
            Value::Null => {}
            Value::String(t) => more["detail"] = json!(t),
            d => more["detail"] = json!(d.to_string()),
        }
        log_row(
            &mut f,
            "stop_unit",
            "u-b",
            &format!("2026-11-17T11:{n:02}:30Z"),
            more,
        );
    }
    let v = indicators_of(&mut f, Some("vps"));
    let (a, b, e) = (&v["units"][0], &v["units"][1], &v["units"][2]);
    let causes: Vec<&str> = stops.iter().map(|s| s.0).collect();
    let scopes: Vec<Value> = stops.iter().map(|s| s.2.clone()).collect();
    assert_eq!(b["stops"], json!(causes));
    assert_eq!(b["stop_scopes"], json!(scopes));
    // The stops recorded before, with no scope in their detail, are scoped by the table.
    assert_eq!(a["stop_scopes"], json!(["platform", "platform"]));
    assert_eq!(e["stop_scopes"], json!([]), "no stop row is no stop");
    // Outside the diff: u-a's 2, then u-b's 1 flaky and 1 platform of the detail, 3 base, 2 page and 3
    // platform of the table (`lead_rejected` unscoped), over 3 units: 12/3.
    let summary = &v["summary"];
    assert_eq!(summary["stops_outside_diff_per_unit"], 4.0);
    assert_eq!(
        (summary["page_stops"].clone(), summary["unscoped"].clone()),
        (json!(2), json!(1))
    );
    let text = text_of(&Call::Indicators(Some("vps".into())), &v);
    let line = text.lines().nth(1).unwrap();
    assert!(
        line.contains(" accept check_failed:flaky,check_failed:platform,check_failed:diff,"),
        "{line}"
    );
    assert!(
        line.contains(",unresolved_threads:diff,lead_rejected,no_pull_request:platform,"),
        "{line}"
    );
    assert!(
        text.ends_with(" first accepted 0.5 outside_diff=4.0 page_stops=2 unscoped=1\n"),
        "{text}"
    );
    // No stop outside the diff: the share is 0.0 in serde's form.
    let mut g = indicator_store();
    g.log.retain(|r| r["action_type"] != "stop_unit");
    log_row(
        &mut g,
        "stop_unit",
        "u-b",
        "2026-11-17T11:05:00Z",
        json!({"cause": "repair_limit"}),
    );
    let v = indicators_of(&mut g, Some("vps"));
    assert_eq!(v["summary"]["stops_outside_diff_per_unit"], json!(0.0));
    let text = text_of(&Call::Indicators(Some("vps".into())), &v);
    assert!(
        text.ends_with(" outside_diff=0.0 page_stops=0 unscoped=0\n"),
        "{text}"
    );
    // A withheld log of `stop_unit`: `stops` and `stop_scopes` are null, and no unit is measured.
    let mut h = indicator_store();
    h.withheld.insert("stop_unit", 1);
    let v = indicators_of(&mut h, Some("vps"));
    for row in v["units"].as_array().unwrap() {
        assert!(
            row["stops"].is_null() && row["stop_scopes"].is_null(),
            "{row}"
        );
    }
    assert_eq!(v["summary"]["stops_outside_diff_per_unit"], Value::Null);
    let text = text_of(&Call::Indicators(Some("vps".into())), &v);
    assert!(
        text.ends_with(" outside_diff=- page_stops=0 unscoped=0\n"),
        "{text}"
    );
}

/// A request routed to an intent, said on the given minute of 2026-11-16.
fn routed(f: &mut F, key: &str, to: &str, minute: u32) {
    f.put("request", key, json!({"topic": "walk/one", "kind": "order", "said_at": format!("2026-11-16T08:{minute:02}:00Z"),
        "status": "current", "route": "intent", "intent": oid("intent", to), "words_verified": true}));
}
fn brief(f: &mut F, intent: &str) -> Vec<String> {
    let call = Call::Brief(intent.into());
    let v = run(f, &call);
    let text = text_of(&call, &v);
    assert!(text.ends_with('\n'));
    text.lines().map(str::to_owned).collect()
}
fn seven_requests(f: &mut F) {
    // Said out of key order: the newest five by `said_at` stay, oldest first.
    for (k, m) in [
        ("r-g", 6),
        ("r-a", 0),
        ("r-f", 5),
        ("r-b", 1),
        ("r-e", 4),
        ("r-c", 2),
        ("r-d", 3),
    ] {
        routed(f, k, "alpha-report", m);
    }
    routed(f, "r-beta", "beta-index", 9);
}

// spec: specs/ap/status.md#R42
#[test]
fn r42_an_intent_shows_its_newest_five_requests_and_their_count() {
    let mut f = fixture();
    seven_requests(&mut f);
    let v = run(&mut f, &key("alpha-report"));
    assert_eq!(v["requests_count"], 7);
    let kept = ["r-c", "r-d", "r-e", "r-f", "r-g"];
    assert_eq!(strs(&column(&v["requests"], "request")), kept);
    // The rows are those of `ap intent show`.
    assert_eq!(
        v["requests"][0],
        json!({"request": "r-c", "topic": "walk/one", "kind": "order", "said_at": "2026-11-16T08:02:00Z", "words_verified": true})
    );
    // `--text` prints the count and the same five.
    let text = text_of(&key("alpha-report"), &v);
    assert!(text.contains("requests_count: 7\n"), "{text}");
    assert!(!text.contains("r-a") && !text.contains("r-b"), "{text}");
    assert!(text.contains("r-g"));
    // `--requests` keeps every one, with the count.
    let all = run(&mut f, &Call::KeyAll("alpha-report".into()));
    assert_eq!(all["requests_count"], 7);
    assert_eq!(
        strs(&column(&all["requests"], "request")),
        ["r-a", "r-b", "r-c", "r-d", "r-e", "r-f", "r-g"]
    );
    let text = text_of(&Call::KeyAll("alpha-report".into()), &all);
    assert!(text.contains("r-a") && text.contains("requests_count: 7"));
    // Five or fewer are all shown; the count is there too.
    let beta = run(&mut f, &key("beta-index"));
    assert_eq!(
        (beta["requests_count"].clone(), count_of(&beta["requests"])),
        (json!(1), 1)
    );
    // A key that names only a unit has neither member, with or without the flag.
    for call in [key("u-run"), Call::KeyAll("u-run".into())] {
        let v = run(&mut f, &call);
        assert!(v.get("requests").is_none() && v.get("requests_count").is_none());
    }
    // The form: a flag with a key only, at most once.
    assert!(matches!(
        args(&["alpha-report", "--requests", "--text"])
            .unwrap()
            .call,
        Call::KeyAll(_)
    ));
    assert!(matches!(
        args(&["--requests", "--store", "/s", "u-run"])
            .unwrap()
            .call,
        Call::KeyAll(_)
    ));
    for bad in [
        vec!["--requests"],
        vec!["--requests", "--text"],
        vec!["k", "--requests", "--requests"],
        vec!["k", "--requests", "--term", "unit"],
        vec!["--term", "unit", "--requests"],
        vec!["--requests", "--indicators"],
        vec!["--requests", "--wait", "k"],
        vec!["--requests", "--brief", "k"],
    ] {
        let e = args(&bad).err().unwrap_or_else(|| panic!("{bad:?}"));
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }
}
fn count_of(v: &Value) -> usize {
    v.as_array().unwrap().len()
}

// spec: specs/ap/status.md#R43
#[test]
fn r43_the_brief_takes_an_intent_or_a_directory_and_a_store_and_only_reads() {
    for ok in [
        vec!["--brief", "alpha-report"],
        vec!["--store", "/s", "--brief", "alpha-report"],
        vec!["--store", "/s", "--brief", "k"],
    ] {
        assert!(matches!(args(&ok).unwrap().call, Call::Brief(_)), "{ok:?}");
    }
    for (ok, directory) in [
        (vec!["--brief"], None),
        (vec!["--brief", "--store", "/s"], None),
        (vec!["--store", "/s", "--brief"], None),
        (vec!["--brief", "--directory", "/w/a"], Some("/w/a")),
        (vec!["--directory", "/w/a/", "--brief"], Some("/w/a/")),
    ] {
        match args(&ok).unwrap().call {
            Call::Open(d) => assert_eq!(d.as_deref(), directory, "{ok:?}"),
            _ => panic!("{ok:?}"),
        }
    }
    let bad: Vec<Vec<&str>> = vec![
        vec!["--brief", "-x"],
        vec!["--brief", ""],
        vec!["--brief", "a\u{1}b"],
        vec!["--brief", "a", "--brief", "b"],
        vec!["--brief", "--brief"],
        vec!["--brief", "a", "--text"],
        vec!["--brief", "--text"],
        vec!["--brief", "a", "b"],
        vec!["--brief", "a", "--wait", "b"],
        vec!["--brief", "a", "--timeout", "40"],
        vec!["--brief", "a", "--indicators"],
        vec!["--brief", "a", "--requests"],
        vec!["k", "--brief"],
        // An intent together with a directory, a directory alone, a relative one and a repeated one.
        vec!["--brief", "a", "--directory", "/w"],
        vec!["--directory", "/w", "--brief", "a"],
        vec!["--directory", "/w"],
        vec!["--directory", "/w", "--text"],
        vec!["--brief", "--directory"],
        vec!["--brief", "--directory", "w"],
        vec!["--brief", "--directory", "/a\n"],
        vec!["--brief", "--directory", "/a", "--directory", "/b"],
    ];
    for a in &bad {
        // Refused before any call: `PATH` names no program.
        let (status, out, e) = status(a);
        assert_eq!(status, Some(2), "{a:?}");
        assert!(out.is_empty());
        assert_eq!(
            e,
            json!({"error": {"code": "usage", "field": "args", "detail": null}}),
            "{a:?}"
        );
    }
    // Only reads, of the store and of delivery's two files; the store is forwarded to every call.
    let mut f = fixture();
    f.cwd = Some("/w/alpha".into());
    for call in [
        Call::Brief("alpha-report".into()),
        Call::Open(Some("/w/alpha".into())),
        Call::Open(None),
    ] {
        f.calls.clear();
        f.stores.clear();
        execute(&mut f, Some("/tmp/scratch/s.sqlite"), &call).unwrap();
        assert!(
            f.stores
                .iter()
                .all(|s| s.as_deref() == Some("/tmp/scratch/s.sqlite"))
        );
        let names = f.names();
        assert!(
            names.iter().all(|n| ["get", "search", "fn"].contains(n)),
            "{names:?}"
        );
    }
    assert!(f.reads.borrow().iter().all(|p| p == CONFIG || p == LAST));
    assert!(f.reads.borrow().iter().any(|p| p == LAST));
    // A key that is no intent, or that names only a unit, is `unknown_intent` with exit 2.
    for k in ["no-such", "u-run"] {
        let e = refusal(&mut f, &Call::Brief(k.into()));
        assert_eq!(
            (e.code, e.field.as_str()),
            ("unknown_intent", "intent"),
            "{k}"
        );
        assert_eq!(ap::status::exit_code(false, &e), 2);
    }
}

fn f_object(f: &F, kind: &str, key: &str) -> Value {
    f.objects[&(kind.to_owned(), key.to_owned())].clone()
}
fn brief_of(f: &mut F, call: &Call) -> Vec<String> {
    let v = run(f, call);
    let text = text_of(call, &v);
    assert!(text.ends_with('\n'));
    text.lines().map(str::to_owned).collect()
}

// spec: specs/ap/status.md#R45
#[test]
fn r45_the_brief_has_the_sections_in_their_order_with_their_lines() {
    let mut f = fixture();
    let lines = brief(&mut f, "alpha-report");
    assert_eq!(
        lines,
        [
            "status alpha-report assumed, confirmed no",
            "status lead -",
            "next -",
            "criterion open 1, pass 2",
            "unit running 1, ready 1, draft 1, merged 1",
            "unit u-run running plain - min",
            "unit u-ready ready contract waits on a unit; a limit",
            "needs (+3 elsewhere: ap status --all)",
            "hold effect of h-intent until a condition intent alpha-report",
            "hold effect of h-unit until a condition unit u-run scope one unit",
            "hold (+2 elsewhere)",
            "delivery 2026-11-17T11:30:00Z current tip 0123abc target /usr/local/bin/ap",
        ]
    );
    // The Lead and who confirmed it; a delegated intent.
    f.put("intent", "alpha-report", {
        let mut o = f_object(&f, "intent", "alpha-report");
        o["status"] = json!("confirmed");
        o["lead_session"] = json!("s-lead");
        o["confirmed_delegated"] = json!(true);
        o
    });
    let lines = brief(&mut f, "alpha-report");
    assert_eq!(
        &lines[..2],
        [
            "status alpha-report confirmed, confirmed by delegation",
            "status lead s-lead"
        ]
    );
    // An intent with nothing else still has its status, Lead, next, counts and delivery; no `(+0 ...)` line.
    intent(&mut f, "empty-one", "draft", json!({}));
    assert_eq!(
        brief(&mut f, "empty-one"),
        [
            "status empty-one draft, confirmed no",
            "status lead -",
            "next -",
            "criterion none",
            "unit none",
            "needs (+3 elsewhere: ap status --all)",
            "hold (+4 elsewhere)",
            "delivery 2026-11-17T11:30:00Z current tip 0123abc target /usr/local/bin/ap",
        ]
    );
    f.files.remove(LAST);
    assert_eq!(
        brief(&mut f, "empty-one").last().unwrap(),
        "delivery unreadable"
    );
}

// spec: specs/ap/status.md#R45
#[test]
fn r45_the_next_lines_are_the_notes_cut_at_a_character_boundary() {
    let mut f = fixture();
    let notes = |f: &mut F, notes: &str| {
        let mut o = f_object(f, "intent", "alpha-report");
        o["notes"] = json!(notes);
        f.put("intent", "alpha-report", o);
        let lines = brief(f, "alpha-report");
        lines
            .into_iter()
            .filter(|l| l.starts_with("next"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        notes(&mut f, "Next: merge the page.\nThen\tstop."),
        ["next Next: merge the page. Then stop."]
    );
    // Three lines of 114 bytes of the notes, the first byte first; the rest is not shown.
    let long = "a".repeat(114) + &"b".repeat(114) + &"c".repeat(114) + "dropped";
    let lines = notes(&mut f, &long);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], format!("next {}", "a".repeat(114)));
    assert_eq!(lines[2], format!("next {}", "c".repeat(114)));
    // Characters of three bytes: a line is cut back to a boundary and never over 119 bytes.
    let wide = "\u{3042}".repeat(300);
    let lines = notes(&mut f, &wide);
    assert_eq!(lines.len(), 3);
    for l in &lines {
        assert_eq!(l.len(), 5 + 114, "{l}");
        assert!(l[5..].chars().all(|c| c == '\u{3042}'));
    }
    assert_eq!(notes(&mut f, "  \n "), ["next -"]);
}

// spec: specs/ap/status.md#R45
#[test]
fn r45_the_brief_counts_the_criteria_and_lists_those_that_fail() {
    let mut f = fixture();
    let lines = |f: &mut F| {
        let all = brief(f, "alpha-report");
        all.into_iter()
            .filter(|l| l.starts_with("criterion"))
            .collect::<Vec<_>>()
    };
    criterion(&mut f, "c-fail-b", "alpha-report", "fail");
    criterion(&mut f, "c-wave", "alpha-report", "waived");
    assert_eq!(
        lines(&mut f),
        [
            "criterion open 1, pass 2, fail 1, waived 1",
            "criterion c-fail-b fail"
        ]
    );
    // Three that fail fit the four lines; four do not: two and the line for the other two.
    criterion(&mut f, "c-fail-a", "alpha-report", "fail");
    criterion(&mut f, "c-fail-c", "alpha-report", "fail");
    assert_eq!(lines(&mut f).len(), 4);
    criterion(&mut f, "c-fail-d", "alpha-report", "fail");
    let shown = lines(&mut f);
    assert_eq!(
        shown,
        [
            "criterion open 1, pass 2, fail 4, waived 1",
            "criterion c-fail-a fail",
            "criterion c-fail-b fail",
            "criterion (+2 more)",
        ]
    );
}

// spec: specs/ap/status.md#R45
#[test]
fn r45_the_brief_units_say_what_is_stopped_waits_is_owed_runs_and_is_ready() {
    let mut f = fixture();
    let a = || oid("intent", "alpha-report");
    let more = |f: &mut F, k: &str, state: &str, class: &str, extra: Value| {
        let mut o = json!({"intent": a(), "class": class});
        for (n, v) in extra.as_object().unwrap() {
            o[n] = v.clone();
        }
        unit(f, k, state, o);
    };
    more(
        &mut f,
        "u-s1",
        "stopped",
        "plain",
        json!({"stop_cause": "ci_failed"}),
    );
    more(&mut f, "u-s2", "stopped", "effect", json!({}));
    // Accepted: a contract or an effect waits for the Lead unless the approved head is the head.
    more(
        &mut f,
        "u-a1",
        "accepted",
        "contract",
        json!({"head": "0123456789abcdef"}),
    );
    more(
        &mut f,
        "u-a2",
        "accepted",
        "effect",
        json!({"head": "aaaaaaaaaa", "approved_head": "bbbbbbbbbb"}),
    );
    more(
        &mut f,
        "u-a3",
        "accepted",
        "contract",
        json!({"head": "cccccccccc", "approved_head": "cccccccccc"}),
    );
    more(
        &mut f,
        "u-a4",
        "accepted",
        "plain",
        json!({"head": "dddddddddd"}),
    );
    more(&mut f, "u-a5", "accepted", "effect", json!({}));
    // Merged with a use: owed unless it says `none:` or the use was recorded.
    more(
        &mut f,
        "u-m1",
        "merged",
        "plain",
        json!({"use": "a real run"}),
    );
    more(
        &mut f,
        "u-m2",
        "merged",
        "plain",
        json!({"use": "none: no user"}),
    );
    more(
        &mut f,
        "u-m3",
        "merged",
        "plain",
        json!({"use": "a real run", "used_at": "2026-11-17T11:00:00Z"}),
    );
    more(&mut f, "u-m4", "merged", "plain", json!({}));
    // A running unit with its minutes; a deferred one is left out of the counts and every list but its line.
    more(
        &mut f,
        "u-r1",
        "running",
        "plain",
        json!({"started_at": "2026-11-17T10:30:00Z"}),
    );
    more(
        &mut f,
        "u-d1",
        "draft",
        "plain",
        json!({"deferred_by": oid("request", "q-start")}),
    );
    more(
        &mut f,
        "u-d2",
        "ready",
        "plain",
        json!({"deferred_by": oid("request", "q-start"), "waits_on": "x"}),
    );
    let lines = brief(&mut f, "alpha-report");
    let units: Vec<&str> = lines
        .iter()
        .filter(|l| l.starts_with("unit"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        units,
        [
            "unit stopped 2, accepted 5, running 2, ready 1, draft 1, merged 5, deferred 2",
            "unit u-s1 stopped plain stopped: ci_failed",
            "unit u-s2 stopped effect stopped: -",
            "unit u-a1 accepted contract waits lead: approve 0123456",
            "unit u-a2 accepted effect waits lead: approve aaaaaaa",
            "unit u-a3 accepted contract waits: merge",
            "unit u-a4 accepted plain waits: merge",
            "unit u-a5 accepted effect waits lead: approve -",
            "unit u-m1 use owed",
            "unit u-r1 running plain 90 min",
            "unit u-run running plain - min",
            "unit u-ready ready contract waits on a unit; a limit",
            "unit u-d1 deferred",
            "unit u-d2 deferred",
        ]
    );
}

// spec: specs/ap/status.md#R45
#[test]
fn r45_a_unit_section_over_its_cap_drops_the_ready_then_the_running_the_owed_the_waiting_then_the_stopped()
 {
    let mut f = fixture();
    let a = || oid("intent", "alpha-report");
    let add = |f: &mut F, n: usize, state: &str, extra: Value| {
        for i in 0..n {
            let mut o = json!({"intent": a(), "class": "plain"});
            for (k, v) in extra.as_object().unwrap() {
                o[k] = v.clone();
            }
            unit(f, &format!("u-{state}-{i:02}"), state, o);
        }
    };
    let section = |f: &mut F| {
        let all = brief(f, "alpha-report");
        all.into_iter()
            .filter(|l| l.starts_with("unit ") || l.starts_with("unit("))
            .collect::<Vec<_>>()
    };
    add(&mut f, 10, "ready", json!({}));
    // 1 counts line, 2 here (u-run, u-ready of the fixture) and 10 more: 13 lines, all shown.
    assert_eq!(section(&mut f).len(), 13);
    add(&mut f, 6, "stopped", json!({"stop_cause": "x"}));
    // 1 + 6 stopped + u-run + 11 ready = 19 lines: two ready ones give way, and the line that says so.
    let s = section(&mut f);
    assert_eq!(s.len(), 18, "{s:?}");
    assert_eq!(s[17], "unit (+2 more)");
    assert_eq!(s.iter().filter(|l| l.contains(" stopped plain")).count(), 6);
    assert!(s.iter().any(|l| l.starts_with("unit u-run running")));
    assert_eq!(s.iter().filter(|l| l.contains(" ready plain")).count(), 8);
    // The stopped, the waiting and the owed stay while the running and the ready are dropped.
    add(&mut f, 8, "accepted", json!({}));
    add(&mut f, 2, "merged", json!({"use": "a run"}));
    let s = section(&mut f);
    assert_eq!(s.len(), 18);
    assert_eq!(s[17], "unit (+12 more)");
    assert_eq!(s.iter().filter(|l| l.contains(" stopped plain")).count(), 6);
    assert_eq!(
        s.iter().filter(|l| l.contains(" accepted plain")).count(),
        8
    );
    assert_eq!(s.iter().filter(|l| l.contains("use owed")).count(), 2);
    assert!(
        !s[1..]
            .iter()
            .any(|l| l.contains(" running ") || l.contains(" ready "))
    );
    // With 25 stopped the stopped ones themselves are cut from the end.
    add(&mut f, 19, "stopped", json!({"stop_cause": "y"}));
    let s = section(&mut f);
    assert_eq!(s.len(), 18);
    assert!(s[1].starts_with("unit u-stopped-00 stopped"));
    assert!(s[16].starts_with("unit u-stopped-15 stopped"));
    assert!(
        s[17].starts_with("unit (+") && s[17].ends_with(" more)"),
        "{s:?}"
    );
}

// spec: specs/ap/status.md#R46
#[test]
fn r46_the_brief_names_the_findings_and_holds_of_the_intent_and_counts_the_others() {
    let mut f = fixture();
    let a = || oid("intent", "alpha-report");
    // Findings whose subject is the intent or one of its units, or that were planned into them, newest first;
    // those of another intent, of a unit of another intent and of a state but open are not the intent's.
    finding(
        &mut f,
        "f-m1",
        "info",
        "open",
        "2026-11-17T08:00:00Z",
        json!({"subject": a()}),
    );
    finding(
        &mut f,
        "f-m2",
        "urgent",
        "open",
        "2026-11-17T09:00:00Z",
        json!({"subject": oid("unit", "u-run")}),
    );
    finding(
        &mut f,
        "f-m3",
        "act",
        "open",
        "2026-11-17T10:00:00Z",
        json!({"intent": a()}),
    );
    finding(
        &mut f,
        "f-beta",
        "urgent",
        "open",
        "2026-11-17T09:00:00Z",
        json!({"subject": oid("intent", "beta-index")}),
    );
    finding(
        &mut f,
        "f-beta-unit",
        "info",
        "open",
        "2026-11-17T09:00:00Z",
        json!({"subject": oid("unit", "u-stop")}),
    );
    finding(
        &mut f,
        "f-closed",
        "urgent",
        "closed",
        "2026-11-17T09:00:00Z",
        json!({"subject": a()}),
    );
    let lines = brief(&mut f, "alpha-report");
    let section = |label: &str, lines: &[String]| -> Vec<String> {
        lines
            .iter()
            .filter(|l| l.starts_with(label))
            .cloned()
            .collect()
    };
    // The four of the fixture and f-beta count as elsewhere; f-beta-unit is info and does not.
    assert_eq!(
        section("needs", &lines),
        [
            "needs finding f-m3 act: Summary of f-m3.",
            "needs finding f-m2 urgent: Summary of f-m2.",
            "needs finding f-m1 info: Summary of f-m1.",
            "needs (+4 elsewhere: ap status --all)",
        ]
    );
    // Eight own findings against six lines: four, the line that counts the other four, and the elsewhere line.
    for n in 0..5 {
        let at = format!("2026-11-17T07:0{n}:00Z");
        finding(
            &mut f,
            &format!("f-x{n}"),
            "info",
            "open",
            &at,
            json!({"subject": a()}),
        );
    }
    let lines = brief(&mut f, "alpha-report");
    assert_eq!(
        section("needs", &lines),
        [
            "needs finding f-m3 act: Summary of f-m3.",
            "needs finding f-m2 urgent: Summary of f-m2.",
            "needs finding f-m1 info: Summary of f-m1.",
            "needs finding f-x4 info: Summary of f-x4.",
            "needs (+4 more)",
            "needs (+4 elsewhere: ap status --all)",
        ]
    );
    // Without a finding elsewhere the section has no such line and gives its line to its own entries.
    for k in ["f-info", "f-act-old", "f-act-new", "f-urgent", "f-beta"] {
        f.objects.remove(&("finding".to_owned(), k.to_owned()));
    }
    let lines = brief(&mut f, "alpha-report");
    let needs = section("needs", &lines);
    assert_eq!(needs.len(), 6);
    assert_eq!(needs[5], "needs (+3 more)");
    // Holds: those of the intent, its units and a host, oldest first; the others are counted.
    hold(
        &mut f,
        "h-host",
        "active",
        "2026-11-17T03:00:00Z",
        json!({"subject": oid("host", "pc"), "scope": "the PC"}),
    );
    let lines = brief(&mut f, "alpha-report");
    assert_eq!(
        section("hold", &lines),
        [
            "hold effect of h-host until a condition host pc scope the PC",
            "hold effect of h-intent until a condition intent alpha-report",
            "hold effect of h-unit until a condition unit u-run scope one unit",
            "hold (+2 elsewhere)",
        ]
    );
    // Eight holds of the intent: five, the line for the three the cap cut and none for the others once gone.
    for n in 0..8 {
        let at = format!("2026-11-17T09:0{n}:00Z");
        hold(
            &mut f,
            &format!("h-m{n}"),
            "active",
            &at,
            json!({"subject": a()}),
        );
    }
    for k in ["h-user", "h-other"] {
        f.objects.remove(&("hold".to_owned(), k.to_owned()));
    }
    let lines = brief(&mut f, "alpha-report");
    let holds = section("hold", &lines);
    assert_eq!(holds.len(), 6);
    assert_eq!(
        holds[0],
        "hold effect of h-host until a condition host pc scope the PC"
    );
    assert_eq!(holds[5], "hold (+6 more)");
    assert!(!holds.iter().any(|l| l.contains("elsewhere")));
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("delivery 2026-11-17T11:30:00Z current tip 0123abc")
    );
}

// spec: specs/ap/status.md#R44
#[test]
fn r44_the_brief_is_at_most_forty_lines_of_at_most_120_bytes_whatever_the_store_holds() {
    let mut f = fixture();
    let a = || oid("intent", "alpha-report");
    // Long values, line breaks, control characters and characters of three bytes.
    let wide = "\u{3042}".repeat(200);
    let nasty = format!("first\nsecond\u{7}third {wide}");
    let mut o = f_object(&f, "intent", "alpha-report");
    o["notes"] = json!(nasty.repeat(3));
    f.put("intent", "alpha-report", o);
    for n in 0..30 {
        criterion(&mut f, &format!("c-{n:02}-{wide}"), "alpha-report", "fail");
        hold(
            &mut f,
            &format!("h-{n:02}"),
            "active",
            "2026-11-17T09:00:00Z",
            json!({"subject": a(), "effect": nasty, "until": nasty}),
        );
    }
    // 60 units of which 25 stopped, 200 findings and 30 holds of the intent.
    for n in 0..60 {
        let (state, extra) = match n % 12 {
            0 | 1 => ("stopped", json!({"stop_cause": nasty})),
            2 => ("accepted", json!({"class": "contract", "head": nasty})),
            3 => ("merged", json!({"use": nasty})),
            4 => ("running", json!({})),
            5 => ("draft", json!({"deferred_by": oid("request", "q-start")})),
            _ => ("ready", json!({"waits_on": nasty})),
        };
        let mut o = json!({"intent": a()});
        for (k, v) in extra.as_object().unwrap() {
            o[k] = v.clone();
        }
        unit(&mut f, &format!("u-{n:02}-{wide}"), state, o);
    }
    for n in 0..5 {
        unit(
            &mut f,
            &format!("u-more-{n}"),
            "stopped",
            json!({"intent": a(), "stop_cause": nasty}),
        );
    }
    for n in 0..200 {
        let on = if n % 2 == 0 {
            json!({"subject": a()})
        } else {
            json!({})
        };
        finding(
            &mut f,
            &format!("f-{n:03}"),
            "urgent",
            "open",
            "2026-11-17T09:00:00Z",
            {
                let mut o = on;
                o["summary"] = json!(nasty);
                o
            },
        );
    }
    let call = Call::Brief("alpha-report".into());
    let v = run(&mut f, &call);
    let text = text_of(&call, &v);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    assert!((30..=40).contains(&lines.len()), "{}", lines.len());
    let labels = [
        "status",
        "next",
        "criterion",
        "unit",
        "needs",
        "hold",
        "delivery",
    ];
    for l in &lines {
        assert!(l.len() <= 120, "{} bytes: {l}", l.len());
        assert!(l.ends_with('\n'));
        let body = &l[..l.len() - 1];
        assert!(!body.chars().any(char::is_control), "{body:?}");
        assert!(
            labels.iter().any(|b| body.split(' ').next() == Some(*b)),
            "{body:?}"
        );
        assert!(!body.contains("(+0 "), "{body:?}");
    }
    // The cut line is at a character boundary: three bytes to a character, never a half.
    assert!(lines.iter().any(|l| l.contains('\u{3042}')));
    // A stored value with a line break is one line.
    assert!(text.contains("first second third "));
    // The sections keep their caps: 2, 3, 4, 18, 6, 6 and 1.
    let of = |label: &str| {
        lines
            .iter()
            .filter(|l| l.split(' ').next() == Some(label))
            .count()
    };
    assert_eq!(
        [
            of("status"),
            of("next"),
            of("criterion"),
            of("unit"),
            of("needs"),
            of("hold"),
            of("delivery")
        ],
        [2, 3, 4, 18, 6, 6, 1]
    );
    assert_eq!(lines.len(), 40);
    // The page's reading of the same intent is the same lines.
    assert!(text.len() <= 40 * 120);
}

// spec: specs/ap/status.md#R37
#[test]
fn a_carried_review_is_not_a_round() {
    // A review `carry_review` made (`carried_from`) is a verdict but not a round: the count leaves it out.
    let mut f = indicator_store();
    f.put(
        "review",
        "rv-8",
        json!({"kind": "packet", "unit": oid("unit", "u-b"), "head": "h2", "status": "closed",
        "verdict": "accept", "started_at": "2026-11-17T11:15:00Z", "closed_at": "2026-11-17T11:15:00Z",
        "carried_from": oid("review", "rv-7")}),
    );
    let v = indicators_of(&mut f, Some("vps"));
    let b = &v["units"][1];
    assert_eq!(
        (
            b["unit"].clone(),
            b["rounds"].clone(),
            b["first_verdict"].clone()
        ),
        (json!("u-b"), json!(1), json!("accept"))
    );
}

// spec: specs/ap/status.md#R58
#[test]
fn r58_sql_brief_runs_sql_functions_and_formats_json_and_text() {
    let args = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
    // Valid argument forms.
    assert!(matches!(
        parse(&args(&["--sql-brief"])).unwrap(),
        ap::status::Args {
            store: None,
            text: false,
            call: Call::SqlBrief
        }
    ));
    assert!(matches!(
        parse(&args(&["--sql-brief", "--text", "--store", "/s"])).unwrap(),
        ap::status::Args {
            store: Some(ref s),
            text: true,
            call: Call::SqlBrief
        } if s == "/s"
    ));
    // Invalid argument combinations are refused `usage` before any store call.
    for bad in [
        vec!["--sql-brief", "--sql-brief"],
        vec!["--sql-brief", "intent-a"],
        vec!["--sql-brief", "--brief"],
        vec!["--sql-brief", "--term", "unit"],
        vec!["--sql-brief", "--wait", "intent-a"],
        vec!["--sql-brief", "--indicators"],
        vec!["--sql-brief", "--requests"],
        vec!["--sql-brief", "--directory", "/w"],
    ] {
        let err = parse(&args(&bad)).err().expect("usage refusal");
        assert_eq!((err.code, err.field.as_str()), ("usage", "args"), "{bad:?}");
    }

    let mut f = F::empty();
    f.fns.insert(
        "sql_work_brief".into(),
        json!([
            {
                "intent_key": "psul-v32",
                "status": "confirmed",
                "outcome": "Fast SQL brief\nwith newline",
                "units_merged": 2,
                "units_draft": 1,
                "units_owing_use": 1,
                "active_holds": 1,
                "open_findings": 3,
                "top_credit_pool": "agy-ultra-5h"
            }
        ]),
    );
    f.fns.insert(
        "sql_route_model".into(),
        json!([
            {
                "pool_key": "agy-ultra-5h",
                "provider": "provider-a",
                "pool_kind": "rolling_5h",
                "remaining_pct": 85,
                "remaining_units": "85pct",
                "expires_at": "",
                "priority": 10,
                "tier_rank": 1,
                "recommended_tier": "frontier_high",
                "route_reason": "rolling_5h_preferred"
            }
        ]),
    );
    f.fns.insert(
        "sql_write_set_overlap".into(),
        json!([
            {
                "unit": "u-a",
                "other_unit": "u-b",
                "intent": "i-1",
                "other_intent": "i-2",
                "state": "draft",
                "other_state": "running",
                "pattern": "crates/ap/src/**"
            },
            {
                "unit": "u-a",
                "other_unit": "u-b",
                "intent": "i-1",
                "other_intent": "i-2",
                "state": "draft",
                "other_state": "running",
                "pattern": "specs/ap/status.md"
            },
            {
                "unit": "u-c",
                "other_unit": "u-d",
                "intent": "i-2",
                "other_intent": "i-3",
                "state": "ready",
                "other_state": "draft",
                "pattern": "docs/foo.md\nbar"
            }
        ]),
    );

    let v = execute(&mut f, Some("/tmp/store"), &Call::SqlBrief).unwrap();
    assert_eq!(f.calls.len(), 5, "must execute 5 SQL functions");
    assert_eq!(f.calls[0].0, vec!["fn", "sql_work_brief"]);
    assert_eq!(f.calls[0].1, json!({"parameters": {}}));
    assert_eq!(f.calls[1].0, vec!["fn", "sql_route_model"]);
    assert_eq!(f.calls[1].1, json!({"parameters": {"risk_tier": "high"}}));
    assert_eq!(f.calls[2].0, vec!["fn", "sql_write_set_overlap"]);
    assert_eq!(f.calls[2].1, json!({"parameters": {}}));
    assert_eq!(f.calls[3].0, vec!["fn", "sql_next_units"]);
    assert_eq!(f.calls[3].1, json!({"parameters": {}}));
    assert_eq!(f.calls[4].0, vec!["fn", "sql_service_health"]);
    assert_eq!(f.calls[4].1, json!({"parameters": {}}));
    assert_eq!(f.stores, vec![Some("/tmp/store".into()); 5]);
    assert_eq!(v["active_holds"], 1);
    assert_eq!(v["open_findings"], 3);
    assert_eq!(v["top_pool"]["pool_key"], "agy-ultra-5h");
    assert_eq!(v["intents"][0]["intent_key"], "psul-v32");
    assert_eq!(
        v["write_set_overlaps"],
        json!([
            {
                "unit": "u-a",
                "other_unit": "u-b",
                "intent": "i-1",
                "other_intent": "i-2",
                "state": "draft",
                "other_state": "running",
                "pattern": "crates/ap/src/**"
            },
            {
                "unit": "u-c",
                "other_unit": "u-d",
                "intent": "i-2",
                "other_intent": "i-3",
                "state": "ready",
                "other_state": "draft",
                "pattern": "docs/foo.md\nbar"
            }
        ])
    );

    let rendered = text_of(&Call::SqlBrief, &v);
    assert!(rendered.contains("sql-brief intents=1 active_holds=1 open_findings=3 top_pool=agy-ultra-5h (frontier_high, 85%) overlaps=2 next=unreadable services=unreadable\n"), "{rendered}");
    assert!(rendered.contains("intent psul-v32 [confirmed] merged=2 draft=1 owing_use=1: Fast SQL brief with newline\n"), "{rendered}");
    assert!(rendered.contains("owed: 1 units_owing_use\n"), "{rendered}");
    assert!(
        rendered.contains(
            "route agy-ultra-5h rank=1 tier=frontier_high pct=85 reason=rolling_5h_preferred\n"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("overlap u-a [i-1] (draft) <-> u-b [i-2] (running): crates/ap/src/**\n"),
        "{rendered}"
    );
    assert!(
        rendered.contains("overlap u-c [i-2] (ready) <-> u-d [i-3] (draft): docs/foo.md bar\n"),
        "{rendered}"
    );
    assert!(
        !rendered.contains("specs/ap/status.md"),
        "only first shared pattern should be kept: {rendered}"
    );

    // Empty overlaps produces [] and no overlap lines; >50 pairs caps at 50.
    f.fns.insert("sql_write_set_overlap".into(), json!([]));
    let empty = run(&mut f, &Call::SqlBrief);
    assert_eq!(empty["write_set_overlaps"], json!([]));
    assert!(!text_of(&Call::SqlBrief, &empty).contains("overlap "));

    let many: Vec<Value> = (0..55)
        .map(|i| {
            json!({
                "unit": format!("u-{i:02}"),
                "other_unit": format!("v-{i:02}"),
                "intent": "i-1",
                "other_intent": "i-2",
                "pattern": format!("src/f{i:02}.rs")
            })
        })
        .collect();
    f.fns.insert("sql_write_set_overlap".into(), json!(many));
    let capped = run(&mut f, &Call::SqlBrief);
    assert_eq!(capped["write_set_overlaps"].as_array().unwrap().len(), 50);

    // Refusal from `ont fn` propagates cleanly.
    let mut f_err = F::empty();
    f_err.refuse = Some(("fn", json!({"code": "not_granted"})));
    let err = execute(&mut f_err, None, &Call::SqlBrief).unwrap_err();
    assert_eq!(ap::store::code(&err), "not_granted");
}

// spec: specs/ap/status.md#R58
#[test]
fn r58_sql_brief_includes_next_units_queue() {
    let mut f = F::empty();
    f.fns.insert("sql_work_brief".into(), json!([]));
    f.fns.insert("sql_route_model".into(), json!([]));
    f.fns.insert("sql_write_set_overlap".into(), json!([]));
    let row = |pos: u64, unit: &str, decision: &str, constraint: &str, blocker: &str| {
        json!({"unit": unit, "intent": "i-1", "wave": "w-1", "repository": "o/r", "priority": 1,
            "ready_at": format!("2026-12-15T00:00:0{pos}Z"), "decision": decision,
            "constraint": constraint, "blocker": blocker, "queue_pos": pos})
    };
    let queue = json!([
        row(1, "u-old", "start_now", "", ""),
        row(2, "u-young", "wait", "write_set_wait", "u-old"),
        row(3, "u-held", "wait", "held", "hold-1\nx"),
        row(4, "u-pool", "wait", "pool_soft", "quota-claude"),
    ]);
    f.fns.insert("sql_next_units".into(), queue.clone());
    let v = execute(&mut f, None, &Call::SqlBrief).unwrap();
    assert_eq!(f.calls[3].0, vec!["fn", "sql_next_units"]);
    assert_eq!(f.calls[3].1, json!({"parameters": {}}));
    assert_eq!(f.calls[4].0, vec!["fn", "sql_service_health"]);
    assert_eq!(f.calls[4].1, json!({"parameters": {}}));
    assert_eq!(f.calls.len(), 5);
    // The rows as the store gives them, in its order, whole.
    assert_eq!(v["next_units"], queue);
    let members: BTreeSet<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        members,
        BTreeSet::from([
            "intents",
            "intents_total",
            "active_holds",
            "open_findings",
            "top_pool",
            "routes",
            "routes_total",
            "write_set_overlaps",
            "next_units",
            "services",
            "services_total",
            "services_unhealthy"
        ])
    );
    let rendered = text_of(&Call::SqlBrief, &v);
    let next: Vec<&str> = rendered
        .lines()
        .filter(|l| l.starts_with("next "))
        .collect();
    assert_eq!(
        next,
        [
            "next 1 u-old [i-1] start_now ready 2026-12-15T00:00:01Z",
            "next 2 u-young [i-1] wait write_set_wait on u-old ready 2026-12-15T00:00:02Z",
            "next 3 u-held [i-1] wait held on hold-1 x ready 2026-12-15T00:00:03Z",
            "next 4 u-pool [i-1] wait pool_soft on quota-claude ready 2026-12-15T00:00:04Z",
        ],
        "{rendered}"
    );
    // An empty queue prints no line.
    f.fns.insert("sql_next_units".into(), json!([]));
    let empty = run(&mut f, &Call::SqlBrief);
    assert_eq!(empty["next_units"], json!([]));
    assert!(!text_of(&Call::SqlBrief, &empty).contains("next "));
    // A store whose schema has no `sql_next_units` (before version 43): null and the rest of the packet.
    f.fns.remove("sql_next_units");
    let old = run(&mut f, &Call::SqlBrief);
    assert_eq!(old["next_units"], Value::Null);
    assert_eq!(old["write_set_overlaps"], json!([]));
    assert!(
        text_of(&Call::SqlBrief, &old).ends_with("next unreadable\n"),
        "{}",
        text_of(&Call::SqlBrief, &old)
    );
    // Any other refusal of the function is the verb's.
    f.fn_refusals
        .insert("sql_next_units".into(), json!({"code": "not_granted"}));
    let err = execute(&mut f, None, &Call::SqlBrief).unwrap_err();
    assert_eq!(ap::store::code(&err), "not_granted");
}

// spec: specs/ap/status.md#R58
// spec: specs/ap/policy.md#R24
#[test]
fn shared_docs_are_no_overlap_in_the_brief() {
    let mut f = F::empty();
    f.fns.insert("sql_work_brief".into(), json!([]));
    f.fns.insert("sql_route_model".into(), json!([]));
    let row = |unit: &str, other: &str, pattern: &str| {
        json!({"unit": unit, "other_unit": other, "intent": "i-1", "other_intent": "i-2",
            "state": "ready", "other_state": "running", "pattern": pattern})
    };
    let rows = json!([
        row("u-a", "u-b", "crates/ap/README.md"),
        row("u-a", "u-b", "crates/ap/src/**"),
        row("u-c", "u-d", "deploy/README.md"),
        row("u-e", "u-f", "docs/x.md"),
    ]);
    f.fns.insert("sql_write_set_overlap".into(), rows.clone());
    // Without a policy every row is read as before.
    let v = run(&mut f, &Call::SqlBrief);
    assert_eq!(v["write_set_overlaps"].as_array().unwrap().len(), 3, "{v}");
    let policy = json!({"repositories": {
        "o/r": {"clone": "/srv/r", "shared_docs": ["crates/ap/README.md", "deploy/README.md"]},
        "o/s": {"clone": "/srv/s"}}});
    f.policy = Some("/etc/invented-policy.json".into());
    f.files
        .insert("/etc/invented-policy.json".into(), policy.to_string());
    let v = run(&mut f, &Call::SqlBrief);
    assert_eq!(f.calls.len(), 5, "the five functions, no more");
    assert_eq!(
        v["write_set_overlaps"],
        json!([
            row("u-a", "u-b", "crates/ap/src/**"),
            row("u-e", "u-f", "docs/x.md")
        ])
    );
    let rendered = text_of(&Call::SqlBrief, &v);
    assert!(!rendered.contains("README"), "{rendered}");
    // A policy that cannot be read leaves every row.
    f.files
        .insert("/etc/invented-policy.json".into(), "not json".into());
    let v = run(&mut f, &Call::SqlBrief);
    assert_eq!(v["write_set_overlaps"].as_array().unwrap().len(), 3, "{v}");
}

// spec: specs/ap/status.md#R58
#[test]
fn r58_sql_brief_caps_intents_routes_and_text_lines() {
    let mut f = F::empty();
    let intent_row = |i: usize, draft: u64, owing: u64, holds: u64, findings: u64| {
        json!({
            "intent_key": format!("intent-{i:02}"),
            "status": "confirmed",
            "outcome": format!("outcome {i}"),
            "units_merged": i,
            "units_draft": draft,
            "units_owing_use": owing,
            "active_holds": holds,
            "open_findings": findings,
        })
    };
    let route_row = |i: usize| {
        json!({
            "pool_key": format!("pool-{i:02}"),
            "tier_rank": i + 1,
            "recommended_tier": "frontier_high",
            "remaining_pct": 90 - i * 10,
            "route_reason": format!("reason_{i}"),
        })
    };

    // 10 intents (row 0 holds active_holds=2/open_findings=5 but is inactive; rows 7, 8, 9 are active).
    let intents_10: Vec<Value> = (0..10)
        .map(|i| match i {
            0 => intent_row(i, 0, 0, 2, 5),
            7 => intent_row(i, 1, 0, 0, 0),
            8 => intent_row(i, 0, 2, 0, 0),
            9 => intent_row(i, 1, 1, 0, 0),
            _ => intent_row(i, 0, 0, 0, 0),
        })
        .collect();
    let routes_6: Vec<Value> = (0..6).map(route_row).collect();
    let overlaps_50: Vec<Value> = (0..50)
        .map(|i| {
            json!({
                "unit": format!("u-{i:02}"),
                "other_unit": format!("v-{i:02}"),
                "intent": "i-1",
                "other_intent": "i-2",
                "state": "ready",
                "other_state": "running",
                "pattern": format!("src/f{i:02}.rs"),
            })
        })
        .collect();
    let next_20: Vec<Value> = (0..20)
        .map(|i| {
            json!({
                "unit": format!("n-{i:02}"),
                "intent": "i-1",
                "wave": "w-1",
                "repository": "o/r",
                "priority": 1,
                "ready_at": format!("2026-12-15T00:00:{i:02}Z"),
                "decision": if i == 0 { "start_now" } else { "wait" },
                "constraint": if i == 0 { "" } else { "held" },
                "blocker": if i == 0 { "" } else { "h-1" },
                "queue_pos": i + 1,
            })
        })
        .collect();

    f.fns.insert("sql_work_brief".into(), json!(intents_10));
    f.fns.insert("sql_route_model".into(), json!(routes_6));
    f.fns
        .insert("sql_write_set_overlap".into(), json!(overlaps_50));
    f.fns.insert("sql_next_units".into(), json!(next_20));

    let v = execute(&mut f, None, &Call::SqlBrief).unwrap();
    assert_eq!(v["intents_total"], 10);
    assert_eq!(v["intents"].as_array().unwrap().len(), 6);
    assert_eq!(v["active_holds"], 2);
    assert_eq!(v["open_findings"], 5);
    let shown_keys: Vec<&str> = v["intents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["intent_key"].as_str().unwrap())
        .collect();
    assert_eq!(
        shown_keys,
        [
            "intent-07",
            "intent-08",
            "intent-09",
            "intent-00",
            "intent-01",
            "intent-02"
        ]
    );
    assert_eq!(v["routes_total"], 6);
    assert_eq!(v["routes"].as_array().unwrap().len(), 3);
    assert_eq!(v["top_pool"]["pool_key"], "pool-00");
    assert_eq!(v["top_pool"], v["routes"][0]);

    let rendered = text_of(&Call::SqlBrief, &v);
    let line_count = rendered.lines().count();
    assert!(
        line_count <= 40,
        "expected <= 40 lines, got {line_count}:\n{rendered}"
    );
    assert!(rendered.contains("intents (+4 more)\n"), "{rendered}");
    assert!(rendered.contains("routes (+3 more)\n"), "{rendered}");
    assert!(
        rendered.contains("wait: 19 waiting, 1 start_now; owed: 3 units_owing_use\n"),
        "{rendered}"
    );
    assert!(rendered.contains("overlaps (+"), "{rendered}");
    assert!(rendered.contains("next (+"), "{rendered}");

    // Under-cap fixtures keep exact order and omit truncation markers.
    let intents_3: Vec<Value> = (0..3).map(|i| intent_row(i, 0, 0, 0, 0)).collect();
    let routes_2: Vec<Value> = (0..2).map(route_row).collect();
    f.fns.insert("sql_work_brief".into(), json!(intents_3));
    f.fns.insert("sql_route_model".into(), json!(routes_2));
    f.fns.insert("sql_write_set_overlap".into(), json!([]));
    f.fns.insert("sql_next_units".into(), json!([]));

    let under = execute(&mut f, None, &Call::SqlBrief).unwrap();
    assert_eq!(under["intents_total"], 3);
    assert_eq!(under["routes_total"], 2);
    let under_keys: Vec<&str> = under["intents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["intent_key"].as_str().unwrap())
        .collect();
    assert_eq!(under_keys, ["intent-00", "intent-01", "intent-02"]);
    let under_text = text_of(&Call::SqlBrief, &under);
    assert!(!under_text.contains("more)"), "{under_text}");
    assert!(!under_text.contains("wait:"), "{under_text}");
    assert!(!under_text.contains("owed:"), "{under_text}");
}

// spec: specs/ap/status.md#R58
#[test]
fn r58_sql_brief_reports_service_health() {
    let svc = |name: &str, outcome: &str, silent: bool, reasons: &str, repeated: &str| {
        json!({
            "service": name,
            "last_outcome": outcome,
            "last_ended_at": "2026-12-19T00:10:00Z",
            "last_ok_at": "2026-12-18T23:00:00Z",
            "next_due_by": "2026-12-19T00:20:00Z",
            "silent": silent,
            "failed_reasons": reasons,
            "repeated_failed_reasons": repeated,
        })
    };

    // (a) unknown_function -> services/services_total/services_unhealthy are null.
    let mut f = F::empty();
    f.fns.insert("sql_work_brief".into(), json!([]));
    f.fns.insert("sql_route_model".into(), json!([]));
    f.fns.insert("sql_write_set_overlap".into(), json!([]));
    f.fns.insert("sql_next_units".into(), json!([]));
    let old = run(&mut f, &Call::SqlBrief);
    assert_eq!(old["services"], Value::Null);
    assert_eq!(old["services_total"], Value::Null);
    assert_eq!(old["services_unhealthy"], Value::Null);
    let old_text = text_of(&Call::SqlBrief, &old);
    assert!(old_text.contains("services=unreadable\n"), "{old_text}");
    assert!(!old_text.contains("\nservice "), "{old_text}");

    // (b) Unhealthy services (degraded/failed/silent) rendered even with 0 open intents.
    f.fns.insert(
        "sql_service_health".into(),
        json!([
            svc(
                "ap-deliver.service",
                "degraded",
                false,
                "pc_sync",
                "pc_sync"
            ),
            svc("ap-merge.service", "ok", false, "", ""),
            svc(
                "ont-backup.service",
                "failed",
                false,
                "remote_copy\nerr",
                ""
            ),
            svc("ap-watch.service", "ok", true, "", ""),
        ]),
    );
    let v = run(&mut f, &Call::SqlBrief);
    assert_eq!(v["intents"], json!([]));
    assert_eq!(v["services_total"], 4);
    assert_eq!(v["services_unhealthy"], 3);
    let bad_names: Vec<&str> = v["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["service"].as_str().unwrap())
        .collect();
    assert_eq!(
        bad_names,
        [
            "ap-deliver.service",
            "ont-backup.service",
            "ap-watch.service"
        ]
    );
    let rendered = text_of(&Call::SqlBrief, &v);
    assert!(rendered.contains("intents=0 "), "{rendered}");
    assert!(rendered.contains("services=3/4\n"), "{rendered}");
    assert!(
        rendered.contains(
            "service ap-deliver.service degraded reasons=pc_sync repeated=pc_sync ended=2026-12-19T00:10:00Z\n"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "service ont-backup.service failed reasons=remote_copy err ended=2026-12-19T00:10:00Z\n"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("service ap-watch.service ok silent ended=2026-12-19T00:10:00Z\n"),
        "{rendered}"
    );
    assert!(!rendered.contains("ap-merge.service"), "{rendered}");

    // (c) Healthy-only services stay compact/bounded (empty array, no per-service lines).
    f.fns.insert(
        "sql_service_health".into(),
        json!([
            svc("ap-deliver.service", "ok", false, "", ""),
            svc("ont-backup.service", "ok", false, "", ""),
        ]),
    );
    let healthy = run(&mut f, &Call::SqlBrief);
    assert_eq!(healthy["services"], json!([]));
    assert_eq!(healthy["services_total"], 2);
    assert_eq!(healthy["services_unhealthy"], 0);
    let healthy_text = text_of(&Call::SqlBrief, &healthy);
    assert!(healthy_text.contains("services=0/2\n"), "{healthy_text}");
    assert!(!healthy_text.contains("\nservice "), "{healthy_text}");

    // Cap unhealthy services to 6 and emit truncation marker.
    let many: Vec<Value> = (0..8)
        .map(|i| svc(&format!("svc-{i:02}.service"), "failed", false, "boom", ""))
        .collect();
    f.fns.insert("sql_service_health".into(), json!(many));
    let capped = run(&mut f, &Call::SqlBrief);
    assert_eq!(capped["services"].as_array().unwrap().len(), 6);
    assert_eq!(capped["services_total"], 8);
    assert_eq!(capped["services_unhealthy"], 8);
    let capped_text = text_of(&Call::SqlBrief, &capped);
    assert!(capped_text.contains("services=8/8\n"), "{capped_text}");
    assert!(
        capped_text.contains("services (+2 more)\n"),
        "{capped_text}"
    );
    assert!(capped_text.lines().count() <= 40, "{capped_text}");

    // Any refusal other than unknown_function passes through.
    f.fn_refusals
        .insert("sql_service_health".into(), json!({"code": "not_granted"}));
    let err = execute(&mut f, None, &Call::SqlBrief).unwrap_err();
    assert_eq!(ap::store::code(&err), "not_granted");
}

// spec: specs/ap/status.md#R55
#[test]
fn sql_brief_marks_any_non_ok_or_silent_service_degraded() {
    let svc = |name: &str, outcome: &str, silent: bool| {
        json!({
            "service": name,
            "last_outcome": outcome,
            "last_ended_at": "2026-12-20T00:10:00Z",
            "last_ok_at": "2026-12-19T23:00:00Z",
            "next_due_by": "2026-12-20T00:20:00Z",
            "silent": silent,
            "failed_reasons": "",
            "repeated_failed_reasons": "",
        })
    };
    let mut f = F::empty();
    f.fns.insert("sql_work_brief".into(), json!([]));
    f.fns.insert("sql_route_model".into(), json!([]));
    f.fns.insert("sql_write_set_overlap".into(), json!([]));
    f.fns.insert("sql_next_units".into(), json!([]));
    f.fns.insert(
        "sql_service_health".into(),
        json!([
            svc("ap-deliver.service", "stale", false),
            svc("ap-watch.service", "ok", true),
            svc("ap-merge.service", "ok", false),
        ]),
    );
    let v = run(&mut f, &Call::SqlBrief);
    assert_eq!(v["services_total"], 3);
    assert_eq!(v["services_unhealthy"], 2);
    let rows = v["services"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["service"], "ap-deliver.service");
    assert_eq!(rows[0]["service_degraded"], true);
    assert_eq!(rows[1]["service"], "ap-watch.service");
    assert_eq!(rows[1]["service_degraded"], true);
}

// spec: specs/ap/status.md#R58
#[test]
fn sql_brief_ignores_uninstalled_services() {
    let svc = |name: &str, outcome: &str, silent: bool| {
        json!({
            "service": name,
            "last_outcome": outcome,
            "last_ended_at": "2026-12-20T00:10:00Z",
            "last_ok_at": "2026-12-19T23:00:00Z",
            "next_due_by": "2026-12-20T00:20:00Z",
            "silent": silent,
            "failed_reasons": "",
            "repeated_failed_reasons": "",
        })
    };
    let mut f = F::empty();
    f.installed_units = Some(BTreeSet::from([
        "ap-deliver.service".into(),
        "ap-watch.service".into(),
    ]));
    f.fns.insert("sql_work_brief".into(), json!([]));
    f.fns.insert("sql_route_model".into(), json!([]));
    f.fns.insert("sql_write_set_overlap".into(), json!([]));
    f.fns.insert("sql_next_units".into(), json!([]));
    f.fns.insert(
        "sql_service_health".into(),
        json!([
            svc("ap-deliver.service", "ok", false),
            svc("ap-watch.service", "ok", true),
            svc("ap-disk-auto-prune.service", "ok", true),
        ]),
    );
    let v = run(&mut f, &Call::SqlBrief);
    assert_eq!(v["services_total"], 2, "{v}");
    assert_eq!(v["services_unhealthy"], 1, "{v}");
    let rows = v["services"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{v}");
    assert_eq!(rows[0]["service"], "ap-watch.service");
    let rendered = text_of(&Call::SqlBrief, &v);
    assert!(rendered.contains("services=1/2\n"), "{rendered}");
    assert!(
        !rendered.contains("ap-disk-auto-prune.service"),
        "{rendered}"
    );
}

fn merged(f: &mut F, key: &str, repository: &str, pr: u64, queued: &str, more: Value) {
    let mut fields = json!({"repository": repository, "pull_request": pr, "queued_at": queued,
        "status": "closed", "outcome": "landed", "check_conclusion": "success", "merged_commit": "c1",
        "closed_at": "2026-11-17T11:00:00Z"});
    for (k, v) in more.as_object().unwrap() {
        fields[k] = v.clone();
    }
    f.put("merge", key, fields);
}
fn wait_pr(pr: u64, repository: Option<&str>, installed: bool) -> Call {
    Call::WaitPr {
        pull_request: pr,
        repository: repository.map(str::to_owned),
        installed,
        timeout: 0,
    }
}

// spec: specs/ap/status.md#R61
#[test]
fn r61_a_wait_on_a_pull_request_that_ended_answers_at_once() {
    let mut f = fixture();
    let at = "2026-11-17T10:00:00Z";
    merged(&mut f, "m-1", "o/platform", 7, at, json!({}));
    let v = run(&mut f, &wait_pr(7, None, false));
    assert_eq!(v["reason"], "landed");
    assert_eq!(
        (
            &v["merged_commit"],
            &v["check"],
            &v["outcome"],
            &v["installed_at"]
        ),
        (
            &json!("c1"),
            &json!("success"),
            &json!("landed"),
            &Value::Null
        )
    );
    assert!(f.names() == ["search"] && v.to_string().len() < 2048);
    // With `--installed` a landed merge is not the end.
    let v = run(&mut f, &wait_pr(7, Some("platform"), true));
    assert_eq!(
        (&v["reason"], &v["status"]),
        (&json!("timeout"), &json!("closed"))
    );
    merged(
        &mut f,
        "m-1",
        "o/platform",
        7,
        at,
        json!({"installed_at": "2026-11-17T11:05:00Z"}),
    );
    let v = run(&mut f, &wait_pr(7, Some("o/platform"), false));
    assert_eq!(
        (&v["reason"], &v["installed_at"]),
        (&json!("installed"), &json!("2026-11-17T11:05:00Z"))
    );
    // The newest request of the pull request is the one that counts: a refusal, then queued again.
    merged(
        &mut f,
        "m-2",
        "o/platform",
        8,
        at,
        json!({"outcome": "check_failed", "detail": "rust"}),
    );
    let v = run(&mut f, &wait_pr(8, None, false));
    assert_eq!(
        (&v["reason"], &v["outcome"]),
        (&json!("refused"), &json!("check_failed"))
    );
    merged(
        &mut f,
        "m-3",
        "o/platform",
        8,
        "2026-11-17T10:30:00Z",
        json!({"status": "queued", "outcome": "none"}),
    );
    let v = run(&mut f, &wait_pr(8, None, false));
    assert_eq!(
        (&v["reason"], &v["merge"]),
        (&json!("timeout"), &json!("m-3"))
    );
}

// spec: specs/ap/status.md#R61
#[test]
fn r61_the_wait_on_a_pull_request_sees_it_land_and_refuses_what_it_cannot_name() {
    let mut f = fixture();
    let at = "2026-11-17T10:00:00Z";
    merged(
        &mut f,
        "m-1",
        "o/a",
        7,
        at,
        json!({"status": "started", "outcome": "none"}),
    );
    f.later = Some((
        "merge",
        "m-1",
        json!({"repository": "o/a", "pull_request": 7, "queued_at": at,
        "status": "closed", "outcome": "landed", "merged_commit": "c9"}),
    ));
    let call = Call::WaitPr {
        pull_request: 7,
        repository: None,
        installed: false,
        timeout: 60,
    };
    let v = run(&mut f, &call);
    assert_eq!(
        (&v["reason"], &v["merged_commit"]),
        (&json!("landed"), &json!("c9"))
    );
    merged(&mut f, "m-2", "o/b", 7, at, json!({}));
    let e = refusal(&mut f, &wait_pr(7, None, false));
    assert_eq!((e.code, e.field.as_str()), ("ambiguous_repository", "repo"));
    assert_eq!(run(&mut f, &wait_pr(7, Some("b"), false))["merge"], "m-2");
    let e = refusal(&mut f, &wait_pr(99, None, false));
    assert_eq!((e.code, e.field.as_str()), ("unknown_pull_request", "pr"));
}

// spec: specs/ap/status.md#R61
#[test]
fn r61_the_form_is_a_wait_with_a_pull_request_and_no_intent() {
    for ok in [
        vec!["--wait", "--pr", "7"],
        vec![
            "--wait",
            "--pr",
            "7",
            "--repo",
            "o/a",
            "--installed",
            "--timeout",
            "60",
            "--store",
            "/s",
        ],
        vec!["--pr", "7", "--wait"],
    ] {
        assert!(
            matches!(
                args(&ok).unwrap().call,
                Call::WaitPr {
                    pull_request: 7,
                    ..
                }
            ),
            "{ok:?}"
        );
    }
    for bad in [
        vec!["--wait"],
        vec!["--pr", "7"],
        vec!["--wait", "walk", "--pr", "7"],
        vec!["--wait", "walk", "--repo", "a"],
        vec!["--wait", "walk", "--installed"],
        vec!["--wait", "--pr", "0"],
        vec!["--wait", "--pr", "x"],
        vec!["--wait", "--pr", "7", "--since-seq", "1"],
        vec!["--wait", "--pr", "7", "--text"],
        vec!["--wait", "--pr", "7", "k"],
        vec!["--full"],
        vec!["k", "--full", "--requests"],
    ] {
        let e = args(&bad).err().unwrap_or_else(|| panic!("{bad:?}"));
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }
}

// spec: specs/ap/status.md#R62
#[test]
fn r62_a_unit_is_answered_short_with_its_stop_and_its_last_review() {
    let mut f = fixture();
    let detail = "a \"quoted\" line\n".repeat(200);
    f.put("unit", "u-st", json!({"state": "stopped", "class": "plain", "lane": "objective", "intent": oid("intent", "alpha-report"),
        "stop_cause": "check_failed", "stop_detail": detail, "objective": "x".repeat(5000)}));
    for (k, started, closed, verdict) in [
        (
            "rv-1",
            "2026-11-17T08:00:00Z",
            Some("2026-11-17T09:00:00Z"),
            "repair",
        ),
        (
            "rv-2",
            "2026-11-17T07:00:00Z",
            Some("2026-11-17T10:00:00Z"),
            "accept",
        ),
        ("rv-3", "2026-11-17T11:00:00Z", None, ""),
    ] {
        let mut r = json!({"kind": "packet", "unit": oid("unit", "u-st"), "head": "h", "status": "closed",
            "started_at": started, "report": format!("/r/{k}.md")});
        if let Some(c) = closed {
            r["closed_at"] = json!(c);
            r["verdict"] = json!(verdict);
        }
        f.put("review", k, r);
    }
    let v = run(&mut f, &key("u-st"));
    assert_eq!(v["stop_cause"], "check_failed");
    assert!(
        v["stop_detail"]
            .as_str()
            .unwrap()
            .starts_with("a \"quoted\" line ")
    );
    assert_eq!(v["stop_detail_cut"], true);
    assert_eq!(
        (&v["last_review"]["verdict"], &v["last_review"]["report"]),
        (&json!("accept"), &json!("/r/rv-2.md"))
    );
    assert_eq!(v["full"], "ap status u-st --full");
    assert!(
        v.get("objective").is_none() && v.to_string().len() < 2048,
        "{v}"
    );
}

// ---- the first answer of a session (R63 to R66) ----

fn front_row(section: &str, key: &str, text: &str, at: &str) -> Value {
    json!({"section": section, "key": key, "text": text, "at": at, "rank": 1})
}
/// The answer of `ap status` in `dir` for a store whose `sql_front_door` answers `rows` and holds no
/// units outside those rows.
fn front(rows: &[Value], dir: &str) -> (F, Vec<String>) {
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit");
    f.fns.insert("sql_front_door".into(), json!(rows));
    f.cwd = Some(dir.into());
    let lines = brief_of(&mut f, &Call::Open(None));
    (f, lines)
}
fn bytes_of(lines: &[String]) -> usize {
    lines.iter().map(|l| l.len() + 1).sum()
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_the_first_answer_is_one_call_and_its_sections_in_order() {
    let rows = [
        front_row(
            "intent",
            "beta-index",
            "install the reader (criteria: 1 open, 2 passed)",
            "2026-11-17T10:00:00Z",
        ),
        front_row(
            "intent",
            "alpha-report",
            "write\nthe page",
            "2026-11-14T10:00:00Z",
        ),
        front_row(
            "owner",
            "q-old",
            "question: Which way?",
            "2026-11-10T09:00:00Z",
        ),
        front_row(
            "broken",
            "act-rq-1",
            "pull request 9 of o/r did not land: failed",
            "2026-11-17T11:15:00Z",
        ),
        front_row(
            "hold",
            "act-rq-2",
            "Use of the stage key",
            "2026-11-17T11:59:30Z",
        ),
        front_row("more", "intent", "3 not shown", ""),
        front_row(
            "more",
            "finding",
            "21 not shown, 12 of them to act on: ont fn sql_decisions_due",
            "",
        ),
    ];
    let (f, lines) = front(&rows, "/w/one");
    assert_eq!(
        lines,
        [
            "next steps of the open intents:",
            "beta-index 2h: install the reader (criteria: 1 open, 2 passed)",
            "alpha-report 3d: write the page",
            "waits for the owner:",
            "q-old 7d: question: Which way?",
            "broken:",
            "- 45m: pull request 9 of o/r did not land: failed",
            "active holds:",
            "- 0m: Use of the stage key",
            "installed: the last delivery ended current at 2026-11-17T11:30:00Z, main 0123abc",
            "left out: intent: 3 not shown; finding: 21 not shown, 12 of them to act on: ont fn sql_decisions_due. Everything: ap status --all; one: ap status <key>",
        ]
    );
    // `sql_front_door` is asked first with the working directory, or the one named.
    assert_eq!(f.calls[0].0, ["fn", "sql_front_door"]);
    assert_eq!(f.calls[0].1, json!({"parameters": {"directory": "/w/one"}}));
    let mut f = f;
    run(&mut f, &Call::Open(Some("/w/two".into())));
    assert_eq!(f.calls[0].1["parameters"]["directory"], "/w/two");
    // A section without a row says so, and a host without a record of delivery too.
    f.fns.insert("sql_front_door".into(), json!([]));
    f.files.remove(LAST);
    assert_eq!(
        brief_of(&mut f, &Call::Open(None)),
        [
            "next steps of the open intents: none",
            "waits for the owner: none",
            "broken: none",
            "active holds: none",
            "installed: no record of a delivery can be read here",
            "left out: nothing. Everything: ap status --all; one: ap status <key>",
        ]
    );
    // While `sql_front_door` does not return units, stopped units still appear under `broken`, and
    // accepted units and owed uses are counted in `left out:`.
    let mut fu = fixture();
    unit(
        &mut fu,
        "u-owed",
        "merged",
        json!({"intent": oid("intent", "beta-index"), "use": "run the command"}),
    );
    fu.fns.insert("sql_front_door".into(), json!([]));
    fu.cwd = Some("/w/one".into());
    let ulines = brief_of(&mut fu, &Call::Open(None));
    assert!(
        ulines.contains(&"u-stop 3h: unit stopped: ci_failed".to_owned()),
        "{ulines:#?}"
    );
    assert!(
        ulines
            .last()
            .unwrap()
            .contains("unit: 1 accepted, 1 owed use"),
        "{ulines:#?}"
    );
    // When `sql_front_door` already includes the stopped unit and unit count, neither is duplicated.
    fu.fns.insert(
        "sql_front_door".into(),
        json!([
            front_row(
                "broken",
                "u-stop",
                "unit stopped: ci_failed",
                "2026-11-17T09:00:00Z"
            ),
            front_row("more", "unit", "1 accepted, 1 owed use", ""),
        ]),
    );
    let ulines = brief_of(&mut fu, &Call::Open(None));
    assert_eq!(
        ulines.iter().filter(|l| l.starts_with("u-stop ")).count(),
        1,
        "{ulines:#?}"
    );
    assert_eq!(
        ulines.last().unwrap().matches("unit:").count(),
        1,
        "{ulines:#?}"
    );
    // When `sql_units_owing_use` is present on the store, its rows give the owed-use count directly;
    // any error other than `unknown_function` is returned rather than hidden.
    fu.fns.insert("sql_front_door".into(), json!([]));
    fu.fns.insert(
        "sql_units_owing_use".into(),
        json!([{"unit_key": "u-1"}, {"unit_key": "u-2"}]),
    );
    let ulines = brief_of(&mut fu, &Call::Open(None));
    assert!(
        ulines
            .last()
            .unwrap()
            .contains("unit: 1 accepted, 2 owed use"),
        "{ulines:#?}"
    );
    fu.fns.remove("sql_units_owing_use");
    fu.fn_refusals
        .insert("sql_units_owing_use".into(), json!({"code": "not_granted"}));
    let e = refusal(&mut fu, &Call::Open(None));
    assert_eq!(ap::store::code(&e), "not_granted");
    // A working directory that cannot be read is `io_error`; an answer that is no list is unreadable.
    f.cwd = None;
    let e = refusal(&mut f, &Call::Open(None));
    assert_eq!((e.code, e.field.as_str()), ("io_error", "directory"));
    f.fns.insert("sql_front_door".into(), json!("a word"));
    let e = refusal(&mut f, &Call::Open(Some("/w".into())));
    assert_eq!(e.code, "store_answer_unreadable");
}

// spec: specs/ap/status.md#R64
#[test]
fn r64_the_first_answer_stays_under_two_kilobytes_and_counts_what_it_leaves_out() {
    let step = "\u{3042}".repeat(50) + " and so on (criteria: 1 open, 2 passed)";
    let many = |section: &str, n: usize| -> Vec<Value> {
        let row = |i| {
            front_row(
                section,
                &format!("{section}-{i:02}"),
                &step,
                "2026-11-17T10:00:00Z",
            )
        };
        (0..n).map(row).collect()
    };
    let with = |intents: usize| {
        [
            many("intent", intents),
            many("owner", 9),
            many("broken", 20),
            many("hold", 5),
        ]
        .concat()
    };
    let shown = |lines: &[String], section: &str| {
        lines
            .iter()
            .filter(|l| l.starts_with(&format!("{section}-")))
            .count()
    };
    // At the work root: all five holds stay shown, at least three of owner and broken, and fourteen
    // intents fit inside 2,048 bytes (the 15th intent yields to holds 4 and 5).
    let root = fixture().work_root().to_str().unwrap().to_owned();
    let (_, lines) = front(&with(15), &root);
    assert!(bytes_of(&lines) <= 2048, "{} {lines:?}", bytes_of(&lines));
    assert_eq!(shown(&lines, "intent"), 14);
    assert_eq!(shown(&lines, "hold"), 5);
    assert!(
        !lines.last().unwrap().contains("hold:"),
        "{}",
        lines.last().unwrap()
    );
    for (section, all) in [("owner", 9), ("broken", 20)] {
        let n = shown(&lines, section);
        assert!(n >= 3, "{section} {n}");
        let last = lines.last().unwrap();
        let left = format!("{section}: {} not shown", all - n);
        assert_eq!(last.contains(&left), n < all, "{last}");
    }
    assert!(lines[1].ends_with("..."), "{}", lines[1]);
    // In a task directory the first intents, which are its own, keep their whole step and criteria.
    let (_, lines) = front(&with(15), &format!("{root}/ws-one/wt/x"));
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    assert!(
        lines[1..=4]
            .iter()
            .all(|l| l.ends_with("(criteria: 1 open, 2 passed)"))
    );
    let n = shown(&lines, "intent");
    assert!((4..15).contains(&n), "{n}");
    assert!(
        lines
            .last()
            .unwrap()
            .contains(&format!("intent: {} not shown", 15 - n))
    );
    // Whatever the store holds.
    let (_, lines) = front(&[with(50), with(50)].concat(), &root);
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    // A section with omitted rows but zero shown rows never claims `none`; an unknown section whose
    // key matches a section name is not miscounted into `out`; and `left out:` counts dropped entries.
    let rows = [
        front_row("more", "owner", "3 not shown", ""),
        front_row("unexpected", "broken", "something odd", ""),
        front_row(
            "more",
            "finding",
            "21 not shown, 12 of them to act on: ont fn sql_decisions_due",
            "",
        ),
        front_row(
            "more",
            "decision",
            "4 due to be judged: ont fn sql_decisions_due",
            "",
        ),
        front_row("more", "alpha", &"x".repeat(80), ""),
        front_row("more", "beta", &"y".repeat(80), ""),
    ];
    let (_, lines) = front(&rows, &root);
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    assert!(
        lines.contains(&"waits for the owner: 3 not shown".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"broken: none".to_owned()),
        "unknown section must not count as broken: {lines:?}"
    );
    let last = lines.last().unwrap();
    assert!(last.contains("owner: 3 not shown"), "{last}");
    assert!(last.contains("broken: something odd"), "{last}");
    assert!(last.contains("; (+2 more). Everything:"), "{last}");
}

// spec: specs/ap/status.md#R63
// spec: specs/ap/status.md#R64
// spec: specs/ap/status.md#R65
#[test]
fn active_holds_are_never_dropped_and_include_subjectless_holds() {
    let root = fixture().work_root().to_str().unwrap().to_owned();
    let long_text = "x".repeat(120);
    let many = |section: &str, n: usize, text: &str| -> Vec<Value> {
        (0..n)
            .map(|i| {
                front_row(
                    section,
                    &format!("{section}-{i:02}"),
                    text,
                    "2026-11-17T10:00:00Z",
                )
            })
            .collect()
    };
    let count_prefix =
        |lines: &[String], prefix: &str| lines.iter().filter(|l| l.starts_with(prefix)).count();
    let hold_bytes = |lines: &[String]| -> usize {
        lines
            .iter()
            .filter(|l| l.starts_with("hold-"))
            .map(|l| l.len() + 1)
            .sum()
    };

    // Five holds beside many broken, owner, and intent rows: all five shown with their effects.
    let five = [
        many("intent", 15, &long_text),
        many("owner", 9, &long_text),
        many("broken", 20, &long_text),
        (0..5)
            .map(|i| {
                front_row(
                    "hold",
                    &format!("hold-{i:02}"),
                    &format!("effect-{i:02} {}", "h".repeat(80)),
                    "2026-11-17T10:00:00Z",
                )
            })
            .collect(),
    ]
    .concat();
    let (_, lines) = front(&five, &root);
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    assert_eq!(count_prefix(&lines, "hold-"), 5, "{lines:#?}");
    for i in 0..5 {
        let line = lines
            .iter()
            .find(|l| l.starts_with(&format!("hold-{i:02} ")))
            .unwrap();
        assert!(line.contains(&format!("effect-{i:02}")), "{line}");
        assert!(line.len() + 1 >= 64, "{line}");
    }
    assert!(
        !lines.last().unwrap().contains("hold:"),
        "{}",
        lines.last().unwrap()
    );

    // Twenty holds beside many broken, owner, and intent rows: all twenty shown within 2,048 bytes.
    let twenty = [
        many("intent", 15, &long_text),
        many("owner", 9, &long_text),
        many("broken", 20, &long_text),
        many("hold", 20, &format!("eff {}", "h".repeat(80))),
    ]
    .concat();
    let (_, lines) = front(&twenty, &root);
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    assert_eq!(count_prefix(&lines, "hold-"), 20, "{lines:#?}");
    assert!(
        !lines.last().unwrap().contains("hold:"),
        "{}",
        lines.last().unwrap()
    );

    // When `sql_front_door` emits a `more` row for `hold` (e.g. 25 active holds > limit 20), all
    // active holds are read directly from the store, including holds without a subject.
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit" && t != "hold");
    let hold_effect = |i: usize| {
        if i.is_multiple_of(5) {
            format!("subjectless-{i:02} {}", "h".repeat(80))
        } else {
            format!("scoped-{i:02} {}", "h".repeat(80))
        }
    };
    for i in 0..25 {
        let more = if i % 5 == 0 {
            json!({"effect": hold_effect(i)})
        } else {
            json!({"subject": oid("intent", "beta-index"), "effect": hold_effect(i)})
        };
        hold(
            &mut f,
            &format!("hold-{i:02}"),
            "active",
            "2026-11-17T10:00:00Z",
            more,
        );
    }
    let mut capped = [
        many("intent", 15, &long_text),
        many("owner", 9, &long_text),
        many("broken", 20, &long_text),
        (0..20)
            .map(|i| {
                front_row(
                    "hold",
                    &format!("hold-{i:02}"),
                    &hold_effect(i),
                    "2026-11-17T10:00:00Z",
                )
            })
            .collect(),
    ]
    .concat();
    capped.push(front_row("more", "hold", "5 not shown", ""));
    f.fns.insert("sql_front_door".into(), json!(capped));
    f.cwd = Some(root.clone());
    let lines = brief_of(&mut f, &Call::Open(None));
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    assert_eq!(count_prefix(&lines, "hold-"), 25, "{lines:#?}");
    assert!(
        !lines.last().unwrap().contains("hold:"),
        "{}",
        lines.last().unwrap()
    );
    for i in (0..25).step_by(5) {
        let line = lines
            .iter()
            .find(|l| l.starts_with(&format!("hold-{i:02} ")))
            .unwrap();
        assert!(line.contains(&format!("subjectless-{i:02}")), "{line}");
    }

    // Holds alone exceeding 2,048 bytes: every hold stays shown (cut to at least 64 bytes), and
    // everything else still obeys 2,048 bytes.
    let thirty_five = [
        many("intent", 10, &long_text),
        many("owner", 10, &long_text),
        many("broken", 10, &long_text),
        many("hold", 35, &long_text),
    ]
    .concat();
    let (_, lines) = front(&thirty_five, &root);
    assert_eq!(count_prefix(&lines, "hold-"), 35, "{lines:#?}");
    assert!(bytes_of(&lines) > 2048, "{}", bytes_of(&lines));
    assert!(
        bytes_of(&lines) - hold_bytes(&lines) <= 2048,
        "{}",
        bytes_of(&lines) - hold_bytes(&lines)
    );
    assert!(
        !lines.last().unwrap().contains("hold:"),
        "{}",
        lines.last().unwrap()
    );
    for i in 0..35 {
        let line = lines
            .iter()
            .find(|l| l.starts_with(&format!("hold-{i:02} ")))
            .unwrap();
        assert!(line.len() + 1 >= 64, "{line}");
    }

    // Without a hold (`sql_front_door`), the answer is byte for byte what it was.
    let no_holds = [
        front_row(
            "intent",
            "beta-index",
            "install the reader (criteria: 1 open, 2 passed)",
            "2026-11-17T10:00:00Z",
        ),
        front_row(
            "owner",
            "q-old",
            "question: Which way?",
            "2026-11-10T09:00:00Z",
        ),
        front_row(
            "broken",
            "act-rq-1",
            "pull request 9 of o/r did not land: failed",
            "2026-11-17T11:15:00Z",
        ),
    ];
    let (_, lines) = front(&no_holds, &root);
    assert_eq!(
        lines,
        [
            "next steps of the open intents:",
            "beta-index 2h: install the reader (criteria: 1 open, 2 passed)",
            "waits for the owner:",
            "q-old 7d: question: Which way?",
            "broken:",
            "- 45m: pull request 9 of o/r did not land: failed",
            "active holds: none",
            "installed: the last delivery ended current at 2026-11-17T11:30:00Z, main 0123abc",
            "left out: nothing. Everything: ap status --all; one: ap status <key>",
        ]
    );

    // Fallback path (no `sql_front_door`): 5 holds and 20 holds (with subjectless holds) are all
    // shown beside many intents, questions, and findings; without a hold, `active holds: none`.
    for hold_count in [5usize, 20usize] {
        let mut fb = F::empty();
        fb.cwd = Some(root.clone());
        fb.files.insert(
            CONFIG.into(),
            json!({"state": "/var/lib/agent-platform/deliver"}).to_string(),
        );
        fb.files.insert(
            LAST.into(),
            json!({"at": "2026-11-17T11:30:00Z", "end": "current", "tip": "0123abc", "target": "/usr/local/bin/ap", "code": null}).to_string(),
        );
        for i in 0..15 {
            intent(
                &mut fb,
                &format!("intent-{i:02}"),
                "confirmed",
                json!({"notes": format!("NEXT: {long_text}")}),
            );
        }
        for i in 0..9 {
            fb.put(
                "question",
                &format!("owner-{i:02}"),
                json!({"state": "open", "to": "user", "class": "decision", "asked_at": "2026-11-17T10:00:00Z", "text": long_text}),
            );
        }
        for i in 0..20 {
            finding(
                &mut fb,
                &format!("broken-{i:02}"),
                "act",
                "open",
                "2026-11-17T10:00:00Z",
                json!({"summary": long_text}),
            );
        }
        for i in 0..hold_count {
            let more = if i % 2 == 0 {
                json!({"effect": format!("nosubj-{i:02} {}", "h".repeat(80))})
            } else {
                json!({"subject": oid("intent", "intent-00"), "effect": format!("eff-{i:02} {}", "h".repeat(80))})
            };
            hold(
                &mut fb,
                &format!("hold-{i:02}"),
                "active",
                "2026-11-17T10:00:00Z",
                more,
            );
        }
        let fb_lines = brief_of(&mut fb, &Call::Open(None));
        assert!(bytes_of(&fb_lines) <= 2048, "{}", bytes_of(&fb_lines));
        assert_eq!(
            count_prefix(&fb_lines, "hold-"),
            hold_count,
            "{fb_lines:#?}"
        );
        assert!(
            !fb_lines.last().unwrap().contains("hold:"),
            "{}",
            fb_lines.last().unwrap()
        );
        for i in 0..hold_count {
            let line = fb_lines
                .iter()
                .find(|l| l.starts_with(&format!("hold-{i:02} ")))
                .unwrap();
            let want = if i % 2 == 0 {
                format!("nosubj-{i:02}")
            } else {
                format!("eff-{i:02}")
            };
            assert!(line.contains(&want), "{line}");
        }
    }

    let mut fb_none = F::empty();
    fb_none.cwd = Some(root);
    fb_none.files.insert(
        CONFIG.into(),
        json!({"state": "/var/lib/agent-platform/deliver"}).to_string(),
    );
    fb_none.files.insert(
        LAST.into(),
        json!({"at": "2026-11-17T11:30:00Z", "end": "current", "tip": "0123abc", "target": "/usr/local/bin/ap", "code": null}).to_string(),
    );
    let fb_lines = brief_of(&mut fb_none, &Call::Open(None));
    assert_eq!(
        fb_lines,
        [
            "next steps of the open intents: none",
            "waits for the owner: none",
            "broken: none",
            "active holds: none",
            "installed: the last delivery ended current at 2026-11-17T11:30:00Z, main 0123abc",
            "left out: not read: merges and installs (no sql_front_door). Everything: ap status --all; one: ap status <key>",
        ]
    );
}

// spec: specs/ap/status.md#R65
#[test]
fn r65_a_store_without_the_function_is_read_by_a_search_for_each_section() {
    let mut f = fixture();
    let mut put = |k: &str, more: Value| {
        let mut o = f_object(&f, "intent", k);
        o.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        f.put("intent", k, o);
    };
    put(
        "alpha-report",
        json!({"directory": "/w/one/", "amended_at": "2026-11-17T09:00:00Z", "notes": "Wave 2.\nNEXT: write the page\nmore"}),
    );
    put(
        "beta-index",
        json!({"directory": "/w/two", "amended_at": "2026-11-17T10:00:00Z", "notes": "PARKED until the user's word."}),
    );
    unit(
        &mut f,
        "u-owed",
        "merged",
        json!({"intent": oid("intent", "beta-index"), "use": "run the command"}),
    );
    for (k, state, to, at) in [
        ("q-new", "open", "user", "2026-11-17T09:00:00Z"),
        ("q-old", "open", "user", "2026-11-10T09:00:00Z"),
        ("q-lead", "open", "design_lead", "2026-11-01T09:00:00Z"),
        ("q-done", "answered", "user", "2026-11-01T09:00:00Z"),
    ] {
        f.put("question", k, json!({"state": state, "to": to, "class": "decision", "asked_at": at, "text": "Which\nway?"}));
    }
    // An intent of the directory, or of one above it, comes first; then the newest. Stopped units
    // appear under `broken`, and drafts, accepted units, owed uses, unrouted requests, hidden
    // findings and unread merges/installs are counted in the `left out:` line.
    f.cwd = Some("/w/one/wt".into());
    let lines = brief_of(&mut f, &Call::Open(None));
    assert_eq!(
        lines[..15],
        [
            "next steps of the open intents:",
            "alpha-report 3h: write the page",
            "beta-index 2h: PARKED until the user's word.",
            "waits for the owner:",
            "q-old 7d: question: Which way?",
            "q-new 3h: question: Which way?",
            "broken:",
            "u-stop 3h: unit stopped: ci_failed",
            "f-urgent 3h: Summary of f-urgent.",
            "f-act-new 1h: Summary of f-act-new.",
            "f-act-old 4h: Summary of f-act-old.",
            "active holds:",
            "h-other 7h: effect of h-other",
            "h-intent 6h: effect of h-intent",
            "h-user 5h: effect of h-user",
        ],
        "{lines:#?}"
    );
    let last = lines.last().unwrap();
    for expected in [
        "draft: 1 not shown",
        "unit: 1 accepted, 1 owed use",
        "request: 3 unrouted",
        "finding: 3 not shown",
        "not read: merges and installs (no sql_front_door)",
    ] {
        assert!(last.contains(expected), "missing `{expected}` in `{last}`");
    }
    f.cwd = Some("/w".into());
    let lines = brief_of(&mut f, &Call::Open(None));
    assert!(lines[1].starts_with("beta-index "), "{}", lines[1]);
    // On an empty store without `sql_front_door`, `left out:` never falsely claims `nothing`.
    let mut empty = F::empty();
    empty.cwd = Some("/w".into());
    let elines = brief_of(&mut empty, &Call::Open(None));
    let elast = elines.last().unwrap();
    assert!(!elast.contains("left out: nothing"), "{elast}");
    assert!(
        elast.contains("not read: merges and installs (no sql_front_door)"),
        "{elast}"
    );
    // Any text cut at 200 bytes on the fallback path ends with `...`, even when spare bytes exist.
    let long = "a".repeat(260);
    let utf8_long = "\u{3042}".repeat(70);
    intent(
        &mut empty,
        "i-long",
        "confirmed",
        json!({"notes": format!("NEXT: {long}")}),
    );
    empty.put(
        "question",
        "q-long",
        json!({"state": "open", "to": "user", "class": "decision", "asked_at": "2026-11-17T10:00:00Z", "text": long}),
    );
    hold(
        &mut empty,
        "h-long",
        "active",
        "2026-11-17T10:00:00Z",
        json!({"effect": utf8_long}),
    );
    let llines = brief_of(&mut empty, &Call::Open(None));
    for prefix in ["i-long ", "q-long ", "h-long "] {
        let line = llines
            .iter()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("missing {prefix} in {llines:#?}"));
        let text = line.split_once(": ").unwrap().1;
        assert!(text.ends_with("..."), "cut text must end with ...: {line}");
        assert!(text.len() <= 200, "cut text over 200 bytes: {}", text.len());
    }
    // Any other refusal of the function is the verb's.
    f.fn_refusals
        .insert("sql_front_door".into(), json!({"code": "not_granted"}));
    let e = refusal(&mut f, &Call::Open(None));
    assert_eq!(ap::store::code(&e), "not_granted");
    assert_eq!(f.calls.len(), 1);
}

// spec: specs/ap/status.md#R66
#[test]
fn r66_a_store_that_does_not_answer_says_what_may_still_be_done() {
    // What the engine prints and how it ends when its store cannot be reached; the real one, with a socket that
    // does not exist, is asked by `the_real_engine_without_its_store_is_said_to_be_down` of tests/measure.rs.
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ap-status-down-{}-{n}", std::process::id()));
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let ont = dir.join("bin/ont");
    std::fs::write(
        &ont,
        "#!/bin/sh\necho store_failure@/a/function.rs:250 >&2\nexit 1\n",
    )
    .unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&ont, mode).unwrap();
    let ap = |args: &[&str], input: &str| {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(args)
            .arg("--store")
            .arg(&dir)
            .env("PATH", dir.join("bin"))
            .env_remove("AP_STORE_URL")
            .env("AP_POLICY_FILE", dir.join("no-policy.json"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), input.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let mut seen = vec![];
    for (args, input) in [
        (&["status"][..], ""),
        (&["status", "--brief"], ""),
        (&["status", "--brief", "k"], ""),
        (&["status", "--all"], ""),
        (&["status", "k"], ""),
        (&["status", "--sql-brief"], ""),
        (&["status", "--indicators"], ""),
        (&["request"], "{\"op\":\"list\"}"),
    ] {
        let out = ap(args, input);
        let said = String::from_utf8(out.stderr).unwrap();
        seen.push((args, out.status.code(), out.stdout.len(), said));
    }
    std::fs::remove_dir_all(&dir).unwrap();
    for (args, code, printed, said) in seen {
        assert_eq!(
            (code, printed, said.lines().count()),
            (Some(2), 0, 1),
            "{args:?} {said}"
        );
        let e: Value = serde_json::from_str(&said).unwrap();
        assert_eq!(
            e["error"]["code"], "store_answer_unreadable",
            "{args:?} {said}"
        );
        assert_eq!(
            e["error"]["detail"],
            ap::host::STORE_DOWN,
            "{args:?} {said}"
        );
    }
    for word in [
        "holds are unknown",
        "Git only",
        "task directory",
        "do not merge, deliver or delete",
    ] {
        assert!(ap::host::STORE_DOWN.contains(word), "{word}");
    }
}

// spec: specs/ap/status.md#R4
// spec: specs/ap/status.md#R17
#[test]
fn r4_r17_parked_findings_lists_non_private_and_counts_private_apart() {
    let mut f = fixture();
    intent(&mut f, "old-retired", "retired", json!({}));
    intent(&mut f, "schedule-work", "retired", json!({}));
    intent(&mut f, "reduce-cost", "met", json!({}));
    intent(&mut f, "academy-ops-v4", "retired", json!({}));
    intent(&mut f, "edu-lessons-flow", "retired", json!({}));
    intent(&mut f, "phone-alerts", "met", json!({}));
    // Non-private parked findings across retired and met intents (including `schedule`/`reduce`).
    finding(
        &mut f,
        "fp-urgent",
        "urgent",
        "planned",
        "2026-11-17T11:00:00Z",
        json!({"intent": oid("intent", "old-retired")}),
    );
    finding(
        &mut f,
        "fp-act-sched",
        "act",
        "planned",
        "2026-11-17T10:00:00Z",
        json!({"intent": oid("intent", "schedule-work")}),
    );
    finding(
        &mut f,
        "fp-info-red",
        "info",
        "planned",
        "2026-11-17T09:00:00Z",
        json!({"intent": oid("intent", "reduce-cost")}),
    );
    // Open finding on a retired intent is not planned and must not be counted as parked.
    finding(
        &mut f,
        "fp-open-retired",
        "act",
        "open",
        "2026-11-17T11:30:00Z",
        json!({"intent": oid("intent", "old-retired")}),
    );
    // Lessons, academy and phone parked findings are counted apart and never listed.
    finding(
        &mut f,
        "fp-academy",
        "act",
        "planned",
        "2026-11-17T11:10:00Z",
        json!({"intent": oid("intent", "academy-ops-v4")}),
    );
    finding(
        &mut f,
        "fp-edu",
        "urgent",
        "planned",
        "2026-11-17T11:20:00Z",
        json!({"intent": oid("intent", "edu-lessons-flow")}),
    );
    finding(
        &mut f,
        "fp-phone",
        "info",
        "planned",
        "2026-11-17T11:05:00Z",
        json!({"intent": oid("intent", "phone-alerts")}),
    );
    let v = run(&mut f, &Call::Overview);
    let p = &v["parked_findings"];
    assert_eq!(p["count"], 6);
    assert_eq!(p["act_or_urgent"], 4);
    assert_eq!(p["excluded"], 3);
    assert_eq!(
        strs(&column(&p["items"], "finding")),
        ["fp-urgent", "fp-act-sched", "fp-info-red"]
    );
    let text = text_of(&Call::Overview, &v);
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|l| *l == "PARKED FINDINGS").unwrap();
    let end = lines.iter().position(|l| *l == "HOLDS").unwrap();
    assert_eq!(
        &lines[start + 1..end],
        [
            "urgent drift fp-urgent (old-retired retired): Summary of fp-urgent.",
            "act drift fp-act-sched (schedule-work retired): Summary of fp-act-sched.",
            "info drift fp-info-red (reduce-cost met): Summary of fp-info-red.",
            "3 lessons/academy/phone counted apart",
        ]
    );
    for hidden in ["fp-academy", "fp-edu", "fp-phone"] {
        assert!(
            !text[text.find("PARKED FINDINGS").unwrap()..text.find("HOLDS").unwrap()]
                .contains(hidden)
        );
    }
    // Over 9 non-private parked findings: capped at 9 with `(+N more)`, staying within 92 lines.
    for i in 0..12 {
        finding(
            &mut f,
            &format!("fp-extra-{i:02}"),
            "act",
            "planned",
            "2026-11-17T08:00:00Z",
            json!({"intent": oid("intent", "old-retired")}),
        );
    }
    let v = run(&mut f, &Call::Overview);
    let text = text_of(&Call::Overview, &v);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.len() <= 92, "{} lines", lines.len());
    let start = lines.iter().position(|l| *l == "PARKED FINDINGS").unwrap();
    let end = lines.iter().position(|l| *l == "HOLDS").unwrap();
    let body = &lines[start + 1..end];
    assert_eq!(body.len(), 11, "{body:?}");
    assert_eq!(body[9], "(+6 more)");
    assert_eq!(body[10], "3 lessons/academy/phone counted apart");
}

// spec: specs/ap/status.md#R68
#[test]
fn r68_open_criteria_of_ended_intents_are_not_counted_over_all_intents() {
    let mut f = fixture();
    let before = run(&mut f, &Call::Overview)["intents"].clone();
    intent(&mut f, "old-retired", "retired", json!({}));
    criterion(&mut f, "c-orphan-1", "old-retired", "open");
    criterion(&mut f, "c-orphan-2", "old-retired", "open");
    criterion(&mut f, "c-orphan-3", "gamma-done", "open");
    let v = run(&mut f, &Call::Overview);
    assert_eq!(v["intents"], before);
    let open = v["intents"].as_array().unwrap().iter();
    let open: u64 = open.map(|i| i["criteria"]["open"].as_u64().unwrap()).sum();
    assert_eq!(open, 1);
    // Asked by its key, the ended intent still shows what the store holds.
    let one = run(&mut f, &Call::Key("old-retired".into()));
    assert_eq!(one["criteria"].as_array().unwrap().len(), 2);
}

// spec: specs/ap/status.md#R69
#[test]
fn r69_brief_names_what_left_the_form_of_the_task_directory() {
    let mut f = fixture();
    let work = std::env::temp_dir().join(format!("ap-brief-form-{}", std::process::id()));
    let one = work.join("one");
    std::fs::create_dir_all(one.join("words")).unwrap();
    std::fs::write(one.join("START.md"), "purpose\n").unwrap();
    f.fns.insert("sql_front_door".into(), json!([]));
    f.cwd = Some(one.join("wt/x").to_str().unwrap().into());
    f.work = Some(work.clone());
    let lines = brief_of(&mut f, &Call::Open(None));
    let at = lines
        .iter()
        .position(|l| l.starts_with("form of this directory: outside it words; "))
        .unwrap_or_else(|| panic!("{lines:#?}"));
    let installed = lines.iter().position(|l| l.starts_with("installed: "));
    assert!(installed.is_some_and(|i| i > at), "{lines:#?}");
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    std::fs::remove_dir(one.join("words")).unwrap();
    let lines = brief_of(&mut f, &Call::Open(None));
    assert!(
        !lines.iter().any(|l| l.starts_with("form of")),
        "{lines:#?}"
    );
    std::fs::remove_dir_all(&work).unwrap();
}

// spec: specs/ap/status.md#R67
// spec: specs/ap/status.md#R64
#[test]
fn r67_brief_names_parked_findings_and_stays_under_two_kilobytes() {
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit");
    intent(&mut f, "old-retired", "retired", json!({}));
    finding(
        &mut f,
        "fp-1",
        "urgent",
        "planned",
        "2026-11-17T10:00:00Z",
        json!({"intent": oid("intent", "old-retired")}),
    );
    finding(
        &mut f,
        "fp-2",
        "act",
        "planned",
        "2026-11-17T09:00:00Z",
        json!({"intent": oid("intent", "gamma-done")}),
    );
    finding(
        &mut f,
        "fp-3",
        "info",
        "planned",
        "2026-11-17T08:00:00Z",
        json!({"intent": oid("intent", "old-retired")}),
    );
    // An open finding on a closed intent and a planned finding on an open intent are not parked.
    finding(
        &mut f,
        "fp-open",
        "urgent",
        "open",
        "2026-11-17T11:00:00Z",
        json!({"intent": oid("intent", "old-retired")}),
    );
    f.fns.insert("sql_front_door".into(), json!([]));
    f.cwd = Some("/w/one".into());
    let lines = brief_of(&mut f, &Call::Open(None));
    let expected = "parked: 3 planned findings on closed intents (2 act or urgent)";
    let pos = lines
        .iter()
        .position(|l| l == expected)
        .unwrap_or_else(|| panic!("missing parked line in {lines:#?}"));
    assert!(lines[pos + 1].starts_with("installed: "), "{lines:#?}");
    assert!(bytes_of(&lines) <= 2048, "{}", bytes_of(&lines));
    // Also appears on the fallback path without `sql_front_door`.
    f.fns.remove("sql_front_door");
    let fallback = brief_of(&mut f, &Call::Open(None));
    assert!(fallback.iter().any(|l| l == expected), "{fallback:#?}");
    assert!(bytes_of(&fallback) <= 2048, "{}", bytes_of(&fallback));
    // Under heavy load, the parked line is never cut or dropped and total stays <= 2048 bytes.
    let step = "x".repeat(120);
    let step = step.as_str();
    let heavy: Vec<Value> = ["intent", "owner", "broken", "hold"]
        .into_iter()
        .flat_map(|s| {
            (0..20).map(move |i| front_row(s, &format!("{s}-{i:02}"), step, "2026-11-17T10:00:00Z"))
        })
        .collect();
    f.fns.insert("sql_front_door".into(), json!(heavy));
    let packed = brief_of(&mut f, &Call::Open(None));
    assert!(bytes_of(&packed) <= 2048, "{}", bytes_of(&packed));
    assert!(packed.iter().any(|l| l == expected), "{packed:#?}");
}

// spec: specs/ap/status.md#R67
#[test]
fn r67_broken_pr_already_landed_or_ancestor_of_main_is_omitted() {
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit");
    f.cwd = Some("/w/one".into());
    f.policy = Some("/etc/agent-platform/policy.json".into());
    f.files.insert(
        "/etc/agent-platform/policy.json".into(),
        json!({
            "repositories": {
                "o/r": {"clone": "/repos/r"}
            }
        })
        .to_string(),
    );
    // PR 958: merge recorded as conflict, but its head is an ancestor of main in the local clone.
    f.put(
        "merge",
        "m-958",
        json!({
            "repository": "o/r",
            "pull_request": 958,
            "head": "075a29e255f3cff3d422d07425df797e1b162b14",
            "outcome": "conflict",
            "status": "closed",
        }),
    );
    f.git_ancestors.insert((
        "/repos/r".into(),
        "075a29e255f3cff3d422d07425df797e1b162b14".into(),
    ));
    // PR 959: squash-merged (head is not an ancestor, but main's log records the PR merge).
    f.put(
        "merge",
        "m-959",
        json!({
            "repository": "o/r",
            "pull_request": 959,
            "head": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "outcome": "failed",
            "status": "closed",
        }),
    );
    f.git_merged_prs.insert(("/repos/r".into(), 959));
    // PR 960: another merge object for the same repo/PR landed, even without a mapped clone.
    f.put(
        "merge",
        "m-960-old",
        json!({
            "repository": "o/other",
            "pull_request": 960,
            "head": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "outcome": "conflict",
            "status": "closed",
        }),
    );
    f.put(
        "merge",
        "m-960-landed",
        json!({
            "repository": "o/other",
            "pull_request": 960,
            "head": "cccccccccccccccccccccccccccccccccccccccc",
            "outcome": "landed",
            "status": "closed",
        }),
    );
    // PR 961: its unit is already in state `merged`.
    unit(&mut f, "u-961", "merged", json!({}));
    f.put(
        "merge",
        "m-961",
        json!({
            "repository": "o/other",
            "pull_request": 961,
            "head": "dddddddddddddddddddddddddddddddddddddddd",
            "unit": oid("unit", "u-961"),
            "outcome": "failed",
            "status": "closed",
        }),
    );
    // PR 962: genuinely broken (not landed, not merged, head not in main).
    f.put(
        "merge",
        "m-962",
        json!({
            "repository": "o/r",
            "pull_request": 962,
            "head": "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "outcome": "conflict",
            "status": "closed",
        }),
    );
    f.fns.insert(
        "sql_front_door".into(),
        json!([
            front_row(
                "broken",
                "m-958",
                "pull request 958 of o/r did not land: conflict",
                "2026-11-17T05:32:36Z"
            ),
            front_row(
                "broken",
                "m-959",
                "pull request 959 of o/r did not land: failed",
                "2026-11-17T06:00:00Z"
            ),
            front_row(
                "broken",
                "m-960-old",
                "pull request 960 of o/other did not land: conflict",
                "2026-11-17T06:10:00Z"
            ),
            front_row(
                "broken",
                "m-961",
                "pull request 961 of o/other did not land: failed",
                "2026-11-17T06:20:00Z"
            ),
            front_row(
                "broken",
                "m-962",
                "pull request 962 of o/r did not land: conflict",
                "2026-11-17T06:30:00Z"
            ),
        ]),
    );
    let lines = brief_of(&mut f, &Call::Open(None));
    let joined = lines.join("\n");
    for gone in ["958", "959", "960", "961"] {
        assert!(
            !joined.contains(gone),
            "PR {gone} should be omitted:\n{joined}"
        );
    }
    assert!(
        joined.contains("pull request 962 of o/r did not land: conflict"),
        "genuinely broken PR 962 must remain:\n{joined}"
    );
}

fn principle(f: &mut F, key: &str, order_key: &str, status: &str, statement: &str) {
    f.put(
        "principle",
        key,
        json!({
            "order_key": order_key,
            "status": status,
            "statement": statement,
            "requests": [],
            "recorded_at": "2026-11-17T10:00:00Z",
            "amended_at": "2026-11-17T10:00:00Z",
        }),
    );
}

// spec: specs/ap/status.md#R63
// spec: specs/ap/status.md#R64
#[test]
fn r63_r64_first_rules_appear_first_in_order_and_whole() {
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit");
    let long_first = format!("Start at the corpus.\n{}", "word ".repeat(60).trim_end());
    principle(&mut f, "p-second", "00.02", "current", "Propose unasked.");
    principle(&mut f, "p-first", "00.01", "current", &long_first);
    principle(&mut f, "p-retired", "00.03", "retired", "Old rule.");
    principle(&mut f, "p-later", "01.01", "current", "Later pillar rule.");
    principle(&mut f, "p-pillar", "00", "current", "Top pillar.");
    f.fns.insert(
        "sql_front_door".into(),
        json!([front_row(
            "intent",
            "beta-index",
            "install the reader",
            "2026-11-17T10:00:00Z"
        )]),
    );
    f.cwd = Some("/w/one".into());

    let lines = brief_of(&mut f, &Call::Open(None));
    let expected_first = format!("00.01 p-first: {}", long_first.replace('\n', " "));
    assert_eq!(lines[0], "first rules:");
    assert_eq!(lines[1], expected_first);
    assert_eq!(lines[2], "00.02 p-second: Propose unasked.");
    assert_eq!(lines[3], "next steps of the open intents:");
    let joined = lines.join("\n");
    for absent in ["p-retired", "p-later", "p-pillar"] {
        assert!(
            !joined.contains(absent),
            "unexpected {absent} in:\n{joined}"
        );
    }
    // Also appears first on the fallback path without `sql_front_door` (R65).
    f.fns.remove("sql_front_door");
    let fallback = brief_of(&mut f, &Call::Open(None));
    assert_eq!(fallback[0], "first rules:");
    assert_eq!(fallback[1], expected_first);
    assert_eq!(fallback[2], "00.02 p-second: Propose unasked.");
    assert_eq!(fallback[3], "next steps of the open intents:");
}

// spec: specs/ap/status.md#R64
#[test]
fn r64_oversize_first_rules_stay_under_three_kilobytes_and_name_missing_keys() {
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit");
    let body = "r".repeat(900);
    for i in 1..=6 {
        principle(
            &mut f,
            &format!("p-rule-{i:02}"),
            &format!("00.{i:02}"),
            "current",
            &body,
        );
    }
    let step = "x".repeat(120);
    let step = step.as_str();
    let heavy: Vec<Value> = ["intent", "owner", "broken", "hold"]
        .into_iter()
        .flat_map(|s| {
            (0..20).map(move |i| front_row(s, &format!("{s}-{i:02}"), step, "2026-11-17T10:00:00Z"))
        })
        .collect();
    f.fns.insert("sql_front_door".into(), json!(heavy));
    f.cwd = Some("/w/one".into());

    let lines = brief_of(&mut f, &Call::Open(None));
    let split = lines
        .iter()
        .position(|l| l.starts_with("next steps of the open intents:"))
        .unwrap();
    let (rules_part, rest_part) = lines.split_at(split);
    assert!(
        bytes_of(rules_part) <= 3072,
        "rules exceeded 3072: {}",
        bytes_of(rules_part)
    );
    assert!(
        bytes_of(rest_part) <= 2048,
        "rest exceeded 2048: {}",
        bytes_of(rest_part)
    );
    assert_eq!(rules_part[0], "first rules:");
    let shown_rules = &rules_part[1..rules_part.len() - 1];
    assert_eq!(shown_rules.len(), 3, "{rules_part:#?}");
    for (idx, line) in shown_rules.iter().enumerate() {
        let n = idx + 1;
        assert_eq!(line, &format!("00.{n:02} p-rule-{n:02}: {body}"));
    }
    assert_eq!(
        rules_part.last().unwrap(),
        "rules not shown: p-rule-04, p-rule-05, p-rule-06"
    );

    // Even an extreme set whose key names alone exceed 3,072 bytes stays within 3,072 bytes.
    let mut extreme = F::empty();
    extreme.fns.insert("sql_front_door".into(), json!([]));
    extreme.cwd = Some("/w/one".into());
    for i in 1..=120 {
        principle(
            &mut extreme,
            &format!("p-very-long-principle-key-name-number-{i:03}"),
            &format!("00.{i:03}"),
            "current",
            &body,
        );
    }
    let elines = brief_of(&mut extreme, &Call::Open(None));
    let esplit = elines
        .iter()
        .position(|l| l.starts_with("next steps of the open intents:"))
        .unwrap();
    let erules = &elines[..esplit];
    assert!(
        bytes_of(erules) <= 3072,
        "extreme rules exceeded 3072: {}",
        bytes_of(erules)
    );
    let last = erules.last().unwrap();
    assert!(last.starts_with("rules not shown: "), "{last}");
    assert!(last.ends_with("more)"), "{last}");
}

// spec: specs/ap/status.md#R3
#[test]
fn r14_intent_shown_read_list_matches_old_way_in_one_call() {
    let setup = || {
        let mut f = fixture();
        f.put(
            "request",
            "q-routed",
            json!({"topic": "walk/one", "kind": "order", "said_at": "2026-11-17T08:30:00Z", "status": "current",
                "route": "intent", "intent": oid("intent", "alpha-report"), "words_verified": true}),
        );
        f.put(
            "request",
            "q-sub",
            json!({"topic": "walk/two", "kind": "order", "said_at": "2026-11-17T08:31:00Z", "status": "current",
                "route": "subject", "subject": oid("intent", "alpha-report"), "words_verified": true}),
        );
        f.put(
            "request",
            "q-aside",
            json!({"topic": "walk/three", "kind": "order", "said_at": "2026-11-17T08:32:00Z", "status": "set_aside",
                "route": "intent", "intent": oid("intent", "alpha-report"), "words_verified": true}),
        );
        f.put(
            "request",
            "q-miss",
            json!({"topic": "walk/four", "kind": "order", "said_at": "2026-11-17T08:33:00Z", "status": "set_aside",
                "route": "intent", "intent": {"kind": "missing"}, "words_verified": true}),
        );
        f
    };
    let mut old_f = setup();
    old_f.read_override = Some((
        false,
        serde_json::to_vec(&json!({"status": "refused", "code": "invalid_argument"})).unwrap(),
    ));
    let old_v = run(&mut old_f, &key("alpha-report"));
    let mut new_f = setup();
    let new_v = run(&mut new_f, &key("alpha-report"));
    assert_eq!(
        serde_json::to_vec(&new_v).unwrap(),
        serde_json::to_vec(&old_v).unwrap()
    );
    assert_eq!(new_f.names().iter().filter(|n| **n == "read").count(), 1);
    assert_eq!(
        new_f
            .calls
            .iter()
            .filter(|c| c.0[0] == "search"
                && matches!(c.1["object_type"].as_str(), Some("criterion" | "request")))
            .count(),
        0
    );
    let read_call = new_f.calls.iter().find(|c| c.0[0] == "read").unwrap();
    assert_eq!(read_call.1["reads"].as_array().unwrap().len(), 3);
    assert_eq!(
        strs(&column(&new_v["requests"], "request")),
        ["q-routed", "q-sub"]
    );
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_builder_outcomes_line_filters_handles_refusals_and_stays_whole() {
    // Normal line: >= 5 first looks, at most 4 rows, after sections and before `installed:`.
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit");
    f.cwd = Some("/w/one".into());
    f.fns.insert("sql_front_door".into(), json!([]));
    f.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "opus", "effort": "high", "first_looks": 87, "accepted": 77, "repair": 10, "landed": 70},
            {"model": "sonnet", "effort": "high", "first_looks": 71, "accepted": 55, "repair": 16, "landed": 50},
            {"model": "haiku", "effort": "low", "first_looks": 10, "accepted": 8, "repair": 2, "landed": 7},
            {"model": "gemini-helium", "effort": "", "first_looks": 6, "accepted": 5, "repair": 1, "landed": 5},
            {"model": "gpt-5", "effort": "high", "first_looks": 5, "accepted": 4, "repair": 1, "landed": 4},
            {"model": "tiny", "effort": "low", "first_looks": 4, "accepted": 3, "repair": 1, "landed": 2}
        ]),
    );
    let lines = brief_of(&mut f, &Call::Open(None));
    let want = "builders, first looks since 12-27 that name one, sent to repair (not corrected for size): opus high 10 of 87, sonnet high 16 of 71, haiku low 2 of 10, gemini-helium 1 of 6";
    let bi = lines
        .iter()
        .position(|l| l == want)
        .unwrap_or_else(|| panic!("missing builders line in {lines:#?}"));
    let ii = lines
        .iter()
        .position(|l| l.starts_with("installed:"))
        .unwrap();
    let hi = lines
        .iter()
        .position(|l| l.starts_with("active holds:"))
        .unwrap();
    assert!(hi < bi && bi < ii, "{lines:#?}");
    let call = f
        .calls
        .iter()
        .find(|c| c.0 == ["fn", "sql_builder_outcomes"])
        .unwrap();
    assert_eq!(
        call.1,
        json!({"parameters": {"since": "2026-12-27T01:23:00Z"}})
    );

    // Fewer than 5 first looks: no line.
    let mut small = fixture();
    small.objects.retain(|(t, _), _| t != "unit");
    small.cwd = Some("/w/one".into());
    small.fns.insert("sql_front_door".into(), json!([]));
    small.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "opus", "effort": "high", "first_looks": 4, "accepted": 3, "repair": 1, "landed": 2}
        ]),
    );
    let slines = brief_of(&mut small, &Call::Open(None));
    assert!(
        !slines.iter().any(|l| l.starts_with("builders,")),
        "{slines:#?}"
    );
    assert!(!slines.last().unwrap().contains("builders"), "{slines:#?}");

    // unknown_function: no line and no word about it.
    let mut missing = fixture();
    missing.objects.retain(|(t, _), _| t != "unit");
    missing.cwd = Some("/w/one".into());
    missing.fns.insert("sql_front_door".into(), json!([]));
    let mlines = brief_of(&mut missing, &Call::Open(None));
    assert!(
        !mlines.iter().any(|l| l.starts_with("builders,")),
        "{mlines:#?}"
    );
    assert!(!mlines.last().unwrap().contains("builders"), "{mlines:#?}");

    // Any other refusal: no line, no failure, and one entry in `left out`.
    let mut refu = fixture();
    refu.objects.retain(|(t, _), _| t != "unit");
    refu.cwd = Some("/w/one".into());
    refu.fns.insert("sql_front_door".into(), json!([]));
    refu.fn_refusals.insert(
        "sql_builder_outcomes".into(),
        json!({"code": "not_granted"}),
    );
    let rlines = brief_of(&mut refu, &Call::Open(None));
    assert!(
        !rlines.iter().any(|l| l.starts_with("builders,")),
        "{rlines:#?}"
    );
    assert!(
        rlines.last().unwrap().contains("builders: not_granted"),
        "{rlines:#?}"
    );

    // Under the 2,048-byte limit, the builders line is a fixed line: kept whole while section rows are left out.
    let mut tight = fixture();
    tight.objects.retain(|(t, _), _| t != "unit");
    tight.cwd = Some("/w/one".into());
    let mut heavy = Vec::new();
    for i in 0..12 {
        heavy.push(front_row(
            "intent",
            &format!("intent-{i}"),
            &"x".repeat(90),
            "2026-11-17T10:00:00Z",
        ));
    }
    for i in 0..12 {
        heavy.push(front_row(
            "owner",
            &format!("owner-{i}"),
            &"y".repeat(120),
            "2026-11-17T10:00:00Z",
        ));
    }
    tight.fns.insert("sql_front_door".into(), json!(heavy));
    tight.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "opus", "effort": "high", "first_looks": 87, "accepted": 77, "repair": 10, "landed": 70}
        ]),
    );
    let t_with = brief_of(&mut tight, &Call::Open(None));
    let tight_want = "builders, first looks since 12-27 that name one, sent to repair (not corrected for size): opus high 10 of 87";
    assert!(bytes_of(&t_with) <= 2048, "{}", bytes_of(&t_with));
    assert!(
        t_with.iter().any(|l| l == tight_want),
        "builders line must stay whole under pressure: {t_with:#?}"
    );
    let ti = t_with.iter().position(|l| l == tight_want).unwrap();
    let tii = t_with
        .iter()
        .position(|l| l.starts_with("installed:"))
        .unwrap();
    assert!(ti < tii, "{t_with:#?}");

    // Bound to 232 bytes: when four builders do not fit, name fewer.
    let mut long_b = fixture();
    long_b.objects.retain(|(t, _), _| t != "unit");
    long_b.cwd = Some("/w/one".into());
    long_b.fns.insert("sql_front_door".into(), json!([]));
    long_b.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "model-alpha-with-a-very-long-name-01", "effort": "high", "first_looks": 80, "accepted": 70, "repair": 10, "landed": 60},
            {"model": "model-beta-with-a-very-long-name-002", "effort": "high", "first_looks": 70, "accepted": 60, "repair": 10, "landed": 50},
            {"model": "model-gamma-with-a-very-long-name-03", "effort": "high", "first_looks": 60, "accepted": 50, "repair": 10, "landed": 40},
            {"model": "model-delta-with-a-very-long-name-04", "effort": "high", "first_looks": 50, "accepted": 40, "repair": 10, "landed": 30}
        ]),
    );
    let blines = brief_of(&mut long_b, &Call::Open(None));
    let bline = blines
        .iter()
        .find(|l| l.starts_with("builders,"))
        .unwrap_or_else(|| panic!("missing bounded builders line in {blines:#?}"));
    assert!(bline.len() <= 232, "len={}: {bline}", bline.len());
    assert!(
        bline.contains("model-alpha-with-a-very-long-name-01"),
        "{bline}"
    );
    assert!(
        bline.contains("model-beta-with-a-very-long-name-002"),
        "{bline}"
    );
    assert!(
        !bline.contains("model-gamma-with-a-very-long-name-03"),
        "{bline}"
    );
    assert!(
        !bline.contains("model-delta-with-a-very-long-name-04"),
        "{bline}"
    );

    // 60 rows (own intents, owner's lines, broken, two holds): builders line whole, every hold present,
    // total <= 2,048 bytes, and `left out:` counts the dropped rows.
    let mut real = fixture();
    real.objects.retain(|(t, _), _| t != "unit");
    real.cwd = Some("/w/one".into());
    real.work = Some("/w".into());
    let mut sixty = Vec::new();
    for i in 0..20 {
        sixty.push(front_row(
            "intent",
            &format!("intent-{i:02}"),
            &"i".repeat(120),
            "2026-11-17T10:00:00Z",
        ));
    }
    for i in 0..20 {
        sixty.push(front_row(
            "owner",
            &format!("owner-{i:02}"),
            &"o".repeat(120),
            "2026-11-17T10:00:00Z",
        ));
    }
    for i in 0..18 {
        sixty.push(front_row(
            "broken",
            &format!("broken-{i:02}"),
            &"b".repeat(120),
            "2026-11-17T10:00:00Z",
        ));
    }
    for i in 0..2 {
        sixty.push(front_row(
            "hold",
            &format!("hold-{i:02}"),
            &format!("hold effect {i}"),
            "2026-11-17T10:00:00Z",
        ));
    }
    assert_eq!(sixty.len(), 60);
    real.fns.insert("sql_front_door".into(), json!(sixty));
    real.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "opus", "effort": "high", "first_looks": 87, "accepted": 77, "repair": 10, "landed": 70},
            {"model": "sonnet", "effort": "high", "first_looks": 71, "accepted": 55, "repair": 16, "landed": 50},
            {"model": "haiku", "effort": "low", "first_looks": 10, "accepted": 8, "repair": 2, "landed": 7},
            {"model": "gemini-helium", "effort": "high", "first_looks": 6, "accepted": 5, "repair": 1, "landed": 5}
        ]),
    );
    let sixty_lines = brief_of(&mut real, &Call::Open(None));
    let sixty_want = "builders, first looks since 12-27 that name one, sent to repair (not corrected for size): opus high 10 of 87, sonnet high 16 of 71, haiku low 2 of 10, gemini-helium high 1 of 6";
    assert!(bytes_of(&sixty_lines) <= 2048, "{}", bytes_of(&sixty_lines));
    assert!(
        sixty_lines.iter().any(|l| l == sixty_want),
        "missing whole builders line: {sixty_lines:#?}"
    );
    for hk in ["hold-00", "hold-01"] {
        assert!(
            sixty_lines.iter().any(|l| l.starts_with(hk)),
            "missing hold {hk}: {sixty_lines:#?}"
        );
    }
    let last = sixty_lines.last().unwrap();
    assert!(last.starts_with("left out: "), "{last}");
    let kept_intent = sixty_lines
        .iter()
        .filter(|l| l.starts_with("intent-"))
        .count();
    let kept_owner = sixty_lines
        .iter()
        .filter(|l| l.starts_with("owner-"))
        .count();
    let kept_broken = sixty_lines
        .iter()
        .filter(|l| l.starts_with("broken-"))
        .count();
    let dropped_intent = 20 - kept_intent;
    let dropped_owner = 20 - kept_owner;
    let dropped_broken = 18 - kept_broken;
    assert!(
        dropped_intent + dropped_owner + dropped_broken > 0,
        "{sixty_lines:#?}"
    );
    for (name, dropped) in [
        ("intent", dropped_intent),
        ("owner", dropped_owner),
        ("broken", dropped_broken),
    ] {
        if dropped > 0 {
            let expected = format!("{name}: {dropped} not shown");
            assert!(
                last.contains(&expected),
                "expected `{expected}` in `{last}`"
            );
        }
    }
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_builder_outcomes_line_reports_too_long_when_no_row_fits() {
    let mut f = fixture();
    f.objects.retain(|(t, _), _| t != "unit");
    f.cwd = Some("/w/one".into());
    f.fns.insert("sql_front_door".into(), json!([]));
    f.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "m".repeat(160), "effort": "high", "first_looks": 10, "accepted": 8, "repair": 2, "landed": 7}
        ]),
    );
    let lines = brief_of(&mut f, &Call::Open(None));
    assert!(
        !lines.iter().any(|l| l.starts_with("builders,")),
        "{lines:#?}"
    );
    assert!(
        lines.last().unwrap().contains("builders: too_long"),
        "{lines:#?}"
    );
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_builder_outcomes_since_uses_constant_before_2027_01_10() {
    let mut f = fixture();
    // 2027-01-10T01:22:59Z: one second before 14 days past 2026-12-27T01:23:00Z.
    f.now = 1_799_544_179;
    f.objects.retain(|(t, _), _| t != "unit");
    f.cwd = Some("/w/one".into());
    f.fns.insert("sql_front_door".into(), json!([]));
    f.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "opus", "effort": "high", "first_looks": 87, "accepted": 77, "repair": 10, "landed": 70}
        ]),
    );
    let lines = brief_of(&mut f, &Call::Open(None));
    let call = f
        .calls
        .iter()
        .find(|c| c.0 == ["fn", "sql_builder_outcomes"])
        .unwrap();
    assert_eq!(
        call.1,
        json!({"parameters": {"since": "2026-12-27T01:23:00Z"}})
    );
    let want = "builders, first looks since 12-27 that name one, sent to repair (not corrected for size): opus high 10 of 87";
    assert!(lines.iter().any(|l| l == want), "{lines:#?}");
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_builder_outcomes_since_uses_14_days_after_2027_01_10() {
    let mut f = fixture();
    // 2027-01-11T12:00:00Z: more than 14 days past 2026-12-27T01:23:00Z.
    f.now = 1_799_668_800;
    f.objects.retain(|(t, _), _| t != "unit");
    f.cwd = Some("/w/one".into());
    f.fns.insert("sql_front_door".into(), json!([]));
    f.fns.insert(
        "sql_builder_outcomes".into(),
        json!([
            {"model": "opus", "effort": "high", "first_looks": 87, "accepted": 77, "repair": 10, "landed": 70}
        ]),
    );
    let lines = brief_of(&mut f, &Call::Open(None));
    let call = f
        .calls
        .iter()
        .find(|c| c.0 == ["fn", "sql_builder_outcomes"])
        .unwrap();
    assert_eq!(
        call.1,
        json!({"parameters": {"since": "2026-12-28T12:00:00Z"}})
    );
    let want = "builders, first looks since 12-28 that name one, sent to repair (not corrected for size): opus high 10 of 87";
    assert!(lines.iter().any(|l| l == want), "{lines:#?}");
}
