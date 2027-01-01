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

/// The version of that schema: it stands there alone, so a new version changes no test.
fn schema_version() -> i64 {
    let schema: serde_json::Value = serde_json::from_str(SCHEMA).unwrap();
    schema["version"].as_i64().unwrap()
}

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
    refuse_search: Option<(&'static str, Value)>,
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
    /// Pairs `(clone_path, head)` where `git merge-base --is-ancestor <head> <main>` succeeds.
    git_ancestors: BTreeSet<(String, String)>,
    /// Pairs `(clone_path, pr)` where `git log` finds a merge commit for `<pr>` on main.
    git_merged_prs: BTreeSet<(String, u64)>,
    /// Current wall clock in seconds since the Unix epoch.
    now: u64,
    /// The path of the table of programs, read from `files`; none by default.
    programs: Option<String>,
    antigravity: bool,
    home: Option<std::path::PathBuf>,
    /// What Git says of a worktree: its commits that are not in main, and its changed files.
    trees: BTreeMap<String, (&'static str, &'static str)>,
    git_seen: Vec<Vec<String>>,
    /// The names whose `tailscale ping` is answered, the logins whose `tailscale ssh` is, whether `tailscale` of this
    /// host works, and the words of every call of it.
    pings: BTreeSet<String>,
    doors: BTreeSet<String>,
    /// What the probes of `ap check` and `ap run` print there.
    tests_probe: String,
    agents_probe: String,
    /// Every call lasts to its bound and fails; what the bounds come to.
    hang: Option<std::time::Instant>,
    hung: std::time::Duration,
    /// So long the store takes for an answer while the others hang.
    slow_store: Option<std::time::Duration>,
    tailscale: bool,
    tailscale_seen: Vec<Vec<String>>,
    /// The environment of the process; none is the real one.
    env: Option<Vec<(String, String)>>,
    /// A file that is there and that may not be read.
    forbidden: Option<String>,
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
            refuse_search: None,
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
            git_ancestors: BTreeSet::new(),
            git_merged_prs: BTreeSet::new(),
            now: NOW,
            programs: None,
            antigravity: false,
            home: None,
            trees: BTreeMap::new(),
            git_seen: vec![],
            pings: BTreeSet::new(),
            doors: BTreeSet::new(),
            tests_probe: String::new(),
            agents_probe: String::new(),
            hang: None,
            hung: std::time::Duration::ZERO,
            slow_store: None,
            tailscale: true,
            tailscale_seen: vec![],
            env: None,
            forbidden: None,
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
                _ => val.as_str().unwrap() >= c["ge"][1].as_str().unwrap(),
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
    fn now(&self) -> std::time::Instant {
        self.hang
            .map_or_else(std::time::Instant::now, |t| t + self.hung)
    }
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        let bound = std::time::Duration::from_millis(ms);
        let answers = self.slow_store.filter(|t| program == "ont" && *t <= bound);
        if self.hang.is_some() && answers.is_some() {
            self.hung += answers.unwrap_or_default();
        } else if self.hang.is_some() {
            self.hung += bound;
            // A name that answers does so at the last moment.
            let pinged = args.iter().any(|a| a == "ping") && !self.pings.is_empty();
            return Ok(Reply {
                success: pinged,
                exit: None,
                bytes: vec![],
                stdout: vec![],
            });
        }
        if program == "git" {
            let strs: Vec<&str> = args.iter().map(String::as_str).collect();
            if let ["--no-optional-locks", "-C", tree, _, _, _, _, ask, ..] = strs.as_slice() {
                self.git_seen.push(args.to_vec());
                let said = self.trees.get(*tree).map(|(ahead, changed)| match *ask {
                    "rev-list" => *ahead,
                    "status" => *changed,
                    other => panic!("git {other}"),
                });
                let out = said.unwrap_or_default().as_bytes().to_vec();
                return Ok(Reply {
                    success: said.is_some(),
                    exit: Some(i32::from(said.is_none())),
                    bytes: out.clone(),
                    stdout: out,
                });
            }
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
        if program == "/usr/bin/env" {
            let at = args.iter().position(|a| a == "tailscale").unwrap();
            let known = ["PATH=", "HOME=", "USER=", "LOGNAME="];
            let clean = args[1..at]
                .iter()
                .all(|a| known.iter().any(|k| a.starts_with(k)));
            assert!(args[0] == "-i" && clean, "{args:?}");
            let words = args[at + 1..].to_vec();
            self.tailscale_seen.push(words.clone());
            let success = self.tailscale
                && match words[0].as_str() {
                    "ping" => self.pings.contains(words.last().unwrap()),
                    "ssh" => self.doors.contains(&words[1]),
                    "status" => true,
                    other => panic!("tailscale {other}"),
                };
            let stdout = match words[0].as_str() {
                "ssh" if success && words[2].contains("ap-check-probe") => {
                    self.tests_probe.clone().into_bytes()
                }
                "ssh" if success => {
                    // The probe of `ap run`, for the runtime that renews no sign-in.
                    assert!(words[2].contains("ap-stage-probe") && words[2].contains(" 'agy' "));
                    self.agents_probe.clone().into_bytes()
                }
                _ => vec![],
            };
            return Ok(Reply {
                success,
                exit: Some(i32::from(!success)),
                bytes: stdout.clone(),
                stdout,
            });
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
            "search" => {
                if let Some((kind, answer)) = &self.refuse_search
                    && input["object_type"] == *kind
                {
                    return refused(answer.clone());
                }
                self.search(input)
            }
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
        if self.forbidden.as_deref() == Some(path) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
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
    fn programs_file(&self) -> Option<std::path::PathBuf> {
        self.programs.as_ref().map(std::path::PathBuf::from)
    }
    fn antigravity(&self) -> bool {
        self.antigravity
    }
    fn home(&self) -> Option<std::path::PathBuf> {
        self.home.clone()
    }
    fn proc_stat(&self, pid: u64) -> std::io::Result<Option<(char, u64)>> {
        Ok((pid == 41).then_some(('S', 77)))
    }
    fn boot_id(&self) -> Option<String> {
        Some("invented-boot".to_owned())
    }
    fn machine_id(&self) -> Option<String> {
        Some("invented-machine".to_owned())
    }
    fn pid_ns(&self) -> Option<String> {
        Some("pid:[1]".to_owned())
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env
            .clone()
            .unwrap_or_else(|| std::env::vars().collect())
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
        .env("AP_CALLS_LOG", "")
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
    assert_eq!(v["schema"], schema_version());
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

// spec: specs/ap/status.md#R11
#[test]
fn r11_delivery_shows_checkouts_that_stayed() {
    let mut f = fixture();
    let tip = "a".repeat(40);
    f.files.insert(
        LAST.into(),
        json!({
            "at": "2026-11-17T11:30:00Z",
            "end": "current",
            "tip": tip,
            "target": "/usr/local/bin/ap",
            "checkouts": [
                {"path": "/root/workspace/platforms/lifecycle-platform", "result": "forwarded"},
                {"path": "/root/workspace/platforms/academy-platform", "result": "not_accepted", "detail": "1234567"},
                {"path": "/root/workspace/external/reference-docs", "result": "store_unreadable"}
            ]
        })
        .to_string(),
    );
    let v = run(&mut f, &Call::Overview);
    assert_eq!(
        v["delivery"]["stayed"],
        json!([
            "not_accepted academy-platform",
            "store_unreadable reference-docs"
        ])
    );
    let text = text_of(&Call::Overview, &v);
    assert!(
        text.contains("not_accepted academy-platform store_unreadable reference-docs\n"),
        "{text}"
    );
    let last = brief(&mut f, "alpha-report").pop().unwrap();
    assert!(last.len() < 120, "{last}");
    assert!(
        last.ends_with("not_accepted academy-platform store_unreadable reference-docs"),
        "{last}"
    );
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
    let golden = GOLDEN.replace("<schema version>", &schema_version().to_string());
    assert_eq!(text, golden, "{text}");
    assert!(text.is_ascii());
}
const GOLDEN: &str = "\
status 2026-11-17T12:00:00Z schema work@<schema version>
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
        Some(
            format!(
                "status 2026-11-17T12:00:00Z schema work@{}",
                schema_version()
            )
            .as_str()
        )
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
        .env("AP_CALLS_LOG", "")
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
    let known = |p: &String| {
        [CONFIG, LAST, CENSUS, CENSUS_UNIT].contains(&p.as_str()) || p.ends_with("/AGENTS.md")
    };
    assert!(f.reads.borrow().iter().all(known));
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

// ---- the first answer of a session (R63, R64, R66) ----

fn bytes_of(lines: &[String]) -> usize {
    lines.iter().map(|l| l.len() + 1).sum()
}

fn question(f: &mut F, key: &str, state: &str, to: &str, asked_at: &str, text: &str, more: Value) {
    let mut o = json!({
        "from": "lead",
        "state": state,
        "to": to,
        "class": "clarification",
        "text": text,
        "asked_at": asked_at,
    });
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("question", key, o);
}

/// A work root on disk with the homes of three programs, and a fake whose table names them.
struct Desk(std::path::PathBuf);
impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Desk {
    fn new(f: &mut F) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ap-brief-{}-{n}", std::process::id()));
        let desk = Self(root);
        for d in ["loom/wt", "loom-old/wt", "class", "talk", "hub", "lead"] {
            std::fs::create_dir_all(desk.0.join(d)).unwrap();
        }
        let row = |name: &str, also: &[&str], intent: &str, data: &str| {
            let also: Vec<String> = also.iter().map(|a| desk.at(a)).collect();
            json!({"name": name, "directory": desk.at(name), "also": also, "intent": intent,
                "repositories": [format!("{name}-app")], "data": data, "copy": "open"})
        };
        let rows = json!([
            row("loom", &["loom-old"], "loom-goal", "none"),
            row("class", &["talk"], "class", "pupils"),
            row("hub", &["lead"], "hub", "none"),
        ]);
        f.files.insert(TABLE.into(), rows.to_string());
        f.programs = Some(TABLE.into());
        f.work = Some(desk.0.clone());
        f.home = Some(desk.0.join("nobody"));
        intent(
            f,
            "loom-goal",
            "confirmed",
            json!({"directory": desk.at("loom"), "lead_session": "5e551011-dead",
            "notes": "where it stands\nnext: weave the second thread.\ndue: 11-20 the first cloth"}),
        );
        intent(
            f,
            "class",
            "assumed",
            json!({"directory": desk.at("class"), "notes": "next: teach."}),
        );
        intent(
            f,
            "hub",
            "assumed",
            json!({"directory": desk.at("hub"), "notes": "next: keep it alive."}),
        );
        desk
    }
    fn at(&self, below: &str) -> String {
        self.0.join(below).to_str().unwrap().to_owned()
    }
    fn open(&self, f: &mut F, below: &str) -> Vec<String> {
        let dir = self.at(below).trim_end_matches('/').to_owned();
        let lines = brief_of(f, &Call::Open(Some(dir)));
        assert!(
            bytes_of(&lines) <= 1500,
            "{} bytes: {lines:#?}",
            bytes_of(&lines)
        );
        lines
    }
}
const TABLE: &str = "/etc/programs.json";
const CENSUS: &str = "/var/lib/agent-platform/place/census.json";
const CENSUS_UNIT: &str = "/etc/systemd/system/ap-place.service";
fn census_file(f: &mut F, at: &str, unread: Value, rows: Value) {
    let census = json!({"at": at, "unread": unread, "first_day": ["/a", "/b", "/c"], "rows": rows});
    f.files.insert(CENSUS.into(), census.to_string());
}
fn said(f: &mut F, key: &str, at: &str, topic: &str, words: &str, more: Value) {
    let mut o = json!({"topic": topic, "kind": "order", "said_at": at, "status": "current", "route": "unrouted",
        "words_verified": true, "words": words, "reading": "invented"});
    for (k, v) in more.as_object().unwrap() {
        o[k] = v.clone();
    }
    f.put("request", key, o);
}
fn starting<'a>(lines: &'a [String], with: &str) -> Vec<&'a str> {
    let all = lines.iter().map(String::as_str);
    all.filter(|l| l.starts_with(with)).collect()
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_a_program_shows_what_is_half_done_next_held_and_his_last_words() {
    let mut f = F::empty();
    let desk = Desk::new(&mut f);
    for tree in [
        "loom/wt/ahead",
        "loom/wt/landed",
        "loom/wt/broken",
        "loom-old/wt/a",
        "loom-old/wt/b",
    ] {
        std::fs::create_dir_all(desk.0.join(tree)).unwrap();
    }
    f.trees.insert(desk.at("loom/wt/ahead"), ("c0ffee\n", ""));
    f.trees.insert(desk.at("loom/wt/landed"), ("", ""));
    std::fs::create_dir_all(desk.0.join("loom/try/cloth/plan.json.d")).unwrap();
    f.files.insert(
        desk.at("loom/try/cloth/plan.json"),
        json!({"pieces": [{"id": "a"}, {"id": "b"}, {"id": "c"}]}).to_string(),
    );
    let ledger = [
        json!({"at": NOW - 9000, "event": "checked", "digest": "d"}),
        json!({"at": NOW - 7500, "event": "given", "lease": "L1", "pieces": ["a", "b"]}),
        json!({"at": NOW - 60, "event": "taken", "piece": "a", "lease": "L1"}),
    ];
    let ledger: Vec<String> = ledger.iter().map(Value::to_string).collect();
    let state = desk.at("loom/try/cloth/plan.json.d/ledger.jsonl");
    f.files.insert(state.clone(), ledger.join("\n"));
    f.files.insert(
        desk.at("loom/AGENTS.md"),
        "# loom\n- For: weavers.\n- Must not: cut a thread.\n".into(),
    );
    unit(
        &mut f,
        "u-stop",
        "stopped",
        json!({"intent": oid("intent", "loom-goal")}),
    );
    unit(
        &mut f,
        "u-else",
        "stopped",
        json!({"intent": oid("intent", "class")}),
    );
    // One waits for an approval of its head; the other has it, and waits for its merge.
    for (key, class, approved) in [
        ("u-approve", "contract", "1111111deadbeef"),
        ("u-merge", "effect", "4be19c2deadbeef"),
    ] {
        let more = json!({"intent": oid("intent", "loom-goal"), "class": class, "head": "4be19c2deadbeef",
            "approved_head": approved});
        unit(&mut f, key, "accepted", more);
    }
    hold(
        &mut f,
        "h-1",
        "active",
        "2026-11-17T08:00:00Z",
        json!({"effect": "start no cloud machine.", "until": "his word"}),
    );
    question(
        &mut f,
        "q-1",
        "open",
        "user",
        "2026-11-17T09:00:00Z",
        "Blue?",
        json!({"intent": oid("intent", "loom-goal")}),
    );
    question(
        &mut f,
        "q-2",
        "open",
        "user",
        "2026-11-17T09:00:00Z",
        "Red?",
        json!({}),
    );
    said(
        &mut f,
        "w-1",
        "2026-11-17T10:00:00Z",
        "loom",
        "make it\nblue",
        json!({}),
    );
    said(
        &mut f,
        "w-2",
        "2026-11-17T11:00:00Z",
        "work",
        "loom: and wide",
        json!({"route": "subject", "subject": oid("intent", "loom-goal")}),
    );
    // Not his for certain, set aside, of another program, or too long ago.
    said(
        &mut f,
        "w-3",
        "2026-11-17T11:10:00Z",
        "loom",
        "an agent's",
        json!({"words_verified": false}),
    );
    said(
        &mut f,
        "w-4",
        "2026-11-17T11:20:00Z",
        "loom",
        "a remark",
        json!({"route": "aside"}),
    );
    said(
        &mut f,
        "w-5",
        "2026-11-17T11:30:00Z",
        "class",
        "a lesson",
        json!({}),
    );
    said(
        &mut f,
        "w-6",
        "2026-11-10T11:30:00Z",
        "loom",
        "long ago",
        json!({"route": "aside"}),
    );
    let expected = [
        "program: loom | intent loom-goal (confirmed, lead 5e551011 not running here) | repositories: loom-app",
        "waits for approval (1): u-approve of 4be19c2",
        "half done: plan cloth/plan out 2 h, 1 of 3 back | units stopped or waiting: u-merge, u-stop | 2 of 3 worktrees with work not in main (ahead, broken?) | 2 worktrees in old homes",
        "next: weave the second thread.",
        "due: 11-20 the first cloth",
        "must not (until: his word): start no cloud machine",
        "must not here: cut a thread.",
        "questions that wait for the owner: 2, 1 of this program (ont fn sql_open_questions to=user)",
        "his words 11-17 11:00Z: \"loom: and wide\"",
        "his words 11-17 10:00Z: \"make it blue\"",
        "unfiled: 2",
        "rules: the owner's first rules bind you; read them once: ap status --rules",
        "more: ap status <key> | ap status --all --text | ap explain <word>",
    ];
    // The home, a worktree in it and an old home are one program.
    for place in ["loom", "loom/wt/ahead", "loom-old"] {
        assert_eq!(desk.open(&mut f, place), expected, "{place}");
    }
    // A plan that came back is no longer out.
    f.files.insert(
        state,
        format!(
            "{}\n{}",
            ledger.join("\n"),
            json!({"at": NOW, "event": "back"})
        ),
    );
    let lines = desk.open(&mut f, "loom");
    assert!(!starting(&lines, "half done:")[0].contains("plan "));
    // No lock is taken in a worktree where another session may work.
    assert!(f.git_seen.iter().all(|a| a[0] == "--no-optional-locks"));
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_open_urgent_findings_are_shown_and_every_list_is_asked_in_bulk() {
    let mut f = F::empty();
    let desk = Desk::new(&mut f);
    for (key, severity, state, seen) in [
        ("f-old", "urgent", "open", "2026-11-17T08:00:00Z"),
        ("f-new", "urgent", "open", "2026-11-17T10:00:00Z"),
        ("f-mid", "urgent", "open", "2026-11-17T09:00:00Z"),
        ("f-info", "info", "open", "2026-11-17T11:00:00Z"),
        ("f-shut", "urgent", "closed", "2026-11-17T11:00:00Z"),
    ] {
        let more = json!({"summary": format!("mend {key}")});
        finding(&mut f, key, severity, state, seen, more);
    }
    for place in ["loom", ""] {
        let lines = desk.open(&mut f, place);
        assert_eq!(
            starting(&lines, "urgent"),
            [
                "urgent f-new: mend f-new",
                "urgent f-mid: mend f-mid",
                "urgent: 1 more: member findings of ap status --all",
            ],
            "{place}"
        );
    }
    for kind in ["hold", "intent", "unit", "question", "finding", "request"] {
        let asked: Vec<&Value> = f.calls.iter().map(|(_, body)| body).collect();
        let of_kind = asked.iter().filter(|b| b["object_type"] == kind);
        for body in of_kind.clone() {
            assert_eq!(body["limit"], 1000, "{kind}: {body}");
            assert!(body["select"].is_array(), "{kind}: {body}");
            let urgent = json!({"eq": ["severity", "urgent"]});
            let all = body["where"]["all"].as_array().unwrap();
            assert_eq!(all.contains(&urgent), kind == "finding", "{body}");
        }
        assert!(of_kind.count() > 0, "{kind} is not asked");
    }
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_a_call_from_antigravity_gets_his_words_only_where_nobodys_data_lies() {
    let mut f = F::empty();
    let desk = Desk::new(&mut f);
    for (key, topic) in [("w-1", "loom"), ("w-2", "class"), ("w-3", "work")] {
        said(
            &mut f,
            key,
            "2026-11-17T10:00:00Z",
            topic,
            "do it",
            json!({}),
        );
    }
    for (antigravity, place, shown) in [
        (false, "loom", 1),
        (false, "class", 1),
        (false, "", 1),
        (true, "loom", 1),
        (true, "class", 0),
        (true, "", 0),
    ] {
        f.antigravity = antigravity;
        let lines = desk.open(&mut f, place);
        let words = starting(&lines, "his words");
        assert_eq!(words.len(), shown, "{antigravity} {place}: {lines:#?}");
    }
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_the_work_root_and_the_desk_show_every_program_and_what_belongs_to_none() {
    let mut f = F::empty();
    let desk = Desk::new(&mut f);
    std::fs::create_dir_all(desk.0.join("stray-idea")).unwrap();
    std::fs::create_dir_all(desk.0.join("loom/wt/ahead")).unwrap();
    f.trees.insert(desk.at("loom/wt/ahead"), ("", " M a\n"));
    said(
        &mut f,
        "w-1",
        "2026-11-17T10:00:00Z",
        "work",
        "do all of it",
        json!({}),
    );
    said(
        &mut f,
        "w-2",
        "2026-11-17T11:00:00Z",
        "loom",
        "only loom",
        json!({}),
    );
    for place in ["", "lead", "lead/try"] {
        let lines = desk.open(&mut f, place);
        assert_eq!(
            lines[0], "no program here; programs: loom, class, hub",
            "{place}"
        );
        for line in [
            "half done: 1 of 1 worktrees with work not in main (loom/ahead)",
            "loom (confirmed) next: weave the second thread.",
            "class (assumed) next: teach.",
            "due: loom 11-20 the first cloth",
            "must not: no hold is active",
            "his words 11-17 10:00Z: \"do all of it\"",
            "unfiled: 1 in work/ and lead/, 2 on the host; file each: ap request, op route",
            "in work/ but of no program: 1, newest first: stray-idea",
        ] {
            assert!(
                lines.contains(&line.to_owned()),
                "{place} {line}: {lines:#?}"
            );
        }
        assert_eq!(starting(&lines, "his words").len(), 1, "{lines:#?}");
    }
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_without_a_table_an_open_intent_names_the_directory_and_a_broken_one_is_said() {
    let mut f = F::empty();
    let desk = Desk::new(&mut f);
    f.programs = None;
    let lines = desk.open(&mut f, "loom/wt");
    assert_eq!(
        lines[0],
        "program: loom-goal | intent loom-goal (confirmed, lead 5e551011 not running here)"
    );
    assert_eq!(
        starting(&lines, "next:"),
        ["next: weave the second thread."]
    );
    // The deepest directory wins, then the newest; a name that only begins alike does not count.
    // The newest is the one with the later of `amended_at` and `noted_at`.
    let deep = json!({"directory": desk.at("loom/wt"), "notes": "next:\n\nBuild it.",
        "amended_at": "2026-11-17T08:00:00Z", "noted_at": "2026-11-17T11:00:00Z"});
    intent(&mut f, "deep", "draft", deep);
    let twin = json!({"directory": desk.at("loom/wt"), "amended_at": "2026-11-17T10:00:00Z"});
    intent(&mut f, "a-twin", "draft", twin);
    assert_eq!(
        starting(&desk.open(&mut f, "loom/wt"), "next:"),
        ["next: Build it."]
    );
    let lines = desk.open(&mut f, "loom-old");
    assert_eq!(
        lines[0],
        "no program here; newest open intents: deep, a-twin, class"
    );
    f.objects.remove(&("intent".into(), "a-twin".into()));
    // Notes without a next step, and an intent without notes.
    intent(
        &mut f,
        "deep",
        "draft",
        json!({"directory": desk.at("loom/wt"), "notes": "Next steps need care."}),
    );
    assert_eq!(
        starting(&desk.open(&mut f, "loom/wt"), "next:"),
        ["next: Next steps need care."]
    );
    intent(
        &mut f,
        "deep",
        "draft",
        json!({"directory": desk.at("loom/wt")}),
    );
    let none = "next: none recorded; write it with ap intent, op note";
    assert_eq!(starting(&desk.open(&mut f, "loom/wt"), "next:"), [none]);
    f.programs = Some(TABLE.into());
    for table in ["{", "[]", "[{\"name\":\"loom\"}]"] {
        f.files.insert(TABLE.into(), table.into());
        let lines = desk.open(&mut f, "loom");
        let said = "the table of programs cannot be read: nothing is filed by itself";
        assert!(lines.contains(&said.to_owned()), "{table}: {lines:#?}");
        assert_eq!(
            starting(&lines, "next:"),
            ["next: weave the second thread."]
        );
    }
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_git_is_asked_while_the_store_has_not_answered() {
    // The invented store answers no list of the first five until Git was started. A brief that asks Git only after
    // the store would wait for ever; the bound only ends such a run, and then the store says that it came to it.
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ap-brief-order-{}-{n}", std::process::id()));
    let home = dir.join("work/loom");
    std::fs::create_dir_all(home.join("wt/tree")).unwrap();
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let ont = r#"#!/bin/sh
read -r asked || :
case "$asked" in
*'"request"'*) ;;
*)
    i=0
    while [ ! -e "$ORDER/git" ]; do
        i=$((i + 1))
        if [ "$i" -gt 200 ]; then
            : > "$ORDER/late"
            break
        fi
        /bin/sleep 0.1
    done
    ;;
esac
echo '{"status":"ok","now":1,"schema":{"work":{"version":"1"}},"result":{"basis":{"qualified":true},"objects":[],"continuation":null}}'
"#;
    let git = "#!/bin/sh\n: > \"$ORDER/git\"\n";
    for (name, script) in [("ont", ont), ("git", git)] {
        let path = dir.join("bin").join(name);
        std::fs::write(&path, script).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&path, mode).unwrap();
    }
    let table = json!([{"name": "loom", "directory": home, "also": [], "intent": "loom-goal",
        "repositories": [], "data": "none"}]);
    std::fs::write(dir.join("programs.json"), table.to_string()).unwrap();
    let mut seen = vec![];
    for place in [dir.join("work"), home] {
        let _ = std::fs::remove_file(dir.join("git"));
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["status", "--brief", "--directory"])
            .arg(&place)
            .arg("--store")
            .arg(&dir)
            .env("PATH", dir.join("bin"))
            .env("ORDER", &dir)
            .env("AP_WORKSPACE_ROOT", &dir)
            .env("AP_PROGRAMS_FILE", dir.join("programs.json"))
            .env("AP_POLICY_FILE", dir.join("no-policy.json"))
            .env("AP_CALLS_LOG", "")
            .env_remove("AP_STORE_URL")
            .output()
            .unwrap();
        seen.push((place, out, dir.join("late").exists()));
    }
    std::fs::remove_dir_all(&dir).unwrap();
    for (place, out, late) in seen {
        assert!(out.status.success(), "{place:?} {out:?}");
        assert!(!late, "{place:?}: Git was asked only after the store");
        let said = String::from_utf8(out.stdout).unwrap();
        assert!(said.contains("\nhalf done: nothing seen\n"), "{said}");
    }
}

// spec: specs/ap/status.md#R64
#[test]
fn r64_whatever_the_store_holds_the_brief_is_short_and_no_hold_is_silent() {
    let mut f = F::empty();
    let desk = Desk::new(&mut f);
    let long = "가나다 ".repeat(400);
    for key in ["loom-goal", "class", "hub"] {
        let more = json!({"directory": desk.at("loom"), "lead_session": "s".repeat(120),
            "notes": format!("next: {long}\ndue: {long}")});
        intent(&mut f, key, "confirmed", more);
    }
    f.files
        .insert(desk.at("loom/AGENTS.md"), format!("- Must not: {long}"));
    let row = json!({"kind": "rises", "path": format!("/root/{}", "p".repeat(900)), "program": "loom",
        "ends": null, "files": 900, "rise": 800, "mb": 7, "since": "2025-12-30", "why": "invented"});
    let old = "2026-01-01T00:00:00Z";
    census_file(&mut f, old, json!(["/x"]), json!([row, row, row]));
    for i in 0..30 {
        let set = format!("2026-11-17T10:{i:02}:00Z");
        let more =
            json!({"effect": format!("eff-{i:02} {long}"), "until": format!("cond-{i:02} {long}")});
        hold(&mut f, &format!("h-{i:02}"), "active", &set, more);
        unit(
            &mut f,
            &format!("u-{i:02}"),
            "stopped",
            json!({"intent": oid("intent", "loom-goal")}),
        );
        let more = json!({"intent": oid("intent", "loom-goal"), "class": "contract", "head": "4be19c2deadbeef"});
        unit(&mut f, &format!("a-{i:02}"), "accepted", more);
        finding(
            &mut f,
            &format!("f-{i:02}"),
            "urgent",
            "open",
            &set,
            json!({"summary": long}),
        );
        question(
            &mut f,
            &format!("q-{i:02}"),
            "open",
            "user",
            &set,
            &long,
            json!({}),
        );
        said(&mut f, &format!("w-{i:02}"), &set, "loom", &long, json!({}));
        std::fs::create_dir_all(desk.0.join(format!("loom/wt/tree-{i:02}"))).unwrap();
        std::fs::create_dir_all(desk.0.join(format!("stray-{i:02}"))).unwrap();
    }
    for place in ["", "loom", "class"] {
        let lines = desk.open(&mut f, place);
        // The newest six with effect and end, and the others counted with the way to them.
        let held = starting(&lines, "must not (until: cond-");
        assert_eq!(held.len(), 6, "{place}: {lines:#?}");
        for (line, i) in held.iter().zip(24..) {
            assert!(
                line.contains(&format!("cond-{i:02}")) && line.contains(&format!("eff-{i:02}")),
                "{line}"
            );
        }
        let older = "must not: 24 older holds, read each before you act: member holds of ap status --all (long: into a file)";
        assert!(lines.contains(&older.to_owned()), "{lines:#?}");
        // At the desk the number of his open questions is whole, though the call beside it may be cut.
        let asked = starting(&lines, "questions that wait for the owner: 30 (");
        assert!(!place.is_empty() || asked.len() == 1, "{lines:#?}");
        for kept in [
            "waits for approval (30): a-00 of 4be19c2, ",
            "half done:",
            "rules:",
            "more:",
            "his words",
        ] {
            assert!(
                place != "loom" || !starting(&lines, kept).is_empty(),
                "{kept}: {lines:#?}"
            );
        }
        assert!(lines.iter().any(|l| l.contains("next: 가나")), "{lines:#?}");
    }
    // The call that the brief names holds every one of them.
    let all = run(&mut f, &Call::Overview);
    assert_eq!(all["holds"].as_array().unwrap().len(), 30);
    let urgent = column(&all["findings"], "severity");
    assert_eq!(urgent, vec![json!("urgent"); 30]);
}

// spec: specs/ap/status.md#R43
// spec: specs/ap/status.md#R63
#[test]
fn r43_r63_an_unreadable_directory_or_hold_is_a_refusal_and_the_words_are_not() {
    let mut f = F::empty();
    f.cwd = None;
    let e = refusal(&mut f, &Call::Open(None));
    assert_eq!((e.code, e.field.as_str()), ("io_error", "directory"));

    let desk = Desk::new(&mut f);
    f.cwd = Some(desk.at("loom"));
    f.refuse_search = Some(("hold", json!({"code": "store_failure"})));
    let e = refusal(&mut f, &Call::Open(None));
    assert_eq!(
        (e.code, e.field.as_str(), e.detail["code"].clone()),
        ("store_refused", "holds", json!("store_failure"))
    );
    f.refuse_search = None;
    f.unqualified = Some("hold");
    let e = refusal(&mut f, &Call::Open(None));
    assert_eq!(
        (e.code, e.field.as_str()),
        ("store_answer_unqualified", "holds")
    );
    f.unqualified = None;

    f.refuse_search = Some(("request", json!({"code": "store_failure"})));
    let lines = desk.open(&mut f, "loom");
    for line in [
        "his words: could not be read now",
        "unfiled: could not be counted now",
    ] {
        assert!(lines.contains(&line.to_owned()), "{lines:#?}");
    }
    assert_eq!(
        starting(&lines, "must not"),
        ["must not: no hold is active"]
    );
}

// spec: specs/ap/status.md#R63
#[test]
fn r63_a_lead_is_alive_when_its_process_is_the_one_that_was_registered() {
    let mut f = F::empty();
    let desk = Desk::new(&mut f);
    let sessions = desk.0.join("nobody/.claude/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for (start, said) in [("77", "alive"), ("78", "not running here")] {
        let file = sessions.join("41.json");
        std::fs::write(&file, "").unwrap();
        let at = json!({"pid": 41, "procStart": start, "sessionId": "5e551011-dead"});
        f.files
            .insert(file.to_str().unwrap().into(), at.to_string());
        let lines = desk.open(&mut f, "loom");
        assert!(
            lines[0].contains(&format!("lead 5e551011 {said}")),
            "{lines:#?}"
        );
    }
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
            .env("AP_CALLS_LOG", "")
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

/// The lines of the census in the brief of `place`.
fn census_lines(desk: &Desk, f: &mut F, place: &str) -> Vec<String> {
    let lines = desk.open(f, place).into_iter();
    lines.filter(|l| l.starts_with("census")).collect()
}
/// A row as `ap-census` writes one of this kind.
fn census_row(kind: &str, path: &str, program: Value, rise: i64, mb: f64) -> Value {
    let (files, rise, mb) = match kind {
        "rises" => (json!(900), json!(rise), json!(mb)),
        "over_limit" => (json!(12), Value::Null, json!(mb)),
        "first_day" => (json!(3), Value::Null, Value::Null),
        _ => (Value::Null, Value::Null, Value::Null),
    };
    json!({"kind": kind, "path": path, "program": program, "ends": null, "files": files,
        "rise": rise, "mb": mb, "since": "2026-11-10", "why": "invented"})
}
/// A desk whose third program is `host`.
fn host_desk(f: &mut F) -> Desk {
    let desk = Desk::new(f);
    let table = f.files[TABLE].replace("\"hub\"", "\"host\"");
    f.files.insert(TABLE.into(), table);
    desk
}

// spec: specs/ap/status.md#R70
#[test]
fn r70_the_census_is_one_line_whole_at_the_desk_and_in_host_and_its_own_rows_elsewhere() {
    let mut f = F::empty();
    let desk = host_desk(&mut f);
    let row = census_row;
    let rows = json!([
        row("first_day", "", Value::Null, 0, 0.0),
        row("over_limit", "/var/log/z", json!("host"), 0, 5000.4),
        row("rises", "/root/b", json!("loom"), 400, 30.0),
        row("new", "/opt/x", Value::Null, 0, 3.0),
        row("rises", "/root/a", Value::Null, 800, 1.0),
    ]);
    let whole = "2 rise, 1 new, 1 over limit, 3 of the first day; worst: /root/a (+800 files), /root/b (+400 files)";
    let own = "1 rise; worst: /root/b (+400 files)";
    // Exactly 36 hours is not old; a second more is, and what was not read is said beside it.
    for (at, unread, head) in [
        ("2026-11-16T00:00:00Z", json!([]), "census: "),
        (
            "2026-11-15T23:59:59Z",
            json!(["/x", "/y"]),
            "census (older than 36 h: 2026-11-15T23:59:59Z, 2 not read): ",
        ),
    ] {
        census_file(&mut f, at, unread, rows.clone());
        for place in ["", "lead/try", "hub"] {
            let said = census_lines(&desk, &mut f, place);
            assert_eq!(said, [format!("{head}{whole}")], "{place}");
        }
        assert_eq!(
            census_lines(&desk, &mut f, "loom"),
            [format!("{head}{own}")]
        );
        assert!(census_lines(&desk, &mut f, "class").is_empty());
    }
    // A row that does not rise shows its size, and two long paths are both seen.
    let long = |c: &str| format!("/{}", c.repeat(300));
    let rows = json!([
        row("over_limit", &long("l"), json!("host"), 0, 5000.4),
        row("rises", &long("r"), Value::Null, 301, 1.0),
    ]);
    census_file(&mut f, "2026-11-17T00:00:00Z", json!([]), rows);
    let said = census_lines(&desk, &mut f, "");
    assert!(said[0].contains("... (+301 files), /lll"), "{said:?}");
    assert!(said[0].ends_with("... (5000 MB)"), "{said:?}");
    // Nobody measured a new path: it is never said to be empty, and stands before what has a size.
    let still_high = row("rises", "/root/s", Value::Null, -40, 9000.0);
    let new = row("new", "/opt/x", Value::Null, 0, 0.0);
    let over = row("over_limit", "/var/log/z", json!("host"), 0, 5000.4);
    for (rows, worst) in [
        (
            json!([over, new, still_high]),
            "/opt/x (new), /root/s (9000 MB)",
        ),
        (
            json!([over, still_high]),
            "/root/s (9000 MB), /var/log/z (5000 MB)",
        ),
        (json!([new]), "/opt/x (new)"),
    ] {
        census_file(&mut f, "2026-11-17T00:00:00Z", json!([]), rows);
        let said = census_lines(&desk, &mut f, "");
        assert!(said[0].ends_with(&format!("; worst: {worst}")), "{said:?}");
    }
}

// spec: specs/ap/status.md#R70
#[test]
fn r70_a_census_that_is_gone_or_broken_is_said_and_a_machine_without_one_is_silent() {
    let mut f = F::empty();
    let desk = host_desk(&mut f);
    let everywhere = ["", "hub", "loom"];
    let silent = |f: &mut F| {
        for place in everywhere {
            let said = census_lines(&desk, f, place);
            assert!(said.is_empty(), "{place}: {said:?}");
        }
    };
    let said_by_the_desk = |f: &mut F, line: &str| {
        for place in ["", "hub"] {
            assert_eq!(census_lines(&desk, f, place), [line], "{place}");
        }
        assert!(census_lines(&desk, f, "loom").is_empty());
    };
    // Neither a unit nor a file; then a unit that does not run the census.
    silent(&mut f);
    let unit = "[Service]\nExecStart=/x/scripts/ap-place pass\n";
    f.files.insert(CENSUS_UNIT.into(), unit.into());
    silent(&mut f);
    let unit = "[Service]\nExecStartPre=-/x/scripts/ap-census pass\n";
    f.files.insert(CENSUS_UNIT.into(), unit.into());
    said_by_the_desk(
        &mut f,
        "census: no file, though ap-place.service runs ap-census each day",
    );
    for broken in ["", "{", "{}", "[]", "{\"rows\": 1}"] {
        f.files.insert(CENSUS.into(), broken.into());
        said_by_the_desk(&mut f, "census: its file cannot be read");
    }
    // One member that is not as `ap-census` writes it: never a clean or a fresh census.
    let fresh = "2026-11-17T00:00:00Z";
    let kinds = ["rises", "new", "over_limit", "first_day"];
    let goods = kinds.map(|kind| census_row(kind, "/a", Value::Null, 400, 1.5));
    let whole = json!({"at": fresh, "unread": ["/x"], "first_day": [], "rows": goods});
    f.files.insert(CENSUS.into(), whole.to_string());
    let said = census_lines(&desk, &mut f, "");
    assert!(
        said[0].starts_with("census (1 not read): 1 rise, 1 new"),
        "{said:?}"
    );
    let mut broken: Vec<(&str, Value)> = vec![];
    for (member, values) in [
        (
            "at",
            json!([null, 7, "", "x", "2026-11-17", "2099-01-01T00:00:00Z"]),
        ),
        ("unread", json!([null, {}, "x", 2, [7]])),
        ("first_day", json!([null, {}, "x", 2, [7]])),
        ("rows", json!([null, {}, ["x"], [{}]])),
    ] {
        broken.extend(
            values
                .as_array()
                .unwrap()
                .iter()
                .map(|v| (member, v.clone())),
        );
    }
    // Every member of a row of every kind, once missing and once of another type than `ap-census` writes.
    for good in &goods {
        for member in good.as_object().unwrap().keys() {
            let mut row = good.clone();
            row.as_object_mut().unwrap().remove(member);
            broken.push(("rows", json!([row])));
            let mut row = good.clone();
            row[member] = match &good[member] {
                Value::Null if ["files", "rise", "mb"].contains(&member.as_str()) => json!(0),
                Value::Null => json!(7),
                _ => json!([]),
            };
            broken.push(("rows", json!([row])));
        }
    }
    for member in ["at", "unread", "first_day", "rows"] {
        broken.push((member, Value::Null));
    }
    for (member, value) in broken {
        let mut census = whole.clone();
        census[member] = value;
        f.files.insert(CENSUS.into(), census.to_string());
        said_by_the_desk(&mut f, "census: its file cannot be read");
    }
    // Nothing named, but not all of it was read; then nothing to say at all.
    let bare = json!({"at": fresh, "unread": ["/x"], "first_day": [], "rows": []});
    f.files.insert(CENSUS.into(), bare.to_string());
    said_by_the_desk(&mut f, "census (1 not read): nothing named");
    let bare = json!({"at": fresh, "unread": [], "first_day": [], "rows": []});
    f.files.insert(CENSUS.into(), bare.to_string());
    silent(&mut f);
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

// spec: specs/ap/status.md#R64
#[test]
fn r64_the_first_rules_are_asked_by_their_own_call_in_order_and_whole() {
    let mut f = F::empty();
    let long = format!("Start at the corpus.\n{}", "word ".repeat(900).trim_end());
    principle(&mut f, "p-second", "00.02", "current", "Propose unasked.");
    principle(&mut f, "p-first", "00.01", "current", &long);
    principle(&mut f, "p-retired", "00.03", "retired", "Old rule.");
    principle(&mut f, "p-later", "01.01", "current", "Later pillar rule.");
    principle(&mut f, "p-pillar", "00", "current", "Top pillar.");
    let call = args(&["--rules"]).unwrap().call;
    let first = format!("00.01 p-first: {}", long.replace('\n', " "));
    assert_eq!(
        brief_of(&mut f, &call),
        ["first rules:", &first, "00.02 p-second: Propose unasked."]
    );
    for bad in [
        &["--rules", "k"][..],
        &["--rules", "--text"],
        &["--brief", "--rules"],
    ] {
        assert!(args(bad).is_err(), "{bad:?}");
    }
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

// `ap status pc` (R71). The evening of 2026-12-31, with invented names: the PC was away from 12:07 to 12:51, and one
// order of an author was running on it.

/// 2026-12-31T12:52:40Z.
const EVENING: u64 = 1798721560;
const TESTS: &str = "checker@invented-tests";
const AGENTS: &str = "stager@invented-agents";
const POLICY: &str = "/invented/policy.json";
const CONTACT: &str = "/invented/guard/contact.json";
const LOST: &str = "/invented/try/first.answer.md.run.json";
const NOT_ASKED: &str = "not asked: the sign-ins of the agents, the programs claude and codex, a free slot for a test, the engine and the owed patch of a worktree";

struct Evening {
    f: F,
    dir: std::path::PathBuf,
    /// Open files with a lock that lasts as long as the fixture.
    locks: Vec<std::fs::File>,
}
impl Drop for Evening {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn pc_policy() -> Value {
    json!({"hosts": {"pc": {"ssh": TESTS, "work": "/invented/checks", "busy_load": 0.8,
        "min_available_mb": 3072, "review_min_available_mb": 1000, "max_authors": 3,
        "stages": {"ssh": AGENTS, "work": "/invented/stages"},
        "windows": {"target": "/invented/target.json", "min_free_mb": 1024}}}})
}
impl Evening {
    fn new(name: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = format!("ap-status-pc.{}.{name}.{n}", std::process::id());
        let dir = std::env::temp_dir().join(dir);
        std::fs::create_dir_all(dir.join("pc-patches")).unwrap();
        let at = |file: &str| dir.join(file).to_str().unwrap().to_owned();
        let mut f = F::empty();
        f.now = EVENING;
        f.policy = Some(POLICY.to_owned());
        f.files.insert(POLICY.to_owned(), pc_policy().to_string());
        f.env = Some(vec![
            ("PATH".to_owned(), "/invented/bin".to_owned()),
            ("INVENTED_SECRET".to_owned(), "not passed on".to_owned()),
            (
                "AP_BATTERY_STATE_DIR".to_owned(),
                "/invented/guard".to_owned(),
            ),
            ("AP_PC_MEMORY_FILE".to_owned(), at("windows.json")),
            ("AP_EGRESS_LOG".to_owned(), at("egress.jsonl")),
        ]);
        f.pings = ["invented-tests", "invented-agents"]
            .map(str::to_owned)
            .into();
        f.doors = [TESTS, AGENTS].map(str::to_owned).into();
        // The order that the PC took with it: the store still calls it running, its `ap run` is gone.
        run_object(
            &mut f,
            "run-lost",
            "running",
            "2026-12-31T12:06:10Z",
            json!({"runtime": "agy", "model": "gemini-helium-high", "host": oid("host", "pc"), "record": LOST}),
        );
        // Its second run on this server, and an order of the PC that ended before.
        let here = json!({"state": "ok", "ended_at": "2026-12-31T12:27:22Z", "host": oid("host", "local")});
        run_object(&mut f, "run-here", "closed", "2026-12-31T12:21:30Z", here);
        let before =
            json!({"state": "ok", "ended_at": "2026-12-31T11:40:00Z", "host": oid("host", "pc")});
        run_object(
            &mut f,
            "run-before",
            "closed",
            "2026-12-31T11:20:00Z",
            before,
        );
        let mut evening = Self {
            f,
            dir,
            locks: vec![],
        };
        evening.tests(14_000);
        evening.agents(14_000, 0);
        evening.contact(json!({}));
        evening.record(LOST, 1, "running");
        evening.windows("2026-12-31T12:52:00Z", Value::Null);
        evening.debt(
            "one.json",
            &json!({"ssh": AGENTS, "out": "/invented/try/first.answer.md"}).to_string(),
        );
        evening
    }
    /// An hour in which nothing is wrong.
    fn quiet(name: &str) -> Self {
        let mut e = Self::new(name);
        e.f.objects
            .remove(&("run".to_owned(), "run-lost".to_owned()));
        e.contact(json!({"last_gap": null}));
        e.windows("2026-12-31T12:52:00Z", json!(5120));
        std::fs::remove_file(e.dir.join("pc-patches/one.json")).unwrap();
        e
    }
    /// The Linux of the tests' side has `mb` available.
    fn tests(&mut self, mb: u64) {
        self.f.tests_probe = format!("22 1.50 {}\nont 0.1 {}\n", mb * 1024, "a".repeat(40));
    }
    /// The Linux of the agents' side has `mb` available, and `stages` orders that build are in flight.
    fn agents(&mut self, mb: u64, stages: u64) {
        self.f.agents_probe = format!(
            "22 1.50 {}\nprograms yes yes yes\negress ap-egress ready 1\nconfig /invented/.cli\nexpires -\nstages {stages}\nstages_review 0\nhead \n",
            mb * 1024
        );
    }
    /// An author's place that is given here and not yet shown on the PC.
    fn place(&mut self, name: &str) {
        let dir = self.dir.join("pc-places");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), "implementer").unwrap();
        let file = std::fs::File::open(dir.join(name)).unwrap();
        file.lock().unwrap();
        self.locks.push(file);
    }
    fn contact(&mut self, more: Value) {
        let mut c = json!({"asked_at": "2026-12-31T12:52:39Z", "answered_at": "2026-12-31T12:52:39Z",
            "watching_since": "2026-12-28T13:20:00Z", "boot_id": "b", "battery": 61, "mains": true,
            "last_gap": {"from": "2026-12-31T12:07:30Z", "to": "2026-12-31T12:51:38Z", "restarted": false}});
        // What an earlier fault of the same fixture wrote stays.
        if let Some(Ok(Value::Object(old))) =
            self.f.files.get(CONTACT).map(|t| serde_json::from_str(t))
        {
            c = Value::Object(old);
        }
        for (k, v) in more.as_object().unwrap() {
            c[k] = v.clone();
        }
        self.f.files.insert(CONTACT.to_owned(), c.to_string());
    }
    /// A record whose `ap run` lives when `ticks` is 77, the start of the one process there is.
    fn record(&mut self, path: &str, ticks: u64, state: &str) {
        let driver = json!({"pid": 41, "start_ticks": ticks, "boot_id": "invented-boot",
            "machine_id": "invented-machine", "pid_ns": "pid:[1]"});
        let record = json!({"state": state, "driver": driver, "end": "2026-12-31T12:20:00Z"});
        self.f.files.insert(path.to_owned(), record.to_string());
    }
    /// An order on the PC that the store calls running.
    fn order(&mut self, name: &str, started: &str, ticks: u64, state: &str) {
        let record = format!("/invented/{name}.run.json");
        let more = json!({"host": oid("host", "pc"), "record": record});
        run_object(&mut self.f, name, "running", started, more);
        self.record(&record, ticks, state);
    }
    fn windows(&self, at: &str, free: Value) {
        let text = json!({"at": at, "free_mb": free}).to_string();
        std::fs::write(self.dir.join("windows.json"), text).unwrap();
    }
    fn debt(&self, name: &str, text: &str) {
        std::fs::write(self.dir.join("pc-patches").join(name), text).unwrap();
    }
    fn held(&mut self) {
        let more = json!({"subject": oid("host", "pc"), "effect": format!("Work on {TESTS}\nis held"),
            "until": "INVENTED-AGENTS at 100.64.0.7 has mains power"});
        hold(
            &mut self.f,
            "hold-pc",
            "active",
            "2026-12-31T12:00:00Z",
            more,
        );
    }
    /// The lines of this fixture. What R71 promises of every answer is asked of each one that a test reads.
    fn lines(&mut self) -> Vec<String> {
        self.f.tailscale_seen.clear();
        let v = run(&mut self.f, &key("pc"));
        let out = text_of(&key("pc"), &v);
        let low = out.to_lowercase();
        for private in [
            "invented-tests",
            "invented-agents",
            "checker",
            "stager",
            "target.json",
            "100.64",
            "fd7a:",
            "@",
        ] {
            assert!(!low.contains(private), "{private} in {out}");
        }
        assert!(
            self.f.calls.iter().all(|c| c.0[0] == "search"),
            "it only reads"
        );
        let lines: Vec<String> = out.lines().map(str::to_owned).collect();
        let labels = [
            "pc: ",
            "now: ",
            "away: ",
            "battery: ",
            "watched: ",
            "orders there now: ",
            "orders caught by the gap: ",
            "other lost orders: ",
            "patches still on the PC: ",
            "held: ",
            "not asked: ",
            "do: ",
        ];
        let heads: Vec<&String> = lines.iter().filter(|l| !l.starts_with("- ")).collect();
        assert_eq!(heads.len(), labels.len(), "{out}");
        assert!(
            heads
                .iter()
                .zip(labels)
                .all(|(l, label)| l.starts_with(label)),
            "{out}"
        );
        let nothing = lines.last().unwrap() == "do: nothing";
        assert_eq!(
            lines[0] == "pc: well",
            nothing,
            "well and nothing to do stand together: {out}"
        );
        lines
    }
    fn line(&mut self, label: &str) -> String {
        let lines = self.lines();
        let mut mine = lines.iter().filter_map(|l| l.strip_prefix(label));
        mine.next()
            .unwrap_or_else(|| panic!("{label} in {lines:?}"))
            .to_owned()
    }
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_the_evening_of_the_gap_is_told_word_for_word() {
    let mut e = Evening::new("evening");
    assert_eq!(
        e.lines(),
        [
            "pc: not well",
            "now: tests answer, agents answer, Windows memory NO READING (null)",
            "away: from 12:07 to 12:51 (44 min), not restarted",
            "battery: 61 %, charging, read 12:52",
            "watched: yes, last asked 12:52",
            "orders there now: none",
            "orders caught by the gap: 1",
            "- implementer gemini-helium-high, started 12:06, lost (its ap run is gone): run-lost",
            "other lost orders: none",
            "patches still on the PC: 1",
            "held: no",
            NOT_ASKED,
            "do: look why Windows gives no reading; read the caught orders",
        ]
    );
    let asked: Vec<&str> = e.f.tailscale_seen.iter().map(|w| w[0].as_str()).collect();
    assert_eq!(asked, ["ping", "ssh", "ping", "ssh"]);
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_the_first_line_has_five_forms() {
    let mut e = Evening::quiet("well");
    assert_eq!(
        e.lines(),
        [
            "pc: well",
            "now: tests answer, agents answer, Windows memory 5120 MB free",
            "away: not in the last 24 hours",
            "battery: 61 %, charging, read 12:52",
            "watched: yes, last asked 12:52",
            "orders there now: none",
            "orders caught by the gap: none",
            "other lost orders: none",
            "patches still on the PC: none",
            "held: no",
            NOT_ASKED,
            "do: nothing",
        ]
    );
    // As many authors as it may have: it is not broken, and it takes no further one.
    e.agents(14_000, 3);
    let lines = e.lines();
    assert_eq!(lines[0], "pc: busy");
    assert!(
        lines[1].starts_with(
            "now: tests answer, agents answer but TAKE NO AUTHOR (it has as many orders"
        ),
        "{lines:?}"
    );
    assert_eq!(lines.last().unwrap(), "do: wait until an order there ends");
    // What is broken goes before a wait, a hold before what is broken, and an absence before a hold.
    e.f.doors.remove(TESTS);
    assert_eq!(e.line("pc: "), "not well");
    e.held();
    assert_eq!(e.line("pc: "), "held");
    assert_eq!(
        e.line("held: "),
        "yes, 1 hold since 12:00 (its words: ap status --all)"
    );
    e.f.pings.clear();
    assert_eq!(e.line("pc: "), "away");
    // A hold on another host, or one that is over, holds nothing here.
    let mut e = Evening::quiet("other-hold");
    hold(
        &mut e.f,
        "h-a",
        "active",
        "2026-12-31T12:00:00Z",
        json!({"subject": oid("host", "cloud")}),
    );
    hold(
        &mut e.f,
        "h-b",
        "lifted",
        "2026-12-31T12:00:00Z",
        json!({"subject": oid("host", "pc")}),
    );
    assert_eq!(e.line("pc: "), "well");
}

type Fault = fn(&mut Evening);
/// Each thing that is not as it should be, and the line, or its beginning, that says so.
const FAULTS: [(&str, Fault, &str); 28] = [
    (
        "stopped",
        |e| e.contact(json!({"asked_at": "2026-12-31T11:52:00Z"})),
        "watched: NO, last asked 11:52",
    ),
    (
        "absent",
        |e| drop(e.f.files.remove(CONTACT)),
        "watched: NO, nothing is written down yet",
    ),
    (
        "broken",
        |e| drop(e.f.files.insert(CONTACT.into(), "{".into())),
        "watched: NO, what it wrote down cannot be read",
    ),
    (
        "nested",
        |e| drop(e.f.files.insert(CONTACT.into(), "[".repeat(16_000))),
        "watched: NO, what it wrote down cannot be read",
    ),
    (
        "forbidden",
        |e| e.f.forbidden = Some(CONTACT.into()),
        "watched: NO, what it wrote down cannot be read",
    ),
    (
        "ahead",
        |e| e.contact(json!({"asked_at": "2026-12-31T14:00:00Z"})),
        "watched: NO, last asked 14:00",
    ),
    (
        "no-answer-yet",
        |e| {
            let none = json!({"answered_at": null, "battery": null, "mains": null, "watching_since": "2026-12-31T12:51:00Z"});
            e.contact(none);
        },
        "battery: not known",
    ),
    (
        "unheard",
        |e| e.contact(json!({"answered_at": "2026-12-31T12:40:00Z"})),
        "away: from 12:40 until just now, or the battery guard gets no answer",
    ),
    (
        "no-mains",
        |e| e.contact(json!({"mains": false})),
        "battery: 61 %, NOT charging",
    ),
    (
        "nearly-empty",
        |e| e.contact(json!({"mains": false, "battery": 9})),
        "battery: 9 %, NOT charging",
    ),
    (
        "tests-silent",
        |e| e.f.doors.retain(|d| d != TESTS),
        "now: tests NO ANSWER, agents answer",
    ),
    (
        "tests-garbled",
        |e| e.f.tests_probe = "Welcome\n".into(),
        "now: tests NO ANSWER, agents answer",
    ),
    (
        "tests-memory",
        |e| e.tests(3_071),
        "now: tests answer but TAKE NOTHING (too little free memory, its Linux has 3071 MB)",
    ),
    (
        "agents-silent",
        |e| e.f.doors.retain(|d| d != AGENTS),
        "now: tests answer, agents NO ANSWER",
    ),
    (
        "agents-garbled",
        |e| e.f.agents_probe.truncate(30),
        "now: tests answer, agents NO ANSWER",
    ),
    (
        "agents-program",
        |e| e.f.agents_probe = e.f.agents_probe.replace("yes yes yes", "yes no yes"),
        "now: tests answer, agents answer but TAKE NOTHING (a program or its way to the network is missing)",
    ),
    (
        "agents-network",
        |e| e.f.agents_probe = e.f.agents_probe.replace("ready", "blocked"),
        "now: tests answer, agents answer but TAKE NOTHING (a program or its way to the network is missing)",
    ),
    (
        "author-memory",
        |e| e.agents(3_071, 0),
        "now: tests answer, agents answer but TAKE NO AUTHOR (too little free memory, its Linux has 3071 MB)",
    ),
    (
        "agents-memory",
        |e| e.agents(999, 0),
        "now: tests answer, agents answer but TAKE NOTHING (too little free memory",
    ),
    (
        "windows-floor",
        |e| e.windows("2026-12-31T12:52:00Z", json!(1_023)),
        "now: tests answer but TAKE NOTHING (too little free memory, its Linux has 14000 MB), agents answer but TAKE NO AUTHOR (too little",
    ),
    (
        "tailscale",
        |e| e.f.tailscale = false,
        "now: tests NOT ASKED, agents NOT ASKED, the network of this server (tailscale) DOES NOT WORK",
    ),
    (
        "windows-absent",
        |e| {
            let _ = std::fs::remove_file(e.dir.join("windows.json"));
        },
        "now: tests answer, agents answer, Windows memory NO READING (absent)",
    ),
    (
        "windows-stale",
        |e| e.windows("2026-12-31T12:00:00Z", json!(5120)),
        "now: tests answer, agents answer, Windows memory NO READING (stale)",
    ),
    (
        "store",
        |e| e.f.refuse = Some(("search", json!({"code": "store_failure"}))),
        "held: not known (the store does not answer)",
    ),
    (
        "runs",
        |e| e.f.refuse_search = Some(("run", json!({"code": "store_failure"}))),
        "other lost orders: not known (the store does not answer)",
    ),
    (
        "debt",
        |e| e.debt("two.json", "{"),
        "patches still on the PC: 0, and 1 not known (the file cannot be read)",
    ),
    (
        "record",
        |e| {
            let more = json!({"host": oid("host", "pc"), "record": "/invented/none.run.json"});
            run_object(
                &mut e.f,
                "run-unread",
                "running",
                "2026-12-31T12:45:00Z",
                more,
            );
        },
        "- implementer invented-model, started 12:45, not known whether it runs (its record cannot be read): run-unread",
    ),
    // No gap is known that could have caught it, and its `ap run` is gone.
    (
        "lost",
        |e| e.order("run-gone", "2026-12-31T12:41:00Z", 1, "running"),
        "- implementer invented-model, started 12:41, lost (its ap run is gone): run-gone",
    ),
];

// spec: specs/ap/status.md#R71
#[test]
fn r71_whatever_is_wrong_is_said_and_never_taken_for_well() {
    for (name, fault, said) in FAULTS {
        let mut e = Evening::quiet(name);
        fault(&mut e);
        let lines = e.lines();
        assert_eq!(lines[0], "pc: not well", "{name}: {lines:?}");
        assert!(
            lines.iter().any(|l| l.starts_with(said)),
            "{name}: {lines:?}"
        );
    }
    // Two at once: `lines` asks of each that it is not well when something is to be done, and the reverse.
    for (one, first, _) in FAULTS {
        for (two, second, _) in FAULTS {
            let mut e = Evening::quiet("two");
            first(&mut e);
            second(&mut e);
            assert_eq!(e.line("pc: "), "not well", "{one} and {two}");
        }
    }
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_well_is_said_exactly_when_the_placement_takes_work() {
    let pc = ap::check::all_hosts(&pc_policy()).unwrap().unwrap().pc;
    let (mut well, mut asked) = (0, 0);
    for tests in [500, 3_071, 3_072, 14_000] {
        for agents in [999, 1_000, 3_072, 9_216, 14_000] {
            for windows in [200, 1_023, 1_024, 5_120] {
                for stages in [0, 1, 3, 20] {
                    let mut e = Evening::quiet("grid");
                    e.tests(tests);
                    e.agents(agents, stages);
                    e.windows("2026-12-31T12:52:00Z", json!(windows));
                    let probe = ap::check::Probe {
                        cpus: 22,
                        load: "1.50".to_owned(),
                        wsl_mb: tests,
                        windows_mb: Some(windows),
                        windows_unknown: None,
                    };
                    // The rule of `ap run` (R58, R77), written down once more by hand: 3 authors, and for every
                    // order its memory beside that of those in flight.
                    let author = windows >= 1_024 && stages < 3 && (stages + 1) * 3_072 <= agents;
                    let reviewer = stages < 16 && stages * 3_072 + 1_000 <= agents;
                    let takes = ap::check::placement(&pc, &probe).is_none() && author && reviewer;
                    let word = e.line("pc: ");
                    assert_eq!(
                        word == "well",
                        takes,
                        "{tests} {agents} {windows} {stages}: {word}"
                    );
                    asked += 1;
                    well += u32::from(takes);
                }
            }
        }
    }
    assert!(well > 0 && well < asked / 2, "{well} of {asked}");
    // Places that are given here and not yet shown there count too, and so does an author of this minute.
    let mut e = Evening::quiet("places");
    e.place("a");
    e.place("b");
    assert_eq!(e.line("pc: "), "well");
    e.place("c");
    assert_eq!(e.line("pc: "), "busy");
    let mut e = Evening::quiet("orphan");
    std::fs::create_dir_all(e.dir.join("pc-places")).unwrap();
    std::fs::write(e.dir.join("pc-places/left"), "implementer").unwrap();
    assert_eq!(e.line("pc: "), "well");
    assert!(e.dir.join("pc-places/left").exists(), "it removes nothing");
    std::fs::write(e.dir.join("pc-author-placed"), format!("{EVENING}\n")).unwrap();
    assert_eq!(e.line("pc: "), "busy");
    std::fs::write(e.dir.join("pc-places"), "").unwrap_or_else(|_| {
        std::fs::remove_dir_all(e.dir.join("pc-places")).unwrap();
        std::fs::write(e.dir.join("pc-places"), "").unwrap();
    });
    assert_eq!(
        e.line("pc: "),
        "not well",
        "the places given here cannot be read"
    );
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_no_name_login_or_address_is_printed_from_any_field() {
    for private in [
        TESTS,
        "invented-tests",
        "Invented-Agents",
        "CHECKER",
        "stager",
        "x-stager-1",
        "100.64.0.7",
        "at-100.64.0.7.",
        "fd7a:115c:a1e0::1",
        "a@b",
        "two words",
        "/home/stager/x.run.json",
        "",
    ] {
        for field in ["role", "model", "record", "state", "key", "effect"] {
            let mut e = Evening::new("private");
            let mut more = json!({"host": oid("host", "pc"), "ended_at": "2026-12-31T12:30:00Z", "state": "failed"});
            let name = if field == "key" {
                private
            } else {
                "run-private"
            };
            if ["role", "model", "record", "state"].contains(&field) {
                more[field] = json!(private);
            }
            run_object(&mut e.f, name, "closed", "2026-12-31T12:05:00Z", more);
            if field == "effect" {
                let more =
                    json!({"subject": oid("host", "pc"), "effect": private, "until": private});
                hold(&mut e.f, "hold-pc", "active", "2026-12-31T12:00:00Z", more);
            }
            let lines = e.lines();
            assert_eq!(lines[6], "orders caught by the gap: 2", "{field} {private}");
            let hidden = lines[7].contains("(not shown)");
            assert_eq!(
                hidden,
                !["record", "effect"].contains(&field),
                "{field} {private}: {lines:?}"
            );
            assert!(
                private.is_empty() || !lines.join("\n").contains(private),
                "{field} {private}: {lines:?}"
            );
        }
    }
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_it_ends_within_90_seconds_when_every_call_hangs() {
    // The names answer or not, and the store fails or answers each question late.
    for (names, store) in [
        (true, None),
        (false, None),
        (true, Some(20)),
        (true, Some(8)),
    ] {
        let mut e = Evening::quiet("hang");
        e.f.hang = Some(std::time::Instant::now());
        e.f.slow_store = store.map(std::time::Duration::from_secs);
        if !names {
            e.f.pings.clear();
        }
        let v = execute(&mut e.f, None, &key("pc")).unwrap();
        assert!(text_of(&key("pc"), &v).starts_with("pc: not well\n"));
        let hung = e.f.hung.as_secs();
        assert!((50..=90).contains(&hung), "{names} {store:?}: {hung}");
    }
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_a_pc_that_is_away_is_asked_no_further_and_its_orders_are_named() {
    let mut e = Evening::new("away");
    e.f.pings.clear();
    e.contact(json!({"answered_at": "2026-12-31T12:07:30Z", "last_gap": null}));
    e.record(LOST, 77, "running");
    let lines = e.lines();
    assert_eq!(lines[0], "pc: away");
    assert_eq!(
        lines[1],
        "now: tests NO ANSWER, agents NO ANSWER, Windows memory NO READING (null)"
    );
    assert_eq!(lines[2], "away: since 12:07");
    let order = "- implementer gemini-helium-high, started 12:06, running: run-lost";
    assert_eq!(
        lines[5..9],
        [
            "orders there now: 1",
            order,
            "orders caught by the gap: 1",
            order
        ]
    );
    assert_eq!(
        lines.last().unwrap(),
        "do: look whether the PC is on and has network"
    );
    assert!(
        e.f.tailscale_seen.iter().all(|w| w[0] != "ssh"),
        "{:?}",
        e.f.tailscale_seen
    );
    // Nobody watched at the time: no start is invented.
    for (more, said) in [
        (
            json!({"watching_since": "2026-12-31T12:30:00Z"}),
            "since 12:30 or earlier",
        ),
        (
            json!({"asked_at": "2026-12-31T12:10:00Z"}),
            "now, since when is not known (last heard 12:07)",
        ),
    ] {
        e.contact(more);
        assert_eq!(e.line("away: "), said);
    }
    e.f.files.remove(CONTACT);
    assert_eq!(e.line("away: "), "now, since when is not known");
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_the_last_absence_is_told_as_far_as_it_was_watched() {
    let gap = |restarted: Value| json!({"from": "2026-12-30T23:30:00Z", "to": "2026-12-31T03:21:00Z", "restarted": restarted});
    for (more, said) in [
        (
            json!({"last_gap": gap(json!(true))}),
            "from 12-30 23:30 to 03:21 (3 h 51 min), restarted",
        ),
        (
            json!({"last_gap": gap(Value::Null)}),
            "from 12-30 23:30 to 03:21 (3 h 51 min), not known whether it restarted",
        ),
        (
            json!({"last_gap": gap(json!(false)), "watching_since": "2026-12-31T09:00:00Z"}),
            "from 12-30 23:30 to 03:21 (3 h 51 min), not restarted; not watched all the time until 09:00",
        ),
        (
            json!({"last_gap": gap(json!(false)), "asked_at": "2026-12-31T10:00:00Z"}),
            "from 12-30 23:30 to 03:21 (3 h 51 min), not restarted; not known since 10:00",
        ),
        (
            json!({"watching_since": "2026-12-31T09:00:00Z", "last_gap": null}),
            "not since 09:00; before that not known",
        ),
        (
            json!({"asked_at": "2026-12-31T10:00:00Z", "last_gap": null}),
            "not known since 10:00",
        ),
        // An absence that ended more than a day ago is none of today's.
        (
            json!({"last_gap": {"from": "2026-12-29T10:00:00Z", "to": "2026-12-29T12:00:00Z", "restarted": true}}),
            "not in the last 24 hours",
        ),
    ] {
        let mut e = Evening::quiet("absence");
        e.contact(more);
        assert_eq!(e.line("away: "), said);
    }
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_the_store_is_not_believed_about_a_run_whose_ap_run_is_gone() {
    let mut e = Evening::quiet("orders");
    e.order("lives", "2026-12-31T12:40:00Z", 77, "running");
    e.order("gone", "2026-12-31T12:41:00Z", 1, "running");
    e.order("ended", "2026-12-31T12:42:00Z", 1, "failed");
    // Lost days ago, and never closed in the store.
    e.order("old", "2026-12-28T09:00:00Z", 1, "running");
    let old = "- implementer invented-model, started 12-28 09:00, lost (its ap run is gone): old";
    let gone = "- implementer invented-model, started 12:41, lost (its ap run is gone): gone";
    assert_eq!(
        e.lines()[5..11],
        [
            "orders there now: 1",
            "- implementer invented-model, started 12:40, running: lives",
            "orders caught by the gap: none",
            "other lost orders: 2",
            old,
            gone,
        ]
    );
    // All are judged by their records when a gap may have caught them; what was lost days ago was not caught today.
    e.contact(json!({"last_gap": {"from": "2026-12-31T12:07:30Z", "to": "2026-12-31T12:51:38Z", "restarted": false}}));
    let lines = e.lines();
    assert_eq!(lines[7], "orders caught by the gap: 3");
    assert_eq!(lines[9], gone);
    assert_eq!(
        lines[10],
        "- implementer invented-model, started 12:42, failed: ended"
    );
    assert_eq!(lines[11..13], ["other lost orders: 1", old]);
    // The runs are asked by required properties only.
    let asked: Vec<&Value> = e.f.calls.iter().map(|c| &c.1["where"]["all"]).collect();
    assert_eq!(asked[1], &json!([{"eq": ["status", "running"]}]));
    assert_eq!(
        asked.last().unwrap(),
        &&json!([{"ge": ["started_at", "2026-12-30T12:07:30Z"]}])
    );
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_the_key_goes_on_without_a_pc_in_the_policy_and_a_broken_policy_is_refused() {
    let mut e = Evening::quiet("policy");
    for call in [
        Call::KeyFull("pc".into()),
        Call::KeyAll("pc".into()),
        key("cloud"),
    ] {
        assert_eq!(refusal(&mut e.f, &call).code, "unknown_key");
    }
    for policy in [Some("{}"), None] {
        e.f.files.remove(POLICY);
        if let Some(p) = policy {
            e.f.files.insert(POLICY.to_owned(), p.to_owned());
        }
        assert_eq!(refusal(&mut e.f, &key("pc")).code, "unknown_key");
    }
    for broken in ["{", r#"{"hosts": {"pc": {"ssh": "no login"}}}"#] {
        e.f.files.insert(POLICY.to_owned(), broken.to_owned());
        assert_eq!(refusal(&mut e.f, &key("pc")).code, "policy_invalid");
        // Any other key is answered without the policy.
        assert_eq!(refusal(&mut e.f, &key("cloud")).code, "unknown_key");
    }
    assert!(e.f.tailscale_seen.is_empty());
}

// spec: specs/ap/status.md#R71
#[test]
fn r71_the_command_prints_plain_lines_and_ends_0_when_nothing_answers() {
    let e = Evening::quiet("command");
    let policy = e.dir.join("policy.json");
    std::fs::write(&policy, pc_policy().to_string()).unwrap();
    for args in [vec!["status", "pc"], vec!["status", "pc", "--text"]] {
        // `PATH` names no program: neither `tailscale` nor the store answers.
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(&args)
            .env("PATH", "/nonexistent")
            .env("AP_CALLS_LOG", "")
            .env("AP_POLICY_FILE", &policy)
            .env("AP_BATTERY_STATE_DIR", e.dir.join("none"))
            .env("AP_PC_MEMORY_FILE", e.dir.join("none.json"))
            .env("AP_EGRESS_LOG", e.dir.join("egress.jsonl"))
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert!(
            said.starts_with("pc: not well\nnow: tests NOT ASKED, agents NOT ASKED, "),
            "{said}"
        );
        assert!(
            said.contains("\nheld: not known (the store does not answer)\n"),
            "{said}"
        );
    }
}
