//! `ap program status` and `ap lead start` (`specs/ap/program.md` R1 to R10) against fakes: a store
//! answering `get` and `search` from objects held in memory, `herdr` answering from a queue, the
//! policy and the kernel's UUID as files of the fake, and for the command itself a fake `ont` on
//! `PATH` in a scratch directory.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Failure, Reply, System};
use ap::{lead, program};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU32, Ordering},
};

static NEXT: AtomicU32 = AtomicU32::new(0);
const STORE: &str = "/invented/scratch/store";
const POLICY: &str = "/invented/policy.json";
const UUID: &str = "0f1e2d3c-4b5a-4968-8778-a6b5c4d3e2f1";
const SECRET: &str = "invented-secret-value-never-printed";

fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type": kind, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key})
}
fn reply(success: bool, v: &Value) -> Answer {
    let bytes = serde_json::to_vec(v).unwrap();
    Ok(Reply {
        success,
        exit: Some(if success { 0 } else { 1 }),
        stdout: bytes.clone(),
        bytes,
    })
}
fn fields(o: &Value) -> Value {
    o.as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
        .collect::<serde_json::Map<_, _>>()
        .into()
}
fn words(a: &[&str]) -> Vec<OsString> {
    a.iter().map(OsString::from).collect()
}

struct F {
    objects: BTreeMap<(String, String), Value>,
    files: BTreeMap<String, Vec<u8>>,
    env: Vec<(String, String)>,
    calls: Vec<(String, Vec<String>, Value)>,
    reads: std::cell::RefCell<Vec<String>>,
    herdr: VecDeque<Answer>,
    refuse: Option<&'static str>,
    unqualified: Option<&'static str>,
}

impl F {
    fn new() -> Self {
        let mut files = BTreeMap::new();
        files.insert(
            "/proc/sys/kernel/random/uuid".to_owned(),
            format!("{UUID}\n").into_bytes(),
        );
        files.insert(POLICY.to_owned(), policy(&json!(null)).into_bytes());
        Self {
            objects: BTreeMap::new(),
            files,
            env: vec![("INVENTED_TOKEN".into(), SECRET.into())],
            calls: vec![],
            reads: std::cell::RefCell::new(vec![]),
            herdr: VecDeque::new(),
            refuse: None,
            unqualified: None,
        }
    }
    fn put(&mut self, kind: &str, key: &str, o: Value) {
        self.objects.insert((kind.into(), key.into()), o);
    }
    fn ont_calls(&self) -> Vec<String> {
        let ont = self.calls.iter().filter(|c| c.0 == "ont");
        ont.map(|c| c.1[0].clone()).collect()
    }
    fn herdr_calls(&self) -> Vec<Vec<String>> {
        let herdr = self.calls.iter().filter(|c| c.0 == "herdr");
        herdr.map(|c| c.1.clone()).collect()
    }
    fn ok(result: Value) -> Answer {
        reply(true, &json!({"status": "ok", "now": 1, "result": result}))
    }
    fn search(&self, b: &Value) -> Answer {
        let kind = b["object_type"].as_str().unwrap();
        let all = b["where"]["all"].as_array().unwrap();
        let holds = |o: &Value| {
            all.iter().all(|c| match (c.get("eq"), c.get("in")) {
                (Some(e), _) => o[e[0].as_str().unwrap()] == e[1],
                (_, Some(i)) => i[1]
                    .as_array()
                    .unwrap()
                    .contains(&o[i[0].as_str().unwrap()]),
                _ => panic!("filter {c}"),
            })
        };
        let found: Vec<Value> = self
            .objects
            .iter()
            .filter(|((k, _), o)| k == kind && holds(o))
            .map(|((k, key), o)| json!({"id": oid(k, key), "head": {"fields": fields(o)}}))
            .collect();
        // Two objects a page, so every list is read over its pages.
        let from: usize = b["continuation"].as_str().map_or(0, |c| c.parse().unwrap());
        let to = (from + 2).min(found.len());
        let next = (to < found.len()).then(|| to.to_string());
        let qualified = self.unqualified != Some(kind);
        Self::ok(
            json!({"basis": {"qualified": qualified}, "objects": found[from..to], "continuation": next}),
        )
    }
    fn get(&self, b: &Value) -> Answer {
        let kind = b["id"]["object_type"].as_str().unwrap();
        let key = b["id"]["native_key"].as_str().unwrap();
        let Some(o) = self.objects.get(&(kind.to_owned(), key.to_owned())) else {
            return reply(false, &json!({"status": "refused", "code": "unavailable"}));
        };
        Self::ok(
            json!({"objects": [{"id": b["id"], "head": "r#1", "observations": [{"revision": "r#1", "fields": fields(o)}]}]}),
        )
    }
}

impl System for F {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        self.calls
            .push((program.to_owned(), args.to_vec(), input.clone()));
        match program {
            "ont" => {
                let at = args.iter().position(|a| a == "--store").unwrap();
                assert_eq!(args[at + 1], STORE, "the store given");
                if self.refuse == Some(args[0].as_str()) {
                    return reply(
                        false,
                        &json!({"status": "refused", "code": "store_unavailable"}),
                    );
                }
                match args[0].as_str() {
                    "get" => self.get(input),
                    "search" => self.search(input),
                    "fn" => reply(
                        false,
                        &json!({"status": "refused", "code": "unknown_function"}),
                    ),
                    other => panic!("ont {other}: the verbs only read"),
                }
            }
            "herdr" => self.herdr.pop_front().expect("an answer of herdr"),
            other => panic!("{other} is never called"),
        }
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.reads.borrow_mut().push(path.to_owned());
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn cwd(&self) -> std::io::Result<PathBuf> {
        Ok(PathBuf::from("/invented/worktree"))
    }
}

/// A policy with the model lists and, when `roles` is not null, the member `roles`.
fn policy(roles: &Value) -> String {
    let mut p = json!({"models": {
        "allowed": ["gemini-4-neon-high", "opus", "invented-contributor"],
        "never": ["*-contributor"]}});
    if !roles.is_null() {
        p["roles"] = roles.clone();
    }
    p.to_string()
}

fn program_fixture() -> F {
    let mut f = F::new();
    let wave = |state: &str, priority: i64, heading: &str| {
        json!({"intent": oid("intent", "invented-intent"), "number": 3, "priority": priority,
            "state": state, "design_path": "docs/design.md", "design_heading": heading,
            "lead_session": "s-1", "lead_lease_until": "2026-12-20T00:00:00Z", "limits": "6 units"})
    };
    f.put("wave", "w-run-b", wave("running", 2, "Run B"));
    f.put("wave", "w-run-a", wave("running", 1, "Run A"));
    f.put("wave", "w-plan", wave("planned", 5, "Plan"));
    f.put("wave", "w-block", wave("blocked", 4, "Block"));
    f.put("wave", "w-done", wave("done", 0, "Done"));
    let question = |to: &str, state: &str, asked: &str| {
        json!({"to": to, "state": state, "class": "decision", "from": "lead",
            "text": "Which one?\nSay.", "wave": oid("wave", "w-run-a"), "asked_at": asked})
    };
    f.put(
        "question",
        "q-user-2",
        question("user", "open", "2026-12-02T00:00:00Z"),
    );
    f.put(
        "question",
        "q-user-1",
        question("user", "open", "2026-12-01T00:00:00Z"),
    );
    f.put(
        "question",
        "q-lead",
        question("design_lead", "open", "2026-12-03T00:00:00Z"),
    );
    f.put(
        "question",
        "q-answered",
        question("user", "answered", "2026-12-01T00:00:00Z"),
    );
    let request = |status: &str, route: &str| {
        json!({"status": status, "route": route, "kind": "order", "topic": "t",
            "reading": "Do it.", "said_at": "2026-12-01T00:00:00Z", "session": "s-2"})
    };
    f.put("request", "act-rq-1", request("current", "unrouted"));
    f.put("request", "act-rq-2", request("current", "intent"));
    f.put("request", "act-rq-3", request("superseded", "unrouted"));
    let hold = |status: &str| {
        json!({"status": status, "effect": "no merge", "until": "the fix", "scope": "all",
            "set_at": "2026-12-01T00:00:00Z", "subject": oid("unit", "u-1")})
    };
    f.put("hold", "act-h-1", hold("active"));
    f.put("hold", "act-h-2", hold("lifted"));
    let pool = |priority: i64| {
        json!({"provider": "invented", "pool_kind": "rolling_5h", "remaining_pct": 40,
            "priority": priority, "updated_at": "2026-12-01T00:00:00Z"})
    };
    f.put("credit_pool", "quota-b", pool(2));
    f.put("credit_pool", "quota-a", pool(1));
    let finding = |severity: &str, state: &str, seen: &str| {
        json!({"severity": severity, "state": state, "kind": "drift", "detector": "watch:x",
            "summary": "Fix it.", "last_seen_at": seen, "subject": oid("intent", "invented-intent")})
    };
    f.put(
        "finding",
        "f-act-old",
        finding("act", "open", "2026-12-01T00:00:00Z"),
    );
    f.put(
        "finding",
        "f-act-new",
        finding("act", "open", "2026-12-05T00:00:00Z"),
    );
    f.put(
        "finding",
        "f-urgent",
        finding("urgent", "open", "2026-12-01T00:00:00Z"),
    );
    f.put(
        "finding",
        "f-info",
        finding("info", "open", "2026-12-01T00:00:00Z"),
    );
    f.put(
        "finding",
        "f-closed",
        finding("urgent", "closed", "2026-12-01T00:00:00Z"),
    );
    f
}

fn keys(v: &Value, member: &str) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|r| r[member].as_str().unwrap().to_owned())
        .collect()
}

// spec: specs/ap/program.md#R1
#[test]
fn r1_the_forms_and_their_refusals() {
    assert_eq!(
        program::parse(&words(&["status", "--text", "--store", STORE])).unwrap(),
        program::Args {
            store: Some(STORE.into()),
            text: true
        }
    );
    for bad in [
        &[][..],
        &["state"][..],
        &["status", "--store", "relative"][..],
        &["status", "--text", "--text"][..],
        &["status", "--store"][..],
        &["status", "extra"][..],
    ] {
        let e = program::parse(&words(bad)).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }
    let a = lead::parse(&words(&[
        "start", "--wave", "w-1", "--model", "opus", "--cli", "claude",
    ]))
    .unwrap();
    assert_eq!(a.role, "execution_lead", "the default role");
    assert!(!a.dry_run && a.account.is_none() && a.store.is_none() && a.policy.is_none());
    let a = lead::parse(&words(&[
        "start",
        "--cli",
        "agy",
        "--model",
        "m",
        "--wave",
        "w",
        "--account",
        "/acct/b",
        "--role",
        "program_lead",
        "--dry-run",
        "--store",
        STORE,
        "--policy",
        POLICY,
    ]))
    .unwrap();
    assert_eq!(
        (a.account.as_deref(), a.role.as_str(), a.dry_run),
        (Some("/acct/b"), "program_lead", true)
    );
    let base = ["start", "--cli", "claude", "--model", "opus", "--wave", "w"];
    for extra in [
        &["--role", "lead"][..],
        &["--account", "relative"][..],
        &["--account", "/a/../b"][..],
        &["--account", "/a/"][..],
        &["--store", "relative"][..],
        &["--policy", "relative"][..],
        &["--dry-run", "--dry-run"][..],
        &["--cli", "agy"][..],
        &["--unknown"][..],
        &["--role"][..],
    ] {
        let mut w: Vec<&str> = base.to_vec();
        w.extend(extra);
        let e = lead::parse(&words(&w)).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{extra:?}");
    }
    for missing in [
        &["start", "--cli", "claude", "--model", "opus"][..],
        &["start", "--cli", "claude", "--wave", "w"][..],
        &["start", "--model", "opus", "--wave", "w"][..],
        &["begin", "--cli", "claude", "--model", "opus", "--wave", "w"][..],
        &[
            "start", "--cli", "claude", "--model", "opus", "--wave", "-w",
        ][..],
    ] {
        let e = lead::parse(&words(missing)).unwrap_err();
        assert_eq!(e.code, "usage", "{missing:?}");
    }
}

// spec: specs/ap/program.md#R2
#[test]
fn r2_the_overview_reads_every_list_and_writes_nothing() {
    let mut f = program_fixture();
    let v = program::status(&mut f, Some(STORE)).unwrap();
    assert!(f.ont_calls().iter().all(|c| c == "search"), "reads only");
    assert_eq!(keys(&v["waves"]["running"], "wave"), ["w-run-a", "w-run-b"]);
    assert_eq!(keys(&v["waves"]["planned"], "wave"), ["w-plan"]);
    assert_eq!(keys(&v["waves"]["blocked"], "wave"), ["w-block"]);
    let w = &v["waves"]["running"][0];
    assert_eq!(
        (&w["intent"], &w["design_heading"], &w["limits"]),
        (
            &json!("invented-intent"),
            &json!("Run A"),
            &json!("6 units")
        )
    );
    assert_eq!(
        keys(&v["questions"]["user"], "question"),
        ["q-user-1", "q-user-2"]
    );
    assert_eq!(keys(&v["questions"]["design_lead"], "question"), ["q-lead"]);
    assert_eq!(v["questions"]["user"][0]["wave"], "w-run-a");
    assert_eq!(keys(&v["requests"], "request"), ["act-rq-1"]);
    assert_eq!(keys(&v["holds"], "hold"), ["act-h-1"]);
    assert_eq!(
        v["holds"][0]["subject"],
        json!({"type": "unit", "key": "u-1"})
    );
    assert_eq!(keys(&v["credit_pools"], "pool"), ["quota-a", "quota-b"]);
    assert_eq!(
        keys(&v["findings"], "finding"),
        ["f-urgent", "f-act-new", "f-act-old"]
    );
    assert_eq!(
        v["counts"],
        json!({"waves": {"running": 2, "planned": 1, "blocked": 1},
            "questions": {"design_lead": 1, "user": 2}, "requests": 1, "holds": 1,
            "credit_pools": 2, "findings": {"urgent": 1, "act": 2}})
    );
    // The filters as sent: the states, the targets and the severities of R2.
    let filters: Vec<(String, Value)> = f
        .calls
        .iter()
        .filter(|c| c.0 == "ont" && c.2["continuation"].is_null())
        .map(|c| {
            (
                c.2["object_type"].as_str().unwrap().to_owned(),
                c.2["where"]["all"].clone(),
            )
        })
        .collect();
    assert_eq!(
        filters,
        [
            (
                "wave".into(),
                json!([{"in": ["state", ["running", "planned", "blocked"]]}])
            ),
            (
                "question".into(),
                json!([{"eq": ["state", "open"]}, {"in": ["to", ["design_lead", "user"]]}])
            ),
            (
                "request".into(),
                json!([{"eq": ["status", "current"]}, {"eq": ["route", "unrouted"]}])
            ),
            ("hold".into(), json!([{"eq": ["status", "active"]}])),
            ("credit_pool".into(), json!([])),
            (
                "finding".into(),
                json!([{"eq": ["state", "open"]}, {"in": ["severity", ["urgent", "act"]]}])
            ),
        ]
    );
}

// spec: specs/ap/program.md#R2
#[test]
fn r2_a_refusal_or_an_unqualified_page_names_the_list() {
    let mut f = program_fixture();
    f.refuse = Some("search");
    let e = program::status(&mut f, Some(STORE)).unwrap_err();
    assert_eq!(
        (ap::store::code(&e).as_str(), e.field.as_str()),
        ("store_unavailable", "waves")
    );
    let mut f = program_fixture();
    f.unqualified = Some("credit_pool");
    let e = program::status(&mut f, Some(STORE)).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str()),
        ("store_answer_unqualified", "credit_pools")
    );
}

// spec: specs/ap/program.md#R3
#[test]
fn r3_the_text_overview_is_a_line_of_counts_then_a_line_a_row() {
    let mut f = program_fixture();
    let long = "x".repeat(400);
    f.put(
        "finding",
        "f-long",
        json!({"severity": "urgent", "state": "open", "kind": "note", "detector": "d",
            "summary": long, "last_seen_at": "2026-12-09T00:00:00Z"}),
    );
    let v = program::status(&mut f, Some(STORE)).unwrap();
    let text = program::text_of(&v);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "program waves running=2 planned=1 blocked=1 questions design_lead=1 user=2 requests=1 holds=1 findings urgent=2 act=2 credit_pools=2"
    );
    let firsts: Vec<String> = lines[1..]
        .iter()
        .map(|l| l.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(
        firsts,
        [
            "wave w-run-a",
            "wave w-run-b",
            "wave w-plan",
            "wave w-block",
            "question q-lead",
            "question q-user-1",
            "question q-user-2",
            "request act-rq-1",
            "hold act-h-1",
            "finding f-long",
            "finding f-urgent",
            "finding f-act-new",
            "finding f-act-old",
            "pool quota-a",
            "pool quota-b",
        ]
    );
    assert!(
        text.contains(
            "question q-user-1 to=user class=decision wave=w-run-a unit=- due=-: Which one? Say.\n"
        ),
        "{text}"
    );
    assert!(text.contains("hold act-h-1 subject=unit:u-1 until=the fix: no merge\n"));
    let long_line = lines
        .iter()
        .find(|l| l.starts_with("finding f-long"))
        .unwrap();
    assert!(
        long_line.ends_with(&format!(": {}", "x".repeat(160))),
        "cut to 160 bytes"
    );
}

fn lead_args(cli: &str, model: &str, more: &[&str]) -> lead::StartArgs {
    let mut w = vec![
        "start", "--cli", cli, "--model", model, "--wave", "w-1", "--store", STORE, "--policy",
        POLICY,
    ];
    w.extend(more);
    lead::parse(&words(&w)).unwrap()
}
fn lead_fixture() -> F {
    let mut f = F::new();
    f.put(
        "wave",
        "w-1",
        json!({"intent": oid("intent", "invented-intent"), "state": "running", "number": 1, "priority": 1}),
    );
    f
}
fn refusal(f: &mut F, a: &lead::StartArgs) -> Failure {
    lead::start(f, a).unwrap_err()
}

// spec: specs/ap/program.md#R4
#[test]
fn r4_codex_and_any_other_cli_are_refused_before_any_read() {
    for cli in ["codex", "grok", "Claude"] {
        let mut f = lead_fixture();
        let e = refusal(&mut f, &lead_args(cli, "opus", &["--dry-run"]));
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail),
            ("unsupported_cli", "cli", &json!(cli))
        );
        assert!(f.calls.is_empty() && f.reads.borrow().is_empty(), "{cli}");
    }
}

// spec: specs/ap/program.md#R5
#[test]
fn r5_the_policy_holds_the_model_and_gives_the_profile() {
    let mut f = lead_fixture();
    f.files.remove(POLICY);
    let e = refusal(&mut f, &lead_args("claude", "opus", &["--dry-run"]));
    assert_eq!((e.code, e.field.as_str()), ("policy_absent", "policy"));
    f.files.insert(POLICY.into(), b"[1]".to_vec());
    let e = refusal(&mut f, &lead_args("claude", "opus", &["--dry-run"]));
    assert_eq!((e.code, e.field.as_str()), ("policy_invalid", "policy"));
    f.files.insert(POLICY.into(), b"{".to_vec());
    let e = refusal(&mut f, &lead_args("claude", "opus", &["--dry-run"]));
    assert_eq!(e.code, "policy_invalid");

    let mut f = lead_fixture();
    for model in ["sonnet", "invented-contributor"] {
        let e = refusal(&mut f, &lead_args("agy", model, &["--dry-run"]));
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail),
            ("model_not_allowed", "model", &json!(model))
        );
    }
    assert!(f.ont_calls().is_empty(), "the store is not read");

    // The defaults of each role.
    for (role, window) in [
        ("execution_lead", 400_000),
        ("exception_lead", 200_000),
        ("program_lead", 850_000),
    ] {
        let p = lead::default_profile(role);
        assert_eq!((p.context_window, p.compact_at), (window, 0.9));
        let mut f = lead_fixture();
        let v = lead::start(
            &mut f,
            &lead_args("claude", "opus", &["--dry-run", "--role", role]),
        )
        .unwrap();
        assert_eq!(v["profile"]["source"], "default");
        assert_eq!(v["profile"]["context_window"], window);
        assert_eq!(
            v["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"],
            window.to_string()
        );
        assert_eq!(v["env"]["CLAUDE_AUTOCOMPACT_PCT_OVERRIDE"], "90");
    }

    // The policy's role.
    let roles = json!({"exception_lead": {"context_window": 300000, "compact_at": 0.75,
        "denied_tools": ["WebFetch", "Monitor"], "limits": "two units", "effort": "medium"}});
    let mut f = lead_fixture();
    f.files.insert(POLICY.into(), policy(&roles).into_bytes());
    let a = lead_args("claude", "opus", &["--dry-run", "--role", "exception_lead"]);
    let v = lead::start(&mut f, &a).unwrap();
    assert_eq!(
        v["profile"],
        json!({"source": "policy", "context_window": 300000, "compact_at": 0.75,
            "denied_tools": ["WebFetch", "Monitor"], "limits": "two units", "effort": "medium"})
    );
    assert_eq!(v["env"]["CLAUDE_CODE_AUTO_COMPACT_WINDOW"], "300000");
    assert_eq!(v["env"]["CLAUDE_AUTOCOMPACT_PCT_OVERRIDE"], "75");
    let argv = v["argv"].as_array().unwrap();
    assert_eq!(
        argv[..7],
        [
            json!("claude"),
            json!("--model"),
            json!("opus"),
            json!("--effort"),
            json!("medium"),
            json!("--disallowedTools"),
            json!("WebFetch,Monitor")
        ]
    );
    assert!(argv[7].as_str().unwrap().contains("two units"));
    // Another role of the same policy keeps its defaults.
    let v = lead::start(&mut f, &lead_args("claude", "opus", &["--dry-run"])).unwrap();
    assert_eq!(v["profile"]["source"], "default");

    // A malformed `roles` is the reader's refusal.
    let mut f = lead_fixture();
    let bad = json!({"execution_lead": {"context_window": 10}});
    f.files.insert(POLICY.into(), policy(&bad).into_bytes());
    let e = refusal(&mut f, &lead_args("claude", "opus", &["--dry-run"]));
    assert_eq!((e.code, e.field.as_str()), ("policy_invalid", "policy"));
    assert!(f.ont_calls().is_empty());
}

// spec: specs/ap/program.md#R6
#[test]
fn r6_the_wave_must_be_open() {
    let mut f = lead_fixture();
    let a = lead::parse(&words(&[
        "start",
        "--cli",
        "agy",
        "--model",
        "gemini-4-neon-high",
        "--wave",
        "w-none",
        "--store",
        STORE,
        "--policy",
        POLICY,
        "--dry-run",
    ]))
    .unwrap();
    let e = refusal(&mut f, &a);
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail),
        ("unknown_wave", "wave", &json!("w-none"))
    );
    f.put("wave", "w-1", json!({"state": "done"}));
    let e = refusal(
        &mut f,
        &lead_args("agy", "gemini-4-neon-high", &["--dry-run"]),
    );
    assert_eq!((e.code, e.field.as_str()), ("wave_done", "wave"));
    f.refuse = Some("get");
    let e = refusal(
        &mut f,
        &lead_args("agy", "gemini-4-neon-high", &["--dry-run"]),
    );
    assert_eq!(
        (ap::store::code(&e).as_str(), e.field.as_str()),
        ("store_unavailable", "wave")
    );
}

// spec: specs/ap/program.md#R7
#[test]
fn r7_the_agy_launch_always_names_the_host_gh_and_git_files() {
    let mut f = lead_fixture();
    let v = lead::start(
        &mut f,
        &lead_args("agy", "gemini-4-neon-high", &["--dry-run"]),
    )
    .unwrap();
    assert_eq!(
        v["env"],
        json!({"HOME": "/root/.agy-accounts/a", "GH_CONFIG_DIR": "/root/.config/gh",
            "GIT_CONFIG_GLOBAL": "/root/.gitconfig", "AGY_CLI_DISABLE_AUTO_UPDATE": "true",
            "AP_SESSION_ID": UUID})
    );
    let argv = v["argv"].as_array().unwrap();
    assert_eq!(
        argv[..4],
        [
            json!("agy"),
            json!("--model"),
            json!("gemini-4-neon-high"),
            json!("--prompt-interactive")
        ]
    );
    assert_eq!(argv.len(), 5, "the prompt last, after --prompt-interactive");
    let prompt = argv[4].as_str().unwrap();
    assert_eq!(prompt, v["prompt"]);
    assert!(prompt.contains("execution_lead") && prompt.contains("w-1"));
    assert!(prompt.contains(&format!("`ap wave brief w-1 --text --store {STORE}`")));
    assert_eq!(v["profile"]["effort"], Value::Null);

    let more = ["--dry-run", "--account", "/invented/accounts/b"];
    let v = lead::start(&mut f, &lead_args("agy", "gemini-4-neon-high", &more)).unwrap();
    assert_eq!(v["env"]["HOME"], "/invented/accounts/b");
    assert_eq!(v["env"]["GH_CONFIG_DIR"], "/root/.config/gh");
    assert_eq!(v["env"]["GIT_CONFIG_GLOBAL"], "/root/.gitconfig");
}

// spec: specs/ap/program.md#R7
#[test]
fn r7_the_claude_launch_and_no_variable_of_the_caller() {
    let mut f = lead_fixture();
    let v = lead::start(&mut f, &lead_args("claude", "opus", &["--dry-run"])).unwrap();
    assert_eq!(
        v["env"],
        json!({"CLAUDE_CODE_AUTO_COMPACT_WINDOW": "400000", "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE": "90",
            "DISABLE_AUTOUPDATER": "1", "AP_SESSION_ID": UUID})
    );
    let argv = v["argv"].as_array().unwrap();
    assert_eq!(
        argv[..5],
        [
            json!("claude"),
            json!("--model"),
            json!("opus"),
            json!("--effort"),
            json!("high")
        ]
    );
    assert_eq!(argv.len(), 6);
    let more = ["--dry-run", "--account", "/invented/accounts/c"];
    let v = lead::start(&mut f, &lead_args("claude", "opus", &more)).unwrap();
    assert_eq!(v["env"]["CLAUDE_CONFIG_DIR"], "/invented/accounts/c");
    assert!(!v.to_string().contains(SECRET), "no variable of the caller");
    assert!(!v.to_string().contains("INVENTED_TOKEN"));
}

// spec: specs/ap/program.md#R8
#[test]
fn r8_the_dry_run_prints_the_plan_and_starts_nothing() {
    let mut f = lead_fixture();
    f.env.push(("HERDR_ENV".into(), "1".into()));
    let v = lead::start(
        &mut f,
        &lead_args("agy", "gemini-4-neon-high", &["--dry-run"]),
    )
    .unwrap();
    let mut members: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    members.sort_unstable();
    assert_eq!(
        members,
        [
            "argv", "brief", "cli", "dry_run", "env", "label", "model", "profile", "prompt",
            "role", "session", "status", "wave"
        ]
    );
    assert_eq!(
        (&v["status"], &v["dry_run"], &v["session"], &v["label"]),
        (
            &json!("planned"),
            &json!(true),
            &json!(UUID),
            &json!("lead-w-1")
        )
    );
    assert_eq!(
        v["brief"],
        json!({"command": ["ap", "wave", "brief", "w-1", "--text", "--store", STORE],
            "intent": "invented-intent", "state": "running"})
    );
    assert!(f.herdr_calls().is_empty(), "nothing started");
    assert_eq!(
        f.ont_calls(),
        ["get", "fn"],
        "one read of the wave plus best-effort sql_pool_daily_share"
    );
}

// spec: specs/ap/program.md#R9
#[test]
fn r9_the_launch_opens_one_tab_and_runs_the_cli_there() {
    let mut f = lead_fixture();
    let e = refusal(&mut f, &lead_args("agy", "gemini-4-neon-high", &[]));
    assert_eq!((e.code, e.field.as_str()), ("herdr_unavailable", "herdr"));
    assert!(f.herdr_calls().is_empty());

    let mut f = lead_fixture();
    f.env.push(("HERDR_ENV".into(), "1".into()));
    f.herdr.push_back(reply(
        true,
        &json!({"result": {"tab": {"tab_id": "w1:t7"}, "root_pane": {"pane_id": "w1:p9"}}}),
    ));
    f.herdr.push_back(reply(true, &json!({"result": {}})));
    let v = lead::start(&mut f, &lead_args("agy", "gemini-4-neon-high", &[])).unwrap();
    assert_eq!(
        (&v["status"], &v["tab"], &v["pane"]),
        (&json!("started"), &json!("w1:t7"), &json!("w1:p9"))
    );
    let calls = f.herdr_calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        [
            "tab",
            "create",
            "--cwd",
            "/invented/worktree",
            "--label",
            "lead-w-1",
            "--no-focus"
        ]
    );
    assert_eq!(calls[1][..3], ["pane", "run", "w1:p9"]);
    let line = &calls[1][3];
    let start = format!(
        "env 'AGY_CLI_DISABLE_AUTO_UPDATE=true' 'AP_SESSION_ID={UUID}' 'GH_CONFIG_DIR=/root/.config/gh' 'GIT_CONFIG_GLOBAL=/root/.gitconfig' 'HOME=/root/.agy-accounts/a' 'agy' "
    );
    assert!(line.starts_with(&start), "{line}");
    assert!(
        line.contains(" 'agy' '--model' 'gemini-4-neon-high' '--prompt-interactive' '"),
        "{line}"
    );
    assert_eq!(lead::command_line(&v), *line);

    // A failed call of herdr.
    let mut f = lead_fixture();
    f.env.push(("HERDR_ENV".into(), "1".into()));
    f.herdr.push_back(reply(false, &json!({"error": "no"})));
    let e = refusal(&mut f, &lead_args("claude", "opus", &[]));
    assert_eq!((e.code, e.field.as_str()), ("herdr_failed", "herdr"));
    assert_eq!(f.herdr_calls().len(), 1);
    let mut f = lead_fixture();
    f.env.push(("HERDR_ENV".into(), "1".into()));
    f.herdr.push_back(reply(true, &json!({"result": {}})));
    let e = refusal(&mut f, &lead_args("claude", "opus", &[]));
    assert_eq!(e.code, "herdr_failed", "no pane in the answer");

    assert_eq!(lead::label("Wave.3a/X"), "lead-wave-3a-x");
    assert_eq!(lead::label(&"w".repeat(60)).len(), 32);
    assert_eq!(lead::quote("it's"), r"'it'\''s'");
}

// spec: specs/ap/program.md#R10
#[test]
fn r10_no_input_to_a_running_session() {
    let source = include_str!("../src/lead.rs");
    for word in ["\"prompt\", \"", "send-keys", "\"agent\"", "\"wait\""] {
        assert!(!source.contains(word), "lead.rs names {word}");
    }
    let source = include_str!("../src/program.rs");
    for word in [".call(", "\"ont\"", "apply", "std::fs"] {
        assert!(!source.contains(word), "program.rs names {word}");
    }
}

/// A scratch directory with a fake `ont` that answers every call with `answer`, and a policy file.
fn scratch(answer: &Value) -> PathBuf {
    let t = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "ap-program-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&t);
    std::fs::create_dir_all(t.join("bin")).unwrap();
    let ont = t.join("bin/ont");
    let script = format!("#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{answer}'\n");
    std::fs::write(&ont, script).unwrap();
    std::fs::set_permissions(&ont, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(t.join("policy.json"), policy(&json!(null))).unwrap();
    t
}
fn ap(t: &Path, args: &[&str], stdout: Stdio) -> std::process::Output {
    let path = format!("{}:/usr/bin:/bin", t.join("bin").display());
    Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(args)
        .env_clear()
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

// spec: specs/ap/program.md#R8
// spec: specs/ap/program.md#R10
#[test]
fn r8_r10_the_command_answers_on_stdout_refuses_on_stderr_and_exits_4_on_a_failed_write() {
    let wave = json!({"intent": {"kind": "value", "value": oid("intent", "i")}, "state": {"kind": "value", "value": "planned"}});
    let answer = json!({"status": "ok", "result": {"objects": [{"id": oid("wave", "w-1"), "head": "r#1",
        "observations": [{"revision": "r#1", "fields": wave}]}]}});
    let t = scratch(&answer);
    let policy = t.join("policy.json");
    let policy = policy.to_str().unwrap();
    let args = [
        "lead",
        "start",
        "--cli",
        "agy",
        "--model",
        "gemini-4-neon-high",
        "--wave",
        "w-1",
        "--dry-run",
        "--store",
        STORE,
        "--policy",
        policy,
    ];
    let out = ap(&t, &args, Stdio::piped());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["status"], "planned");
    assert_eq!(v["env"]["GH_CONFIG_DIR"], "/root/.config/gh");
    assert_eq!(v["env"]["GIT_CONFIG_GLOBAL"], "/root/.gitconfig");
    assert!(out.stderr.is_empty());

    if let Ok(full) = std::fs::OpenOptions::new().write(true).open("/dev/full") {
        let out = ap(&t, &args, Stdio::from(full));
        assert_eq!(out.status.code(), Some(4));
    }

    let mut codex = args;
    codex[3] = "codex";
    let out = ap(&t, &codex, Stdio::piped());
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    assert_eq!(
        out.stderr,
        b"{\"error\":{\"code\":\"unsupported_cli\",\"detail\":\"codex\",\"field\":\"cli\"}}\n"
    );
    let out = ap(
        &t,
        &["program", "status", "--store", "relative"],
        Stdio::piped(),
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        out.stderr,
        b"{\"error\":{\"code\":\"usage\",\"detail\":null,\"field\":\"args\"}}\n"
    );
    let _ = std::fs::remove_dir_all(&t);
}
