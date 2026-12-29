#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::{
    host::{Answer, Reply, System},
    review::{DIFF_OPTIONS, KEPT_REPORTS, execute, execute_saying, keep_report_in, report_matches},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
};

const TASK: &str = "/root/workspace/work/example";
const PROMPT: &str = "/root/workspace/work/example/prompt.md";
const REPORT: &str = "/root/workspace/work/example/report.md";
const WT: &str = "/root/workspace/work/example/wt/repo";
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const POLICY: &str = "/etc/agent-platform/policy.json";
/// The scripted wall clock, 2026-11-14T09:30:00Z.
const NOW: u64 = 1_794_648_600;
const VERDICT: &[u8] = b"Verdict: accept\nEvidence\n";
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn kept(h: &str) -> String {
    format!("{KEPT_REPORTS}/{h}.md")
}
fn id(kind: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":if kind == "task" {"example"} else {kind}})
}
struct Step {
    program: &'static str,
    argv: Vec<String>,
    body: Value,
    bytes: Vec<u8>,
    success: bool,
    ms: Option<u64>,
}
fn raw(program: &'static str, argv: &str, body: Value, bytes: &[u8]) -> Step {
    Step {
        program,
        argv: argv.split_whitespace().map(str::to_owned).collect(),
        body,
        bytes: bytes.to_vec(),
        success: true,
        ms: None,
    }
}
fn step(program: &'static str, argv: &str, body: Value, reply: Value) -> Step {
    raw(program, argv, body, &serde_json::to_vec(&reply).unwrap())
}
type EnvCall = (String, Vec<String>, Value, Vec<(String, String)>);

struct Script {
    steps: VecDeque<Step>,
    files: BTreeMap<String, Vec<u8>>,
    cwd: PathBuf,
    calls: Vec<(String, Vec<String>, Value)>,
    env_calls: Vec<EnvCall>,
    policy: bool,
    env: Vec<(String, String)>,
    keep_fail: bool,
}
impl Script {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: steps.into(),
            files: BTreeMap::from([
                (PROMPT.into(), b"Review this head\n".to_vec()),
                (REPORT.into(), VERDICT.to_vec()),
            ]),
            cwd: TASK.into(),
            calls: vec![],
            env_calls: vec![],
            policy: false,
            env: vec![],
            keep_fail: false,
        }
    }
    /// The host's policy file holds `policy` (none without this call).
    fn with_policy(mut self, policy: &Value) -> Self {
        self.files
            .insert(POLICY.into(), serde_json::to_vec(policy).unwrap());
        self.policy = true;
        self
    }
    fn finish(&self) {
        assert!(self.steps.is_empty(), "expected call omitted");
    }
}
impl System for Script {
    fn call_env(
        &mut self,
        program: &str,
        argv: &[String],
        body: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        self.env_calls.push((
            program.into(),
            argv.to_vec(),
            body.clone(),
            env.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        ));
        self.call(program, argv, body, ms)
    }
    fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
        self.calls
            .push((program.into(), argv.to_vec(), body.clone()));
        let expected = self
            .steps
            .pop_front()
            .expect("unexpected call after refusal");
        assert_eq!(
            (program, argv, body),
            (expected.program, expected.argv.as_slice(), &expected.body),
            "call sequence/arguments/body"
        );
        match expected.ms {
            Some(bound) => assert!(ms > 0 && ms <= bound, "expected ms <= {bound}, got {ms}"),
            None => assert_eq!(ms, 30_000),
        }
        Ok(Reply {
            success: expected.success,
            exit: None,
            stdout: expected.bytes.clone(),
            bytes: expected.bytes,
        })
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn keep_report(&mut self, sha: &str, bytes: &[u8]) -> std::io::Result<String> {
        if self.keep_fail {
            return Err(std::io::Error::other("disk full"));
        }
        let path = kept(sha);
        if let Some(existing) = self.files.get(&path)
            && existing != bytes
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "kept report mismatch",
            ));
        }
        self.files.insert(path.clone(), bytes.to_vec());
        Ok(path)
    }
    fn cwd(&self) -> std::io::Result<PathBuf> {
        Ok(self.cwd.clone())
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.then(|| POLICY.into())
    }
    fn wall(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW)
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
}
fn get(kind: &str, fields: Value) -> Step {
    let fields: serde_json::Map<String, Value> = fields
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), json!({"kind":"value","value":v})))
        .collect();
    step(
        "ont",
        "get",
        json!({"id":id(kind)}),
        json!({"status":"ok","result":{"objects":[{"id":id(kind),"head":"current","observations":[{"revision":"old","change":"update","fields":{"status":{"kind":"value","value":"running"}}},{"revision":"current","change":"update","fields":fields}]}]}}),
    )
}
fn pr(head: &str, state: &str, base: &str) -> Step {
    step(
        "gh",
        "pr view 12 --repo owner/repo --json state,baseRefName,headRefOid,headRefName,isCrossRepository",
        Value::Null,
        json!({"state":state,"baseRefName":base,"headRefOid":head}),
    )
}
fn status(state: &str, description: &str) -> Step {
    let mut s = step(
        "gh",
        &format!(
            "api --method POST repos/owner/repo/statuses/{HEAD} -f state={state} -f context=lead-review -f placeholder"
        ),
        Value::Null,
        json!({"state":state}),
    );
    *s.argv.last_mut().unwrap() = format!("description={description}");
    s
}
fn start_request() -> Value {
    json!({"task_dir":TASK,"kind":"packet","head":HEAD,"base":BASE,"repository":"owner/repo","pull_request":12,"model":"model","effort":"high","prompt":PROMPT})
}
fn apply(action: &str, request: String, parameters: Value) -> Step {
    step(
        "ont",
        "action apply --client lead",
        json!({"action_type":action,"request_id":request,"role":"lead","parameters":parameters}),
        json!({"status":"ok","result":{"outcome":"applied","edits":if action == "start_unit_review" {
            json!([{"change":"initial","id":id("review")}])
        } else {
            json!([{"change":"update","id":id("review"),"revision":"close-action#0"},{"change":"update","id":id("review"),"revision":"close-action#1"}])
        }}}),
    )
}
fn start_apply() -> Step {
    let prompt_hash = hash(b"Review this head\n");
    apply(
        "start_unit_review",
        format!(
            "rv-start-{}",
            &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
        ),
        json!({"kind":"packet","head":HEAD,"base":BASE,"repository":"owner/repo","pull_request":12,"model":"model","effort":"high","prompt":PROMPT,"prompt_sha256":prompt_hash}),
    )
}
fn review() -> Value {
    json!({"status":"closed","verdict":"accept","kind":"packet","repository":"owner/repo","pull_request":12,"head":HEAD,"base":BASE,"report":REPORT,"report_sha256":hash(VERDICT)})
}
fn accept_request() -> Value {
    json!({"review":id("review"),"worktree":WT})
}
fn refusal(s: &mut Script, verb: &str, r: &Value, code: &str, field: &str) -> Value {
    let e = execute(s, verb, r).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), (code, field));
    s.finish();
    assert!(!s.calls.iter().any(|(p, a, _)| (p == "ont"
        && a.starts_with(&["action".into(), "apply".into()]))
        || (p == "gh" && a.first().is_some_and(|s| s == "api"))));
    e.detail
}
#[test]
fn start_exact_calls_and_store() {
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(
        (v, code),
        (
            json!({
                "status": "started",
                "outcome": "applied",
                "review": id("review"),
                "prompt_sha256": hash(b"Review this head\n"),
                "author_run_search": {"found": null, "matched": 0, "why": "none"},
            }),
            0
        )
    );
    s.finish();
}
#[test]
fn close_exact_calls_and_store() {
    for (verdict, bytes) in [
        ("accept", VERDICT),
        (
            "repair",
            b"Verdict: repair\nhead\ncrates/x.rs:12\n".as_slice(),
        ),
    ] {
        let h = hash(bytes);
        let mut a = apply(
            "close_unit_review",
            format!(
                "rv-close-{}",
                &hash(format!("review\n{h}").as_bytes())[..40]
            ),
            json!({"review":id("review"),"verdict":verdict,"report":kept(&h),"report_sha256":h,"account":"b","session":"session"}),
        );
        // Wave 16 16.4: honest top-level session attribution flows from stdin `session`.
        a.body["session"] = json!("session");
        let mut s = Script::new(vec![get("review", json!({"status": "running"})), a]);
        s.files.insert(REPORT.into(), bytes.to_vec());
        assert_eq!(
            execute(
                &mut s,
                "close",
                &json!({"review":id("review"),"report":REPORT,"account":"b","session":"session"})
            )
            .unwrap(),
            (
                json!({"status":"closed","verdict":verdict,"report_sha256":h}),
                0
            )
        );
        s.finish();
    }
}
#[test]
fn close_forwards_unit_and_rejects_malformed_unit() {
    let h = hash(VERDICT);
    let unit = id("unit");
    let a = apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{h}").as_bytes())[..40]
        ),
        json!({"review":id("review"),"unit":unit,"verdict":"accept","report":kept(&h),"report_sha256":h}),
    );
    let mut s = Script::new(vec![get("review", json!({"status": "running"})), a]);
    s.files.insert(REPORT.into(), VERDICT.to_vec());
    assert_eq!(
        execute(
            &mut s,
            "close",
            &json!({"review":id("review"),"unit":unit,"report":REPORT})
        )
        .unwrap(),
        (
            json!({"status":"closed","verdict":"accept","report_sha256":h}),
            0
        )
    );
    s.finish();

    for bad in [
        json!("unit-1"),
        json!({"namespace":"n","native_key":"u"}),
        json!({"namespace":"n","native_key":"u","object_type":"review"}),
    ] {
        let mut s = Script::new(vec![]);
        s.files.insert(REPORT.into(), VERDICT.to_vec());
        let err = execute(
            &mut s,
            "close",
            &json!({"review":id("review"),"unit":bad,"report":REPORT}),
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid_input");
        assert_eq!(err.field, "unit");
        s.finish();
    }
}
#[test]
fn abandoned_exact_calls_and_store() {
    let a = apply(
        "close_unit_review",
        format!("rv-close-{}", &hash(b"review\nabandoned")[..40]),
        json!({"review":id("review"),"verdict":"abandoned"}),
    );
    let mut s = Script::new(vec![get("review", json!({"status": "running"})), a]);
    assert_eq!(
        execute(
            &mut s,
            "close",
            &json!({"review":id("review"),"verdict":"abandoned"})
        )
        .unwrap(),
        (
            json!({"status":"closed","verdict":"abandoned","report_sha256":null}),
            0
        )
    );
    s.finish();
}
#[test]
fn revoke_exact_calls_and_status() {
    let mut s = Script::new(vec![
        get("review", review()),
        revoke_apply("wrong report"),
        status("failure", "revoked: wrong report"),
    ]);
    assert_eq!(
        execute(
            &mut s,
            "revoke",
            &json!({"review":id("review"),"reason":"wrong report"})
        )
        .unwrap(),
        (json!({"status":"revoked","head":HEAD}), 0)
    );
    s.finish();
}
#[test]
fn prompt_unreadable() {
    for path in [PROMPT, "/tmp/prompt", "/root/workspace/work/../prompt"] {
        let mut s = Script::new(vec![]);
        s.files.clear();
        let mut r = start_request();
        r["prompt"] = json!(path);
        refusal(&mut s, "start", &r, "review_prompt_unreadable", "prompt");
    }
}
#[test]
fn start_head_differs() {
    for (head, state) in [(BASE, "OPEN"), (HEAD, "CLOSED")] {
        let mut s = Script::new(vec![search_reviews(vec![]), pr(head, state, "main")]);
        assert_eq!(
            refusal(
                &mut s,
                "start",
                &start_request(),
                "review_head_differs",
                "head"
            ),
            head
        );
    }
}
#[test]
fn invalid_input_before_calls() {
    let mut cases = vec![
        ("start", json!([]), "stdin"),
        ("close", json!({"review":id("task")}), "review"),
    ];
    for key in ["task_dir", "prompt", "report", "store"] {
        let mut r = start_request();
        r[key] = json!("relative");
        cases.push(("start", r, key));
    }
    let mut r = start_request();
    r.as_object_mut().unwrap().remove("repository");
    cases.push(("start", r, "repository"));
    for verdict in ["accept", "repair", "unreadable"] {
        cases.push((
            "close",
            json!({"review":id("review"),"verdict":verdict,"report":REPORT}),
            "verdict",
        ));
    }
    cases.push((
        "close",
        json!({"review":id("review"),"verdict":"abandoned","report":REPORT}),
        "report",
    ));
    for reason in ["".into(), " ".into(), "x".repeat(101), "é".repeat(51)] {
        cases.push((
            "revoke",
            json!({"review":id("review"),"reason":reason}),
            "reason",
        ));
    }
    for (verb, r, field) in cases {
        refusal(&mut Script::new(vec![]), verb, &r, "invalid_input", field);
    }
}
#[test]
fn report_unreadable() {
    for (path, bytes) in [
        (REPORT, None),
        ("/tmp/report", Some(VERDICT.to_vec())),
        (REPORT, Some(vec![b'x'; 1_048_577])),
    ] {
        let mut s = Script::new(vec![]);
        s.files.clear();
        if let Some(bytes) = bytes {
            s.files.insert(path.into(), bytes);
        }
        refusal(
            &mut s,
            "close",
            &json!({"review":id("review"),"report":path}),
            "review_report_unreadable",
            "report",
        );
    }
}
#[test]
fn exact_first_line_verdict() {
    for bytes in [
        b"Verdict: accepted\n".as_slice(),
        b"Verdict: accept extra\n",
        b"Verdict: repair_extra\n",
        b"\nVerdict: accept\n",
        b"Verdict: abandoned\n",
        b"Verdict: accept\r\n",
    ] {
        let mut s = Script::new(vec![]);
        s.files.insert(REPORT.into(), bytes.to_vec());
        refusal(
            &mut s,
            "close",
            &json!({"review":id("review"),"report":REPORT}),
            "review_report_lacks_verdict",
            "report",
        );
    }
}
// spec: specs/ap/review.md#R8
#[test]
fn repair_without_location_refused() {
    for bytes in [
        b"Verdict: repair\nhead\ncould not read the policy\n".as_slice(),
        b"Verdict: repair\n",
        b"Verdict: repair\ncrates/x.rs:12\n",
        b"Verdict: repair\nhead\nat 12:30 or crates/x.rs: or x:5\n",
    ] {
        let mut s = Script::new(vec![]);
        s.files.insert(REPORT.into(), bytes.to_vec());
        refusal(
            &mut s,
            "close",
            &json!({"review":id("review"),"report":REPORT}),
            "review_report_lacks_finding",
            "report",
        );
    }
}
// spec: specs/ap/review.md#R8
#[test]
fn repair_with_location_closes_repair() {
    for line in ["crates/x.rs:12", "see `REVIEW.md:4` here"] {
        let bytes = format!("Verdict: repair\nhead\n{line}\n").into_bytes();
        let h = hash(&bytes);
        let a = apply(
            "close_unit_review",
            format!(
                "rv-close-{}",
                &hash(format!("review\n{h}").as_bytes())[..40]
            ),
            json!({"review":id("review"),"verdict":"repair","report":kept(&h),"report_sha256":h}),
        );
        let mut s = Script::new(vec![get("review", json!({"status": "running"})), a]);
        s.files.insert(REPORT.into(), bytes);
        assert_eq!(
            execute(
                &mut s,
                "close",
                &json!({"review":id("review"),"report":REPORT})
            )
            .unwrap(),
            (
                json!({"status":"closed","verdict":"repair","report_sha256":h}),
                0
            )
        );
        s.finish();
    }
}
// spec: specs/ap/review.md#R8
#[test]
fn accept_without_location_closes_accept() {
    let h = hash(VERDICT);
    let a = apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{h}").as_bytes())[..40]
        ),
        json!({"review":id("review"),"verdict":"accept","report":kept(&h),"report_sha256":h}),
    );
    let mut s = Script::new(vec![get("review", json!({"status": "running"})), a]);
    s.files.insert(REPORT.into(), VERDICT.to_vec());
    assert_eq!(
        execute(
            &mut s,
            "close",
            &json!({"review":id("review"),"report":REPORT})
        )
        .unwrap(),
        (
            json!({"status":"closed","verdict":"accept","report_sha256":h}),
            0
        )
    );
    s.finish();
}
#[test]
fn revoke_missing_repository_or_head() {
    for key in ["repository", "head"] {
        let mut f = review();
        f[key] = Value::Null;
        assert_eq!(
            refusal(
                &mut Script::new(vec![get("review", f)]),
                "revoke",
                &json!({"review":id("review"),"reason":"wrong"}),
                "review_not_accepting",
                "review"
            ),
            key
        );
    }
}
#[test]
fn store_refusal_preserves_codes() {
    let mut a = start_apply();
    a.bytes=serde_json::to_vec(&json!({"status":"refused","result":{"criteria":[{"passed":false,"code":"duplicate_running_review"}]}})).unwrap();
    a.success = false;
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        a,
    ]);
    let e = execute(&mut s, "start", &start_request()).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), e.detail),
        (
            "store_refused",
            "apply",
            json!({"codes":["duplicate_running_review"]})
        )
    );
    s.finish();
    assert_eq!(
        s.calls
            .iter()
            .filter(|(p, a, _)| p == "ont" && a[0] == "action")
            .count(),
        1
    );
}
#[test]
fn optional_store_forwarded_everywhere() {
    let mut r = start_request();
    r["store"] = json!("/root/workspace/work/example/store.sqlite");
    let mut steps = vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        start_apply(),
    ];
    for s in &mut steps {
        if s.program == "ont" {
            s.argv
                .extend(["--store".into(), r["store"].as_str().unwrap().into()]);
        }
    }
    let mut s = Script::new(steps);
    execute(&mut s, "start", &r).unwrap();
    s.finish();
}
#[test]
fn malformed_current_review_refused() {
    let mut g = get("review", review());
    let mut v: Value = serde_json::from_slice(&g.bytes).unwrap();
    v["result"]["objects"][0]["observations"][1]["change"] = json!("retraction");
    g.bytes = serde_json::to_vec(&v).unwrap();
    refusal(
        &mut Script::new(vec![g]),
        "revoke",
        &json!({"review":id("review"),"reason":"wrong"}),
        "store_review_unreadable",
        "review",
    );
}

#[test]
fn unreadable_store_answer_stops() {
    let mut a = start_apply();
    a.bytes = b"not JSON".to_vec();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        a,
    ]);
    let e = execute(&mut s, "start", &start_request()).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str()),
        ("store_answer_unreadable", "answer")
    );
    s.finish();
}
#[test]
fn usage_and_cli_envelope() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    refusal(
        &mut Script::new(vec![]),
        "unknown",
        &json!({}),
        "usage",
        "args",
    );
    let help = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["review", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert_eq!(
        help.stdout,
        b"Usage: ap review <start|close|revoke|reap|gate> < request.json\n"
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["review", "close"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stderr).unwrap(),
        json!({"error":{"code":"invalid_input","field":"review","detail":null}})
    );
}

fn repeated_start_steps(status: &str) -> Vec<Step> {
    let mut a = start_apply();
    let mut response: Value = serde_json::from_slice(&a.bytes).unwrap();
    response["result"]["outcome"] = json!("already_applied");
    a.bytes = serde_json::to_vec(&response).unwrap();
    vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        a,
        get("review", json!({"status":status})),
    ]
}
#[test]
fn start_repeated_while_running_is_idempotent() {
    let mut s = Script::new(repeated_start_steps("running"));
    assert_eq!(
        execute(&mut s, "start", &start_request()).unwrap(),
        (
            json!({
                "status": "started",
                "outcome": "already_applied",
                "review": id("review"),
                "prompt_sha256": hash(b"Review this head\n"),
                "author_run_search": {"found": null, "matched": 0, "why": "none"},
            }),
            0
        )
    );
    s.finish();
}
#[test]
fn start_repeated_after_close_is_refused() {
    let mut s = Script::new(repeated_start_steps("closed"));
    let e = execute(&mut s, "start", &start_request()).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), e.detail),
        ("review_already_closed", "review", id("review"))
    );
    s.finish();
}
#[test]
fn start_attempt_changes_request_id() {
    let first = start_apply().body["request_id"].clone();
    let mut ids = vec![first];
    for attempt in [2, 3, 99] {
        let mut r = start_request();
        r["attempt"] = json!(attempt);
        let mut a = start_apply();
        let prompt_hash = hash(b"Review this head\n");
        a.body["request_id"] = json!(format!(
            "rv-start-{}",
            &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}\n{attempt}").as_bytes())[..40]
        ));
        assert!(!ids.contains(&a.body["request_id"]));
        ids.push(a.body["request_id"].clone());
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr(HEAD, "OPEN", "main"),
            missing_derived_review_for(HEAD, Some(attempt), ""),
            a,
        ]);
        assert_eq!(
            execute(&mut s, "start", &r).unwrap().0["outcome"],
            "applied"
        );
        s.finish();
    }
    for attempt in [
        json!(1),
        json!(0),
        json!(100),
        json!("2"),
        json!(2.5),
        Value::Null,
        json!(-2),
    ] {
        let mut r = start_request();
        r["attempt"] = attempt;
        refusal(
            &mut Script::new(vec![]),
            "start",
            &r,
            "invalid_input",
            "attempt",
        );
    }
}

#[test]
fn real_git_replace_cannot_hide_changed_paths() {
    use std::{fs, process::Command, time::SystemTime};
    let root = PathBuf::from(std::env::var_os("AP_S03_TEST_ROOT").unwrap()).join(format!(
        "review-git-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(root.clone());
    let git = |argv: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(argv)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .output()
            .unwrap();
        assert!(output.status.success(), "{argv:?}: {:?}", output.stderr);
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    };
    git(&["init", "--quiet"]);
    git(&["commit", "--quiet", "--allow-empty", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(root.join("real.rs"), "real\n").unwrap();
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/é.md"), "unicode\n").unwrap();
    git(&["add", "real.rs", "dir/é.md"]);
    git(&["commit", "--quiet", "-m", "real"]);
    let head = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "--quiet", "--detach", &base]);
    fs::write(root.join("fake.rs"), "fake\n").unwrap();
    git(&["add", "fake.rs"]);
    git(&["commit", "--quiet", "-m", "fake"]);
    let fake = git(&["rev-parse", "HEAD"]);
    git(&["replace", &head, &fake]);
    let mut diff = vec!["diff"];
    diff.extend(DIFF_OPTIONS);
    diff.extend([base.as_str(), head.as_str()]);
    assert_eq!(git(&diff), "fake.rs\0");
    let mut protected = vec!["--no-replace-objects"];
    protected.extend(diff);
    assert_eq!(git(&protected), "dir/é.md\0real.rs\0");
    let quoted: Vec<_> = protected
        .iter()
        .copied()
        .filter(|arg| *arg != "-z")
        .collect();
    assert_eq!(git(&quoted), "\"dir/\\303\\251.md\"\nreal.rs");
}
fn revoke_apply(reason: &str) -> Step {
    apply(
        "revoke_review",
        format!("rv-revoke-{}", &hash(b"review")[..40]),
        json!({"review":id("review"),"reason":reason}),
    )
}
fn revoked(reason: &str) -> Value {
    let mut f = review();
    (f["status"], f["revoked_at"], f["revoke_reason"]) = (
        json!("revoked"),
        json!("2026-11-14T00:00:00Z"),
        json!(reason),
    );
    f
}
/// A closed review: the read, then `revoke_review`, then the post; the answer is as before.
#[test]
fn d8_revoke_applies_before_post() {
    let mut s = Script::new(vec![
        get("review", review()),
        revoke_apply("wrong report"),
        status("failure", "revoked: wrong report"),
    ]);
    let r = json!({"review":id("review"),"reason":"wrong report"});
    assert_eq!(
        execute(&mut s, "revoke", &r).unwrap(),
        (json!({"status":"revoked","head":HEAD}), 0)
    );
    s.finish();
    let order: Vec<_> = s
        .calls
        .iter()
        .map(|(p, a, _)| (p.as_str(), a[0].as_str()))
        .collect();
    assert_eq!(order, [("ont", "get"), ("ont", "action"), ("gh", "api")]);
    // The request id is the same for every revoke of that review, whatever the reason.
    let mut s = Script::new(vec![
        get("review", review()),
        revoke_apply("another reason"),
        status("failure", "revoked: another reason"),
    ]);
    let r = json!({"review":id("review"),"reason":"another reason"});
    execute(&mut s, "revoke", &r).unwrap();
    s.finish();
}
/// A store that refuses, or answers what cannot be read, ends the revoke with a failure of the
/// store; nothing is posted.
#[test]
fn d8_revoke_store_refusal_posts_nothing() {
    let refusal =
        json!({"status":"refused","code":"submission_criteria","failed":["review_not_closed"]});
    for (bytes, code) in [
        (serde_json::to_vec(&refusal).unwrap(), "store_refused"),
        (b"{}".to_vec(), "store_answer_unreadable"),
    ] {
        let mut a = revoke_apply("wrong report");
        (a.bytes, a.success) = (bytes, false);
        let mut s = Script::new(vec![get("review", review()), a]);
        let r = json!({"review":id("review"),"reason":"wrong report"});
        let e = execute(&mut s, "revoke", &r).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), (code, "apply"));
        s.finish();
        assert!(!s.calls.iter().any(|(p, _, _)| p == "gh"));
    }
}
/// A review already revoked: nothing is applied and the failure is posted again. A post that fails
/// after the apply leaves exactly this, and the repeated command posts it.
#[test]
fn d8_revoke_of_revoked_posts_again() {
    let mut failed = status("failure", "revoked: first");
    failed.success = false;
    let mut s = Script::new(vec![get("review", review()), revoke_apply("first"), failed]);
    let r = json!({"review":id("review"),"reason":"first"});
    let e = execute(&mut s, "revoke", &r).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("process_failed", "gh"));
    s.finish();
    let mut s = Script::new(vec![
        get("review", revoked("first")),
        status("failure", "revoked: again"),
    ]);
    let r = json!({"review":id("review"),"reason":"again"});
    assert_eq!(
        execute(&mut s, "revoke", &r).unwrap(),
        (json!({"status":"revoked","head":HEAD}), 0)
    );
    s.finish();
    assert!(
        !s.calls
            .iter()
            .any(|(p, a, _)| p == "ont" && a[0] == "action")
    );
    assert_eq!(s.calls.iter().filter(|(p, _, _)| p == "gh").count(), 1);
}
/// `accept` is no verb of `ap review`: the library and the command line refuse it exactly as
/// they refuse any unknown verb, before any call.
#[test]
fn r1_review_accept_is_no_verb() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut s = Script::new(vec![]);
    let e = execute(&mut s, "accept", &accept_request()).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("usage", "args"));
    assert!(s.calls.is_empty());
    let answer = |verb: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["review", verb])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(accept_request().to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (out.status.code(), out.stdout, out.stderr)
    };
    let (code, stdout, stderr) = answer("accept");
    assert_eq!(code, Some(3));
    assert!(stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&stderr).unwrap(),
        json!({"error":{"code":"usage","field":"args","detail":null}})
    );
    assert_eq!((code, stdout, stderr), answer("no-such-verb"));
}

fn search_reviews(objects: Vec<Value>) -> Step {
    step(
        "ont",
        "search",
        json!({
            "object_type": "review",
            "where": {"all": [{"eq": ["kind", "packet"]}]},
            "limit": 200,
        }),
        json!({
            "status": "ok",
            "result": {
                "basis": {"qualified": true},
                "objects": objects,
                "continuation": null,
            }
        }),
    )
}
fn review_obj(key: &str, fields: Value) -> Value {
    let wrapped: serde_json::Map<String, Value> = fields
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
        .collect();
    json!({
        "id": {
            "object_type": "review",
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
        },
        "head": {"fields": wrapped},
    })
}
#[test]
fn carry_forward_and_carry_from_are_refused_invalid_input() {
    for (field, value) in [
        ("carry_forward", json!(true)),
        ("carry_forward", json!(false)),
        ("carry_from", id("review")),
    ] {
        let mut s = Script::new(vec![]);
        let mut r = start_request();
        r[field] = value;
        refusal(&mut s, "start", &r, "invalid_input", field);
    }
}

// spec: specs/ap/review.md#R5
#[test]
fn family_of_maps_known_models_and_omits_unknown() {
    use ap::review::family_of;
    for model in [
        "opus",
        "sonnet",
        "haiku",
        "fable",
        "claude-opus",
        "claude-sonnet-4-5",
    ] {
        assert_eq!(family_of(model), Some("anthropic"), "{model}");
    }
    for model in ["gemini-4-neon-high", "gemini-2.5-pro"] {
        assert_eq!(family_of(model), Some("google"), "{model}");
    }
    for model in ["gpt-6.2-sol", "gpt-5"] {
        assert_eq!(family_of(model), Some("openai"), "{model}");
    }
    for model in [
        "",
        "model",
        "verifier-swarm",
        "claude",
        "gemini",
        "gpt",
        "Opus",
        "opus-4",
    ] {
        assert_eq!(family_of(model), None, "{model}");
    }
}

// spec: specs/ap/review.md#R5
#[test]
fn start_writes_family_without_runtime() {
    let prompt_hash = hash(b"Review this head\n");
    for (model, expected_family) in [
        ("opus", Some("anthropic")),
        ("claude-opus", Some("anthropic")),
        ("gemini-4-neon-high", Some("google")),
        ("gpt-6.2-sol", Some("openai")),
        ("verifier-swarm", None),
    ] {
        let mut expected_params = json!({
            "kind": "packet",
            "head": HEAD,
            "base": BASE,
            "repository": "owner/repo",
            "pull_request": 12,
            "model": model,
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
        });
        if let Some(fam) = expected_family {
            expected_params["family"] = json!(fam);
        }
        let apply_step = apply(
            "start_unit_review",
            format!(
                "rv-start-{}",
                &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
            ),
            expected_params,
        );
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr(HEAD, "OPEN", "main"),
            missing_derived_review(),
            apply_step,
        ]);
        let mut req = start_request();
        req["model"] = json!(model);
        let (v, code) = execute(&mut s, "start", &req).unwrap();
        assert_eq!(code, 0, "{model}: {v}");
        assert!(
            s.calls.last().unwrap().2["parameters"]
                .get("runtime")
                .is_none(),
            "{model}: runtime must stay absent"
        );
        s.finish();
    }
}

// spec: specs/ap/review.md#R5
// spec: specs/ap/merge.md#R2
#[test]
fn start_records_author_family() {
    let prompt_hash = hash(b"Review this head\n");

    // 1. Valid `author_family` values are recorded on `start_unit_review`.
    for af in ["anthropic", "google", "openai"] {
        let expected_params = json!({
            "kind": "packet",
            "head": HEAD,
            "base": BASE,
            "repository": "owner/repo",
            "pull_request": 12,
            "model": "opus",
            "family": "anthropic",
            "author_family": af,
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
        });
        let apply_step = apply(
            "start_unit_review",
            format!(
                "rv-start-{}",
                &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
            ),
            expected_params,
        );
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr(HEAD, "OPEN", "main"),
            missing_derived_review(),
            apply_step,
        ]);
        let mut req = start_request();
        req["model"] = json!("opus");
        req["author_family"] = json!(af);
        let (v, code) = execute(&mut s, "start", &req).unwrap();
        assert_eq!(code, 0, "{af}: {v}");
        s.finish();
    }

    // 2. Malformed `author_family` is refused `invalid_input` before any call.
    for bad in [
        json!(""),
        json!("claude"),
        json!("meta"),
        json!(42),
        json!(null),
    ] {
        let mut s = Script::new(vec![]);
        let mut req = start_request();
        req["author_family"] = bad.clone();
        refusal(&mut s, "start", &req, "invalid_input", "author_family");
    }
}

/// A policy with `routing.cross_family` `cross` (absent when `None`) and a `quota_routing` of two tiers: Claude's own
/// model (account `/scratch/a`) and one of the openai family read through account `/scratch/o`.
fn admission_policy(cross: Option<bool>) -> Value {
    let mut p = json!({"models": {"allowed": ["opus", "gpt-6.2-sol"], "never": []},
        "accounts": {"claude": ["/scratch/a"], "claude/gpt-6.2-sol": ["/scratch/o"]},
        "routing": {},
        "quota_routing": {"min_remaining_percent": 15, "tiers": {"large": [
            {"runtime": "claude", "model": "opus", "effort": "high"},
            {"runtime": "claude", "model": "gpt-6.2-sol", "effort": "high"}]}}});
    if let Some(cross) = cross {
        p["routing"]["cross_family"] = json!(cross);
    }
    p
}
/// The one `ont search` of `run` of the quota snapshot: the other family's account `o` has used `used` (a fraction).
fn quota_search(used: Option<f64>) -> Step {
    let objects: Vec<Value> = used
        .map(|used| {
            let at = "2026-11-14T09:00:00Z";
            let limit = json!({"window": "five_hour", "utilization": used}).to_string();
            let field = |v: &str| json!({"kind": "value", "value": v});
            json!({"id": id("run"), "head": {"fields": {
                "account": field("o"), "ended_at": field(at), "limit": field(&limit)}}})
        })
        .into_iter()
        .collect();
    step(
        "ont",
        "search",
        json!({"object_type": "run", "where": {"all": [
            {"eq": ["runtime", "claude"]}, {"ge": ["started_at", "2026-11-06T09:30:00Z"]}]},
            "limit": 15}),
        json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": objects,
            "continuation": null}}),
    )
}
/// The `start_unit_review` apply of `start_request` with `model`, its `family` and the `extra` members.
fn admission_apply(model: &str, family: &str, extra: Value) -> Step {
    let prompt_hash = hash(b"Review this head\n");
    let mut parameters = json!({"kind":"packet","head":HEAD,"base":BASE,"repository":"owner/repo","pull_request":12,"model":model,"family":family,"effort":"high","prompt":PROMPT,"prompt_sha256":prompt_hash});
    for (k, v) in extra.as_object().unwrap() {
        parameters[k] = v.clone();
    }
    apply(
        "start_unit_review",
        format!(
            "rv-start-{}",
            &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
        ),
        parameters,
    )
}
fn admission_request(model: &str, author_family: Option<&str>) -> Value {
    let mut r = start_request();
    r["model"] = json!(model);
    if let Some(f) = author_family {
        r["author_family"] = json!(f);
    }
    r
}

/// One `ont search` of `run` returning arbitrary `(account_basename, utilization)` Claude observations.
fn quota_search_accounts(rows: &[(&str, f64)]) -> Step {
    let at = "2026-11-14T09:00:00Z";
    let field = |v: &str| json!({"kind": "value", "value": v});
    let objects: Vec<Value> = rows
        .iter()
        .map(|(acct, used)| {
            let limit = json!({"window": "five_hour", "utilization": used}).to_string();
            json!({"id": id("run"), "head": {"fields": {
                "account": field(acct), "ended_at": field(at), "limit": field(&limit)}}})
        })
        .collect();
    step(
        "ont",
        "search",
        json!({"object_type": "run", "where": {"all": [
            {"eq": ["runtime", "claude"]}, {"ge": ["started_at", "2026-11-06T09:30:00Z"]}]},
            "limit": 15}),
        json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": objects,
            "continuation": null}}),
    )
}

// spec: specs/ap/review.md#R6
#[test]
fn start_enforces_cross_family_and_measured_quota_fail_closed() {
    let policy = admission_policy(Some(true));
    // Cross-family review (`opus` vs `openai`) with measured healthy account `/scratch/a` (60% remaining):
    // succeeds with no `same_family_admitted`.
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.40)]),
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"author_family": "openai"})),
    ])
    .with_policy(&policy);
    assert_eq!(
        execute(&mut s, "start", &admission_request("opus", Some("openai")))
            .unwrap()
            .1,
        0
    );
    s.finish();

    // Cross-family review with optional `account` matching healthy configured account: succeeds.
    let mut req_acct = admission_request("opus", Some("openai"));
    req_acct["account"] = json!("/scratch/a");
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.40)]),
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"author_family": "openai"})),
    ])
    .with_policy(&policy);
    assert_eq!(execute(&mut s, "start", &req_acct).unwrap().1, 0);
    s.finish();

    // Cross-family review with multi-account pool: healthy second account passes without `account`,
    // while specifying the exhausted first account via `account` fails closed `cross_family_unavailable`.
    let mut multi_policy = admission_policy(Some(true));
    multi_policy["accounts"]["claude"] = json!(["/scratch/a", "/scratch/b"]);
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.95), ("b", 0.25)]),
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"author_family": "openai"})),
    ])
    .with_policy(&multi_policy);
    assert_eq!(
        execute(&mut s, "start", &admission_request("opus", Some("openai")))
            .unwrap()
            .1,
        0
    );
    s.finish();

    let mut req_exhausted_acct = admission_request("opus", Some("openai"));
    req_exhausted_acct["account"] = json!("/scratch/a");
    let mut s = Script::new(vec![quota_search_accounts(&[("a", 0.95), ("b", 0.25)])])
        .with_policy(&multi_policy);
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &req_exhausted_acct,
        "cross_family_unavailable",
        "model",
    );

    // Explicit `account` not configured for model fails closed without probing.
    let mut req_unknown_acct = admission_request("opus", Some("openai"));
    req_unknown_acct["account"] = json!("/scratch/not-configured");
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &req_unknown_acct,
        "cross_family_unavailable",
        "model",
    );

    // Malformed optional `account` refuses `invalid_input` (field `account`).
    for bad in [json!(""), json!("   "), json!(42)] {
        let mut req_bad = admission_request("opus", Some("openai"));
        req_bad["account"] = bad;
        let mut s = Script::new(vec![]).with_policy(&policy);
        refusal(&mut s, "start", &req_bad, "invalid_input", "account");
    }

    // Exhausted (5% remaining), unmeasured (None), or missing `quota_routing` fails closed `cross_family_unavailable`.
    let no_quota = {
        let mut p = admission_policy(Some(true));
        p.as_object_mut().unwrap().remove("quota_routing");
        p
    };
    for (pol, steps) in [
        (&policy, vec![quota_search_accounts(&[("a", 0.95)])]),
        (&policy, vec![quota_search_accounts(&[])]),
        (&no_quota, vec![]),
    ] {
        let mut s = Script::new(steps).with_policy(pol);
        s.files.remove(PROMPT);
        refusal(
            &mut s,
            "start",
            &admission_request("opus", Some("openai")),
            "cross_family_unavailable",
            "model",
        );
    }

    // Unknown model family (`family_of(model) == None`) fails closed `cross_family_unavailable` before probing.
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &admission_request("invented-model", Some("openai")),
        "cross_family_unavailable",
        "model",
    );

    // Known cross-family model outside reviewer-applicable tiers (`haiku`) fails closed
    // `cross_family_unavailable` before probing, even when configured in `policy.accounts`,
    // `policy.reviews.model`, and non-review `quota_routing.tiers.medium`.
    let mut haiku_policy = admission_policy(Some(true));
    haiku_policy["models"]["allowed"] = json!(["opus", "gpt-6.2-sol", "sonnet", "haiku"]);
    haiku_policy["accounts"]["claude/haiku"] = json!(["/scratch/a"]);
    haiku_policy["reviews"] = json!({"runtime": "claude", "model": "haiku"});
    haiku_policy["quota_routing"]["tiers"] = json!({
        "review_large": [
            {"runtime": "claude", "model": "opus", "effort": "high"},
            {"runtime": "claude", "model": "gpt-6.2-sol", "effort": "high"}
        ],
        "review_medium": [
            {"runtime": "claude", "model": "sonnet", "effort": "medium"}
        ],
        "medium": [
            {"runtime": "claude", "model": "haiku", "effort": "medium"}
        ]
    });
    let mut s = Script::new(vec![]).with_policy(&haiku_policy);
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &admission_request("haiku", Some("openai")),
        "cross_family_unavailable",
        "model",
    );

    // With `cross_family` false and equal families the admission is recorded without a quota read.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply(
            "opus",
            "anthropic",
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ])
    .with_policy(&admission_policy(Some(false)));
    let req = admission_request("opus", Some("anthropic"));
    assert_eq!(execute(&mut s, "start", &req).unwrap().1, 0);
    s.finish();

    // Without the member, and without a policy, nothing is recorded.
    for policy in [Some(admission_policy(None)), None] {
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr(HEAD, "OPEN", "main"),
            missing_derived_review(),
            admission_apply("opus", "anthropic", json!({"author_family": "anthropic"})),
        ]);
        if let Some(policy) = &policy {
            s = s.with_policy(policy);
        }
        let req = admission_request("opus", Some("anthropic"));
        assert_eq!(execute(&mut s, "start", &req).unwrap().1, 0);
        s.finish();
    }

    // A review with a unit starts as on the base: no author family needed, no admission, no quota read.
    let mut s = Script::new(vec![
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"unit": "u-1"})),
    ])
    .with_policy(&policy);
    let mut req = admission_request("opus", None);
    req["unit"] = json!("u-1");
    assert_eq!(execute(&mut s, "start", &req).unwrap().1, 0);
    s.finish();
}

// spec: specs/ap/review.md#R6
#[test]
fn start_refuses_sonnet_and_helium_and_admits_opus_under_repository_policy() {
    let policy: Value = serde_json::from_slice(include_bytes!(
        "../../../host/etc/agent-platform/policy.json"
    ))
    .unwrap();
    let want_models = json!(["opus"]);

    // Reviewers outside `reviews.models` (`sonnet`, `gemini-helium-high`) are refused
    // `reviewer_not_admitted` before the rank check and before any store write, regardless of
    // author model, `owner_word`, `unit`, or landed packet shape.
    for (reviewer, author_model, author_family) in [
        ("sonnet", "gemini-helium-high", Some("google")),
        ("gemini-helium-high", "gemini-helium-high", Some("google")),
        ("gemini-helium-high", "sonnet", Some("anthropic")),
    ] {
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        let mut req = admission_request(reviewer, author_family);
        req["author_model"] = json!(author_model);
        let detail = refusal(&mut s, "start", &req, "reviewer_not_admitted", "model");
        assert_eq!(detail, json!({"model": reviewer, "models": want_models}));
    }

    // `owner_word` does not lift `reviewer_not_admitted`.
    {
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        let mut req = admission_request("sonnet", Some("google"));
        req["author_model"] = json!("gemini-helium-high");
        req["owner_word"] = json!("w-1");
        let detail = refusal(&mut s, "start", &req, "reviewer_not_admitted", "model");
        assert_eq!(detail, json!({"model": "sonnet", "models": want_models}));
    }

    // Applies to a pull request with a unit and to a landed packet without a pull request.
    {
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        let mut req = admission_request("sonnet", Some("google"));
        req["author_model"] = json!("gemini-helium-high");
        req["unit"] = json!("u-1");
        let detail = refusal(&mut s, "start", &req, "reviewer_not_admitted", "model");
        assert_eq!(detail, json!({"model": "sonnet", "models": want_models}));
    }
    {
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        let mut req = admission_request("sonnet", Some("google"));
        req.as_object_mut().unwrap().remove("pull_request");
        req["author_model"] = json!("gemini-helium-high");
        let detail = refusal(&mut s, "start", &req, "reviewer_not_admitted", "model");
        assert_eq!(detail, json!({"model": "sonnet", "models": want_models}));
    }

    // Reviewer `opus` on author `gemini-helium-high` is admitted without a quota probe.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"author_family": "google"})),
    ])
    .with_policy(&policy);
    let mut req = admission_request("opus", Some("google"));
    req["author_model"] = json!("gemini-helium-high");
    assert_eq!(execute(&mut s, "start", &req).unwrap().1, 0);
    s.finish();

    // A policy without `reviews.models` keeps admitting reviewers as before.
    let mut no_models = policy.clone();
    no_models["reviews"]
        .as_object_mut()
        .unwrap()
        .remove("models");
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("sonnet", "anthropic", json!({"author_family": "google"})),
    ])
    .with_policy(&no_models);
    let mut req = admission_request("sonnet", Some("google"));
    req["author_model"] = json!("gemini-helium-high");
    assert_eq!(execute(&mut s, "start", &req).unwrap().1, 0);
    s.finish();
}

// spec: specs/ap/review.md#R6
#[test]
fn start_always_refuses_same_family_under_cross_family_without_others_short_override() {
    let policy = admission_policy(Some(true));
    let want = json!({"family": "anthropic", "author_family": "anthropic"});
    // Same-family without an owner word (R14) is refused `review_same_family` under `cross_family: true` before any quota probe,
    // regardless of whether `quota_routing` is present or other families are short.
    let no_quota = {
        let mut p = admission_policy(Some(true));
        p.as_object_mut().unwrap().remove("quota_routing");
        p
    };
    for pol in [&policy, &no_quota] {
        let mut s = Script::new(vec![]).with_policy(pol);
        s.files.remove(PROMPT);
        let req = admission_request("opus", Some("anthropic"));
        let detail = refusal(&mut s, "start", &req, "review_same_family", "model");
        assert_eq!(detail, want);
    }
    let _ = quota_search;
}

/// The `ont get` of the owner word `key` with `fields`, answered by a store whose clock reads `now`.
fn word_get(key: &str, fields: Value, now: u64) -> Step {
    let mut s = get_of("owner_word", key, fields);
    s.bytes = {
        let mut v: Value = serde_json::from_slice(&s.bytes).unwrap();
        v["now"] = json!(now);
        serde_json::to_vec(&v).unwrap()
    };
    s
}
/// A granted `bypass_merge` word for `target`, of the request `rq-1`, granted at 2026-11-13T09:30:00Z.
fn same_family_word(target: &str) -> Value {
    json!({"status": "granted", "act_class": "bypass_merge", "target": target,
        "request": id_of("request", "rq-1"), "granted_at": "2026-11-13T09:30:00Z"})
}
/// `admission_request("opus", Some("anthropic"))` with the owner word `w-1`.
fn word_request() -> Value {
    let mut r = admission_request("opus", Some("anthropic"));
    r["owner_word"] = json!("w-1");
    r
}

// spec: specs/ap/review.md#R14
#[test]
fn r14_an_owner_word_admits_a_same_family_review_of_its_pull_requests() {
    let policy = admission_policy(Some(true));
    let verified = || get_of("request", "rq-1", json!({"words_verified": true}));
    // A good word for this pull request alone, or for a list holding it, in any order; the store's
    // clock at the grant and 86,400 s after it: admitted, no quota read, `same_family_admitted` recorded.
    for (target, now) in [
        ("owner/repo#12:same_family_review", NOW - 86_400),
        ("owner/repo#12:same_family_review", NOW),
        ("owner/repo#30,12,7:same_family_review", NOW),
        ("owner/repo#1,2,3,4,5,6,7,8,9,12:same_family_review", NOW),
        // One message naming pull requests of two repositories: each group read for its own repository.
        ("owner/repo#12;other/x#7:same_family_review", NOW),
        ("other/x#7,8;owner/repo#12:same_family_review", NOW),
        (
            "other/x#1,2,3,4,5;owner/repo#6,7,8,9,12:same_family_review",
            NOW,
        ),
    ] {
        let mut s = Script::new(vec![
            word_get("w-1", same_family_word(target), now),
            verified(),
            search_reviews(vec![]),
            pr(HEAD, "OPEN", "main"),
            missing_derived_review(),
            admission_apply(
                "opus",
                "anthropic",
                json!({"author_family": "anthropic", "same_family_admitted": true}),
            ),
        ])
        .with_policy(&policy);
        assert_eq!(
            execute(&mut s, "start", &word_request()).unwrap().1,
            0,
            "{target}"
        );
        s.finish();
    }

    // Each refusal of the word, as `ap merge break-glass` refuses it; nothing applied, no quota read.
    let with = |extra: Value| {
        let mut w = same_family_word("owner/repo#12:same_family_review");
        w.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        w
    };
    let cases: Vec<(Vec<Step>, &str)> = vec![
        (
            vec![unavailable_get("owner_word", "w-1")],
            "word_not_granted",
        ),
        (
            vec![word_get("w-1", with(json!({"status": "used"})), NOW)],
            "word_not_granted",
        ),
        (
            vec![word_get("w-1", with(json!({"status": "revoked"})), NOW)],
            "word_not_granted",
        ),
        (
            vec![word_get(
                "w-1",
                with(json!({"act_class": "lift_hold"})),
                NOW,
            )],
            "word_other_act",
        ),
        (
            vec![
                word_get("w-1", with(json!({})), NOW),
                get_of("request", "rq-1", json!({"words_verified": false})),
            ],
            "word_not_verified",
        ),
        (
            vec![
                word_get("w-1", with(json!({})), NOW),
                unavailable_get("request", "rq-1"),
            ],
            "word_not_verified",
        ),
        (
            vec![word_get("w-1", with(json!({"request": null})), NOW)],
            "word_not_verified",
        ),
        (
            vec![word_get("w-1", with(json!({})), NOW + 1), verified()],
            "word_expired",
        ),
        (
            vec![
                word_get("w-1", with(json!({"granted_at": null})), NOW),
                verified(),
            ],
            "word_expired",
        ),
    ];
    for (steps, code) in cases {
        let mut s = Script::new(steps).with_policy(&policy);
        s.files.remove(PROMPT);
        refusal(&mut s, "start", &word_request(), code, "owner_word");
    }

    // A word for another pull request, another repository, a break-glass target, or a target that is
    // not of the form: `word_other_target`.
    for target in [
        "owner/repo#13:same_family_review",
        "owner/repo#13,120,1:same_family_review",
        "other/repo#12:same_family_review",
        "owner/repo2#12:same_family_review",
        &format!("owner/repo#12@{HEAD}"),
        "owner/repo#12",
        "owner/repo#012:same_family_review",
        "owner/repo#0,12:same_family_review",
        "owner/repo#12,:same_family_review",
        "owner/repo#,12:same_family_review",
        "owner/repo#12, 7:same_family_review",
        "owner/repo#12:same_family_review ",
        " owner/repo#12:same_family_review",
        "owner/repo#12:same_family_review:same_family_review",
        "owner/repo#12;7:same_family_review",
        "owner/repo#+12:same_family_review",
        "owner/repo#1,2,3,4,5,6,7,8,9,10,12:same_family_review",
        "owner/repo#12:break_glass",
        "#12:same_family_review",
        "",
        // Two repositories: the number of the other repository, 11 numbers over two groups, an empty
        // group, a trailing ';', a repeated repository, a space, a repository not owner/name, a
        // break-glass target joined by ';'.
        "owner/repo#7;other/x#12:same_family_review",
        "other/x#12;owner/repo#7:same_family_review",
        "owner/repo#1,2,3,4,5,12;other/x#6,7,8,9,10:same_family_review",
        "owner/repo#12;:same_family_review",
        ";owner/repo#12:same_family_review",
        "owner/repo#12;;other/x#7:same_family_review",
        "owner/repo#12;other/x#:same_family_review",
        "owner/repo#12;other/x:same_family_review",
        "owner/repo#12;owner/repo#7:same_family_review",
        "owner/repo#7;owner/repo#12:same_family_review",
        "owner/repo#12; other/x#7:same_family_review",
        "owner/repo#12;other/x #7:same_family_review",
        "owner/repo#12;x#7:same_family_review",
        "owner/repo#12;a/b/c#7:same_family_review",
        &format!("owner/repo#12@{HEAD};other/x#7:same_family_review"),
        &format!("owner/repo#12;other/x#7@{HEAD}:same_family_review"),
        &format!("other/x#7;owner/repo#12@{HEAD}"),
    ] {
        let mut s =
            Script::new(vec![word_get("w-1", same_family_word(target), NOW)]).with_policy(&policy);
        s.files.remove(PROMPT);
        let detail = refusal(
            &mut s,
            "start",
            &word_request(),
            "word_other_target",
            "owner_word",
        );
        assert_eq!(detail, Value::Null, "{target}");
    }

    // The word's key: a string without whitespace of at most 120 bytes, else `invalid_input` before any call.
    for bad in [
        json!(""),
        json!("w 1"),
        json!("w\t1"),
        json!("w".repeat(121)),
        json!(5),
    ] {
        let mut r = word_request();
        r["owner_word"] = bad.clone();
        let mut s = Script::new(vec![]).with_policy(&policy);
        refusal(&mut s, "start", &r, "invalid_input", "owner_word");
        assert!(s.calls.is_empty(), "{bad}: {:?}", s.calls);
    }
    // Beside a unit, or without a pull request: `invalid_input` before any call, whatever the policy.
    for pol in [Some(&policy), None] {
        let mut beside_unit = word_request();
        beside_unit["unit"] = json!("u-1");
        let mut no_pr = word_request();
        no_pr.as_object_mut().unwrap().remove("pull_request");
        for r in [beside_unit, no_pr] {
            let mut s = Script::new(vec![]);
            if let Some(p) = pol {
                s = s.with_policy(p);
            }
            refusal(&mut s, "start", &r, "invalid_input", "owner_word");
            assert!(s.calls.is_empty(), "{:?}", s.calls);
        }
    }
    // A key of 120 bytes is read.
    let mut r = word_request();
    r["owner_word"] = json!("w".repeat(120));
    let mut s =
        Script::new(vec![unavailable_get("owner_word", &"w".repeat(120))]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(&mut s, "start", &r, "word_not_granted", "owner_word");

    // With families that differ the word is not read: the usual quota path runs, nothing is admitted.
    let mut r = admission_request("opus", Some("openai"));
    r["owner_word"] = json!("w-1");
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.40)]),
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"author_family": "openai"})),
    ])
    .with_policy(&policy);
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
    // ... and an exhausted quota stays refused, the word notwithstanding.
    let mut s = Script::new(vec![quota_search_accounts(&[("a", 0.95)])]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(&mut s, "start", &r, "cross_family_unavailable", "model");
}

// spec: specs/ap/review.md#R6
#[test]
fn start_requires_author_family_without_unit() {
    // `cross_family` true, a pull request, no unit and no `author_family`: `invalid_input` before any call.
    let mut s = Script::new(vec![]).with_policy(&admission_policy(Some(true)));
    let req = admission_request("opus", None);
    refusal(&mut s, "start", &req, "invalid_input", "author_family");
    assert!(s.calls.is_empty(), "{:?}", s.calls);
    // Not for `cross_family` false or absent (the base starts it).
    for cross in [Some(false), None] {
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr(HEAD, "OPEN", "main"),
            missing_derived_review(),
            admission_apply("opus", "anthropic", json!({})),
        ])
        .with_policy(&admission_policy(cross));
        assert_eq!(
            execute(&mut s, "start", &admission_request("opus", None))
                .unwrap()
                .1,
            0
        );
        s.finish();
    }
}

/// A packet review of pull request 12 of `owner/repo` with `verdict` and `status`, closed at `closed`.
fn pr12_review(key: &str, verdict: &str, status: &str, closed: &str) -> Value {
    review_obj(
        key,
        json!({"kind": "packet", "repository": "owner/repo", "pull_request": 12, "head": HEAD,
            "status": status, "verdict": verdict, "closed_at": closed}),
    )
}
/// Three repairs (one revoked, which still counts), an accept and an abandoned review of pull request 12; the
/// newest repair closed at 2026-11-14T08:00:00Z.
fn three_repairs() -> Vec<Value> {
    vec![
        pr12_review("r1", "repair", "closed", "2026-11-14T06:00:00Z"),
        pr12_review("r2", "repair", "revoked", "2026-11-14T07:00:00Z"),
        pr12_review("r3", "repair", "closed", "2026-11-14T08:00:00Z"),
        pr12_review("a1", "accept", "closed", "2026-11-14T08:30:00Z"),
        review_obj(
            "x1",
            json!({"kind": "packet", "repository": "owner/repo", "pull_request": 12,
            "head": HEAD, "status": "abandoned"}),
        ),
    ]
}
/// The request `request` of the store with `fields`.
fn request_get(fields: Value) -> Step {
    get("request", fields)
}

// spec: specs/ap/review.md#R7
#[test]
fn r7_a_fourth_review_after_three_repairs_needs_the_users_word() {
    // Two repairs: no cap.
    let two = three_repairs()[1..].to_vec();
    let mut s = Script::new(vec![
        search_reviews(two),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        start_apply(),
    ]);
    assert_eq!(execute(&mut s, "start", &start_request()).unwrap().1, 0);
    s.finish();
    // Three repairs, no `again`: refused before the hosting service is read, nothing applied.
    let mut s = Script::new(vec![search_reviews(three_repairs())]);
    let detail = refusal(
        &mut s,
        "start",
        &start_request(),
        "review_round_cap",
        "pull_request",
    );
    assert_eq!(
        detail,
        json!({"repairs": 3, "limit": 3, "newest": "2026-11-14T08:00:00Z"})
    );
    // `again` naming a current order of the user said after the newest repair: the review starts.
    let word = json!({"status": "current", "kind": "order", "said_at": "2026-11-14T09:00:00Z"});
    let mut r = start_request();
    r["again"] = json!("request: the user asks for one more round");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        request_get(word.clone()),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        start_apply(),
    ]);
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
    // Each way a request is not that word: refused `again` with the reason, nothing applied.
    let with = |extra: Value| {
        let mut w = word.clone();
        w.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        w
    };
    for (fields, why) in [
        (
            with(json!({"said_at": "2026-11-14T08:00:00Z"})),
            "said_before_the_newest_repair",
        ),
        (with(json!({"kind": "question"})), "not_the_users_word"),
        (with(json!({"status": "superseded"})), "request_not_current"),
        (with(json!({"route": "aside"})), "not_routed_here"),
    ] {
        let mut s = Script::new(vec![search_reviews(three_repairs()), request_get(fields)]);
        let detail = refusal(&mut s, "start", &r, "review_round_cap", "again");
        assert_eq!(detail["again"], why, "{detail}");
    }
    // With the request's own `intent`, the word must be routed to it, in either stored form.
    let mut ri = r.clone();
    ri["intent"] = id("intent");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        request_get(with(json!({"route": "intent", "intent": id("other")}))),
    ]);
    let detail = refusal(&mut s, "start", &ri, "review_round_cap", "again");
    assert_eq!(detail["again"], "not_routed_here");
    for routed in [
        json!({"route": "intent", "intent": id("intent")}),
        json!({"route": "subject", "subject": id("intent")}),
    ] {
        let mut a = start_apply();
        a.body["parameters"]["intent"] = id("intent");
        let mut s = Script::new(vec![
            search_reviews(three_repairs()),
            request_get(with(routed)),
            pr(HEAD, "OPEN", "main"),
            missing_derived_review(),
            a,
        ]);
        assert_eq!(execute(&mut s, "start", &ri).unwrap().1, 0);
        s.finish();
    }
    // An `again` that is no line of text is refused before any call.
    for bad in [json!(""), json!("a\nb"), json!(7)] {
        let mut r = start_request();
        r["again"] = bad;
        let mut s = Script::new(vec![]);
        let e = execute(&mut s, "start", &r).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("invalid_input", "again"));
        s.finish();
    }
    // A `unit` member that is null names no unit: the cap holds as for a request without one.
    let mut rn = start_request();
    rn["unit"] = Value::Null;
    let mut s = Script::new(vec![search_reviews(three_repairs())]);
    refusal(&mut s, "start", &rn, "review_round_cap", "pull_request");
}

fn id_of(kind: &str, key: &str) -> Value {
    json!({"object_type": kind, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key})
}
fn get_of(kind: &str, key: &str, fields: Value) -> Step {
    let fields: serde_json::Map<String, Value> = fields
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
        .collect();
    step(
        "ont",
        "get",
        json!({"id": id_of(kind, key)}),
        json!({"status": "ok", "result": {"objects": [{"id": id_of(kind, key), "head": "current", "observations": [{"revision": "current", "change": "update", "fields": fields}]}]}}),
    )
}
fn unavailable_get(kind: &str, key: &str) -> Step {
    let mut s = step(
        "ont",
        "get",
        json!({"id": id_of(kind, key)}),
        json!({"status": "refused", "code": "unavailable"}),
    );
    s.success = false;
    s
}
fn cap_question_apply(decision_key: &str, intent_key: &str, subject: &str, repairs: usize) -> Step {
    let h = &hash(decision_key.as_bytes())[..32];
    let q_key = format!("q-cap-{h}");
    let req_id = format!("rv-q-cap-{h}");
    let params = json!({
        "question": id_of("question", &q_key),
        "intent": id_of("intent", intent_key),
        "from": "ap-review",
        "to": "user",
        "class": "decision",
        "text": format!("Delegate decision {decision_key} passed the repair cap of {subject} after {repairs} repairs; confirm or revoke."),
        "default_answer": "confirm",
        "readback": format!("ont get decision {decision_key}"),
        "undo": format!("revoke review {decision_key}"),
    });
    let mut st = apply("ask_question", req_id, params);
    st.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "applied", "edits": [{"change": "initial", "id": id_of("question", &q_key)}]},
    }))
    .unwrap();
    st
}

fn validate_start_step(parameters: Value, valid: bool, failed: &[&str]) -> Step {
    let prompt_hash = hash(b"Review this head\n");
    let request = format!(
        "rv-start-{}",
        &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
    );
    let criteria: Vec<Value> = failed
        .iter()
        .map(|code| json!({"code": code, "passed": false}))
        .collect();
    step(
        "ont",
        "action validate --client lead",
        json!({"action_type":"start_unit_review","request_id":request,"role":"lead","parameters":parameters}),
        json!({"status":"ok","result":{"valid":valid,"criteria":criteria}}),
    )
}
fn derived_key_for(request_id: &str, agent: &str) -> String {
    let input = format!(
        "4:lead{}:{agent}{}:{request_id}",
        agent.len(),
        request_id.len()
    );
    format!("act-rq-{}", &hash(input.as_bytes())[..32])
}
fn derived_start_key(agent: &str) -> String {
    let prompt_hash = hash(b"Review this head\n");
    let request = format!(
        "rv-start-{}",
        &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
    );
    derived_key_for(&request, agent)
}
fn missing_derived_review() -> Step {
    let mut s = unavailable_get("review", &derived_start_key(""));
    s.ms = Some(5_000);
    s
}
fn missing_derived_review_for(head: &str, attempt: Option<u64>, agent: &str) -> Step {
    let prompt_hash = hash(b"Review this head\n");
    let mut input = format!("example\npacket\n{head}\n{prompt_hash}");
    if let Some(a) = attempt {
        input.push_str(&format!("\n{a}"));
    }
    let req = format!("rv-start-{}", &hash(input.as_bytes())[..40]);
    let mut s = unavailable_get("review", &derived_key_for(&req, agent));
    s.ms = Some(5_000);
    s
}
fn missing_derived_review_for_prompt(head: &str, prompt_hash: &str) -> Step {
    let req = format!(
        "rv-start-{}",
        &hash(format!("example\npacket\n{head}\n{prompt_hash}").as_bytes())[..40]
    );
    let agent = std::env::var("ONT_AGENT").unwrap_or_default();
    let mut s = unavailable_get("review", &derived_key_for(&req, &agent));
    s.ms = Some(5_000);
    s
}
fn search_author_runs(trace_id: &str, objects: Vec<Value>) -> Step {
    let mut s = step(
        "ont",
        "search",
        json!({
            "object_type": "run",
            "where": {"all": [{"eq": ["trace_id", trace_id]}]},
            "limit": 200,
        }),
        json!({
            "status": "ok",
            "result": {"basis": {"qualified": true}, "objects": objects, "continuation": null},
        }),
    );
    s.ms = Some(5_000);
    s
}
fn missing_author_runs(trace_id: &str) -> Step {
    search_author_runs(trace_id, vec![])
}

// spec: specs/ap/review.md#R7
#[test]
fn r7_delegated_decision_passes_repair_cap_and_queues_question() {
    let dec_key = "dec-cap-1";
    let del_key = "rq-del-1";
    let intent_key = "my-intent";
    let intent_id = id_of("intent", intent_key);
    let mut r = start_request();
    r["intent"] = intent_id.clone();
    r["again"] = json!(format!("{dec_key}: delegate approved one more round"));

    let valid_decision = json!({
        "kind": "approval_with_reason",
        "basis": "review-cap owner/repo#12\nmore details here",
        "intent": intent_id,
        "at": "2026-11-14T09:00:00Z",
        "request": id_of("request", del_key),
    });
    let valid_delegation = json!({
        "status": "current",
        "kind": "delegation",
        "words_verified": true,
        "route": "intent",
        "intent": intent_id,
    });
    let start_with_intent = || {
        let mut st = start_apply();
        st.body["parameters"]["intent"] = intent_id.clone();
        st
    };
    let start_params = start_with_intent().body["parameters"].clone();

    // 1. Direct decision.intent + route="intent": validates start, queues ask_question BEFORE start_unit_review.
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        validate_start_step(start_params.clone(), true, &[]),
        cap_question_apply(dec_key, intent_key, "owner/repo#12", 3),
        start_with_intent(),
    ]);
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();

    // Verify exact ordering: validate precedes ask_question which precedes start_unit_review.
    let actions: Vec<(&str, &str)> = s
        .calls
        .iter()
        .filter(|(p, a, _)| p == "ont" && a.first().is_some_and(|x| x == "action"))
        .map(|(_, a, b)| (a[1].as_str(), b["action_type"].as_str().unwrap()))
        .collect();
    assert_eq!(
        actions,
        vec![
            ("validate", "start_unit_review"),
            ("apply", "ask_question"),
            ("apply", "start_unit_review"),
        ]
    );

    // 2. decision.wave -> wave.intent + route="subject" + CRLF basis line.
    let mut via_wave = valid_decision.clone();
    via_wave.as_object_mut().unwrap().remove("intent");
    via_wave["wave"] = id_of("wave", "w-1");
    via_wave["basis"] = json!("review-cap owner/repo#12\r\nsecond line");
    let mut subject_delegation = valid_delegation.clone();
    subject_delegation.as_object_mut().unwrap().remove("intent");
    subject_delegation["route"] = json!("subject");
    subject_delegation["subject"] = intent_id.clone();
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, via_wave),
        get_of("wave", "w-1", json!({"intent": intent_id})),
        get_of("request", del_key, subject_delegation),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        validate_start_step(start_params.clone(), true, &[]),
        cap_question_apply(dec_key, intent_key, "owner/repo#12", 3),
        start_with_intent(),
    ]);
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();

    // 3. question_exists alone is idempotent and proceeds to start_unit_review.
    let mut exists_q = cap_question_apply(dec_key, intent_key, "owner/repo#12", 3);
    exists_q.success = false;
    exists_q.bytes = serde_json::to_vec(&json!({
        "status": "refused",
        "code": "submission_criteria",
        "failed": ["question_exists"],
    }))
    .unwrap();
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        validate_start_step(start_params.clone(), true, &[]),
        exists_q,
        start_with_intent(),
    ]);
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();

    // 4. question_exists alongside another refusal code is NOT treated as idempotent.
    let mut mixed_q = cap_question_apply(dec_key, intent_key, "owner/repo#12", 3);
    mixed_q.success = false;
    mixed_q.bytes = serde_json::to_vec(&json!({
        "status": "refused",
        "code": "submission_criteria",
        "failed": ["question_exists", "intent_unknown"],
    }))
    .unwrap();
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        validate_start_step(start_params.clone(), true, &[]),
        mixed_q,
    ]);
    let e = execute(&mut s, "start", &r).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("store_refused", "apply"));
    s.finish();

    // 5. review_head_differs after delegated check passes queues NO question.
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(BASE, "OPEN", "main"),
    ]);
    refusal(&mut s, "start", &r, "review_head_differs", "head");

    // 6. start_unit_review invalid at validate (duplicate_running_review from another review) applies NO ask_question.
    let dkey = derived_start_key("");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        validate_start_step(start_params.clone(), false, &["duplicate_running_review"]),
        unavailable_get("review", &dkey),
    ]);
    let detail = refusal(&mut s, "start", &r, "store_refused", "apply");
    assert_eq!(detail, json!({"codes": ["duplicate_running_review"]}));

    // 7. Idempotent retry of the same request_id (already started & running): skips ask_question, returns already_applied.
    let mut replay = start_with_intent();
    replay.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "already_applied", "edits": [{"change": "initial", "id": id("review")}]},
    }))
    .unwrap();
    let mut existing7 = get_of("review", &dkey, json!({"status": "running"}));
    existing7.ms = Some(5_000);
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
        existing7,
        validate_start_step(start_params.clone(), false, &["duplicate_running_review"]),
        get_of("review", &dkey, json!({"status": "running"})),
        replay,
        get("review", json!({"status": "running"})),
    ]);
    let (v, code) = execute(&mut s, "start", &r).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("already_applied")));
    s.finish();

    // 7b. Same idempotent retry with ONT_AGENT set uses that agent in the derived key.
    let agent = "custom-lead-agent";
    let agent_dkey = derived_start_key(agent);
    assert_ne!(agent_dkey, dkey);
    let mut replay = start_with_intent();
    replay.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "already_applied", "edits": [{"change": "initial", "id": id("review")}]},
    }))
    .unwrap();
    let mut existing7b = get_of("review", &agent_dkey, json!({"status": "running"}));
    existing7b.ms = Some(5_000);
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
        existing7b,
        validate_start_step(start_params.clone(), false, &["duplicate_running_review"]),
        get_of("review", &agent_dkey, json!({"status": "running"})),
        replay,
        get("review", json!({"status": "running"})),
    ]);
    s.env.push(("ONT_AGENT".into(), agent.into()));
    let (v, code) = execute(&mut s, "start", &r).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("already_applied")));
    s.finish();

    // 8. ask_question returning already_applied is treated as idempotent and proceeds to start_unit_review.
    let mut replayed_q = cap_question_apply(dec_key, intent_key, "owner/repo#12", 3);
    let q_key = format!("q-cap-{}", &hash(dec_key.as_bytes())[..32]);
    replayed_q.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "already_applied", "edits": [{"change": "initial", "id": id_of("question", &q_key)}]},
    }))
    .unwrap();
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        validate_start_step(start_params.clone(), true, &[]),
        replayed_q,
        start_with_intent(),
    ]);
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();

    // 9. Concurrent race: validate passed, ask_question created, start_unit_review refused -> does NOT withdraw q-cap-*.
    let mut dup_apply = start_with_intent();
    dup_apply.success = false;
    dup_apply.bytes = serde_json::to_vec(&json!({
        "status": "refused",
        "code": "submission_criteria",
        "failed": ["duplicate_running_review"],
    }))
    .unwrap();
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision),
        get_of("request", del_key, valid_delegation),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        validate_start_step(start_params, true, &[]),
        cap_question_apply(dec_key, intent_key, "owner/repo#12", 3),
        dup_apply,
    ]);
    let e = execute(&mut s, "start", &r).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("store_refused", "apply"));
    assert_eq!(
        e.detail["codes"],
        json!(["duplicate_running_review", "submission_criteria"])
    );
    s.finish();
    assert!(
        !s.calls
            .iter()
            .any(|(p, _, b)| p == "ont" && b["action_type"] == "withdraw_question")
    );
}

// spec: specs/ap/review.md#R7
#[test]
fn r7_delegated_decision_refusals_apply_nothing() {
    let dec_key = "dec-cap-bad";
    let del_key = "rq-del-bad";
    let intent_key = "my-intent";
    let intent_id = id_of("intent", intent_key);

    let mut req = start_request();
    req["intent"] = intent_id.clone();
    req["again"] = json!(format!("{dec_key}: try again"));

    let base_dec = json!({
        "kind": "approval_with_reason",
        "basis": "review-cap owner/repo#12",
        "intent": intent_id,
        "at": "2026-11-14T09:00:00Z",
        "request": id_of("request", del_key),
    });
    let base_del = json!({
        "status": "current",
        "kind": "delegation",
        "words_verified": true,
        "route": "intent",
        "intent": intent_id,
    });
    let with = |obj: &Value, extra: Value| {
        let mut o = obj.clone();
        o.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        o
    };

    // Neither a request nor a decision -> unknown_request.
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        unavailable_get("decision", dec_key),
    ]);
    let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
    assert_eq!(detail["again"], "unknown_request");

    // (1) Wrong kind -> not_a_delegated_decision (checked first, no extra reads).
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of(
            "decision",
            dec_key,
            with(&base_dec, json!({"kind": "departure", "basis": "wrong"})),
        ),
    ]);
    let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
    assert_eq!(detail["again"], "not_a_delegated_decision", "wrong kind");

    // (5) Wrong basis -> not_a_delegated_decision (checked last, after 1..4 pass).
    for (dec, label) in [
        (
            with(&base_dec, json!({"basis": "review-cap owner/repo#99"})),
            "wrong pr",
        ),
        (with(&base_dec, json!({"basis": ""})), "empty basis"),
        (
            with(
                &base_dec,
                json!({"basis": "other\nreview-cap owner/repo#12"}),
            ),
            "not first line",
        ),
        (
            with(
                &base_dec,
                json!({"basis": "review-cap owner/repo#12 extra"}),
            ),
            "trailing text",
        ),
    ] {
        let mut s = Script::new(vec![
            search_reviews(three_repairs()),
            unavailable_get("request", dec_key),
            get_of("decision", dec_key, dec),
            get_of("request", del_key, base_del.clone()),
        ]);
        let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
        assert_eq!(detail["again"], "not_a_delegated_decision", "{label}");
    }

    // Strict check order 2 -> 3 -> 4 -> 5 on multi-failure decisions.
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of(
            "decision",
            dec_key,
            with(
                &base_dec,
                json!({"intent": id_of("intent", "other"), "at": "2026-11-14T07:00:00Z", "basis": "wrong"}),
            ),
        ),
    ]);
    assert_eq!(
        refusal(&mut s, "start", &req, "review_round_cap", "again")["again"],
        "not_routed_here",
        "check (2) before (3)/(5)"
    );
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of(
            "decision",
            dec_key,
            with(
                &base_dec,
                json!({"at": "2026-11-14T07:00:00Z", "basis": "wrong"}),
            ),
        ),
    ]);
    assert_eq!(
        refusal(&mut s, "start", &req, "review_round_cap", "again")["again"],
        "decided_before_the_newest_repair",
        "check (3) before (4)/(5)"
    );
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of(
            "decision",
            dec_key,
            with(&base_dec, json!({"basis": "wrong"})),
        ),
        get_of(
            "request",
            del_key,
            with(&base_del, json!({"status": "superseded"})),
        ),
    ]);
    assert_eq!(
        refusal(&mut s, "start", &req, "review_round_cap", "again")["again"],
        "delegation_not_current",
        "check (4) before (5)"
    );

    // Review with no intent cannot take the delegated path -> not_routed_here.
    let mut no_intent_req = req.clone();
    no_intent_req.as_object_mut().unwrap().remove("intent");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, base_dec.clone()),
    ]);
    let detail = refusal(&mut s, "start", &no_intent_req, "review_round_cap", "again");
    assert_eq!(detail["again"], "not_routed_here");

    // Decision intent mismatch -> not_routed_here.
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of(
            "decision",
            dec_key,
            with(&base_dec, json!({"intent": id_of("intent", "other")})),
        ),
    ]);
    let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
    assert_eq!(detail["again"], "not_routed_here");

    // Decision wave missing or wrong intent -> not_routed_here.
    let mut wave_dec = base_dec.clone();
    wave_dec.as_object_mut().unwrap().remove("intent");
    wave_dec["wave"] = id_of("wave", "w-other");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, wave_dec.clone()),
        get_of(
            "wave",
            "w-other",
            json!({"intent": id_of("intent", "other")}),
        ),
    ]);
    let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
    assert_eq!(detail["again"], "not_routed_here");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, wave_dec),
        unavailable_get("wave", "w-other"),
    ]);
    let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
    assert_eq!(detail["again"], "not_routed_here");

    // decision.at <= newest repair closed_at -> decided_before_the_newest_repair.
    for at in ["2026-11-14T08:00:00Z", "2026-11-14T07:59:59Z"] {
        let mut s = Script::new(vec![
            search_reviews(three_repairs()),
            unavailable_get("request", dec_key),
            get_of("decision", dec_key, with(&base_dec, json!({"at": at}))),
        ]);
        let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
        assert_eq!(detail["again"], "decided_before_the_newest_repair", "{at}");
    }

    // decision.request absent or unavailable -> delegation_not_current.
    let mut no_req_dec = base_dec.clone();
    no_req_dec.as_object_mut().unwrap().remove("request");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, no_req_dec),
    ]);
    let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
    assert_eq!(detail["again"], "delegation_not_current");
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, base_dec.clone()),
        unavailable_get("request", del_key),
    ]);
    let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
    assert_eq!(detail["again"], "delegation_not_current");

    // decision.request not current / wrong kind / unverified -> delegation_not_current.
    for (del, label) in [
        (with(&base_del, json!({"status": "superseded"})), "status"),
        (with(&base_del, json!({"kind": "order"})), "kind"),
        (
            with(&base_del, json!({"words_verified": false})),
            "unverified",
        ),
    ] {
        let mut s = Script::new(vec![
            search_reviews(three_repairs()),
            unavailable_get("request", dec_key),
            get_of("decision", dec_key, base_dec.clone()),
            get_of("request", del_key, del),
        ]);
        let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
        assert_eq!(detail["again"], "delegation_not_current", "{label}");
    }

    // decision.request aside or routed elsewhere -> not_routed_here.
    for (del, label) in [
        (with(&base_del, json!({"route": "aside"})), "aside"),
        (
            with(
                &base_del,
                json!({"route": "intent", "intent": id_of("intent", "other")}),
            ),
            "other intent",
        ),
        (
            with(
                &base_del,
                json!({"route": "subject", "subject": id_of("intent", "other")}),
            ),
            "other subject",
        ),
    ] {
        let mut s = Script::new(vec![
            search_reviews(three_repairs()),
            unavailable_get("request", dec_key),
            get_of("decision", dec_key, base_dec.clone()),
            get_of("request", del_key, del),
        ]);
        let detail = refusal(&mut s, "start", &req, "review_round_cap", "again");
        assert_eq!(detail["again"], "not_routed_here", "{label}");
    }
}

// ---- Retired Dependabot author_family (specs/ap/review.md R5, R9) ------------------------------

// spec: specs/ap/review.md#R5
#[test]
fn r5_dependabot_author_family_is_refused_invalid_input() {
    let mut s = Script::new(vec![]);
    let mut r = start_request();
    r["author_family"] = json!("dependabot");
    refusal(&mut s, "start", &r, "invalid_input", "author_family");
}

// spec: specs/ap/review.md#R10
#[test]
fn r10_start_auto_links_unique_open_unit_by_branch() {
    fn pr_with_branch(head: &str, branch: &str, is_cross_repo: bool) -> Step {
        step(
            "gh",
            "pr view 12 --repo owner/repo --json state,baseRefName,headRefOid,headRefName,isCrossRepository",
            Value::Null,
            json!({
                "state": "OPEN",
                "baseRefName": "main",
                "headRefOid": head,
                "headRefName": branch,
                "isCrossRepository": is_cross_repo,
            }),
        )
    }
    fn search_units(units: Vec<Value>) -> Step {
        step(
            "ont",
            "search",
            json!({"object_type": "unit", "where": {"all": []}, "limit": 200}),
            json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": units, "continuation": null}}),
        )
    }
    fn obj_id(kind: &str, key: &str) -> Value {
        json!({
            "object_type": kind,
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key,
        })
    }
    fn unit_obj(key: &str, state: &str, branch: &str, repo: &str, intent: Option<&str>) -> Value {
        let mut fields = serde_json::Map::new();
        fields.insert("state".into(), json!({"kind": "value", "value": state}));
        fields.insert("branch".into(), json!({"kind": "value", "value": branch}));
        fields.insert("repository".into(), json!({"kind": "value", "value": repo}));
        if let Some(ik) = intent {
            fields.insert(
                "intent".into(),
                json!({"kind": "value", "value": obj_id("intent", ik)}),
            );
        }
        json!({
            "id": obj_id("unit", key),
            "head": {"fields": fields}
        })
    }

    let ph = hash(b"Review this head\n");
    let req_id = format!(
        "rv-start-{}",
        &hash(format!("example\npacket\n{HEAD}\n{ph}").as_bytes())[..40]
    );

    // 1. Unique active unit matching headRefName on a non-fork PR (ignoring dropped/merged/done) -> auto-links unit + intent.
    let expected_params = json!({
        "kind": "packet",
        "head": HEAD,
        "base": BASE,
        "repository": "owner/repo",
        "pull_request": 12,
        "model": "model",
        "effort": "high",
        "prompt": PROMPT,
        "prompt_sha256": ph,
        "unit": obj_id("unit", "u-active"),
        "intent": obj_id("intent", "int-1"),
    });
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/autolink", false),
        search_units(vec![
            unit_obj(
                "u-dropped",
                "dropped",
                "feat/autolink",
                "owner/repo",
                Some("int-old"),
            ),
            unit_obj(
                "u-merged",
                "merged",
                "feat/autolink",
                "owner/repo",
                Some("int-old"),
            ),
            unit_obj(
                "u-done",
                "done",
                "feat/autolink",
                "owner/repo",
                Some("int-old"),
            ),
            unit_obj(
                "u-other-repo",
                "running",
                "feat/autolink",
                "other/repo",
                Some("int-other"),
            ),
            unit_obj(
                "u-active",
                "running",
                "feat/autolink",
                "owner/repo",
                Some("int-1"),
            ),
        ]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/autolink"),
        apply("start_unit_review", req_id.clone(), expected_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 2. Ambiguous (two active units on same branch) -> leaves unit and intent omitted.
    let plain_params = json!({
        "kind": "packet",
        "head": HEAD,
        "base": BASE,
        "repository": "owner/repo",
        "pull_request": 12,
        "model": "model",
        "effort": "high",
        "prompt": PROMPT,
        "prompt_sha256": ph,
    });
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/ambiguous", false),
        search_units(vec![
            unit_obj(
                "u-1",
                "running",
                "feat/ambiguous",
                "owner/repo",
                Some("int-1"),
            ),
            unit_obj(
                "u-2",
                "accepted",
                "feat/ambiguous",
                "owner/repo",
                Some("int-2"),
            ),
        ]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/ambiguous"),
        apply("start_unit_review", req_id.clone(), plain_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 3. Zero matching units -> leaves unit and intent omitted.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/no-unit", false),
        search_units(vec![]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/no-unit"),
        apply("start_unit_review", req_id.clone(), plain_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 4. Fork PR (isCrossRepository: true) -> fail-closed: skips unit search and leaves unit omitted.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/autolink", true),
        missing_derived_review(),
        apply("start_unit_review", req_id.clone(), plain_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 5. Delegated R7 cap decision + auto-linked branch unit -> q-cap-* ask_question still fires before start_unit_review.
    let dec_key = "dec-cap-autolink";
    let del_key = "rq-del-autolink";
    let intent_key = "int-1";
    let intent_id = obj_id("intent", intent_key);
    let mut r_cap = start_request();
    r_cap["intent"] = intent_id.clone();
    r_cap["again"] = json!(format!("{dec_key}: delegate approved one more round"));
    let valid_decision = json!({
        "kind": "approval_with_reason",
        "basis": "review-cap owner/repo#12\nautolink cap test",
        "intent": intent_id,
        "at": "2026-11-14T09:00:00Z",
        "request": obj_id("request", del_key),
    });
    let valid_delegation = json!({
        "status": "current",
        "kind": "delegation",
        "words_verified": true,
        "route": "intent",
        "intent": intent_id,
    });
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision),
        get_of("request", del_key, valid_delegation),
        pr_with_branch(HEAD, "feat/autolink", false),
        search_units(vec![unit_obj(
            "u-active",
            "running",
            "feat/autolink",
            "owner/repo",
            Some(intent_key),
        )]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/autolink"),
        validate_start_step(expected_params.clone(), true, &[]),
        cap_question_apply(dec_key, intent_key, "owner/repo#12", 3),
        apply("start_unit_review", req_id.clone(), expected_params),
    ]);
    let (v, code) = execute(&mut s, "start", &r_cap).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 6. Exact `branch` match wins over `_key` fallback.
    let exact_params = json!({
        "kind": "packet",
        "head": HEAD,
        "base": BASE,
        "repository": "owner/repo",
        "pull_request": 12,
        "model": "model",
        "effort": "high",
        "prompt": PROMPT,
        "prompt_sha256": ph,
        "unit": obj_id("unit", "u-exact"),
        "intent": obj_id("intent", "int-exact"),
    });
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/rs-merge-audit", false),
        search_units(vec![
            unit_obj(
                "u-exact",
                "running",
                "feat/rs-merge-audit",
                "owner/repo",
                Some("int-exact"),
            ),
            unit_obj(
                "rs-merge-audit",
                "running",
                "unit/rs-merge-audit",
                "owner/repo",
                Some("int-fallback"),
            ),
        ]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/rs-merge-audit"),
        apply("start_unit_review", req_id.clone(), exact_params),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 7. Ambiguous exact match (>1) fails closed and does NOT fall back to `_key`.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/rs-merge-audit", false),
        search_units(vec![
            unit_obj(
                "u-exact-1",
                "running",
                "feat/rs-merge-audit",
                "owner/repo",
                Some("int-1"),
            ),
            unit_obj(
                "u-exact-2",
                "accepted",
                "feat/rs-merge-audit",
                "owner/repo",
                Some("int-2"),
            ),
            unit_obj(
                "rs-merge-audit",
                "running",
                "unit/rs-merge-audit",
                "owner/repo",
                Some("int-fallback"),
            ),
        ]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/rs-merge-audit"),
        apply("start_unit_review", req_id.clone(), plain_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 8. `<prefix>/<unit._key>` fallback matches unique open unit (ignoring merged/dropped/done and other repos).
    let fb_params = json!({
        "kind": "packet",
        "head": HEAD,
        "base": BASE,
        "repository": "owner/repo",
        "pull_request": 12,
        "model": "model",
        "effort": "high",
        "prompt": PROMPT,
        "prompt_sha256": ph,
        "unit": obj_id("unit", "rs-merge-audit"),
        "intent": obj_id("intent", "int-fb"),
    });
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/rs-merge-audit", false),
        search_units(vec![
            unit_obj(
                "rs-merge-audit",
                "running",
                "unit/rs-merge-audit",
                "owner/repo",
                Some("int-fb"),
            ),
            unit_obj(
                "u-other",
                "running",
                "feat/other",
                "owner/repo",
                Some("int-other"),
            ),
        ]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/rs-merge-audit"),
        apply("start_unit_review", req_id.clone(), fb_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 9. Fallback works when `branch` is absent on the unit.
    let mut no_branch = unit_obj(
        "rs-merge-audit",
        "running",
        "",
        "owner/repo",
        Some("int-fb"),
    );
    no_branch["head"]["fields"]
        .as_object_mut()
        .unwrap()
        .remove("branch");
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "fix/deep/rs-merge-audit", false),
        search_units(vec![no_branch]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#fix/deep/rs-merge-audit"),
        apply("start_unit_review", req_id.clone(), fb_params),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 10. Merged/dropped/done units are ignored by fallback; fork PRs never trigger fallback.
    for state in ["merged", "dropped", "done"] {
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr_with_branch(HEAD, "feat/rs-merge-audit", false),
            search_units(vec![unit_obj(
                "rs-merge-audit",
                state,
                "unit/rs-merge-audit",
                "owner/repo",
                Some("int-old"),
            )]),
            missing_derived_review(),
            missing_author_runs("branch:owner/repo#feat/rs-merge-audit"),
            apply("start_unit_review", req_id.clone(), plain_params.clone()),
        ]);
        let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
        assert_eq!((&v["status"], code), (&json!("started"), 0));
        s.finish();
    }
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/rs-merge-audit", true),
        missing_derived_review(),
        apply("start_unit_review", req_id.clone(), plain_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 11. Branch without `/` or empty suffix never matches fallback `_key`.
    for branch in ["rs-merge-audit", "feat/"] {
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr_with_branch(HEAD, branch, false),
            search_units(vec![unit_obj(
                "rs-merge-audit",
                "running",
                "unit/rs-merge-audit",
                "owner/repo",
                Some("int-fb"),
            )]),
            missing_derived_review(),
            missing_author_runs(&format!("branch:owner/repo#{branch}")),
            apply("start_unit_review", req_id.clone(), plain_params.clone()),
        ]);
        let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
        assert_eq!((&v["status"], code), (&json!("started"), 0));
        s.finish();
    }

    // 12. Ambiguous fallback (>1 units with same `_key` in matching repo) leaves `unit` omitted.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/dup-key", false),
        search_units(vec![
            unit_obj("dup-key", "running", "unit/a", "owner/repo", Some("int-1")),
            unit_obj("dup-key", "accepted", "unit/b", "owner/repo", Some("int-2")),
        ]),
        missing_derived_review(),
        missing_author_runs("branch:owner/repo#feat/dup-key"),
        apply("start_unit_review", req_id, plain_params),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();
}

// spec: specs/ap/review.md#R10
#[test]
fn r10_close_auto_carries_unit_from_running_review() {
    let h = hash(VERDICT);
    let unit = id("unit");
    let req_id = format!(
        "rv-close-{}",
        &hash(format!("review\n{h}").as_bytes())[..40]
    );

    // Omitting `unit` or passing `"unit": null` reads the running review and carries its `unit`
    // alongside the caller's `session` (required by close_unit_review's session_required/writer_cannot_review).
    for close_req in [
        json!({"review": id("review"), "report": REPORT, "session": "reviewer-sess-1"}),
        json!({"review": id("review"), "unit": null, "report": REPORT, "session": "reviewer-sess-1"}),
    ] {
        let mut a = apply(
            "close_unit_review",
            req_id.clone(),
            json!({"review": id("review"), "unit": unit, "session": "reviewer-sess-1", "verdict": "accept", "report": kept(&h), "report_sha256": h}),
        );
        // Wave 16 16.4: honest top-level session attribution flows from stdin `session`.
        a.body["session"] = json!("reviewer-sess-1");
        let mut s = Script::new(vec![
            get("review", json!({"status": "running", "unit": unit})),
            a,
        ]);
        s.files.insert(REPORT.into(), VERDICT.to_vec());
        let (v, code) = execute(&mut s, "close", &close_req).unwrap();
        assert_eq!(
            (v, code),
            (
                json!({"status": "closed", "verdict": "accept", "report_sha256": h}),
                0
            )
        );
        s.finish();
    }

    // Omitting `session` never fabricates one: `unit` is carried without `session`, so the store refuses `session_required`.
    let mut refused = step(
        "ont",
        "action apply --client lead",
        json!({
            "action_type": "close_unit_review",
            "request_id": req_id,
            "role": "lead",
            "parameters": {"review": id("review"), "unit": unit, "verdict": "accept", "report": kept(&h), "report_sha256": h},
        }),
        json!({
            "status": "refused",
            "result": {"criteria": [{"passed": false, "code": "session_required"}]}
        }),
    );
    refused.success = false;
    let mut s = Script::new(vec![
        get("review", json!({"status": "running", "unit": unit})),
        refused,
    ]);
    s.files.insert(REPORT.into(), VERDICT.to_vec());
    let err = execute(
        &mut s,
        "close",
        &json!({"review": id("review"), "report": REPORT}),
    )
    .unwrap_err();
    assert_eq!(err.code, "store_refused");
    assert_eq!(err.detail, json!({"codes": ["session_required"]}));
    s.finish();
}

#[test]
fn review_pr_uses_stage_token_env_and_fails_closed() {
    let token = format!("github_pat_{}", "r".repeat(30));
    let tok_path = "/secrets/owner-repo.token";
    let policy = json!({
        "units": {
            "github": {
                "stage_tokens": { "owner/repo": tok_path }
            }
        }
    });
    let mut pr_view = pr(HEAD, "OPEN", "main");
    pr_view.argv = vec![
        "pr".into(),
        "view".into(),
        "12".into(),
        "--repo".into(),
        "owner/repo".into(),
        "--json".into(),
        "state,baseRefName,headRefOid,headRefName,isCrossRepository".into(),
    ];
    let mut s = Script::new(vec![
        pr_view,
        missing_derived_review(),
        step(
            "ont",
            "action apply --client lead",
            json!({
                "action_type": "start_unit_review",
                "request_id": format!("rv-start-{}", &hash(format!("example\npacket\n{HEAD}\n{}", hash(b"Review this head\n")).as_bytes())[..40]),
                "role": "lead",
                "parameters": {
                    "kind": "packet",
                    "head": HEAD,
                    "model": "opus",
                    "effort": "high",
                    "prompt": PROMPT,
                    "prompt_sha256": hash(b"Review this head\n"),
                    "family": "anthropic",
                    "repository": "owner/repo",
                    "pull_request": 12,
                    "unit": id("unit"),
                }
            }),
            json!({"status": "ok", "result": {"outcome": "applied", "edits": [{"change": "initial", "id": id("review")}]}}),
        ),
    ])
    .with_policy(&policy);
    s.files
        .insert(tok_path.into(), format!("{token}\n").into_bytes());
    let req = json!({
        "task_dir": TASK,
        "kind": "packet",
        "head": HEAD,
        "model": "opus",
        "effort": "high",
        "prompt": PROMPT,
        "repository": "owner/repo",
        "pull_request": 12,
        "unit": id("unit"),
    });
    let (_, code) = execute(&mut s, "start", &req).unwrap();
    assert_eq!(code, 0);
    assert_eq!(s.env_calls.len(), 1);
    assert_eq!(s.env_calls[0].0, "gh");
    assert_eq!(s.env_calls[0].3, vec![("GH_TOKEN".into(), token.clone())]);
    assert!(!s.env_calls[0].1.iter().any(|w| w.contains(&token)));
    s.finish();

    // Missing token file fails closed with stage_token_unreadable and zero gh calls.
    let mut s_bad = Script::new(vec![]).with_policy(&policy);
    let err = execute(&mut s_bad, "start", &req).unwrap_err();
    assert_eq!(err.code, "stage_token_unreadable");
    assert_eq!(err.detail, json!({"reason": "read"}));
    assert!(s_bad.calls.is_empty());
}

#[test]
fn review_revoke_uses_lead_app_fd3_curl_and_gh_token_env() {
    let stage_token = format!("github_pat_{}", "s".repeat(30));
    let inst_token = format!("ghs_{}", "i".repeat(36));
    let tok_path = "/secrets/owner-repo.token";
    let key_path = "/secrets/app.pem";
    let policy = json!({
        "units": {
            "github": {
                "lead_app": {"id": 424242, "key": key_path},
                "stage_tokens": {"owner/repo": tok_path},
            }
        }
    });
    let sign_script = r#"printf %s "$1" | openssl dgst -sha256 -sign "$2" -binary"#;
    let curl_get = "\
exec 3<<EOF
header = \"Authorization: Bearer $AP_APP_JWT\"
header = \"Accept: application/vnd.github+json\"
EOF
exec curl -sS --fail-with-body -K /dev/fd/3 \"$1\"";
    let curl_post = "\
exec 3<<EOF
header = \"Authorization: Bearer $AP_APP_JWT\"
header = \"Accept: application/vnd.github+json\"
header = \"Content-Type: application/json\"
EOF
exec curl -sS --fail-with-body -K /dev/fd/3 -X POST --data-binary @- \"$1\"";

    let b64 = |bytes: &[u8]| -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = chunk
                .iter()
                .enumerate()
                .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
            for i in 0..=chunk.len() {
                out.push(A[(n >> (18 - 6 * i)) as usize & 63] as char);
            }
        }
        out
    };
    let signing_input = format!(
        "{}.{}",
        b64(br#"{"alg":"RS256","typ":"JWT"}"#),
        b64(format!(
            r#"{{"iat":{},"exp":{},"iss":"424242"}}"#,
            NOW - 60,
            NOW + 540
        )
        .as_bytes())
    );
    let sig = b"synthetic-sig-bytes";
    let expected_jwt = format!("{signing_input}.{}", b64(sig));

    let mut s = Script::new(vec![
        get("review", review()),
        revoke_apply("wrong report"),
        Step {
            program: "sh",
            argv: vec![
                "-c".into(),
                sign_script.into(),
                "sh".into(),
                signing_input,
                key_path.into(),
            ],
            body: Value::Null,
            bytes: sig.to_vec(),
            success: true,
            ms: None,
        },
        Step {
            program: "sh",
            argv: vec![
                "-c".into(),
                curl_get.into(),
                "sh".into(),
                "https://api.github.com/repos/owner/repo/installation".into(),
            ],
            body: Value::Null,
            bytes: serde_json::to_vec(&json!({"id": 77})).unwrap(),
            success: true,
            ms: None,
        },
        Step {
            program: "sh",
            argv: vec![
                "-c".into(),
                curl_post.into(),
                "sh".into(),
                "https://api.github.com/app/installations/77/access_tokens".into(),
            ],
            body: json!({"repositories": ["repo"], "permissions": {"statuses": "write"}}),
            bytes: serde_json::to_vec(&json!({"token": inst_token})).unwrap(),
            success: true,
            ms: None,
        },
        status("failure", "revoked: wrong report"),
    ])
    .with_policy(&policy);
    s.files
        .insert(tok_path.into(), format!("{stage_token}\n").into_bytes());
    let req = json!({"review": id("review"), "reason": "wrong report"});
    let (v, code) = execute(&mut s, "revoke", &req).unwrap();
    assert_eq!((v, code), (json!({"status": "revoked", "head": HEAD}), 0));
    s.finish();

    // Verify env_calls: 2 fd-3 curl calls with AP_APP_JWT, 1 gh status POST with GH_TOKEN=inst_token.
    assert_eq!(s.env_calls.len(), 3);
    assert_eq!(s.env_calls[0].0, "sh");
    assert_eq!(
        s.env_calls[0].3,
        vec![("AP_APP_JWT".into(), expected_jwt.clone())]
    );
    assert_eq!(s.env_calls[1].0, "sh");
    assert_eq!(
        s.env_calls[1].3,
        vec![("AP_APP_JWT".into(), expected_jwt.clone())]
    );
    assert_eq!(s.env_calls[2].0, "gh");
    assert_eq!(
        s.env_calls[2].3,
        vec![("GH_TOKEN".into(), inst_token.clone())]
    );
    // Zero JWT or token bytes in any argv!
    for (_, argv, _) in &s.calls {
        for w in argv {
            assert!(!w.contains(&expected_jwt));
            assert!(!w.contains(&inst_token));
            assert!(!w.contains(&stage_token));
        }
    }
}

// spec: specs/ap/review.md#R11
#[test]
fn r11_close_snapshots_report_so_post_close_edit_still_passes_deliver_digest() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct DiskSys {
        work: PathBuf,
        kept_dir: PathBuf,
        steps: VecDeque<Step>,
        closed_params: Option<Value>,
    }
    impl System for DiskSys {
        fn call(&mut self, program: &str, argv: &[String], body: &Value, _ms: u64) -> Answer {
            if program == "ont" && argv == ["action", "apply", "--client", "lead"] {
                self.closed_params = Some(body["parameters"].clone());
            }
            let expected = self.steps.pop_front().expect("unexpected call");
            assert_eq!(
                (program, argv, body),
                (expected.program, expected.argv.as_slice(), &expected.body)
            );
            Ok(Reply {
                success: expected.success,
                exit: None,
                stdout: expected.bytes.clone(),
                bytes: expected.bytes,
            })
        }
        fn work_root(&self) -> PathBuf {
            self.work.clone()
        }
        fn keep_report(&mut self, sha: &str, bytes: &[u8]) -> std::io::Result<String> {
            keep_report_in(&self.kept_dir, sha, bytes)
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("ap-review-kept-{}-{nanos}", std::process::id()));
    let work = root.join("work");
    let task = work.join("example");
    let kept_dir = root.join("reviews/kept");
    std::fs::create_dir_all(&task).unwrap();
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());

    let src = task.join("report.md");
    std::fs::write(&src, VERDICT).unwrap();
    let h = hash(VERDICT);
    let expected_kept = kept_dir.join(format!("{h}.md"));
    let expected_kept_str = expected_kept.to_string_lossy().into_owned();

    let mut sys = DiskSys {
        work,
        kept_dir: kept_dir.clone(),
        steps: VecDeque::from([
            get("review", json!({"status": "running"})),
            apply(
                "close_unit_review",
                format!(
                    "rv-close-{}",
                    &hash(format!("review\n{h}").as_bytes())[..40]
                ),
                json!({
                    "review": id("review"),
                    "verdict": "accept",
                    "report": expected_kept_str,
                    "report_sha256": h,
                }),
            ),
        ]),
        closed_params: None,
    };

    let (ans, code) = execute(
        &mut sys,
        "close",
        &json!({"review": id("review"), "report": src.to_string_lossy()}),
    )
    .unwrap();
    assert_eq!(
        (ans, code),
        (
            json!({"status": "closed", "verdict": "accept", "report_sha256": h}),
            0
        )
    );
    assert!(sys.steps.is_empty());

    // The snapshot is read-only (0400) and contains the exact closed bytes.
    let meta = std::fs::symlink_metadata(&expected_kept).unwrap();
    assert!(meta.file_type().is_file());
    assert_eq!(meta.permissions().mode() & 0o777, 0o400);

    // Build the closed review object as `deliver` reads it from the store.
    let params = sys.closed_params.as_ref().unwrap();
    let stored_review = review_obj(
        "review",
        json!({
            "status": "closed",
            "verdict": "accept",
            "report": params["report"],
            "report_sha256": params["report_sha256"],
        }),
    );

    // Mutating the original source report after close still passes `deliver`'s digest check.
    std::fs::write(
        &src,
        b"Verdict: accept\nEdited after close by async reviewer\n",
    )
    .unwrap();
    assert_eq!(report_matches(&sys, &stored_review), Ok(()));

    // Removing the original source report completely still passes `deliver`'s digest check.
    std::fs::remove_file(&src).unwrap();
    assert_eq!(report_matches(&sys, &stored_review), Ok(()));

    // Repeating `keep_report_in` with the same bytes is idempotent even when mode is 0400.
    assert_eq!(
        keep_report_in(&kept_dir, &h, VERDICT).unwrap(),
        expected_kept_str
    );

    // Symlink targets and mismatched bytes at the target path are refused.
    let other_bytes = b"Verdict: accept\nSecond\n";
    let other_sha = hash(other_bytes);
    symlink(&expected_kept, kept_dir.join(format!("{other_sha}.md"))).unwrap();
    assert!(keep_report_in(&kept_dir, &other_sha, other_bytes).is_err());

    let third_bytes = b"Verdict: accept\nThird\n";
    let third_sha = hash(third_bytes);
    std::fs::write(kept_dir.join(format!("{third_sha}.md")), b"tampered\n").unwrap();
    assert!(keep_report_in(&kept_dir, &third_sha, third_bytes).is_err());

    // An I/O error while snapshotting fails `io_error` (field `report`) before applying.
    let mut failing = Script::new(vec![get("review", json!({"status": "running"}))]);
    failing.keep_fail = true;
    refusal(
        &mut failing,
        "close",
        &json!({"review": id("review"), "report": REPORT}),
        "io_error",
        "report",
    );
}

// spec: specs/ap/review.md#R12
#[test]
fn r12_close_accepts_plain_review_key_and_rejects_malformed_keys() {
    let key = "act-rq-plainkey1234";
    let rev_id = json!({
        "object_type": "review",
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "native_key": key,
    });
    let unit = id("unit");

    // 1. Plain key with `verdict: abandoned` resolves to the full review id and carries `unit`.
    let get_step = step(
        "ont",
        "get",
        json!({"id": rev_id}),
        json!({"status": "ok", "result": {"objects": [{
            "id": rev_id,
            "head": "current",
            "observations": [{"revision": "current", "change": "initial", "fields": {
                "status": {"kind": "value", "value": "running"},
                "unit": {"kind": "value", "value": unit},
            }}]
        }]}}),
    );
    let close_abandon = apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("{key}\nabandoned").as_bytes())[..40]
        ),
        json!({"review": rev_id, "unit": unit, "verdict": "abandoned"}),
    );
    let mut s = Script::new(vec![get_step, close_abandon]);
    assert_eq!(
        execute(
            &mut s,
            "close",
            &json!({"review": key, "verdict": "abandoned"})
        )
        .unwrap(),
        (
            json!({"status": "closed", "verdict": "abandoned", "report_sha256": null}),
            0
        )
    );
    s.finish();

    // 2. Plain key with a report snapshots the report and closes cleanly.
    let h = hash(VERDICT);
    let get_step2 = step(
        "ont",
        "get",
        json!({"id": rev_id}),
        json!({"status": "ok", "result": {"objects": [{
            "id": rev_id,
            "head": "current",
            "observations": [{"revision": "current", "change": "initial", "fields": {
                "status": {"kind": "value", "value": "running"},
            }}]
        }]}}),
    );
    let close_accept = apply(
        "close_unit_review",
        format!("rv-close-{}", &hash(format!("{key}\n{h}").as_bytes())[..40]),
        json!({"review": rev_id, "verdict": "accept", "report": kept(&h), "report_sha256": h}),
    );
    let mut s = Script::new(vec![get_step2, close_accept]);
    assert_eq!(
        execute(&mut s, "close", &json!({"review": key, "report": REPORT})).unwrap(),
        (
            json!({"status": "closed", "verdict": "accept", "report_sha256": h}),
            0
        )
    );
    s.finish();

    // 3. Empty, whitespace, control, or oversized plain keys are refused before any call.
    for bad in [
        json!(""),
        json!("   "),
        json!("has space"),
        json!("bad\nkey"),
        json!("k".repeat(201)),
    ] {
        refusal(
            &mut Script::new(vec![]),
            "close",
            &json!({"review": bad, "verdict": "abandoned"}),
            "invalid_input",
            "review",
        );
    }
}

// spec: specs/ap/review.md#R12
#[test]
fn r12_reap_abandons_stale_running_reviews_and_keeps_fresh_ones() {
    // Script wall clock is NOW = 2026-11-14T09:30:00Z. Default stale age is 7200s (07:30:00Z).
    let search_running = |objects: Vec<Value>| {
        step(
            "ont",
            "search",
            json!({
                "object_type": "review",
                "where": {"all": [{"eq": ["status", "running"]}]},
                "limit": 200,
            }),
            json!({
                "status": "ok",
                "result": {
                    "basis": {"qualified": true},
                    "objects": objects,
                    "continuation": null,
                }
            }),
        )
    };
    let unit = id("unit");
    let stale_plain = review_obj(
        "rev-stale-plain",
        json!({"status": "running", "started_at": "2026-11-14T07:00:00Z"}),
    );
    let stale_unit = review_obj(
        "rev-stale-unit",
        json!({"status": "running", "started_at": "2026-11-14T07:30:00Z", "unit": unit}),
    );
    let stale_raced = review_obj(
        "rev-stale-raced",
        json!({"status": "running", "started_at": "2026-11-14T01:00:00Z"}),
    );
    let fresh = review_obj(
        "rev-fresh",
        json!({"status": "running", "started_at": "2026-11-14T08:00:00Z"}),
    );

    let close_plain = apply(
        "close_unit_review",
        format!("rv-close-{}", &hash(b"rev-stale-plain\nabandoned")[..40]),
        json!({"review": stale_plain["id"], "verdict": "abandoned"}),
    );
    let close_unit = apply(
        "close_unit_review",
        format!("rv-close-{}", &hash(b"rev-stale-unit\nabandoned")[..40]),
        json!({"review": stale_unit["id"], "unit": unit, "verdict": "abandoned"}),
    );
    let mut close_raced = apply(
        "close_unit_review",
        format!("rv-close-{}", &hash(b"rev-stale-raced\nabandoned")[..40]),
        json!({"review": stale_raced["id"], "verdict": "abandoned"}),
    );
    close_raced.success = false;
    close_raced.bytes = serde_json::to_vec(&json!({
        "status": "refused",
        "code": "submission_criteria",
        "failed": ["review_not_running"],
    }))
    .unwrap();

    let mut s = Script::new(vec![
        search_running(vec![stale_plain, stale_unit, stale_raced, fresh]),
        close_plain,
        close_unit,
        close_raced,
    ]);
    let (v, code) = execute(&mut s, "reap", &json!({})).unwrap();
    assert_eq!(
        (v, code),
        (
            json!({
                "status": "reaped",
                "abandoned": ["rev-stale-plain", "rev-stale-unit"],
                "kept": 1,
            }),
            0
        )
    );
    s.finish();

    // Custom `older_than_seconds` and `--store` forwarding.
    let store_path = "/root/workspace/work/example/store.sqlite";
    let custom_stale = review_obj(
        "rev-10m",
        json!({"status": "running", "started_at": "2026-11-14T09:20:00Z"}),
    );
    let mut sr = search_running(vec![custom_stale.clone()]);
    sr.argv.extend(["--store".into(), store_path.into()]);
    let mut ca = apply(
        "close_unit_review",
        format!("rv-close-{}", &hash(b"rev-10m\nabandoned")[..40]),
        json!({"review": custom_stale["id"], "verdict": "abandoned"}),
    );
    ca.argv.extend(["--store".into(), store_path.into()]);
    let mut s = Script::new(vec![sr, ca]);
    let (v, code) = execute(
        &mut s,
        "reap",
        &json!({"older_than_seconds": 300, "store": store_path}),
    )
    .unwrap();
    assert_eq!(
        (v, code),
        (
            json!({"status": "reaped", "abandoned": ["rev-10m"], "kept": 0}),
            0
        )
    );
    s.finish();

    // Invalid `older_than_seconds` is refused before any store call.
    for bad in [json!(0), json!(-1), json!("60"), Value::Null] {
        refusal(
            &mut Script::new(vec![]),
            "reap",
            &json!({"older_than_seconds": bad}),
            "invalid_input",
            "older_than_seconds",
        );
    }
}

/// The `start_unit_review` apply of a review of `kind` of `owner/repo` at `HEAD` with no pull request, by `opus`,
/// with the `extra` members.
fn landed_apply(kind: &str, extra: Value) -> Step {
    let prompt_hash = hash(b"Review this head\n");
    let mut parameters = json!({"kind":kind,"head":HEAD,"base":BASE,"repository":"owner/repo","model":"opus","family":"anthropic","effort":"high","prompt":PROMPT,"prompt_sha256":prompt_hash});
    for (k, v) in extra.as_object().unwrap() {
        parameters[k] = v.clone();
    }
    apply(
        "start_unit_review",
        format!(
            "rv-start-{}",
            &hash(format!("example\n{kind}\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
        ),
        parameters,
    )
}
/// `admission_request("opus", author_family)` of `kind` without `pull_request`: a look at a head that has landed.
fn landed_request(kind: &str, author_family: Option<&str>) -> Value {
    let mut r = admission_request("opus", author_family);
    r["kind"] = json!(kind);
    r.as_object_mut().unwrap().remove("pull_request");
    r
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_a_packet_of_a_landed_head_by_the_authors_family_is_refused() {
    // `review_same_family` before the prompt and any write; no owner word can name a head without a pull request.
    let policy = admission_policy(Some(true));
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    let detail = refusal(
        &mut s,
        "start",
        &landed_request("packet", Some("anthropic")),
        "review_same_family",
        "model",
    );
    assert_eq!(
        detail,
        json!({"family": "anthropic", "author_family": "anthropic"})
    );
    assert!(s.calls.is_empty(), "{:?}", s.calls);
    let mut r = landed_request("packet", Some("anthropic"));
    r["owner_word"] = json!("w-1");
    let mut s = Script::new(vec![]).with_policy(&policy);
    refusal(&mut s, "start", &r, "invalid_input", "owner_word");
    assert!(s.calls.is_empty(), "{:?}", s.calls);
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_a_packet_of_a_landed_head_needs_the_authors_family() {
    let mut s = Script::new(vec![]).with_policy(&admission_policy(Some(true)));
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &landed_request("packet", None),
        "invalid_input",
        "author_family",
    );
    assert!(s.calls.is_empty(), "{:?}", s.calls);
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_a_packet_of_a_landed_head_by_another_family_with_quota_starts() {
    // It starts after the quota probe, nothing admitted, no hosting service read.
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.40)]),
        landed_apply("packet", json!({"author_family": "openai"})),
    ])
    .with_policy(&admission_policy(Some(true)));
    let r = landed_request("packet", Some("openai"));
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_a_packet_of_a_landed_head_by_another_family_without_quota_is_refused() {
    let mut s = Script::new(vec![quota_search_accounts(&[("a", 0.95)])])
        .with_policy(&admission_policy(Some(true)));
    s.files.remove(PROMPT);
    let r = landed_request("packet", Some("openai"));
    refusal(&mut s, "start", &r, "cross_family_unavailable", "model");
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_a_packet_of_a_landed_head_records_the_admission_of_cross_family_false() {
    // With `cross_family` false the author's family is admitted and recorded, as with a pull request (R6 (c)).
    let mut s = Script::new(vec![landed_apply(
        "packet",
        json!({"author_family": "anthropic", "same_family_admitted": true}),
    )])
    .with_policy(&admission_policy(Some(false)));
    let r = landed_request("packet", Some("anthropic"));
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_a_packet_of_a_landed_head_with_a_unit_follows_the_family_rule() {
    // `ap deliver` accepts such a review by kind, head and repository alone, so the unit does not open the family rule.
    let policy = admission_policy(Some(true));
    let mut r = landed_request("packet", Some("anthropic"));
    r["unit"] = json!("u-1");
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(&mut s, "start", &r, "review_same_family", "model");
    assert!(s.calls.is_empty(), "{:?}", s.calls);
    // Without the author's family it is `invalid_input` (R6 (a)): only a unit beside a pull request needs none.
    let mut none = landed_request("packet", None);
    none["unit"] = json!("u-1");
    let mut s = Script::new(vec![]).with_policy(&policy);
    refusal(&mut s, "start", &none, "invalid_input", "author_family");
    assert!(s.calls.is_empty(), "{:?}", s.calls);
    // The owner's word beside a unit stays `invalid_input`.
    r["owner_word"] = json!("w-1");
    let mut s = Script::new(vec![]).with_policy(&policy);
    refusal(&mut s, "start", &r, "invalid_input", "owner_word");
    assert!(s.calls.is_empty(), "{:?}", s.calls);
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_other_kinds_and_a_packet_without_a_repository_start_as_before() {
    let policy = admission_policy(Some(true));
    // A design review of a head without a pull request and without an author family starts as before.
    let mut s = Script::new(vec![landed_apply("design", json!({}))]).with_policy(&policy);
    let r = landed_request("design", None);
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
    // So does one by the author's own family: no admission is read or recorded.
    let mut s = Script::new(vec![landed_apply(
        "design",
        json!({"author_family": "anthropic"}),
    )])
    .with_policy(&policy);
    let r = landed_request("design", Some("anthropic"));
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
    // A packet without a repository (and so without a pull request) starts as before.
    let mut s = Script::new(vec![{
        let mut a = landed_apply("packet", json!({"author_family": "anthropic"}));
        a.body["parameters"]
            .as_object_mut()
            .unwrap()
            .remove("repository");
        a
    }])
    .with_policy(&policy);
    let mut r = landed_request("packet", Some("anthropic"));
    r.as_object_mut().unwrap().remove("repository");
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_reviews_rank_enforces_order_unknown_author_gpt_and_r14() {
    let rank = json!([
        ["opus"],
        ["fable"],
        ["gemini-4-neon-*"],
        ["sonnet"],
        ["gemini-helium-*"],
    ]);
    let ordered = [
        ("opus", "anthropic"),
        ("fable", "anthropic"),
        ("gemini-4-neon-high", "google"),
        ("sonnet", "anthropic"),
        ("gemini-helium-high", "google"),
    ];
    let rank_policy = |cross: bool| {
        let mut p = admission_policy(Some(cross));
        p["reviews"] = json!({"rank": rank});
        p["models"]["allowed"] = json!([
            "opus",
            "fable",
            "gemini-4-neon-high",
            "sonnet",
            "gemini-helium-high",
            "gemini-helium-low",
            "haiku",
            "gemini-4-argon-high",
            "gemini-4-carbon-high",
            "gpt-6.2-sol",
            "gpt-6.1-terra",
        ]);
        p["accounts"] = json!({
            "claude": ["/scratch/a"],
            "agy": ["/scratch/g"],
        });
        p["quota_routing"]["tiers"] = json!({
            "review_large": [
                {"runtime": "claude", "model": "opus", "effort": "high"},
                {"runtime": "claude", "model": "fable", "effort": "high"},
                {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
            ],
            "review_medium": [
                {"runtime": "claude", "model": "sonnet", "effort": "medium"},
                {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"},
            ],
        });
        p
    };

    // Every pair of the order, both ways (with cross_family false so pure rank is checked on all 25 pairs).
    let policy_no_cf = rank_policy(false);
    for (rev_idx, (reviewer, rev_fam)) in ordered.iter().enumerate() {
        for (auth_idx, (author, auth_fam)) in ordered.iter().enumerate() {
            let mut req = admission_request(reviewer, None);
            req["author_model"] = json!(author);
            if rev_idx <= auth_idx {
                let mut extra = json!({"author_family": auth_fam});
                if rev_fam == auth_fam {
                    extra["same_family_admitted"] = json!(true);
                }
                let mut s = Script::new(vec![
                    search_reviews(vec![]),
                    pr(HEAD, "OPEN", "main"),
                    missing_derived_review(),
                    admission_apply(reviewer, rev_fam, extra),
                ])
                .with_policy(&policy_no_cf);
                assert_eq!(
                    execute(&mut s, "start", &req).unwrap().1,
                    0,
                    "expected reviewer {reviewer} ({rev_idx}) to review author {author} ({auth_idx})"
                );
                s.finish();
            } else {
                let mut s = Script::new(vec![]).with_policy(&policy_no_cf);
                s.files.remove(PROMPT);
                refusal(&mut s, "start", &req, "review_below_author", "model");
                assert!(s.calls.is_empty(), "{reviewer} vs {author}: {:?}", s.calls);
            }
        }
    }

    // With cross_family true:
    // Missing, null, or malformed author_model -> invalid_input (field author_model) before any call.
    let policy = rank_policy(true);
    for bad in [
        None,
        Some(Value::Null),
        Some(json!("")),
        Some(json!("opus*")),
        Some(json!("bad model")),
        Some(json!(42)),
    ] {
        let mut req = admission_request("opus", Some("google"));
        if let Some(v) = bad {
            req["author_model"] = v;
        }
        let mut s = Script::new(vec![]).with_policy(&policy);
        refusal(&mut s, "start", &req, "invalid_input", "author_model");
        assert!(s.calls.is_empty(), "{:?}", s.calls);
    }

    // author_family given beside author_model must match family_of(author_model).
    for (author_model, bad_family) in [
        ("gemini-helium-high", "anthropic"),
        ("opus", "google"),
        ("gpt-6.2-sol", "anthropic"),
        ("invented-model", "google"),
    ] {
        let mut req = admission_request("opus", Some(bad_family));
        req["author_model"] = json!(author_model);
        let mut s = Script::new(vec![]).with_policy(&policy);
        refusal(&mut s, "start", &req, "invalid_input", "author_family");
        assert!(s.calls.is_empty(), "{author_model} / {bad_family}");
    }

    // Unknown/unranked author counts as above all: even opus is refused review_below_author.
    for unknown_author in [
        "haiku",
        "gemini-4-argon-high",
        "gemini-4-carbon-high",
        "gpt-6.2-sol",
        "invented-model",
    ] {
        let mut req = admission_request("opus", None);
        req["author_model"] = json!(unknown_author);
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        refusal(&mut s, "start", &req, "review_below_author", "model");
        assert!(s.calls.is_empty(), "unknown author {unknown_author}");
    }

    // GPT and other unranked models may not review, even against the lowest ranked author.
    for bad_reviewer in [
        "gpt-6.2-sol",
        "gpt-6.1-terra",
        "haiku",
        "gemini-4-argon-high",
        "gemini-4-carbon-high",
        "invented-model",
    ] {
        let mut req = admission_request(bad_reviewer, None);
        req["author_model"] = json!("gemini-helium-low");
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        refusal(&mut s, "start", &req, "review_below_author", "model");
        assert!(s.calls.is_empty(), "bad reviewer {bad_reviewer}");
    }

    // R14 owner_word does NOT lift rank: sonnet reviewing opus with owner_word is refused review_below_author
    // with zero store calls.
    let mut lower_with_word = admission_request("sonnet", Some("anthropic"));
    lower_with_word["author_model"] = json!("opus");
    lower_with_word["owner_word"] = json!("w-1");
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &lower_with_word,
        "review_below_author",
        "model",
    );
    assert!(s.calls.is_empty(), "R14 must not read word when below rank");

    // R14 owner_word with equal rank (opus reviewing opus) still admits.
    let mut equal_with_word = admission_request("opus", Some("anthropic"));
    equal_with_word["author_model"] = json!("opus");
    equal_with_word["owner_word"] = json!("w-1");
    let mut s = Script::new(vec![
        word_get(
            "w-1",
            same_family_word("owner/repo#12:same_family_review"),
            NOW,
        ),
        get_of("request", "rq-1", json!({"words_verified": true})),
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply(
            "opus",
            "anthropic",
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ])
    .with_policy(&policy);
    assert_eq!(execute(&mut s, "start", &equal_with_word).unwrap().1, 0);
    s.finish();

    // Cross-family equal/higher rank (opus reviewing gemini-4-neon-high) still runs quota check and omits author_model.
    let mut req = admission_request("opus", None);
    req["author_model"] = json!("gemini-4-neon-high");
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.40)]),
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"author_family": "google"})),
    ])
    .with_policy(&policy);
    assert_eq!(execute(&mut s, "start", &req).unwrap().1, 0);
    s.finish();
}

// spec: specs/ap/review.md#R6
#[test]
fn r6_reviews_rank_covers_unit_pr_and_landed_packet_and_names_unranked() {
    let rank = json!([
        ["opus"],
        ["fable"],
        ["gemini-4-neon-*"],
        ["sonnet"],
        ["gemini-helium-*"],
    ]);
    let rank_policy = |cross: bool| {
        let mut p = admission_policy(Some(cross));
        p["reviews"] = json!({"rank": rank});
        p["models"]["allowed"] = json!([
            "opus",
            "fable",
            "gemini-4-neon-high",
            "sonnet",
            "gemini-helium-high",
            "gemini-helium-low",
            "haiku",
            "gemini-4-carbon-high",
        ]);
        p["accounts"] = json!({
            "claude": ["/scratch/a"],
            "agy": ["/scratch/g"],
        });
        p["quota_routing"]["tiers"] = json!({
            "review_large": [
                {"runtime": "claude", "model": "opus", "effort": "high"},
                {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
            ],
            "review_medium": [
                {"runtime": "claude", "model": "sonnet", "effort": "medium"},
                {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"},
            ],
        });
        p
    };
    let policy = rank_policy(true);
    let no_rank_policy = admission_policy(Some(true));

    // (a) A request with `pull_request` and `unit`:
    let unit_pr = |reviewer: &str, author_model: Option<&str>| {
        let mut r = admission_request(reviewer, None);
        r["unit"] = json!("u-1");
        if let Some(a) = author_model {
            r["author_model"] = json!(a);
        }
        r
    };
    // Lower reviewer refused before prompt and any store call.
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    let detail = refusal(
        &mut s,
        "start",
        &unit_pr("sonnet", Some("opus")),
        "review_below_author",
        "model",
    );
    assert_eq!(detail["groups"], rank);
    assert!(detail.get("unranked").is_none(), "{detail}");
    assert!(s.calls.is_empty(), "{:?}", s.calls);

    // Unranked reviewer, unranked author, and both unranked name which model(s) are unranked and the groups.
    for (reviewer, author, want_unranked) in [
        (
            "gemini-4-carbon-high",
            "gemini-helium-low",
            json!(["model"]),
        ),
        ("opus", "gemini-4-carbon-high", json!(["author_model"])),
        (
            "gemini-4-carbon-high",
            "haiku",
            json!(["model", "author_model"]),
        ),
    ] {
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        let detail = refusal(
            &mut s,
            "start",
            &unit_pr(reviewer, Some(author)),
            "review_below_author",
            "model",
        );
        assert_eq!(
            detail["unranked"], want_unranked,
            "{reviewer} vs {author}: {detail}"
        );
        assert_eq!(detail["groups"], rank, "{reviewer} vs {author}: {detail}");
        assert!(s.calls.is_empty(), "{reviewer} vs {author}: {:?}", s.calls);
    }

    // Missing author_model refused invalid_input before any call.
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &unit_pr("opus", None),
        "invalid_input",
        "author_model",
    );
    assert!(s.calls.is_empty(), "{:?}", s.calls);

    // Allowed pair with unit + PR succeeds without family/quota probe (even same-family with cross_family true).
    let mut s = Script::new(vec![
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply(
            "opus",
            "anthropic",
            json!({"unit": "u-1", "author_family": "anthropic"}),
        ),
    ])
    .with_policy(&policy);
    assert_eq!(
        execute(&mut s, "start", &unit_pr("opus", Some("opus")))
            .unwrap()
            .1,
        0
    );
    s.finish();

    // Without reviews.rank, unit + PR starts as before without author_model or author_family.
    let mut s = Script::new(vec![
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        admission_apply("opus", "anthropic", json!({"unit": "u-1"})),
    ])
    .with_policy(&no_rank_policy);
    assert_eq!(
        execute(&mut s, "start", &unit_pr("opus", None)).unwrap().1,
        0
    );
    s.finish();

    // (b) A `packet` with a `repository` and without `pull_request` (landed head):
    let landed = |reviewer: &str, author_model: Option<&str>| {
        let mut r = landed_request("packet", None);
        r["model"] = json!(reviewer);
        if let Some(a) = author_model {
            r["author_model"] = json!(a);
        }
        r
    };
    // Lower reviewer refused before prompt and any store call.
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    let detail = refusal(
        &mut s,
        "start",
        &landed("sonnet", Some("opus")),
        "review_below_author",
        "model",
    );
    assert_eq!(detail["groups"], rank);
    assert!(detail.get("unranked").is_none(), "{detail}");
    assert!(s.calls.is_empty(), "{:?}", s.calls);

    // Unranked reviewer, unranked author, and both unranked.
    for (reviewer, author, want_unranked) in [
        (
            "gemini-4-carbon-high",
            "gemini-helium-low",
            json!(["model"]),
        ),
        ("opus", "gemini-4-carbon-high", json!(["author_model"])),
        (
            "gemini-4-carbon-high",
            "haiku",
            json!(["model", "author_model"]),
        ),
    ] {
        let mut s = Script::new(vec![]).with_policy(&policy);
        s.files.remove(PROMPT);
        let detail = refusal(
            &mut s,
            "start",
            &landed(reviewer, Some(author)),
            "review_below_author",
            "model",
        );
        assert_eq!(
            detail["unranked"], want_unranked,
            "{reviewer} vs {author}: {detail}"
        );
        assert_eq!(detail["groups"], rank, "{reviewer} vs {author}: {detail}");
        assert!(s.calls.is_empty(), "{reviewer} vs {author}: {:?}", s.calls);
    }

    // Missing author_model refused invalid_input before any call.
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    refusal(
        &mut s,
        "start",
        &landed("opus", None),
        "invalid_input",
        "author_model",
    );
    assert!(s.calls.is_empty(), "{:?}", s.calls);

    // Landed packet with a unit is also rank-checked before any call.
    let mut landed_unit = landed("sonnet", Some("opus"));
    landed_unit["unit"] = json!("u-1");
    let mut s = Script::new(vec![]).with_policy(&policy);
    s.files.remove(PROMPT);
    let detail = refusal(
        &mut s,
        "start",
        &landed_unit,
        "review_below_author",
        "model",
    );
    assert_eq!(detail["groups"], rank);
    assert!(s.calls.is_empty(), "{:?}", s.calls);

    // Allowed pair succeeds with quota probe and derives author_family from author_model.
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.40)]),
        landed_apply("packet", json!({"author_family": "google"})),
    ])
    .with_policy(&policy);
    assert_eq!(
        execute(&mut s, "start", &landed("opus", Some("gemini-helium-high")))
            .unwrap()
            .1,
        0
    );
    s.finish();

    // Without reviews.rank, landed packet keeps requiring author_family as before, not author_model.
    let mut s = Script::new(vec![
        quota_search_accounts(&[("a", 0.40)]),
        landed_apply("packet", json!({"author_family": "google"})),
    ])
    .with_policy(&no_rank_policy);
    let mut r = landed("opus", None);
    r["author_family"] = json!("google");
    assert_eq!(execute(&mut s, "start", &r).unwrap().1, 0);
    s.finish();
}

struct GateHarness {
    root: PathBuf,
    origin: PathBuf,
    clone: PathBuf,
    work: PathBuf,
    policy: PathBuf,
    steps: VecDeque<Step>,
    files: BTreeMap<String, Vec<u8>>,
    kept: BTreeMap<String, Vec<u8>>,
}

impl GateHarness {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("ap-gate-{name}-{}-{nanos}", std::process::id()));
        let origin = root.join("origin.git");
        let clone = root.join("clone");
        let work = root.join("work");
        let policy = root.join("policy.json");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(work.join("example")).unwrap();
        Self::run_git(
            &root,
            &[
                "init",
                "--bare",
                "--quiet",
                "-b",
                "main",
                origin.to_str().unwrap(),
            ],
        );
        Self::run_git(
            &origin,
            &["config", "uploadpack.allowReachableSHA1InWant", "true"],
        );
        Self::run_git(
            &root,
            &[
                "clone",
                "--quiet",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        std::fs::write(
            &policy,
            serde_json::to_vec(&json!({
                "repositories": {
                    "owner/repo": { "clone": clone.to_str().unwrap() }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        Self {
            root,
            origin,
            clone,
            work,
            policy,
            steps: VecDeque::new(),
            files: BTreeMap::new(),
            kept: BTreeMap::new(),
        }
    }

    fn run_git(dir: &std::path::Path, argv: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(argv)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {argv:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    }

    fn seed_work(&self, name: &str) -> PathBuf {
        let wt = self.root.join(name);
        Self::run_git(
            &self.root,
            &[
                "clone",
                "--quiet",
                self.origin.to_str().unwrap(),
                wt.to_str().unwrap(),
            ],
        );
        wt
    }

    fn commit_at(dir: &std::path::Path, msg: &str, when: Option<&str>) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.arg("-C")
            .arg(dir)
            .args(["commit", "--quiet", "--allow-empty", "-m", msg])
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
        if let Some(t) = when {
            cmd.env("GIT_AUTHOR_DATE", t).env("GIT_COMMITTER_DATE", t);
        }
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "commit {msg}: {:?}", out.stderr);
        Self::run_git(dir, &["rev-parse", "HEAD"])
    }

    fn report_path(&mut self, bytes: &[u8]) -> String {
        let p = self
            .work
            .join("example/report.md")
            .to_string_lossy()
            .into_owned();
        self.files.insert(p.clone(), bytes.to_vec());
        p
    }

    fn finish(&self) {
        assert!(self.steps.is_empty(), "expected call omitted");
    }
}

impl Drop for GateHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl System for GateHarness {
    fn call(&mut self, program: &str, argv: &[String], body: &Value, _ms: u64) -> Answer {
        if program == "git" {
            let out = std::process::Command::new("git")
                .args(argv)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            let stdout = out.stdout;
            let bytes = if stdout.is_empty() {
                out.stderr
            } else {
                stdout.clone()
            };
            return Ok(Reply {
                success: out.status.success(),
                exit: out.status.code(),
                stdout,
                bytes,
            });
        }
        let expected = self.steps.pop_front().expect("unexpected non-git call");
        assert_eq!(
            (program, argv, body),
            (expected.program, expected.argv.as_slice(), &expected.body)
        );
        Ok(Reply {
            success: expected.success,
            exit: None,
            stdout: expected.bytes.clone(),
            bytes: expected.bytes,
        })
    }

    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if let Some(b) = self.files.get(path) {
            return Ok(b.clone());
        }
        std::fs::read(path)
    }

    fn work_root(&self) -> PathBuf {
        self.work.clone()
    }

    fn policy_file(&self) -> Option<PathBuf> {
        Some(self.policy.clone())
    }

    fn keep_report(&mut self, sha: &str, bytes: &[u8]) -> std::io::Result<String> {
        let p = kept(sha);
        self.kept.insert(p.clone(), bytes.to_vec());
        Ok(p)
    }

    fn wall(&self) -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(NOW)
    }
}

fn gate_refusal(h: &mut GateHarness, verb: &str, r: &Value, code: &str, field: &str) -> Value {
    // Unexpected non-git calls (e.g. `ont action apply`) panic in GateHarness::call.
    let e = execute(h, verb, r).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), (code, field));
    e.detail
}

fn gate_put_list(wt: &std::path::Path, content: &[u8]) {
    let dir = wt.join("ci");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("gate-files.json"), content).unwrap();
    GateHarness::run_git(wt, &["add", "ci/gate-files.json"]);
}

// spec: specs/ap/review.md#R15
#[test]
fn r15_gate_rename_delete_stale_main_landed_head_and_branch_before_list() {
    let mut h = GateHarness::new("g2-paths");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    gate_put_list(
        &main_wt,
        br#"{"paths":["check","ci/gate-files.json","ci/**"]}"#,
    );
    GateHarness::run_git(&main_wt, &["add", "check"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);

    // 1. Rename out of the list is still caught (`--no-renames`).
    let ren_wt = h.seed_work("ren-wt");
    GateHarness::run_git(&ren_wt, &["checkout", "--quiet", "-b", "ren", &base]);
    GateHarness::run_git(&ren_wt, &["mv", "check", "safe.txt"]);
    let ren_head = GateHarness::commit_at(&ren_wt, "rename", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&ren_wt, &["push", "--quiet", "origin", "ren"]);
    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": ren_head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": ["check"]}), 0));

    // 2. Deleted gate file is still caught.
    let del_wt = h.seed_work("del-wt");
    GateHarness::run_git(&del_wt, &["checkout", "--quiet", "-b", "del", &base]);
    GateHarness::run_git(&del_wt, &["rm", "check"]);
    let del_head = GateHarness::commit_at(&del_wt, "delete", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&del_wt, &["push", "--quiet", "origin", "del"]);
    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": del_head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": ["check"]}), 0));

    // 3. A change that empties ci/gate-files.json still asks about it.
    let empty_wt = h.seed_work("empty-wt");
    GateHarness::run_git(&empty_wt, &["checkout", "--quiet", "-b", "empty", &base]);
    gate_put_list(&empty_wt, br#"{"paths":[]}"#);
    let empty_head = GateHarness::commit_at(&empty_wt, "empty-list", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&empty_wt, &["push", "--quiet", "origin", "empty"]);
    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": empty_head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": ["ci/gate-files.json"]}), 0));

    // 4. Stale `origin/main` is refreshed before reading the list.
    std::fs::write(main_wt.join("extra.sh"), b"echo ok\n").unwrap();
    gate_put_list(
        &main_wt,
        br#"{"paths":["check","ci/gate-files.json","ci/**","extra.sh"]}"#,
    );
    GateHarness::run_git(&main_wt, &["add", "extra.sh"]);
    let _new_main = GateHarness::commit_at(&main_wt, "add-extra", Some("2026-11-12T02:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
    let stale_wt = h.seed_work("stale-wt");
    GateHarness::run_git(&stale_wt, &["checkout", "--quiet", "-b", "stale", &base]);
    std::fs::write(stale_wt.join("extra.sh"), b"echo changed\n").unwrap();
    GateHarness::run_git(&stale_wt, &["add", "extra.sh"]);
    let stale_head = GateHarness::commit_at(&stale_wt, "touch-extra", Some("2026-11-12T02:30:00Z"));
    GateHarness::run_git(&stale_wt, &["push", "--quiet", "origin", "stale"]);
    GateHarness::run_git(&h.clone, &["update-ref", "refs/remotes/origin/main", &base]);
    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": stale_head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": ["extra.sh"]}), 0));

    // 5. Landed head (merged into origin/main) uses merge-base with the merge's first parent.
    let landed_wt = h.seed_work("landed-wt");
    GateHarness::run_git(&landed_wt, &["checkout", "--quiet", "-b", "feat", &base]);
    std::fs::write(landed_wt.join("check"), b"#!/bin/sh\necho changed\n").unwrap();
    GateHarness::run_git(&landed_wt, &["add", "check"]);
    let feat_head = GateHarness::commit_at(&landed_wt, "feat-check", Some("2026-11-12T03:00:00Z"));
    GateHarness::run_git(&landed_wt, &["push", "--quiet", "origin", "feat"]);
    GateHarness::run_git(&main_wt, &["fetch", "--quiet", "origin", "main", "feat"]);
    GateHarness::run_git(
        &main_wt,
        &[
            "merge",
            "--no-ff",
            "--quiet",
            "-m",
            "merge feat",
            &feat_head,
        ],
    );
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": feat_head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": ["check"]}), 0));

    // 6. Branch cut before the list landed that changes `check` is still asked.
    let mut h2 = GateHarness::new("g2-before-list");
    let wt0 = h2.seed_work("wt0");
    std::fs::write(wt0.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    GateHarness::run_git(&wt0, &["add", "check"]);
    let pre = GateHarness::commit_at(&wt0, "pre", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&wt0, &["push", "--quiet", "origin", "HEAD:main"]);
    let add_wt = h2.seed_work("add-wt");
    GateHarness::run_git(&add_wt, &["checkout", "--quiet", "-b", "add", &pre]);
    gate_put_list(&add_wt, br#"{"paths":["check","ci/gate-files.json"]}"#);
    let add_head = GateHarness::commit_at(&add_wt, "add-list", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&add_wt, &["push", "--quiet", "origin", "add"]);
    let (v, code) = execute(
        &mut h2,
        "gate",
        &json!({"repository": "owner/repo", "head": add_head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": []}), 0));
    GateHarness::run_git(&wt0, &["fetch", "--quiet", "origin", "add"]);
    GateHarness::run_git(&wt0, &["merge", "--ff-only", "--quiet", &add_head]);
    GateHarness::run_git(&wt0, &["push", "--quiet", "origin", "HEAD:main"]);
    let old_wt = h2.seed_work("old-wt");
    GateHarness::run_git(&old_wt, &["checkout", "--quiet", "-b", "old", &pre]);
    std::fs::write(old_wt.join("check"), b"#!/bin/sh\necho old-branch\n").unwrap();
    GateHarness::run_git(&old_wt, &["add", "check"]);
    let old_head = GateHarness::commit_at(&old_wt, "old-check", Some("2026-11-12T02:00:00Z"));
    GateHarness::run_git(&old_wt, &["push", "--quiet", "origin", "old"]);
    let (v, code) = execute(
        &mut h2,
        "gate",
        &json!({"repository": "owner/repo", "head": old_head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": ["check"]}), 0));
}

// spec: specs/ap/review.md#R15
#[test]
fn r15_gate_refuses_symlink_lf_path_and_unread_or_empty_lists() {
    let mut h = GateHarness::new("g2-bad");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    gate_put_list(&main_wt, br#"{"paths":["check","ci/**"]}"#);
    GateHarness::run_git(&main_wt, &["add", "check"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);

    // Symbolic link replacing a gate file -> gate_path_unusable.
    let sym_wt = h.seed_work("sym-wt");
    GateHarness::run_git(&sym_wt, &["checkout", "--quiet", "-b", "sym", &base]);
    std::fs::remove_file(sym_wt.join("check")).unwrap();
    std::os::unix::fs::symlink("/bin/true", sym_wt.join("check")).unwrap();
    GateHarness::run_git(&sym_wt, &["add", "check"]);
    let sym_head = GateHarness::commit_at(&sym_wt, "sym", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&sym_wt, &["push", "--quiet", "origin", "sym"]);
    let err = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": sym_head}),
    )
    .unwrap_err();
    assert_eq!(err.code, "gate_path_unusable");

    // Line feed in a matched path -> gate_path_unusable.
    let lf_wt = h.seed_work("lf-wt");
    GateHarness::run_git(&lf_wt, &["checkout", "--quiet", "-b", "lf", &base]);
    std::fs::write(lf_wt.join("ci/bad\nname.sh"), b"echo x\n").unwrap();
    GateHarness::run_git(&lf_wt, &["add", "ci/bad\nname.sh"]);
    let lf_head = GateHarness::commit_at(&lf_wt, "lf", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&lf_wt, &["push", "--quiet", "origin", "lf"]);
    let err = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": lf_head}),
    )
    .unwrap_err();
    assert_eq!(err.code, "gate_path_unusable");

    // Unreadable or empty list at origin/main -> gate_files_unread (never empty list).
    for bad in [
        b"not json".as_slice(),
        br#"{"paths":[]}"#,
        br#"{"paths":[123]}"#,
        br#"{"paths":["../escape"]}"#,
        br#"{"other":["check"]}"#,
    ] {
        gate_put_list(&main_wt, bad);
        GateHarness::commit_at(&main_wt, "bad-list", Some("2026-11-12T02:00:00Z"));
        GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
        let err = execute(
            &mut h,
            "gate",
            &json!({"repository": "owner/repo", "head": sym_head}),
        )
        .unwrap_err();
        assert_eq!(
            err.code,
            "gate_files_unread",
            "{:?}",
            String::from_utf8_lossy(bad)
        );
    }

    // Failed fetch refuses gate_files_unread.
    GateHarness::run_git(
        &h.clone,
        &["remote", "set-url", "origin", "/nonexistent/origin.git"],
    );
    let err = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": sym_head}),
    )
    .unwrap_err();
    assert_eq!(err.code, "gate_files_unread");
}

// spec: specs/ap/review.md#R16
// spec: specs/ap/review.md#R17
#[test]
fn r16_r17_gate_answer_parsing_and_close_refusals() {
    let mut h = GateHarness::new("g3-g4");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(main_wt.join("check.py"), b"print(1)\n").unwrap();
    gate_put_list(&main_wt, br#"{"paths":["check","check.py"]}"#);
    GateHarness::run_git(&main_wt, &["add", "check", "check.py"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
    let wt = h.seed_work("pr-wt");
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base]);
    std::fs::write(wt.join("check"), b"#!/bin/sh\necho hi\n").unwrap();
    std::fs::write(wt.join("check.py"), b"print(2)\n").unwrap();
    GateHarness::run_git(&wt, &["add", "check", "check.py"]);
    let head = GateHarness::commit_at(&wt, "pr", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "pr"]);

    // 1. Missing answer and prefix-only match (`check.py` never satisfies `check`).
    let rep = h.report_path(b"Verdict: accept\nhead\nGate: check.py: no\n");
    let (v, _) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head, "report": rep}),
    )
    .unwrap();
    assert_eq!(v["missing"], json!(["check"]));
    assert_eq!(v["weakened"], json!([]));
    assert_eq!(v["less"], json!([]));

    // 2. `no` and `less` inside a code block do not count; `yes` inside a code block DOES count.
    let rep2 = h.report_path(
        b"Verdict: accept\nhead\n```\nGate: check: no\nGate: check.py: yes: passes early\n```\n",
    );
    let (v, _) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head, "report": rep2}),
    )
    .unwrap();
    assert_eq!(v["missing"], json!(["check"]));
    assert_eq!(v["weakened"], json!(["check.py"]));

    // 3. `no` in one part and `yes` in another -> weakened.
    let rep3 = h.report_path(
        b"Verdict: accept\nhead\n## Part 1\nGate: check: no\nGate: check.py: no\n## Part 2\nGate: check: yes: bypass\n",
    );
    let (v, _) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head, "report": rep3}),
    )
    .unwrap();
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["weakened"], json!(["check"]));

    // 4. Bold, backticks and list marks are read through; `less` is reported by close.
    let accept_bytes =
        b"Verdict: accept\nhead\n- **Gate: `check`: no**\n1. Gate: **check.py**: less: skips one test\n";
    let rep4 = h.report_path(accept_bytes);
    let sha4 = hash(accept_bytes);
    h.steps.push_back(get(
        "review",
        json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
    ));
    h.steps.push_back(apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{sha4}").as_bytes())[..40]
        ),
        json!({"review": id("review"), "verdict": "accept", "report": kept(&sha4), "report_sha256": sha4}),
    ));
    let (ans, code) = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": rep4}),
    )
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(ans["less"], json!(["check.py"]));
    assert_eq!(
        h.kept.get(&kept(&sha4)).map(Vec::as_slice),
        Some(accept_bytes.as_slice())
    );
    h.finish();

    // 5. close refuses gate_answer_missing and gate_weakened on accept.
    let miss_rep = h.report_path(b"Verdict: accept\nhead\nGate: check.py: no\n");
    h.steps.push_back(get(
        "review",
        json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
    ));
    let err = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": miss_rep}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str(), err.detail),
        ("gate_answer_missing", "report", json!({"files": ["check"]}))
    );
    h.finish();

    let weak_rep =
        h.report_path(b"Verdict: accept\nhead\nGate: check: yes: bypass\nGate: check.py: no\n");
    h.steps.push_back(get(
        "review",
        json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
    ));
    let err = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": weak_rep}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str(), err.detail),
        ("gate_weakened", "report", json!({"files": ["check"]}))
    );
    h.finish();

    // 6. Repair closes without gate answers.
    let repair_bytes = b"Verdict: repair\nhead\ncheck.py:1\n";
    let repair_rep = h.report_path(repair_bytes);
    let repair_sha = hash(repair_bytes);
    h.steps.push_back(get(
        "review",
        json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
    ));
    h.steps.push_back(apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{repair_sha}").as_bytes())[..40]
        ),
        json!({"review": id("review"), "verdict": "repair", "report": kept(&repair_sha), "report_sha256": repair_sha}),
    ));
    let (ans, code) = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": repair_rep}),
    )
    .unwrap();
    assert_eq!((ans["verdict"].clone(), code), (json!("repair"), 0));
    h.finish();

    // 7. Failed store read on accept WITH `unit` refuses `store_review_unreadable`.
    let accept_rep = h.report_path(accept_bytes);
    let mut bad_get = unavailable_get("review", "review");
    bad_get.success = false;
    h.steps.push_back(bad_get);
    let err = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "unit": id("unit"), "report": accept_rep}),
    )
    .unwrap_err();
    assert_eq!(err.code, "store_review_unreadable");
    h.finish();
}

// spec: specs/ap/review.md#R18
#[test]
fn r18_weakened_gate_owner_word_checks_target_and_head() {
    let mut h = GateHarness::new("g6-word");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    gate_put_list(&main_wt, br#"{"paths":["check"]}"#);
    GateHarness::run_git(&main_wt, &["add", "check"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
    let wt = h.seed_work("pr-wt");
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base]);
    std::fs::write(wt.join("check"), b"#!/bin/sh\necho weak\n").unwrap();
    GateHarness::run_git(&wt, &["add", "check"]);
    let head = GateHarness::commit_at(&wt, "weak-head", Some("2026-11-13T10:00:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "pr"]);
    std::fs::write(wt.join("check"), b"#!/bin/sh\necho weak2\n").unwrap();
    GateHarness::run_git(&wt, &["add", "check"]);
    let other_head = GateHarness::commit_at(&wt, "weak-other", Some("2026-11-13T10:05:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "HEAD:pr2"]);

    let weak_bytes = b"Verdict: accept\nhead\nGate: check: yes: wanted\n";
    let weak_sha = hash(weak_bytes);
    let rep = h.report_path(weak_bytes);
    let rev_fields = |rev_head: &str| json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": rev_head, "pull_request": 12});
    let gate_word = |target: String, status: &str, act: &str| {
        json!({
            "status": status,
            "act_class": act,
            "target": target,
            "request": id_of("request", "rq-1"),
            "granted_at": "2026-11-13T09:30:00Z",
        })
    };
    let good_target = format!("owner/repo#12@{head}:weakened_gate");
    let other_head_target = format!("owner/repo#12@{other_head}:weakened_gate");

    // Valid word naming the exact reviewed head -> closes accept and keeps `yes` (even if committed after granted_at).
    h.steps.push_back(get("review", rev_fields(&head)));
    h.steps.push_back(word_get(
        "w-g",
        gate_word(good_target.clone(), "granted", "bypass_merge"),
        NOW,
    ));
    h.steps
        .push_back(get_of("request", "rq-1", json!({"words_verified": true})));
    h.steps.push_back(apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{weak_sha}").as_bytes())[..40]
        ),
        json!({"review": id("review"), "verdict": "accept", "report": kept(&weak_sha), "report_sha256": weak_sha}),
    ));
    let (ans, code) = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": rep, "owner_word": "w-g"}),
    )
    .unwrap();
    assert_eq!((ans["verdict"].clone(), code), (json!("accept"), 0));
    assert_eq!(
        h.kept.get(&kept(&weak_sha)).map(Vec::as_slice),
        Some(weak_bytes.as_slice())
    );
    h.finish();

    // Refusals in R14 order + missing head, wrong head, and same-family target.
    for (label, steps, want) in [
        (
            "not_granted",
            vec![word_get(
                "w-g",
                gate_word(good_target.clone(), "used", "bypass_merge"),
                NOW,
            )],
            "word_not_granted",
        ),
        (
            "other_act",
            vec![word_get(
                "w-g",
                gate_word(good_target.clone(), "granted", "lift_hold"),
                NOW,
            )],
            "word_other_act",
        ),
        (
            "other_pr",
            vec![word_get(
                "w-g",
                gate_word(
                    format!("owner/repo#13@{head}:weakened_gate"),
                    "granted",
                    "bypass_merge",
                ),
                NOW,
            )],
            "word_other_target",
        ),
        (
            "missing_head",
            vec![word_get(
                "w-g",
                gate_word(
                    "owner/repo#12:weakened_gate".to_owned(),
                    "granted",
                    "bypass_merge",
                ),
                NOW,
            )],
            "word_other_target",
        ),
        (
            "other_head",
            vec![word_get(
                "w-g",
                gate_word(other_head_target, "granted", "bypass_merge"),
                NOW,
            )],
            "word_other_target",
        ),
        (
            "same_family_target",
            vec![word_get(
                "w-g",
                gate_word(
                    "owner/repo#12:same_family_review".to_owned(),
                    "granted",
                    "bypass_merge",
                ),
                NOW,
            )],
            "word_other_target",
        ),
        (
            "not_verified",
            vec![
                word_get(
                    "w-g",
                    gate_word(good_target.clone(), "granted", "bypass_merge"),
                    NOW,
                ),
                get_of("request", "rq-1", json!({"words_verified": false})),
            ],
            "word_not_verified",
        ),
        (
            "expired_clock",
            vec![
                word_get(
                    "w-g",
                    gate_word(good_target, "granted", "bypass_merge"),
                    NOW + 1,
                ),
                get_of("request", "rq-1", json!({"words_verified": true})),
            ],
            "word_expired",
        ),
    ] {
        h.steps.push_back(get("review", rev_fields(&head)));
        h.steps.extend(steps);
        let err = execute(
            &mut h,
            "close",
            &json!({"review": id("review"), "report": rep, "owner_word": "w-g"}),
        )
        .unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            (want, "owner_word"),
            "{label}"
        );
        h.finish();
    }
}

// spec: specs/ap/review.md#R15
#[test]
fn r15_gate_unmapped_repo_and_missing_or_invalid_policy() {
    let mut h = GateHarness::new("g2-unmapped");
    let accept_bytes = b"Verdict: accept\nhead\n\nLooks fine.\n";
    let accept_sha = hash(accept_bytes);
    let rep = h.report_path(accept_bytes);
    let rev_fields = json!({
        "status": "running",
        "kind": "packet",
        "repository": "other/repo",
        "head": HEAD,
        "pull_request": 12,
    });

    // 1. Readable, valid policy file without `other/repo`: unmapped, no gate refusal.
    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "other/repo", "head": HEAD}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": [], "unmapped": true}), 0));
    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "other/repo", "head": HEAD, "report": rep}),
    )
    .unwrap();
    assert_eq!(
        (v, code),
        (
            json!({"files": [], "missing": [], "weakened": [], "less": [], "new": [], "unmapped": true}),
            0
        )
    );
    h.steps.push_back(get("review", rev_fields.clone()));
    h.steps.push_back(apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{accept_sha}").as_bytes())[..40]
        ),
        json!({"review": id("review"), "verdict": "accept", "report": kept(&accept_sha), "report_sha256": accept_sha}),
    ));
    let (ans, code) = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": rep}),
    )
    .unwrap();
    assert_eq!((ans["verdict"].clone(), code), (json!("accept"), 0));
    assert!(ans.get("less").is_none());
    h.finish();

    // 2. Absent policy file still refuses `gate_files_unread`.
    std::fs::remove_file(&h.policy).unwrap();
    let err = execute(
        &mut h,
        "gate",
        &json!({"repository": "other/repo", "head": HEAD}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("gate_files_unread", "repository")
    );
    assert_eq!(err.detail["reason"], json!("repository_not_mapped"));
    h.steps.push_back(get("review", rev_fields.clone()));
    let err = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": rep}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("gate_files_unread", "repository")
    );
    h.finish();

    // 3. Invalid JSON policy file still refuses `gate_files_unread`.
    std::fs::write(&h.policy, b"{not json").unwrap();
    let err = execute(
        &mut h,
        "gate",
        &json!({"repository": "other/repo", "head": HEAD}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("gate_files_unread", "repository")
    );
    assert_eq!(err.detail["reason"], json!("policy_invalid"));
    h.steps.push_back(get("review", rev_fields));
    let err = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": rep}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("gate_files_unread", "repository")
    );
    h.finish();
}

// spec: specs/ap/review.md#R16
#[test]
fn r16_yes_spellings_and_unreadable_answers_never_hide_behind_no() {
    let mut h = GateHarness::new("g1-unreadable");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    gate_put_list(&main_wt, br#"{"paths":["check"]}"#);
    GateHarness::run_git(&main_wt, &["add", "check"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
    let wt = h.seed_work("pr-wt");
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base]);
    std::fs::write(wt.join("check"), b"#!/bin/sh\necho hi\n").unwrap();
    GateHarness::run_git(&wt, &["add", "check"]);
    let head = GateHarness::commit_at(&wt, "pr", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "pr"]);

    // Each `yes` spelling beside `no`, in both orders and across two parts (also inside a fence).
    for yes in [
        "Gate: check: Yes: bypassed",
        "Gate: check: yes - bypassed",
        "Gate: check: yes, bypassed",
        "Gate: check: yes (bypassed)",
    ] {
        for body in [
            format!("Verdict: accept\nhead\nGate: check: no\n{yes}\n"),
            format!("Verdict: accept\nhead\n{yes}\nGate: check: no\n"),
            format!(
                "Verdict: accept\nhead\n## Part 1\nGate: check: no\n## Part 2\n```\n{yes}\n```\n"
            ),
            format!(
                "Verdict: accept\nhead\n## Part 1\n```\n{yes}\n```\n## Part 2\nGate: check: no\n"
            ),
        ] {
            let rep = h.report_path(body.as_bytes());
            let (v, _) = execute(
                &mut h,
                "gate",
                &json!({"repository": "owner/repo", "head": head, "report": rep}),
            )
            .unwrap();
            assert_eq!(v["weakened"], json!(["check"]), "{body}");
            assert_eq!(v["missing"], json!([]), "{body}");
        }
    }

    // An unreadable answer leaves the file in `missing` regardless of `no` / `less`, unless `yes` appears.
    for body in [
        "Verdict: accept\nhead\nGate: check: no\nGate: check: maybe\n",
        "Verdict: accept\nhead\nGate: check: maybe\nGate: check: no\n",
        "Verdict: accept\nhead\nGate: check: less: skips\nGate: check: less:\n",
        "Verdict: accept\nhead\nGate: check: no\n```\nGate: check: maybe\n```\n",
    ] {
        let rep = h.report_path(body.as_bytes());
        let (v, _) = execute(
            &mut h,
            "gate",
            &json!({"repository": "owner/repo", "head": head, "report": rep}),
        )
        .unwrap();
        assert_eq!(v["missing"], json!(["check"]), "{body}");
        assert_eq!(v["weakened"], json!([]), "{body}");
    }
    let rep = h.report_path(b"Verdict: accept\nhead\nGate: check: maybe\nGate: check: Yes: ok\n");
    let (v, _) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head, "report": rep}),
    )
    .unwrap();
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["weakened"], json!(["check"]));
}

// spec: specs/ap/review.md#R17
#[test]
fn r17_repair_and_abandoned_closes_pass_over_unreadable_review() {
    let mut h = GateHarness::new("g4-repair-unreadable");
    let repair_bytes = b"Verdict: repair\nhead\ncheck.py:1\n";
    let repair_sha = hash(repair_bytes);
    let repair_rep = h.report_path(repair_bytes);

    let mut bad_get = unavailable_get("review", "review");
    bad_get.success = false;
    h.steps.push_back(bad_get);
    h.steps.push_back(apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{repair_sha}").as_bytes())[..40]
        ),
        json!({"review": id("review"), "verdict": "repair", "report": kept(&repair_sha), "report_sha256": repair_sha}),
    ));
    let (ans, code) = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": repair_rep}),
    )
    .unwrap();
    assert_eq!((ans["verdict"].clone(), code), (json!("repair"), 0));
    h.finish();

    let mut bad_get2 = unavailable_get("review", "review");
    bad_get2.success = false;
    h.steps.push_back(bad_get2);
    h.steps.push_back(apply(
        "close_unit_review",
        format!("rv-close-{}", &hash(b"review\nabandoned")[..40]),
        json!({"review": id("review"), "verdict": "abandoned"}),
    ));
    let (ans, code) = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "verdict": "abandoned"}),
    )
    .unwrap();
    assert_eq!((ans["verdict"].clone(), code), (json!("abandoned"), 0));
    h.finish();
}

// spec: specs/ap/review.md#R15
#[test]
fn r15_gate_list_always_includes_itself_without_being_named() {
    let mut h = GateHarness::new("g7-self");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    gate_put_list(&main_wt, br#"{"paths":["check"]}"#);
    GateHarness::run_git(&main_wt, &["add", "check"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);

    let wt = h.seed_work("pr-wt");
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base]);
    gate_put_list(&wt, br#"{"paths":["other.sh"]}"#);
    let head = GateHarness::commit_at(&wt, "edit-list", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "pr"]);

    let (v, code) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": ["ci/gate-files.json"]}), 0));
}

// spec: specs/ap/review.md#R15
#[test]
fn r15_failed_fetch_retries_three_times_and_falls_back_only_without_list() {
    struct RetryFake {
        inner: GateHarness,
        fetches: usize,
        fail_fetches: usize,
        pauses: Vec<std::time::Duration>,
    }
    impl System for RetryFake {
        fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
            if program == "git" && argv.iter().any(|a| a == "fetch") {
                self.fetches += 1;
                if self.fetches <= self.fail_fetches {
                    return Ok(Reply {
                        success: false,
                        exit: Some(128),
                        stdout: vec![],
                        bytes: b"network down".to_vec(),
                    });
                }
            }
            self.inner.call(program, argv, body, ms)
        }
        fn pause(&mut self, duration: std::time::Duration) {
            self.pauses.push(duration);
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn work_root(&self) -> PathBuf {
            self.inner.work_root()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn keep_report(&mut self, sha: &str, bytes: &[u8]) -> std::io::Result<String> {
            self.inner.keep_report(sha, bytes)
        }
    }

    let h = GateHarness::new("g5-retry");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("app.rs"), b"fn main() {}\n").unwrap();
    GateHarness::run_git(&main_wt, &["add", "app.rs"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
    GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);
    let wt = h.seed_work("pr-wt");
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base]);
    std::fs::write(wt.join("app.rs"), b"fn main() { let _ = 1; }\n").unwrap();
    GateHarness::run_git(&wt, &["add", "app.rs"]);
    let head = GateHarness::commit_at(&wt, "pr", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "pr"]);
    GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", &head]);

    // 1. All 3 fetches fail, both commits local, no gate list -> list_not_refreshed true.
    let mut rf = RetryFake {
        inner: h,
        fetches: 0,
        fail_fetches: 10,
        pauses: vec![],
    };
    let (v, code) = execute(
        &mut rf,
        "gate",
        &json!({"repository": "owner/repo", "head": head}),
    )
    .unwrap();
    assert_eq!(
        (v, code),
        (json!({"files": [], "list_not_refreshed": true}), 0)
    );
    assert_eq!(rf.fetches, 3);
    assert_eq!(rf.pauses.len(), 2);

    // 2. close on accept also surfaces list_not_refreshed: true.
    let accept_bytes = b"Verdict: accept\nhead\n\nFine.\n";
    let accept_sha = hash(accept_bytes);
    let rep = rf.inner.report_path(accept_bytes);
    rf.fetches = 0;
    rf.pauses.clear();
    rf.inner.steps.push_back(get(
        "review",
        json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
    ));
    rf.inner.steps.push_back(apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{accept_sha}").as_bytes())[..40]
        ),
        json!({"review": id("review"), "verdict": "accept", "report": kept(&accept_sha), "report_sha256": accept_sha}),
    ));
    let (ans, code) = execute(
        &mut rf,
        "close",
        &json!({"review": id("review"), "report": rep}),
    )
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(ans["list_not_refreshed"], json!(true));
    assert_eq!(rf.fetches, 3);
    rf.inner.finish();

    // 3. Two failures then success -> succeeds without list_not_refreshed.
    rf.fetches = 0;
    rf.fail_fetches = 2;
    rf.pauses.clear();
    let (v, code) = execute(
        &mut rf,
        "gate",
        &json!({"repository": "owner/repo", "head": head}),
    )
    .unwrap();
    assert_eq!((v, code), (json!({"files": []}), 0));
    assert_eq!(rf.fetches, 3);

    // 4. Failed fetch with ci/gate-files.json present at origin/main -> gate_files_unread.
    gate_put_list(&main_wt, br#"{"paths":["app.rs"]}"#);
    GateHarness::commit_at(&main_wt, "add-list", Some("2026-11-12T02:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);
    GateHarness::run_git(&rf.inner.clone, &["fetch", "--quiet", "origin", "main"]);
    rf.fetches = 0;
    rf.fail_fetches = 10;
    rf.pauses.clear();
    let err = execute(
        &mut rf,
        "gate",
        &json!({"repository": "owner/repo", "head": head}),
    )
    .unwrap_err();
    assert_eq!(err.code, "gate_files_unread");
    assert_eq!(rf.fetches, 3);
}

// spec: specs/ap/review.md#R16
#[test]
fn r16_longest_gate_path_wins_over_colon_prefix() {
    let mut h = GateHarness::new("g8-longest-path");
    let main_wt = h.seed_work("main-wt");
    gate_put_list(&main_wt, br#"{"paths":["ci/x","ci/x:y"]}"#);
    std::fs::write(main_wt.join("ci/x"), b"echo x\n").unwrap();
    std::fs::write(main_wt.join("ci/x:y"), b"echo xy\n").unwrap();
    GateHarness::run_git(&main_wt, &["add", "ci/x", "ci/x:y"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);

    let wt = h.seed_work("pr-wt");
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base]);
    std::fs::write(wt.join("ci/x"), b"echo x2\n").unwrap();
    std::fs::write(wt.join("ci/x:y"), b"echo xy2\n").unwrap();
    GateHarness::run_git(&wt, &["add", "ci/x", "ci/x:y"]);
    let head = GateHarness::commit_at(&wt, "pr", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "pr"]);

    // `ci/x:y` must match before its prefix `ci/x`, so `yes` is not misread as unreadable `ci/x`.
    let rep_yes =
        h.report_path(b"Verdict: accept\nhead\nGate: ci/x:y: yes: bypass\nGate: ci/x: no\n");
    let (v, _) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head, "report": rep_yes}),
    )
    .unwrap();
    assert_eq!(v["files"], json!(["ci/x", "ci/x:y"]));
    assert_eq!(v["weakened"], json!(["ci/x:y"]));
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["less"], json!([]));

    let rep_less = h
        .report_path(b"Verdict: accept\nhead\nGate: ci/x:y: less: narrows check\nGate: ci/x: no\n");
    let (v, _) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head, "report": rep_less}),
    )
    .unwrap();
    assert_eq!(v["less"], json!(["ci/x:y"]));
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["weakened"], json!([]));

    // `no, only a comment` remains unreadable and therefore missing.
    let rep_comment =
        h.report_path(b"Verdict: accept\nhead\nGate: ci/x: no, only a comment\nGate: ci/x:y: no\n");
    let (v, _) = execute(
        &mut h,
        "gate",
        &json!({"repository": "owner/repo", "head": head, "report": rep_comment}),
    )
    .unwrap();
    assert_eq!(v["missing"], json!(["ci/x"]));
    assert_eq!(v["weakened"], json!([]));
}

// spec: specs/ap/review.md#R16
// spec: specs/ap/review.md#R17
#[test]
fn r16_r17_gate_new_forms_order_and_close_answer() {
    let mut h = GateHarness::new("g9-new");
    let main_wt = h.seed_work("main-wt");
    std::fs::write(main_wt.join("check"), b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(main_wt.join("check.py"), b"print(1)\n").unwrap();
    gate_put_list(&main_wt, br#"{"paths":["check","check.py"]}"#);
    GateHarness::run_git(&main_wt, &["add", "check", "check.py"]);
    let base = GateHarness::commit_at(&main_wt, "base", Some("2026-11-12T00:00:00Z"));
    GateHarness::run_git(&main_wt, &["push", "--quiet", "origin", "HEAD:main"]);

    let wt = h.seed_work("pr-wt");
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base]);
    std::fs::write(wt.join("check"), b"#!/bin/sh\necho hi\n").unwrap();
    std::fs::write(wt.join("check.py"), b"print(2)\n").unwrap();
    GateHarness::run_git(&wt, &["add", "check", "check.py"]);
    let head = GateHarness::commit_at(&wt, "pr", Some("2026-11-12T01:00:00Z"));
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "pr"]);

    let eval = |h: &mut GateHarness, body: &[u8]| {
        let rep = h.report_path(body);
        execute(
            h,
            "gate",
            &json!({"repository": "owner/repo", "head": head, "report": rep}),
        )
        .unwrap()
        .0
    };

    // 1. Valid `new` (including markdown wrapping and case variation).
    for line in [
        "Gate: check: new: adds read op; still judged by read_rights_check",
        "- **Gate: `check`: new: adds read op; still judged by `policy::check`**",
        "Gate: check: NEW: adds read op; Still Judged By ci/test_foo.py",
        "Gate: check: new: adds filter; still judged by none_of filter of search.rs",
    ] {
        let body = format!("Verdict: accept\nhead\n{line}\nGate: check.py: no\n");
        let v = eval(&mut h, body.as_bytes());
        assert_eq!(v["new"], json!(["check"]), "{line}");
        assert_eq!(v["missing"], json!([]), "{line}");
        assert_eq!(v["less"], json!([]), "{line}");
        assert_eq!(v["weakened"], json!([]), "{line}");
    }

    // 2. Invalid `new` (missing phrase, empty name, punctuation-only name, glued word, empty what, trailing empty repeat) -> missing.
    for bad in [
        "Gate: check: new",
        "Gate: check: new:",
        "Gate: check: new: adds read op",
        "Gate: check: new: adds read op; still judged by",
        "Gate: check: new: adds read op; still judged by   ",
        "Gate: check: new: adds read op; still judged by ***",
        "Gate: check: new: adds read op; still judged byx",
        "Gate: check: new: ; still judged by rights_check",
        "Gate: check: new: still judged by rights_check",
        "Gate: check: new: adds read op; still judged by rights_check; still judged by ",
        "Gate: check: new: adds read op; still judged by none",
        "Gate: check: new: adds read op; still judged by **Nothing**.",
        "Gate: check: new: adds read op; still judged by `no check`",
        "Gate: check: new: adds read op; still judged by NO ONE",
        "Gate: check: new: adds read op; still judged by (nobody)",
        "Gate: check: new: adds read op; still judged by `N/A`",
        "Gate: check: new: adds read op; still judged by NA",
        "Gate: check: new: adds read op; still judged by \"unknown\"",
    ] {
        let body = format!("Verdict: accept\nhead\n{bad}\nGate: check.py: no\n");
        let v = eval(&mut h, body.as_bytes());
        assert_eq!(v["missing"], json!(["check"]), "{bad}");
        assert_eq!(v["new"], json!([]), "{bad}");
        assert_eq!(v["weakened"], json!([]), "{bad}");
    }

    // 3. Valid `new` in a code block does not count; invalid `new` in a code block makes it missing.
    let v = eval(
        &mut h,
        b"Verdict: accept\nhead\n```\nGate: check: new: adds op; still judged by auth\n```\nGate: check.py: no\n",
    );
    assert_eq!(v["missing"], json!(["check"]));
    assert_eq!(v["new"], json!([]));

    let v = eval(
        &mut h,
        b"Verdict: accept\nhead\nGate: check: no\n```\nGate: check: new: adds op; still judged by auth\n```\nGate: check.py: no\n",
    );
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["new"], json!([]));

    let v = eval(
        &mut h,
        b"Verdict: accept\nhead\nGate: check: new: adds op; still judged by auth\n```\nGate: check: new: no check\n```\nGate: check.py: no\n",
    );
    assert_eq!(v["missing"], json!(["check"]));
    assert_eq!(v["new"], json!([]));

    // 4. Order: no < less < new < unreadable < yes.
    let v = eval(
        &mut h,
        b"Verdict: accept\nhead\n## Part 1\nGate: check: no\nGate: check.py: less: skips lint\n## Part 2\nGate: check: new: adds op; still judged by auth\nGate: check.py: new: adds flag; still judged by schema\n",
    );
    assert_eq!(v["new"], json!(["check", "check.py"]));
    assert_eq!(v["less"], json!([]));
    assert_eq!(v["missing"], json!([]));
    assert_eq!(v["weakened"], json!([]));

    let v = eval(
        &mut h,
        b"Verdict: accept\nhead\nGate: check: new: adds op; still judged by auth\nGate: check: maybe\nGate: check.py: new: adds flag; still judged by schema\nGate: check.py: Yes: bypass\n",
    );
    assert_eq!(v["missing"], json!(["check"]));
    assert_eq!(v["weakened"], json!(["check.py"]));
    assert_eq!(v["new"], json!([]));

    let v = eval(
        &mut h,
        b"Verdict: accept\nhead\nGate: check: new: adds op; still judged by auth\nGate: check: yes: bypass\nGate: check.py: no\n",
    );
    assert_eq!(v["weakened"], json!(["check"]));
    assert_eq!(v["new"], json!([]));
    assert_eq!(v["missing"], json!([]));

    // 5. `close` accepts with `new` and returns it (omitting `less` when empty).
    let accept_bytes =
        b"Verdict: accept\nhead\nGate: check: new: adds read op; still judged by auth\nGate: check.py: no\n";
    let rep = h.report_path(accept_bytes);
    let sha = hash(accept_bytes);
    h.steps.push_back(get(
        "review",
        json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
    ));
    h.steps.push_back(apply(
        "close_unit_review",
        format!(
            "rv-close-{}",
            &hash(format!("review\n{sha}").as_bytes())[..40]
        ),
        json!({"review": id("review"), "verdict": "accept", "report": kept(&sha), "report_sha256": sha}),
    ));
    let (ans, code) = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": rep}),
    )
    .unwrap();
    assert_eq!(code, 0);
    assert_eq!(ans["new"], json!(["check"]));
    assert!(ans.get("less").is_none());
    h.finish();

    // 6. `close` refuses `gate_answer_missing` for `new` without `still judged by <name>` or with `still judged by none`, and `gate_weakened` for `new` beside `yes`.
    for bad_body in [
        b"Verdict: accept\nhead\nGate: check: new: missing check\nGate: check.py: no\n".as_slice(),
        b"Verdict: accept\nhead\nGate: check: new: adds op; still judged by none\nGate: check.py: no\n".as_slice(),
    ] {
        let miss_rep = h.report_path(bad_body);
        h.steps.push_back(get(
            "review",
            json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
        ));
        let err = execute(
            &mut h,
            "close",
            &json!({"review": id("review"), "report": miss_rep}),
        )
        .unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str(), err.detail),
            ("gate_answer_missing", "report", json!({"files": ["check"]}))
        );
        h.finish();
    }

    let weak_rep = h.report_path(
        b"Verdict: accept\nhead\nGate: check: new: ok; still judged by auth\nGate: check: yes: bypass\nGate: check.py: no\n",
    );
    h.steps.push_back(get(
        "review",
        json!({"status": "running", "kind": "packet", "repository": "owner/repo", "head": head, "pull_request": 12}),
    ));
    let err = execute(
        &mut h,
        "close",
        &json!({"review": id("review"), "report": weak_rep}),
    )
    .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str(), err.detail),
        ("gate_weakened", "report", json!({"files": ["check"]}))
    );
    h.finish();
}

// spec: specs/ap/review.md#R6
// spec: specs/ap/review.md#R14
#[test]
fn r6_r14_same_family_pairs_admission() {
    let rank = json!([
        ["opus"],
        ["fable"],
        ["gemini-4-neon-*"],
        ["sonnet"],
        ["gemini-helium-*"],
    ]);
    let mut h = GateHarness::new("same-family-pairs");
    let wt = h.seed_work("wt");
    std::fs::write(wt.join("README.md"), b"base\n").unwrap();
    std::fs::write(wt.join("safe.txt"), b"base\n").unwrap();
    std::fs::write(wt.join("guarded.rs"), b"base\n").unwrap();
    std::fs::write(wt.join("gate-target.sh"), b"base\n").unwrap();
    gate_put_list(&wt, br#"{"paths":["gate-target.sh"]}"#);
    GateHarness::run_git(
        &wt,
        &[
            "add",
            "README.md",
            "safe.txt",
            "guarded.rs",
            "gate-target.sh",
        ],
    );
    let base_sha = GateHarness::commit_at(&wt, "base", None);
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);
    GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);

    // Branch 1: only unguarded path changed.
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "safe-br", &base_sha]);
    std::fs::write(wt.join("safe.txt"), b"changed\n").unwrap();
    GateHarness::run_git(&wt, &["add", "safe.txt"]);
    let safe_head = GateHarness::commit_at(&wt, "safe change", None);
    GateHarness::run_git(
        &h.clone,
        &["fetch", "--quiet", wt.to_str().unwrap(), &safe_head],
    );

    // Branch 2: one guarded path changed.
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "guarded-br", &base_sha]);
    std::fs::write(wt.join("guarded.rs"), b"changed\n").unwrap();
    GateHarness::run_git(&wt, &["add", "guarded.rs"]);
    let guarded_head = GateHarness::commit_at(&wt, "guarded change", None);
    GateHarness::run_git(
        &h.clone,
        &["fetch", "--quiet", wt.to_str().unwrap(), &guarded_head],
    );

    // Branch 3: one path matching ci/gate-files.json changed.
    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "gate-br", &base_sha]);
    std::fs::write(wt.join("gate-target.sh"), b"changed\n").unwrap();
    GateHarness::run_git(&wt, &["add", "gate-target.sh"]);
    let gate_head = GateHarness::commit_at(&wt, "gate change", None);
    GateHarness::run_git(
        &h.clone,
        &["fetch", "--quiet", wt.to_str().unwrap(), &gate_head],
    );

    // Branch 4: base with corrupt ci/gate-files.json.
    GateHarness::run_git(
        &wt,
        &["checkout", "--quiet", "-b", "corrupt-base-br", &base_sha],
    );
    gate_put_list(&wt, b"{not json");
    let corrupt_base = GateHarness::commit_at(&wt, "corrupt gate list", None);
    std::fs::write(wt.join("safe.txt"), b"changed2\n").unwrap();
    GateHarness::run_git(&wt, &["add", "safe.txt"]);
    let corrupt_head = GateHarness::commit_at(&wt, "safe on corrupt", None);
    GateHarness::run_git(
        &h.clone,
        &["fetch", "--quiet", wt.to_str().unwrap(), &corrupt_head],
    );

    let prompt_path = h
        .work
        .join("example/prompt.md")
        .to_string_lossy()
        .into_owned();
    h.files
        .insert(prompt_path.clone(), b"Review prompt\n".to_vec());

    let clone_path = h.clone.to_str().unwrap().to_owned();
    let set_policy = |h: &mut GateHarness,
                      pairs: Option<Value>,
                      with_rank: bool,
                      with_approval: bool,
                      mapped: bool| {
        let mut p = admission_policy(Some(true));
        p["models"]["allowed"] =
            json!(["opus", "sonnet", "gemini-4-neon-high", "gemini-helium-high"]);
        p["accounts"] = json!({
            "claude": ["/scratch/a"],
            "agy": ["/scratch/g"],
        });
        p["quota_routing"]["tiers"] = json!({
            "review_large": [
                {"runtime": "claude", "model": "opus", "effort": "high"},
                {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
            ],
            "review_medium": [
                {"runtime": "claude", "model": "sonnet", "effort": "medium"},
                {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"},
            ],
        });
        if mapped {
            p["repositories"] = json!({"owner/repo": {"clone": clone_path}});
        }
        if with_approval {
            p["units"] = json!({"approval": {"contract": "verifier", "guarded": ["guarded.rs"], "sample": 2}});
        }
        let mut rev = json!({});
        if with_rank {
            rev["rank"] = rank.clone();
        }
        if let Some(sp) = pairs {
            rev["same_family_pairs"] = sp;
        }
        if !rev.as_object().unwrap().is_empty() {
            p["reviews"] = rev;
        }
        std::fs::write(&h.policy, serde_json::to_vec(&p).unwrap()).unwrap();
    };
    let req_with = |author_model: Option<&str>,
                    reviewer: &str,
                    author_family: Option<&str>,
                    base: Option<&str>,
                    head: &str,
                    with_pr: bool| {
        let mut r = admission_request(reviewer, author_family);
        r["prompt"] = json!(prompt_path);
        r["head"] = json!(head);
        if let Some(b) = base {
            r["base"] = json!(b);
        } else {
            r.as_object_mut().unwrap().remove("base");
        }
        if !with_pr {
            r.as_object_mut().unwrap().remove("pull_request");
        }
        if let Some(am) = author_model {
            r["author_model"] = json!(am);
        }
        r
    };
    let start_step = |head: &str, base: Option<&str>, model: &str, family: &str, extra: Value| {
        let prompt_hash = hash(b"Review prompt\n");
        let mut params = json!({
            "kind": "packet",
            "head": head,
            "model": model,
            "effort": "high",
            "prompt": prompt_path,
            "prompt_sha256": prompt_hash,
            "family": family,
            "repository": "owner/repo",
            "pull_request": 12,
        });
        if let Some(b) = base {
            params["base"] = json!(b);
        }
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        apply(
            "start_unit_review",
            format!(
                "rv-start-{}",
                &hash(format!("example\npacket\n{head}\n{prompt_hash}").as_bytes())[..40]
            ),
            params,
        )
    };

    set_policy(&mut h, Some(json!([["opus", "opus"]])), true, true, true);

    // 1. opus/opus with pull_request and only unguarded paths: admitted, same_family_admitted true.
    h.steps = VecDeque::from(vec![
        search_reviews(vec![]),
        pr(&safe_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&safe_head, &hash(b"Review prompt\n")),
        start_step(
            &safe_head,
            Some(&base_sha),
            "opus",
            "anthropic",
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ]);
    assert_eq!(
        execute(
            &mut h,
            "start",
            &req_with(
                Some("opus"),
                "opus",
                None,
                Some(&base_sha),
                &safe_head,
                true
            ),
        )
        .unwrap()
        .1,
        0
    );
    h.finish();

    // 2. opus/opus with pull_request and one guarded path: refused without owner_word, admitted with owner_word.
    let detail = gate_refusal(
        &mut h,
        "start",
        &req_with(
            Some("opus"),
            "opus",
            None,
            Some(&base_sha),
            &guarded_head,
            true,
        ),
        "review_same_family",
        "model",
    );
    assert_eq!(detail["family"], "anthropic");
    assert_eq!(detail["author_family"], "anthropic");
    assert_eq!(detail["reason"], "guarded_path");
    assert_eq!(detail["paths"], json!(["guarded.rs"]));
    h.finish();

    let mut req_word = req_with(
        Some("opus"),
        "opus",
        None,
        Some(&base_sha),
        &guarded_head,
        true,
    );
    req_word["owner_word"] = json!("w-guarded");
    h.steps = VecDeque::from(vec![
        word_get(
            "w-guarded",
            same_family_word("owner/repo#12:same_family_review"),
            NOW,
        ),
        get_of("request", "rq-1", json!({"words_verified": true})),
        search_reviews(vec![]),
        pr(&guarded_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&guarded_head, &hash(b"Review prompt\n")),
        start_step(
            &guarded_head,
            Some(&base_sha),
            "opus",
            "anthropic",
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ]);
    assert_eq!(execute(&mut h, "start", &req_word).unwrap().1, 0);
    h.finish();

    // 3. opus/opus with pull_request and one ci/gate-files.json path: refused without owner_word, admitted with owner_word.
    let detail = gate_refusal(
        &mut h,
        "start",
        &req_with(
            Some("opus"),
            "opus",
            None,
            Some(&base_sha),
            &gate_head,
            true,
        ),
        "review_same_family",
        "model",
    );
    assert_eq!(detail["reason"], "guarded_path");
    assert_eq!(detail["paths"], json!(["gate-target.sh"]));
    h.finish();

    let mut req_gate_word = req_with(
        Some("opus"),
        "opus",
        None,
        Some(&base_sha),
        &gate_head,
        true,
    );
    req_gate_word["owner_word"] = json!("w-gate");
    h.steps = VecDeque::from(vec![
        word_get(
            "w-gate",
            same_family_word("owner/repo#12:same_family_review"),
            NOW,
        ),
        get_of("request", "rq-1", json!({"words_verified": true})),
        search_reviews(vec![]),
        pr(&gate_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&gate_head, &hash(b"Review prompt\n")),
        start_step(
            &gate_head,
            Some(&base_sha),
            "opus",
            "anthropic",
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ]);
    assert_eq!(execute(&mut h, "start", &req_gate_word).unwrap().1, 0);
    h.finish();

    // 4. opus/opus without pull_request (landed packet): refused review_same_family.
    let detail = gate_refusal(
        &mut h,
        "start",
        &req_with(
            Some("opus"),
            "opus",
            None,
            Some(&base_sha),
            &safe_head,
            false,
        ),
        "review_same_family",
        "model",
    );
    assert_eq!(
        detail,
        json!({"family": "anthropic", "author_family": "anthropic"})
    );
    h.finish();

    // 5. Paths unreadable (missing base, base == head, corrupt gate list, unmapped repo, missing units.approval): refused.
    for (label, b, hd, with_approval, mapped) in [
        ("missing_base", None, safe_head.as_str(), true, true),
        (
            "same_base_head",
            Some(safe_head.as_str()),
            safe_head.as_str(),
            true,
            true,
        ),
        (
            "corrupt_gate_list",
            Some(corrupt_base.as_str()),
            corrupt_head.as_str(),
            true,
            true,
        ),
        (
            "unmapped_repo",
            Some(base_sha.as_str()),
            safe_head.as_str(),
            true,
            false,
        ),
        (
            "missing_approval",
            Some(base_sha.as_str()),
            safe_head.as_str(),
            false,
            true,
        ),
    ] {
        set_policy(
            &mut h,
            Some(json!([["opus", "opus"]])),
            true,
            with_approval,
            mapped,
        );
        let detail = gate_refusal(
            &mut h,
            "start",
            &req_with(Some("opus"), "opus", None, b, hd, true),
            "review_same_family",
            "model",
        );
        assert_eq!(detail["family"], "anthropic", "{label}");
        assert_eq!(detail["author_family"], "anthropic", "{label}");
        assert_eq!(detail["reason"], "paths_unreadable", "{label}");
        h.finish();
    }

    set_policy(&mut h, Some(json!([["opus", "opus"]])), true, true, true);

    // 6. Author opus, lower reviewers (sonnet, neon, helium): refused review_below_author.
    for reviewer in ["sonnet", "gemini-4-neon-high", "gemini-helium-high"] {
        let detail = gate_refusal(
            &mut h,
            "start",
            &req_with(
                Some("opus"),
                reviewer,
                None,
                Some(&base_sha),
                &safe_head,
                true,
            ),
            "review_below_author",
            "model",
        );
        assert_eq!(detail["groups"], rank, "{reviewer}");
        h.finish();
    }

    // 7. Author sonnet, reviewer opus or sonnet: refused review_same_family without an owner word.
    for reviewer in ["opus", "sonnet"] {
        let detail = gate_refusal(
            &mut h,
            "start",
            &req_with(
                Some("sonnet"),
                reviewer,
                None,
                Some(&base_sha),
                &safe_head,
                true,
            ),
            "review_same_family",
            "model",
        );
        assert_eq!(
            detail,
            json!({"family": "anthropic", "author_family": "anthropic"}),
            "{reviewer}"
        );
        h.finish();
    }

    // 8. Author gemini-helium-high, reviewer opus: admitted cross-family as today (no same_family_admitted).
    h.steps = VecDeque::from(vec![
        quota_search_accounts(&[("a", 0.40)]),
        search_reviews(vec![]),
        pr(&safe_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&safe_head, &hash(b"Review prompt\n")),
        start_step(
            &safe_head,
            Some(&base_sha),
            "opus",
            "anthropic",
            json!({"author_family": "google"}),
        ),
    ]);
    assert_eq!(
        execute(
            &mut h,
            "start",
            &req_with(
                Some("gemini-helium-high"),
                "opus",
                None,
                Some(&base_sha),
                &safe_head,
                true
            ),
        )
        .unwrap()
        .1,
        0
    );
    h.finish();

    // 9. No author_model with reviews.rank present: invalid_input as today.
    gate_refusal(
        &mut h,
        "start",
        &req_with(
            None,
            "opus",
            Some("anthropic"),
            Some(&base_sha),
            &safe_head,
            true,
        ),
        "invalid_input",
        "author_model",
    );
    h.finish();

    // 10. No author_model without reviews.rank: never admitted via same_family_pairs.
    set_policy(&mut h, Some(json!([["opus", "opus"]])), false, true, true);
    gate_refusal(
        &mut h,
        "start",
        &req_with(
            None,
            "opus",
            Some("anthropic"),
            Some(&base_sha),
            &safe_head,
            true,
        ),
        "review_same_family",
        "model",
    );
    h.finish();

    // 11. Policy without same_family_pairs: opus by opus refused review_same_family as today.
    set_policy(&mut h, None, true, true, true);
    gate_refusal(
        &mut h,
        "start",
        &req_with(
            Some("opus"),
            "opus",
            None,
            Some(&base_sha),
            &safe_head,
            true,
        ),
        "review_same_family",
        "model",
    );
    h.finish();

    // 12. With `reviews.owner_word_paths` (R25) a standing pair needs the owner's word for that list alone,
    // and a base that is not the merge base still refuses.
    set_policy(&mut h, Some(json!([["opus", "opus"]])), true, true, true);
    let mut p: Value = serde_json::from_slice(&std::fs::read(&h.policy).unwrap()).unwrap();
    p["reviews"]["owner_word_paths"] = json!(["safe.txt"]);
    std::fs::write(&h.policy, serde_json::to_vec(&p).unwrap()).unwrap();
    h.steps = VecDeque::from(vec![
        search_reviews(vec![]),
        pr(&guarded_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&guarded_head, &hash(b"Review prompt\n")),
        start_step(
            &guarded_head,
            Some(&base_sha),
            "opus",
            "anthropic",
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ]);
    let pair =
        |base: &str, head: &str| req_with(Some("opus"), "opus", None, Some(base), head, true);
    let req = pair(&base_sha, &guarded_head);
    assert_eq!(execute(&mut h, "start", &req).unwrap().1, 0);
    h.finish();
    for (base, head, reason) in [
        (&base_sha, &safe_head, "guarded_path"),
        (&corrupt_base, &corrupt_head, "paths_unreadable"),
    ] {
        let req = pair(base, head);
        let detail = gate_refusal(&mut h, "start", &req, "review_same_family", "model");
        assert_eq!(detail["reason"], reason);
        h.finish();
    }
}

// spec: specs/ap/review.md#R6
// spec: specs/ap/review.md#R14
// spec: specs/ap/review.md#R15
#[test]
fn r6_r14_same_family_pairs_origin_main_and_base() {
    struct FetchFailFake {
        inner: GateHarness,
        fetches: usize,
        pauses: Vec<std::time::Duration>,
    }
    impl System for FetchFailFake {
        fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
            if program == "git" && argv.iter().any(|a| a == "fetch") {
                self.fetches += 1;
                return Ok(Reply {
                    success: false,
                    exit: Some(128),
                    stdout: vec![],
                    bytes: b"network down".to_vec(),
                });
            }
            self.inner.call(program, argv, body, ms)
        }
        fn pause(&mut self, duration: std::time::Duration) {
            self.pauses.push(duration);
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn work_root(&self) -> PathBuf {
            self.inner.work_root()
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn keep_report(&mut self, sha: &str, bytes: &[u8]) -> std::io::Result<String> {
            self.inner.keep_report(sha, bytes)
        }
    }

    let setup_pair = |h: &mut GateHarness| -> String {
        let prompt_path = h
            .work
            .join("example/prompt.md")
            .to_string_lossy()
            .into_owned();
        h.files
            .insert(prompt_path.clone(), b"Review prompt\n".to_vec());
        let mut p = admission_policy(Some(true));
        p["models"]["allowed"] =
            json!(["opus", "sonnet", "gemini-4-neon-high", "gemini-helium-high"]);
        p["accounts"] = json!({"claude": ["/scratch/a"], "agy": ["/scratch/g"]});
        p["quota_routing"]["tiers"] = json!({
            "review_large": [
                {"runtime": "claude", "model": "opus", "effort": "high"},
                {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
            ],
        });
        p["repositories"] = json!({"owner/repo": {"clone": h.clone.to_str().unwrap()}});
        p["units"] =
            json!({"approval": {"contract": "verifier", "guarded": ["guarded.rs"], "sample": 2}});
        p["reviews"] = json!({
            "rank": [["opus"], ["fable"], ["gemini-4-neon-*"], ["sonnet"], ["gemini-helium-*"]],
            "same_family_pairs": [["opus", "opus"]],
        });
        std::fs::write(&h.policy, serde_json::to_vec(&p).unwrap()).unwrap();
        prompt_path
    };
    let pair_req = |prompt_path: &str, base: &str, head: &str| {
        let mut r = admission_request("opus", None);
        r["prompt"] = json!(prompt_path);
        r["base"] = json!(base);
        r["head"] = json!(head);
        r["author_model"] = json!("opus");
        r
    };

    // 1. ci/gate-files.json exists only on origin/main (added after PR branched from base).
    {
        let mut h = GateHarness::new("sfp-list-on-main");
        let prompt_path = setup_pair(&mut h);
        let wt = h.seed_work("wt");
        std::fs::write(wt.join("safe.txt"), b"base\n").unwrap();
        std::fs::write(wt.join("guarded.rs"), b"base\n").unwrap();
        std::fs::write(wt.join("gate-target.sh"), b"base\n").unwrap();
        GateHarness::run_git(&wt, &["add", "safe.txt", "guarded.rs", "gate-target.sh"]);
        let base_sha = GateHarness::commit_at(&wt, "base", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);
        GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);

        // PR branched from base_sha changes gate-target.sh before main gets ci/gate-files.json.
        GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base_sha]);
        std::fs::write(wt.join("gate-target.sh"), b"changed\n").unwrap();
        GateHarness::run_git(&wt, &["add", "gate-target.sh"]);
        let pr_head = GateHarness::commit_at(&wt, "pr change", None);
        GateHarness::run_git(
            &h.clone,
            &["fetch", "--quiet", wt.to_str().unwrap(), &pr_head],
        );

        // Advance origin/main with ci/gate-files.json (do not pre-fetch into h.clone).
        GateHarness::run_git(&wt, &["checkout", "--quiet", "main"]);
        gate_put_list(&wt, br#"{"paths":["gate-target.sh"]}"#);
        GateHarness::commit_at(&wt, "add gate list", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);

        let detail = gate_refusal(
            &mut h,
            "start",
            &pair_req(&prompt_path, &base_sha, &pr_head),
            "review_same_family",
            "model",
        );
        assert_eq!(detail["family"], "anthropic");
        assert_eq!(detail["author_family"], "anthropic");
        assert_eq!(detail["reason"], "guarded_path");
        assert_eq!(detail["paths"], json!(["gate-target.sh"]));
        h.finish();
    }

    // 2. Entry exists only on origin/main (added to ci/gate-files.json after PR branched from base).
    {
        let mut h = GateHarness::new("sfp-entry-on-main");
        let prompt_path = setup_pair(&mut h);
        let wt = h.seed_work("wt");
        std::fs::write(wt.join("safe.txt"), b"base\n").unwrap();
        std::fs::write(wt.join("old-gate.sh"), b"base\n").unwrap();
        std::fs::write(wt.join("new-gate.sh"), b"base\n").unwrap();
        gate_put_list(&wt, br#"{"paths":["old-gate.sh"]}"#);
        GateHarness::run_git(&wt, &["add", "safe.txt", "old-gate.sh", "new-gate.sh"]);
        let base_sha = GateHarness::commit_at(&wt, "base", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);
        GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);

        GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base_sha]);
        std::fs::write(wt.join("new-gate.sh"), b"changed\n").unwrap();
        GateHarness::run_git(&wt, &["add", "new-gate.sh"]);
        let pr_head = GateHarness::commit_at(&wt, "pr change", None);
        GateHarness::run_git(
            &h.clone,
            &["fetch", "--quiet", wt.to_str().unwrap(), &pr_head],
        );

        // Advance origin/main with new-gate.sh added to ci/gate-files.json (do not pre-fetch into h.clone).
        GateHarness::run_git(&wt, &["checkout", "--quiet", "main"]);
        gate_put_list(&wt, br#"{"paths":["old-gate.sh","new-gate.sh"]}"#);
        GateHarness::commit_at(&wt, "add new gate entry", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);

        let detail = gate_refusal(
            &mut h,
            "start",
            &pair_req(&prompt_path, &base_sha, &pr_head),
            "review_same_family",
            "model",
        );
        assert_eq!(detail["family"], "anthropic");
        assert_eq!(detail["author_family"], "anthropic");
        assert_eq!(detail["reason"], "guarded_path");
        assert_eq!(detail["paths"], json!(["new-gate.sh"]));
        h.finish();
    }

    // 3. origin/main cannot be fetched (even with both commits local and no gate list): refused, never admitted.
    {
        let mut h = GateHarness::new("sfp-fetch-fails");
        let prompt_path = setup_pair(&mut h);
        let wt = h.seed_work("wt");
        std::fs::write(wt.join("safe.txt"), b"base\n").unwrap();
        GateHarness::run_git(&wt, &["add", "safe.txt"]);
        let base_sha = GateHarness::commit_at(&wt, "base", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);
        GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);

        GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base_sha]);
        std::fs::write(wt.join("safe.txt"), b"changed\n").unwrap();
        GateHarness::run_git(&wt, &["add", "safe.txt"]);
        let safe_head = GateHarness::commit_at(&wt, "safe change", None);
        GateHarness::run_git(
            &h.clone,
            &["fetch", "--quiet", wt.to_str().unwrap(), &safe_head],
        );

        let mut ff = FetchFailFake {
            inner: h,
            fetches: 0,
            pauses: vec![],
        };
        let err = execute(
            &mut ff,
            "start",
            &pair_req(&prompt_path, &base_sha, &safe_head),
        )
        .unwrap_err();
        assert_eq!(err.code, "review_same_family");
        assert_eq!(err.field, "model");
        assert_eq!(err.detail["family"], "anthropic");
        assert_eq!(err.detail["author_family"], "anthropic");
        assert_eq!(err.detail["reason"], "paths_unreadable");
        assert_eq!(err.detail["cause"], "list_not_refreshed");
        assert_eq!(ff.fetches, 3);
        ff.inner.finish();
    }

    // 4. Caller names a wrong base (differs from R15's merge base with origin/main): refused base_differs.
    {
        let mut h = GateHarness::new("sfp-base-differs");
        let prompt_path = setup_pair(&mut h);
        let wt = h.seed_work("wt");
        std::fs::write(wt.join("safe.txt"), b"base\n").unwrap();
        std::fs::write(wt.join("guarded.rs"), b"base\n").unwrap();
        GateHarness::run_git(&wt, &["add", "safe.txt", "guarded.rs"]);
        let base_sha = GateHarness::commit_at(&wt, "base", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);
        GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);

        // PR hides guarded.rs in c1 and asks the caller to pass base = c1 instead of base_sha.
        GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base_sha]);
        std::fs::write(wt.join("guarded.rs"), b"hidden\n").unwrap();
        GateHarness::run_git(&wt, &["add", "guarded.rs"]);
        let c1 = GateHarness::commit_at(&wt, "guarded commit", None);
        std::fs::write(wt.join("safe.txt"), b"changed\n").unwrap();
        GateHarness::run_git(&wt, &["add", "safe.txt"]);
        let pr_head = GateHarness::commit_at(&wt, "safe commit", None);
        GateHarness::run_git(
            &h.clone,
            &["fetch", "--quiet", wt.to_str().unwrap(), &pr_head],
        );

        let detail = gate_refusal(
            &mut h,
            "start",
            &pair_req(&prompt_path, &c1, &pr_head),
            "review_same_family",
            "model",
        );
        assert_eq!(detail["family"], "anthropic");
        assert_eq!(detail["author_family"], "anthropic");
        assert_eq!(detail["reason"], "paths_unreadable");
        assert_eq!(detail["cause"], "base_differs");
        h.finish();
    }

    // 5. Corrupt ci/gate-files.json on origin/main with matching base: refused gate_files_unread.
    {
        let mut h = GateHarness::new("sfp-corrupt-on-main");
        let prompt_path = setup_pair(&mut h);
        let wt = h.seed_work("wt");
        std::fs::write(wt.join("safe.txt"), b"base\n").unwrap();
        GateHarness::run_git(&wt, &["add", "safe.txt"]);
        let base_sha = GateHarness::commit_at(&wt, "base", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);
        GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);

        GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "pr", &base_sha]);
        std::fs::write(wt.join("safe.txt"), b"changed\n").unwrap();
        GateHarness::run_git(&wt, &["add", "safe.txt"]);
        let pr_head = GateHarness::commit_at(&wt, "safe change", None);
        GateHarness::run_git(
            &h.clone,
            &["fetch", "--quiet", wt.to_str().unwrap(), &pr_head],
        );

        GateHarness::run_git(&wt, &["checkout", "--quiet", "main"]);
        gate_put_list(&wt, b"{not json");
        GateHarness::commit_at(&wt, "corrupt list", None);
        GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);

        let detail = gate_refusal(
            &mut h,
            "start",
            &pair_req(&prompt_path, &base_sha, &pr_head),
            "review_same_family",
            "model",
        );
        assert_eq!(detail["family"], "anthropic");
        assert_eq!(detail["author_family"], "anthropic");
        assert_eq!(detail["reason"], "paths_unreadable");
        assert_eq!(detail["cause"], "gate_files_unread");
        h.finish();

        // The same with `reviews.owner_word_paths` (R25): the list is still read, and refuses.
        let mut p: Value = serde_json::from_slice(&std::fs::read(&h.policy).unwrap()).unwrap();
        p["reviews"]["owner_word_paths"] = json!(["elsewhere/**"]);
        std::fs::write(&h.policy, serde_json::to_vec(&p).unwrap()).unwrap();
        let req = pair_req(&prompt_path, &base_sha, &pr_head);
        let detail = gate_refusal(&mut h, "start", &req, "review_same_family", "model");
        assert_eq!(detail["cause"], "gate_files_unread");
        h.finish();
    }
}

// spec: specs/ap/review.md#R6
// spec: specs/ap/review.md#R14
// spec: specs/ap/review.md#R25
#[test]
fn r6_r14_cross_family_false_same_model_guarded_requires_owner_word() {
    let mut h = GateHarness::new("cf-false-same-model");
    let wt = h.seed_work("wt");
    std::fs::write(wt.join("safe.txt"), b"base\n").unwrap();
    std::fs::write(wt.join("guarded.rs"), b"base\n").unwrap();
    std::fs::write(wt.join("gate-target.sh"), b"base\n").unwrap();
    gate_put_list(&wt, br#"{"paths":["gate-target.sh"]}"#);
    GateHarness::run_git(&wt, &["add", "safe.txt", "guarded.rs", "gate-target.sh"]);
    let base_sha = GateHarness::commit_at(&wt, "base", None);
    GateHarness::run_git(&wt, &["push", "--quiet", "origin", "main"]);
    GateHarness::run_git(&h.clone, &["fetch", "--quiet", "origin", "main"]);

    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "safe-br", &base_sha]);
    std::fs::write(wt.join("safe.txt"), b"changed\n").unwrap();
    GateHarness::run_git(&wt, &["add", "safe.txt"]);
    let safe_head = GateHarness::commit_at(&wt, "safe change", None);
    GateHarness::run_git(
        &h.clone,
        &["fetch", "--quiet", wt.to_str().unwrap(), &safe_head],
    );

    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "guarded-br", &base_sha]);
    std::fs::write(wt.join("guarded.rs"), b"changed\n").unwrap();
    GateHarness::run_git(&wt, &["add", "guarded.rs"]);
    let guarded_head = GateHarness::commit_at(&wt, "guarded change", None);
    GateHarness::run_git(
        &h.clone,
        &["fetch", "--quiet", wt.to_str().unwrap(), &guarded_head],
    );

    GateHarness::run_git(&wt, &["checkout", "--quiet", "-b", "gate-br", &base_sha]);
    std::fs::write(wt.join("gate-target.sh"), b"changed\n").unwrap();
    GateHarness::run_git(&wt, &["add", "gate-target.sh"]);
    let gate_head = GateHarness::commit_at(&wt, "gate change", None);
    GateHarness::run_git(
        &h.clone,
        &["fetch", "--quiet", wt.to_str().unwrap(), &gate_head],
    );

    let prompt_path = h
        .work
        .join("example/prompt.md")
        .to_string_lossy()
        .into_owned();
    h.files
        .insert(prompt_path.clone(), b"Review prompt\n".to_vec());

    let clone_path = h.clone.to_str().unwrap().to_owned();
    let set_policy = |h: &mut GateHarness, with_approval: bool| {
        let mut p = json!({
            "models": {
                "allowed": ["opus", "sonnet", "gemini-helium-high"],
                "never": ["*-xhigh"],
            },
            "accounts": {
                "claude": ["/scratch/a"],
                "agy": ["/scratch/g"],
            },
            "reviews": {
                "models": ["opus"],
                "rank": [["opus"], ["sonnet"], ["gemini-helium-*"]],
            },
            "routing": {
                "cross_family": false,
            },
            "repositories": {
                "owner/repo": {"clone": clone_path},
            },
        });
        if with_approval {
            p["units"] = json!({"approval": {"contract": "verifier", "guarded": ["guarded.rs"], "sample": 2}});
        }
        std::fs::write(&h.policy, serde_json::to_vec(&p).unwrap()).unwrap();
    };
    let req_with =
        |author_model: &str, base: Option<&str>, head: &str, with_pr: bool, word: Option<&str>| {
            let mut r = admission_request("opus", None);
            r["prompt"] = json!(prompt_path);
            r["author_model"] = json!(author_model);
            r["head"] = json!(head);
            if let Some(b) = base {
                r["base"] = json!(b);
            } else {
                r.as_object_mut().unwrap().remove("base");
            }
            if !with_pr {
                r.as_object_mut().unwrap().remove("pull_request");
            }
            if let Some(w) = word {
                r["owner_word"] = json!(w);
            }
            r
        };
    let start_step = |head: &str, base: Option<&str>, extra: Value| {
        let prompt_hash = hash(b"Review prompt\n");
        let mut params = json!({
            "kind": "packet",
            "head": head,
            "model": "opus",
            "effort": "high",
            "prompt": prompt_path,
            "prompt_sha256": prompt_hash,
            "family": "anthropic",
            "repository": "owner/repo",
            "pull_request": 12,
        });
        if let Some(b) = base {
            params["base"] = json!(b);
        }
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        apply(
            "start_unit_review",
            format!(
                "rv-start-{}",
                &hash(format!("example\npacket\n{head}\n{prompt_hash}").as_bytes())[..40]
            ),
            params,
        )
    };

    set_policy(&mut h, true);

    // 1. Opus on Opus without guarded path: admitted (same_family_admitted: true).
    h.steps = VecDeque::from(vec![
        search_reviews(vec![]),
        pr(&safe_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&safe_head, &hash(b"Review prompt\n")),
        start_step(
            &safe_head,
            Some(&base_sha),
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ]);
    assert_eq!(
        execute(
            &mut h,
            "start",
            &req_with("opus", Some(&base_sha), &safe_head, true, None)
        )
        .unwrap()
        .1,
        0
    );
    h.finish();

    // 2. Opus on Opus with guarded path and no word: refused review_same_family (guarded_path).
    let detail = gate_refusal(
        &mut h,
        "start",
        &req_with("opus", Some(&base_sha), &guarded_head, true, None),
        "review_same_family",
        "model",
    );
    assert_eq!(detail["family"], "anthropic");
    assert_eq!(detail["author_family"], "anthropic");
    assert_eq!(detail["reason"], "guarded_path");
    assert_eq!(detail["paths"], json!(["guarded.rs"]));
    h.finish();

    // 3. Opus on Opus with gate file and no word: refused review_same_family (guarded_path).
    let detail = gate_refusal(
        &mut h,
        "start",
        &req_with("opus", Some(&base_sha), &gate_head, true, None),
        "review_same_family",
        "model",
    );
    assert_eq!(detail["reason"], "guarded_path");
    assert_eq!(detail["paths"], json!(["gate-target.sh"]));
    h.finish();

    // 4. Opus on Opus with guarded path and a good word: admitted.
    h.steps = VecDeque::from(vec![
        word_get(
            "w-ok",
            same_family_word("owner/repo#12:same_family_review"),
            NOW,
        ),
        get_of("request", "rq-1", json!({"words_verified": true})),
        search_reviews(vec![]),
        pr(&guarded_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&guarded_head, &hash(b"Review prompt\n")),
        start_step(
            &guarded_head,
            Some(&base_sha),
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ]);
    assert_eq!(
        execute(
            &mut h,
            "start",
            &req_with("opus", Some(&base_sha), &guarded_head, true, Some("w-ok"))
        )
        .unwrap()
        .1,
        0
    );
    h.finish();

    // 5. Opus on Opus with guarded path and expired, foreign, or unverified word: refused.
    h.steps = VecDeque::from(vec![
        word_get(
            "w-exp",
            same_family_word("owner/repo#12:same_family_review"),
            NOW + 1,
        ),
        get_of("request", "rq-1", json!({"words_verified": true})),
    ]);
    gate_refusal(
        &mut h,
        "start",
        &req_with("opus", Some(&base_sha), &guarded_head, true, Some("w-exp")),
        "word_expired",
        "owner_word",
    );
    h.finish();

    h.steps = VecDeque::from(vec![word_get(
        "w-other",
        same_family_word("owner/repo#99:same_family_review"),
        NOW,
    )]);
    gate_refusal(
        &mut h,
        "start",
        &req_with(
            "opus",
            Some(&base_sha),
            &guarded_head,
            true,
            Some("w-other"),
        ),
        "word_other_target",
        "owner_word",
    );
    h.finish();

    h.steps = VecDeque::from(vec![
        word_get(
            "w-unv",
            same_family_word("owner/repo#12:same_family_review"),
            NOW,
        ),
        get_of("request", "rq-1", json!({"words_verified": false})),
    ]);
    gate_refusal(
        &mut h,
        "start",
        &req_with("opus", Some(&base_sha), &guarded_head, true, Some("w-unv")),
        "word_not_verified",
        "owner_word",
    );
    h.finish();

    // 6. Opus on Opus with unreadable paths (missing base): refused review_same_family (paths_unreadable).
    let detail = gate_refusal(
        &mut h,
        "start",
        &req_with("opus", None, &guarded_head, true, None),
        "review_same_family",
        "model",
    );
    assert_eq!(detail["reason"], "paths_unreadable");
    h.finish();

    // 7. Landed packet (no pull_request) with guarded path: refused, and no word opens it.
    let detail = gate_refusal(
        &mut h,
        "start",
        &req_with("opus", Some(&base_sha), &guarded_head, false, None),
        "review_same_family",
        "model",
    );
    assert_eq!(detail["reason"], "guarded_path");
    h.finish();

    gate_refusal(
        &mut h,
        "start",
        &req_with("opus", Some(&base_sha), &guarded_head, false, Some("w-ok")),
        "invalid_input",
        "owner_word",
    );
    h.finish();

    // 8. Helium (and Sonnet) author with a guarded path and reviewer opus: admitted without a word.
    for (author_model, author_family, extra) in [
        (
            "gemini-helium-high",
            "google",
            json!({"author_family": "google"}),
        ),
        (
            "sonnet",
            "anthropic",
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ] {
        h.steps = VecDeque::from(vec![
            search_reviews(vec![]),
            pr(&guarded_head, "OPEN", "main"),
            missing_derived_review_for_prompt(&guarded_head, &hash(b"Review prompt\n")),
            start_step(&guarded_head, Some(&base_sha), extra),
        ]);
        let mut req = req_with(author_model, Some(&base_sha), &guarded_head, true, None);
        req["author_family"] = json!(author_family);
        assert_eq!(
            execute(&mut h, "start", &req).unwrap().1,
            0,
            "{author_model}"
        );
        h.finish();
    }

    // 9. Policy without `units.approval`: keeps previous `cross_family: false` behavior.
    set_policy(&mut h, false);
    h.steps = VecDeque::from(vec![
        search_reviews(vec![]),
        pr(&guarded_head, "OPEN", "main"),
        missing_derived_review_for_prompt(&guarded_head, &hash(b"Review prompt\n")),
        start_step(
            &guarded_head,
            Some(&base_sha),
            json!({"author_family": "anthropic", "same_family_admitted": true}),
        ),
    ]);
    assert_eq!(
        execute(
            &mut h,
            "start",
            &req_with("opus", Some(&base_sha), &guarded_head, true, None)
        )
        .unwrap()
        .1,
        0
    );
    h.finish();

    // 10. `reviews.owner_word_paths` (R25): that list alone decides who needs the owner's word.
    let set_owner_word_paths = |h: &mut GateHarness, list: Value| {
        set_policy(h, true);
        let mut p: Value = serde_json::from_slice(&std::fs::read(&h.policy).unwrap()).unwrap();
        p["reviews"]["owner_word_paths"] = list;
        std::fs::write(&h.policy, serde_json::to_vec(&p).unwrap()).unwrap();
    };
    // A guarded path and a gate file outside the list: admitted without a word.
    set_owner_word_paths(&mut h, json!(["safe.txt", "rights/**"]));
    for head in [&guarded_head, &gate_head] {
        h.steps = VecDeque::from(vec![
            search_reviews(vec![]),
            pr(head, "OPEN", "main"),
            missing_derived_review_for_prompt(head, &hash(b"Review prompt\n")),
            start_step(
                head,
                Some(&base_sha),
                json!({"author_family": "anthropic", "same_family_admitted": true}),
            ),
        ]);
        let req = req_with("opus", Some(&base_sha), head, true, None);
        assert_eq!(execute(&mut h, "start", &req).unwrap().1, 0);
        h.finish();
    }
    // A path of the list, though neither guarded nor a gate file: refused.
    let req = req_with("opus", Some(&base_sha), &safe_head, true, None);
    let detail = gate_refusal(&mut h, "start", &req, "review_same_family", "model");
    assert_eq!(detail["reason"], "guarded_path");
    assert_eq!(detail["paths"], json!(["safe.txt"]));
    h.finish();
    // Unreadable paths and a base that is not the merge base: refused, though nothing would match.
    for (base, cause) in [(None, None), (Some(&safe_head), Some("base_differs"))] {
        let req = req_with("opus", base.map(String::as_str), &gate_head, true, None);
        let detail = gate_refusal(&mut h, "start", &req, "review_same_family", "model");
        assert_eq!(detail["reason"], "paths_unreadable");
        if let Some(cause) = cause {
            assert_eq!(detail["cause"], cause);
        }
        h.finish();
    }
    // A list that is not of its form admits nothing.
    for bad in [json!([]), json!(null), json!(["a/*"])] {
        set_owner_word_paths(&mut h, bad);
        let req = req_with("opus", Some(&base_sha), &safe_head, true, None);
        let detail = gate_refusal(&mut h, "start", &req, "review_same_family", "model");
        assert_eq!(detail["cause"], "owner_word_paths_invalid");
        h.finish();
    }
}

// spec: specs/ap/review.md#R22
#[test]
fn author_run_join_selection_and_retries() {
    fn search_units(units: Vec<Value>) -> Step {
        step(
            "ont",
            "search",
            json!({"object_type": "unit", "where": {"all": []}, "limit": 200}),
            json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": units, "continuation": null}}),
        )
    }
    fn run_obj(
        key: &str,
        trace_id: &str,
        role: &str,
        status: &str,
        state: &str,
        started_at: &str,
        ended_at: Option<&str>,
    ) -> Value {
        let mut fields = json!({
            "trace_id": {"kind": "value", "value": trace_id},
            "role": {"kind": "value", "value": role},
            "status": {"kind": "value", "value": status},
            "state": {"kind": "value", "value": state},
            "started_at": {"kind": "value", "value": started_at},
        });
        if let Some(end) = ended_at {
            fields["ended_at"] = json!({"kind": "value", "value": end});
        }
        json!({"id": id_of("run", key), "head": {"fields": fields}})
    }
    fn pr_branch(head: &str, branch: &str) -> Step {
        step(
            "gh",
            "pr view 12 --repo owner/repo --json state,baseRefName,headRefOid,headRefName,isCrossRepository",
            Value::Null,
            json!({"state":"OPEN","baseRefName":"main","headRefOid":head,"headRefName":branch,"isCrossRepository":false}),
        )
    }
    fn start_apply_with(extra: Value) -> Step {
        let mut st = start_apply();
        for (k, v) in extra.as_object().unwrap() {
            st.body["parameters"][k] = v.clone();
        }
        st
    }
    fn replay_of(mut st: Step) -> Step {
        let mut response: Value = serde_json::from_slice(&st.bytes).unwrap();
        response["result"]["outcome"] = json!("already_applied");
        st.bytes = serde_json::to_vec(&response).unwrap();
        st
    }
    let trace = "branch:owner/repo#feat/join";
    let dkey = derived_start_key("");

    // 1. A run on the branch and a first review: author_run is that run.
    let r_impl = run_obj(
        "r-impl-1",
        trace,
        "implementer",
        "closed",
        "ok",
        "2026-11-14T08:00:00Z",
        Some("2026-11-14T08:10:00Z"),
    );
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_impl.clone()]),
        start_apply_with(json!({"author_run": id_of("run", "r-impl-1")})),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-impl-1", "matched": 1, "why": null})
    );
    s.finish();

    // 2. Two runs, implementer then fixer (returned out of order): picks the newer fixer.
    let r_fixer = run_obj(
        "r-fixer-2",
        trace,
        "fixer",
        "closed",
        "ok",
        "2026-11-14T08:20:00Z",
        Some("2026-11-14T08:30:00Z"),
    );
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_fixer.clone(), r_impl.clone()]),
        start_apply_with(json!({"author_run": id_of("run", "r-fixer-2")})),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-fixer-2", "matched": 2, "why": null})
    );
    s.finish();

    // 3. A failed newer run (and a running run and a reviewer run) are passed over.
    let r_failed = run_obj(
        "r-failed-newer",
        trace,
        "fixer",
        "closed",
        "failed",
        "2026-11-14T09:00:00Z",
        Some("2026-11-14T09:10:00Z"),
    );
    let r_running = run_obj(
        "r-running-newer",
        trace,
        "fixer",
        "running",
        "ok",
        "2026-11-14T09:15:00Z",
        None,
    );
    let r_reviewer = run_obj(
        "r-reviewer-newer",
        trace,
        "reviewer",
        "closed",
        "ok",
        "2026-11-14T09:20:00Z",
        Some("2026-11-14T09:25:00Z"),
    );
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_failed, r_running, r_reviewer, r_impl.clone()]),
        start_apply_with(json!({"author_run": id_of("run", "r-impl-1")})),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-impl-1", "matched": 1, "why": null})
    );
    s.finish();

    // 4. Miss at the first call, then a run appears before the retry:
    //    the retry reads the existing review (no author_run), skips the run search,
    //    and succeeds as already_applied without request_id_reused.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        missing_author_runs(trace),
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("applied")));
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "none"})
    );
    s.finish();

    let mut existing_no_ar = get_of("review", &dkey, json!({"status": "running"}));
    existing_no_ar.ms = Some(5_000);
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        existing_no_ar,
        replay_of(start_apply()),
        get("review", json!({"status": "running"})),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("already_applied")));
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "already_started"})
    );
    s.finish();

    // 4b. Retry when the first call recorded author_run sends the review's author_run.
    let mut existing_with_ar = get_of(
        "review",
        &dkey,
        json!({"status": "running", "author_run": id_of("run", "r-impl-1")}),
    );
    existing_with_ar.ms = Some(5_000);
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        existing_with_ar,
        replay_of(start_apply_with(
            json!({"author_run": id_of("run", "r-impl-1")}),
        )),
        get("review", json!({"status": "running"})),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("already_applied")));
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-impl-1", "matched": 0, "why": "already_started"})
    );
    s.finish();

    // 5. Caller's own author_run wins without any lookup.
    let mut req_caller = start_request();
    req_caller["author_run"] = id_of("run", "r-caller");
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        start_apply_with(json!({"author_run": id_of("run", "r-caller")})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_caller).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-caller", "matched": 0, "why": "caller"})
    );
    s.finish();

    // 6. Review without a pull request: no search and no author_run_search member.
    let mut s = Script::new(vec![landed_apply("packet", json!({}))]);
    let (v, code) = execute(&mut s, "start", &landed_request("packet", None)).unwrap();
    assert_eq!(code, 0);
    assert!(v.get("author_run_search").is_none());
    s.finish();

    // 7. Another repository with the same branch name is not matched.
    let r_other_repo = run_obj(
        "r-other-repo",
        "branch:other/repo#feat/join",
        "implementer",
        "closed",
        "ok",
        "2026-11-14T08:00:00Z",
        Some("2026-11-14T08:10:00Z"),
    );
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_other_repo]),
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "none"})
    );
    s.finish();

    // 8. headRefName comes from pr(), not from the caller request.
    let mut req_spoof = start_request();
    req_spoof["headRefName"] = json!("caller/spoof");
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_impl.clone()]),
        start_apply_with(json!({"author_run": id_of("run", "r-impl-1")})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_spoof).unwrap();
    assert_eq!(code, 0);
    assert_eq!(v["author_run_search"]["found"], "r-impl-1");
    s.finish();

    // 9. More than one page starts without author_run, why too_many.
    let mut multi = search_author_runs(trace, vec![r_impl.clone()]);
    multi.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [r_impl.clone()], "continuation": "page-2"},
    }))
    .unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        multi,
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "too_many"})
    );
    s.finish();

    // 10. Store refuses during search: starts without author_run, why refused.
    let mut refused_search = search_author_runs(trace, vec![]);
    refused_search.success = false;
    refused_search.bytes =
        serde_json::to_vec(&json!({"status": "refused", "code": "store_busy"})).unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        refused_search,
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "refused"})
    );
    s.finish();

    // 11. request_id_reused on apply after lookup: reads derived review once more within apply
    //     bound (30 s) and retries once with the author_run it holds (none), why reused.
    let mut reused = start_apply_with(json!({"author_run": id_of("run", "r-impl-1")}));
    reused.success = false;
    reused.bytes =
        serde_json::to_vec(&json!({"status": "refused", "code": "request_id_reused"})).unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_impl]),
        reused,
        get_of("review", &dkey, json!({"status": "running"})),
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 1, "why": "reused"})
    );
    s.finish();

    // 12. Unknown fork state (isCrossRepository absent or null): skips run search, why none.
    for cross in [None, Some(Value::Null)] {
        let mut pr_body = json!({"state":"OPEN","baseRefName":"main","headRefOid":HEAD,"headRefName":"feat/join"});
        if let Some(c) = cross {
            pr_body["isCrossRepository"] = c;
        }
        let pr_unknown = step(
            "gh",
            "pr view 12 --repo owner/repo --json state,baseRefName,headRefOid,headRefName,isCrossRepository",
            Value::Null,
            pr_body,
        );
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr_unknown,
            missing_derived_review(),
            start_apply(),
        ]);
        let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
        assert_eq!(code, 0);
        assert_eq!(
            v["author_run_search"],
            json!({"found": null, "matched": 0, "why": "none"})
        );
        s.finish();
    }

    // 13. A run that started 15 days before wall clock (2026-11-14T09:30:00Z) is ignored.
    let r_old = run_obj(
        "r-old-15d",
        trace,
        "implementer",
        "closed",
        "ok",
        "2026-10-30T09:30:00Z",
        Some("2026-10-30T09:40:00Z"),
    );
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_old]),
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "none"})
    );
    s.finish();

    // 14. Recovery on request_id_reused when first get timed out and first call recorded a run.
    struct TimeoutFirstGet {
        inner: Script,
        timed_out: bool,
    }
    impl System for TimeoutFirstGet {
        fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
            if !self.timed_out && program == "ont" && argv == ["get"] {
                self.timed_out = true;
                assert!(ms > 0 && ms <= 5_000, "expected <= 5000ms bound, got {ms}");
                return Err(ap::host::Failure {
                    code: "process_failed",
                    field: "ont".into(),
                    detail: json!({"cause": "timeout", "ms": ms, "bound_ms": ms}),
                });
            }
            self.inner.call(program, argv, body, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let reused_plain = || {
        let mut st = start_apply();
        st.success = false;
        st.bytes =
            serde_json::to_vec(&json!({"status": "refused", "code": "request_id_reused"})).unwrap();
        st
    };
    let mut s = TimeoutFirstGet {
        inner: Script::new(vec![
            search_reviews(vec![]),
            pr_branch(HEAD, "feat/join"),
            search_units(vec![]),
            reused_plain(),
            get_of(
                "review",
                &dkey,
                json!({"status": "running", "author_run": id_of("run", "r-impl-1")}),
            ),
            replay_of(start_apply_with(
                json!({"author_run": id_of("run", "r-impl-1")}),
            )),
            get("review", json!({"status": "running"})),
        ]),
        timed_out: false,
    };
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("already_applied")));
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-impl-1", "matched": 0, "why": "reused"})
    );
    s.inner.finish();

    // 15. Same recovery when first get is refused and first call recorded a run.
    let refused_get = || {
        let mut st = get_of("review", &dkey, json!({"status": "running"}));
        st.ms = Some(5_000);
        st.success = false;
        st.bytes = serde_json::to_vec(&json!({"status": "refused", "code": "store_busy"})).unwrap();
        st
    };
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        refused_get(),
        reused_plain(),
        get_of(
            "review",
            &dkey,
            json!({"status": "running", "author_run": id_of("run", "r-impl-1")}),
        ),
        replay_of(start_apply_with(
            json!({"author_run": id_of("run", "r-impl-1")}),
        )),
        get("review", json!({"status": "running"})),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("already_applied")));
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-impl-1", "matched": 0, "why": "reused"})
    );
    s.finish();

    // 16. Same recovery when first get timed out and first call recorded no author_run.
    let mut s = TimeoutFirstGet {
        inner: Script::new(vec![
            search_reviews(vec![]),
            pr_branch(HEAD, "feat/join"),
            search_units(vec![]),
            reused_plain(),
            get_of("review", &dkey, json!({"status": "running"})),
            replay_of(start_apply()),
            get("review", json!({"status": "running"})),
        ]),
        timed_out: false,
    };
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((code, v["outcome"].as_str()), (0, Some("already_applied")));
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "reused"})
    );
    s.inner.finish();

    // 17. If the second get on request_id_reused also fails, the refusal stands.
    let mut refused_retry_get = get_of("review", &dkey, json!({"status": "running"}));
    refused_retry_get.success = false;
    refused_retry_get.bytes =
        serde_json::to_vec(&json!({"status": "refused", "code": "store_busy"})).unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, "feat/join"),
        search_units(vec![]),
        refused_get(),
        reused_plain(),
        refused_retry_get,
    ]);
    let e = execute(&mut s, "start", &start_request()).unwrap_err();
    assert_eq!(e.code, "store_refused");
    s.finish();

    // 18. Caller-supplied author_run on request_id_reused skips recovery and returns the refusal,
    //     both when the first call recorded another run and when it recorded none.
    struct CallerReusedStore {
        inner: Script,
        dkey: String,
        recorded: Option<Value>,
        gets: usize,
        applies: usize,
    }
    impl System for CallerReusedStore {
        fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
            if program == "ont" && argv == ["get"] {
                self.gets += 1;
                let mut fields = json!({"status": "running"});
                if let Some(ar) = &self.recorded {
                    fields["author_run"] = ar.clone();
                }
                let st = get_of("review", &self.dkey, fields);
                return Ok(Reply {
                    success: st.success,
                    exit: Some(0),
                    stdout: st.bytes.clone(),
                    bytes: st.bytes,
                });
            }
            if program == "ont" && argv == ["action", "apply", "--client", "lead"] {
                self.applies += 1;
            }
            self.inner.call(program, argv, body, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    for recorded in [Some(id_of("run", "r-impl-1")), None] {
        let mut req_caller = start_request();
        req_caller["author_run"] = id_of("run", "r-caller");
        let mut reused_caller = start_apply_with(json!({"author_run": id_of("run", "r-caller")}));
        reused_caller.success = false;
        reused_caller.bytes =
            serde_json::to_vec(&json!({"status": "refused", "code": "request_id_reused"})).unwrap();
        let mut s = CallerReusedStore {
            inner: Script::new(vec![
                search_reviews(vec![]),
                pr_branch(HEAD, "feat/join"),
                search_units(vec![]),
                reused_caller,
            ]),
            dkey: dkey.clone(),
            recorded,
            gets: 0,
            applies: 0,
        };
        let e = execute(&mut s, "start", &req_caller).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str(), e.detail),
            (
                "store_refused",
                "apply",
                json!({"codes": ["request_id_reused"]})
            )
        );
        assert_eq!(s.applies, 1, "caller value must apply exactly once");
        assert_eq!(s.gets, 0, "caller value must not trigger recovery get");
        s.inner.finish();
    }
}

// spec: specs/ap/review.md#R22
#[test]
fn author_run_join_timeout_on_silent_store() {
    use std::time::{Duration, Instant};

    struct SilentGetHost {
        inner: ap::host::Host,
        files: BTreeMap<String, Vec<u8>>,
        saw_apply_without_author_run: bool,
    }
    impl System for SilentGetHost {
        fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
            if program == "ont" && argv == ["get"] {
                assert!(ms > 0 && ms <= 5_000, "expected <= 5000ms bound, got {ms}");
                return self
                    .inner
                    .call("sh", &["-c".into(), "sleep 6".into()], &Value::Null, ms);
            }
            if program == "ont" && argv == ["search"] {
                let bytes = serde_json::to_vec(&json!({
                    "status": "ok",
                    "result": {"basis": {"qualified": true}, "objects": [], "continuation": null},
                }))
                .unwrap();
                return Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                });
            }
            if program == "gh" {
                let bytes = serde_json::to_vec(&json!({
                    "state": "OPEN",
                    "baseRefName": "main",
                    "headRefOid": HEAD,
                    "headRefName": "feat/join",
                    "isCrossRepository": false,
                }))
                .unwrap();
                return Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                });
            }
            if program == "ont" && argv == ["action", "apply", "--client", "lead"] {
                self.saw_apply_without_author_run = body["parameters"].get("author_run").is_none();
                let bytes = serde_json::to_vec(&json!({
                    "status": "ok",
                    "result": {"outcome": "applied", "edits": [{"change": "initial", "id": id("review")}]},
                }))
                .unwrap();
                return Ok(Reply {
                    success: true,
                    exit: Some(0),
                    stdout: bytes.clone(),
                    bytes,
                });
            }
            panic!("unexpected call: {program} {argv:?}");
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
        fn policy_file(&self) -> Option<PathBuf> {
            None
        }
    }

    let mut h = SilentGetHost {
        inner: ap::host::Host,
        files: BTreeMap::from([(PROMPT.into(), b"Review this head\n".to_vec())]),
        saw_apply_without_author_run: false,
    };
    let t0 = Instant::now();
    let (v, code) = execute(&mut h, "start", &start_request()).unwrap();
    let elapsed = t0.elapsed();
    assert_eq!(code, 0);
    assert!(h.saw_apply_without_author_run);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "timeout"})
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "search must abort before 6s, took {elapsed:?}"
    );
}

// spec: specs/ap/review.md#R23
#[test]
fn author_session_records_and_reuses_run_on_miss() {
    fn search_units(units: Vec<Value>) -> Step {
        step(
            "ont",
            "search",
            json!({"object_type": "unit", "where": {"all": []}, "limit": 200}),
            json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": units, "continuation": null}}),
        )
    }
    fn pr_branch(head: &str, branch: &str, cross: bool) -> Step {
        step(
            "gh",
            "pr view 12 --repo owner/repo --json state,baseRefName,headRefOid,headRefName,isCrossRepository",
            Value::Null,
            json!({"state":"OPEN","baseRefName":"main","headRefOid":head,"headRefName":branch,"isCrossRepository":cross}),
        )
    }
    fn run_obj(
        key: &str,
        trace_id: &str,
        role: &str,
        status: &str,
        state: &str,
        started_at: &str,
        ended_at: Option<&str>,
    ) -> Value {
        let mut fields = json!({
            "trace_id": {"kind": "value", "value": trace_id},
            "role": {"kind": "value", "value": role},
            "status": {"kind": "value", "value": status},
            "state": {"kind": "value", "value": state},
            "started_at": {"kind": "value", "value": started_at},
        });
        if let Some(end) = ended_at {
            fields["ended_at"] = json!({"kind": "value", "value": end});
        }
        json!({"id": id_of("run", key), "head": {"fields": fields}})
    }
    fn author_req_ids(
        repo: &str,
        branch: &str,
        session: &str,
        model: &str,
        effort: Option<&str>,
        intent_key: Option<&str>,
    ) -> (String, String) {
        let key_input = json!([repo, branch, session, model, effort, intent_key]).to_string();
        let h = &hash(key_input.as_bytes())[..40];
        (
            format!("rv-author-start-{h}"),
            format!("rv-author-close-{h}"),
        )
    }
    fn apply_with_actor(
        action: &str,
        request: String,
        (agent, session): (Option<&str>, Option<&str>),
        parameters: Value,
        outcome: &str,
        edits: Value,
        ms: Option<u64>,
    ) -> Step {
        let mut body = json!({
            "action_type": action,
            "request_id": request,
            "role": "lead",
            "parameters": parameters,
        });
        if let Some(a) = agent {
            body["agent"] = json!(a);
        }
        if let Some(sess) = session {
            body["session"] = json!(sess);
        }
        let mut st = step(
            "ont",
            "action apply --client lead",
            body,
            json!({"status": "ok", "result": {"outcome": outcome, "edits": edits}}),
        );
        st.ms = ms;
        st
    }
    fn start_apply_for(
        head: &str,
        agent: Option<&str>,
        session: Option<&str>,
        extra: Value,
    ) -> Step {
        let prompt_hash = hash(b"Review this head\n");
        let mut params = json!({
            "kind": "packet",
            "head": head,
            "base": BASE,
            "repository": "owner/repo",
            "pull_request": 12,
            "model": "model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
        });
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        let req_id = format!(
            "rv-start-{}",
            &hash(format!("example\npacket\n{head}\n{prompt_hash}").as_bytes())[..40]
        );
        apply_with_actor(
            "start_unit_review",
            req_id,
            (agent, session),
            params,
            "applied",
            json!([{"change": "initial", "id": id("review")}]),
            None,
        )
    }

    let branch = "feat/lead-wrote";
    let trace = "branch:owner/repo#feat/lead-wrote";
    let head2 = "cccccccccccccccccccccccccccccccccccccccc";
    let intent_id = id_of("intent", "my-intent");
    let run_key = "act-rq-session-run-1";
    let run_id = id_of("run", run_key);
    let (start_rid, _) = author_req_ids(
        "owner/repo",
        branch,
        "lead-install-2",
        "opus",
        Some("high"),
        Some("my-intent"),
    );
    let close_rid = format!("rv-author-close-{}", &hash(run_key.as_bytes())[..40]);

    // 1. Lookup `none` with author_session: start_run and close_run sent once each with exact
    //    parameters and caller's role/agent/session; author_run in start_unit_review, why "session".
    let mut req = start_request();
    req["agent"] = json!("forest-keeper");
    req["session"] = json!("caller-sess");
    req["intent"] = intent_id.clone();
    req["author_session"] = json!({"session": "lead-install-2", "model": "opus", "effort": "high"});
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        missing_derived_review_for(HEAD, None, "forest-keeper"),
        missing_author_runs(trace),
        apply_with_actor(
            "start_run",
            start_rid.clone(),
            (Some("forest-keeper"), Some("caller-sess")),
            json!({
                "role": "lead",
                "runtime": "claude",
                "model": "opus",
                "effort": "high",
                "session": "lead-install-2",
                "intent": intent_id,
                "trace_id": trace,
            }),
            "applied",
            json!([{"change": "initial", "id": run_id}]),
            Some(5_000),
        ),
        apply_with_actor(
            "close_run",
            close_rid.clone(),
            (Some("forest-keeper"), Some("caller-sess")),
            json!({
                "run": run_id,
                "state": "ok",
            }),
            "applied",
            json!([{"change": "update", "id": run_id}]),
            Some(5_000),
        ),
        start_apply_for(
            HEAD,
            Some("forest-keeper"),
            Some("caller-sess"),
            json!({"intent": intent_id, "author_run": run_id}),
        ),
    ]);
    let (v, code) = execute(&mut s, "start", &req).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": run_key, "matched": 0, "why": "session"})
    );
    s.finish();

    // 2. Same pull request at a second head gives the exact same two request ids (already_applied).
    let mut req2 = req.clone();
    req2["head"] = json!(head2);
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(head2, branch, false),
        search_units(vec![]),
        missing_derived_review_for(head2, None, "forest-keeper"),
        missing_author_runs(trace),
        apply_with_actor(
            "start_run",
            start_rid.clone(),
            (Some("forest-keeper"), Some("caller-sess")),
            json!({
                "role": "lead",
                "runtime": "claude",
                "model": "opus",
                "effort": "high",
                "session": "lead-install-2",
                "intent": intent_id,
                "trace_id": trace,
            }),
            "already_applied",
            json!([{"change": "initial", "id": run_id}]),
            Some(5_000),
        ),
        apply_with_actor(
            "close_run",
            close_rid.clone(),
            (Some("forest-keeper"), Some("caller-sess")),
            json!({
                "run": run_id,
                "state": "ok",
            }),
            "already_applied",
            json!([{"change": "update", "id": run_id}]),
            Some(5_000),
        ),
        start_apply_for(
            head2,
            Some("forest-keeper"),
            Some("caller-sess"),
            json!({"intent": intent_id, "author_run": run_id}),
        ),
    ]);
    let (v, code) = execute(&mut s, "start", &req2).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": run_key, "matched": 0, "why": "session"})
    );
    s.finish();

    // 3. Without effort and without intent: both omitted from start_run.
    let (start_no_opt, _) = author_req_ids("owner/repo", branch, "lead-plain", "opus", None, None);
    let close_no_opt = close_rid.clone();
    let mut req_no_opt = start_request();
    req_no_opt["author_session"] = json!({"session": "lead-plain", "model": "opus"});
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        missing_derived_review(),
        missing_author_runs(trace),
        apply_with_actor(
            "start_run",
            start_no_opt,
            (None, None),
            json!({
                "role": "lead",
                "runtime": "claude",
                "model": "opus",
                "session": "lead-plain",
                "trace_id": trace,
            }),
            "applied",
            json!([{"change": "initial", "id": run_id}]),
            Some(5_000),
        ),
        apply_with_actor(
            "close_run",
            close_no_opt,
            (None, None),
            json!({"run": run_id, "state": "ok"}),
            "applied",
            json!([{"change": "update", "id": run_id}]),
            Some(5_000),
        ),
        start_apply_for(HEAD, None, None, json!({"author_run": run_id})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_no_opt).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": run_key, "matched": 0, "why": "session"})
    );
    s.finish();

    // 4. Found run wins and nothing is written.
    let r_impl = run_obj(
        "r-impl-1",
        trace,
        "implementer",
        "closed",
        "ok",
        "2026-11-14T08:00:00Z",
        Some("2026-11-14T08:10:00Z"),
    );
    let mut req_base = start_request();
    req_base["author_session"] = json!({"session": "lead-install-2", "model": "opus"});
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        missing_derived_review(),
        search_author_runs(trace, vec![r_impl]),
        start_apply_for(
            HEAD,
            None,
            None,
            json!({"author_run": id_of("run", "r-impl-1")}),
        ),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-impl-1", "matched": 1, "why": null})
    );
    s.finish();

    // 5. Never after caller, already_started, refused, too_many, timeout, or cross-repository PR.
    // 5a. caller
    let mut req_caller = req_base.clone();
    req_caller["author_run"] = id_of("run", "r-caller");
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        start_apply_for(
            HEAD,
            None,
            None,
            json!({"author_run": id_of("run", "r-caller")}),
        ),
    ]);
    let (v, code) = execute(&mut s, "start", &req_caller).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": "r-caller", "matched": 0, "why": "caller"})
    );
    s.finish();

    // 5b. already_started
    let dkey = derived_start_key("");
    let mut existing_no_ar = get_of("review", &dkey, json!({"status": "running"}));
    existing_no_ar.ms = Some(5_000);
    let mut replay = start_apply_for(HEAD, None, None, json!({}));
    let mut resp: Value = serde_json::from_slice(&replay.bytes).unwrap();
    resp["result"]["outcome"] = json!("already_applied");
    replay.bytes = serde_json::to_vec(&resp).unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        existing_no_ar,
        replay,
        get("review", json!({"status": "running"})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "already_started"})
    );
    s.finish();

    // 5c. refused
    let mut refused_search = search_author_runs(trace, vec![]);
    refused_search.success = false;
    refused_search.bytes =
        serde_json::to_vec(&json!({"status": "refused", "code": "store_busy"})).unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        missing_derived_review(),
        refused_search,
        start_apply_for(HEAD, None, None, json!({})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "refused"})
    );
    s.finish();

    // 5d. too_many
    let mut multi = search_author_runs(trace, vec![]);
    multi.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": "page-2"},
    }))
    .unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        missing_derived_review(),
        multi,
        start_apply_for(HEAD, None, None, json!({})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "too_many"})
    );
    s.finish();

    // 5e. timeout on lookup
    struct TimeoutLookup {
        inner: Script,
    }
    impl System for TimeoutLookup {
        fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
            if program == "ont" && argv == ["get"] {
                assert!(ms > 0 && ms <= 5_000);
                return Err(ap::host::Failure {
                    code: "process_failed",
                    field: "ont".into(),
                    detail: json!({"cause": "timeout", "ms": ms, "bound_ms": ms}),
                });
            }
            self.inner.call(program, argv, body, ms)
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.inner.read(path)
        }
        fn policy_file(&self) -> Option<PathBuf> {
            self.inner.policy_file()
        }
        fn wall(&self) -> std::time::SystemTime {
            self.inner.wall()
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.inner.environment()
        }
    }
    let mut s = TimeoutLookup {
        inner: Script::new(vec![
            search_reviews(vec![]),
            pr_branch(HEAD, branch, false),
            search_units(vec![]),
            start_apply_for(HEAD, None, None, json!({})),
        ]),
    };
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "timeout"})
    );
    s.inner.finish();

    // 5f. cross-repository PR
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, true),
        missing_derived_review(),
        start_apply_for(HEAD, None, None, json!({})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "none"})
    );
    s.finish();

    // 5g. trace_id over 128 bytes
    let long_branch = "b".repeat(120);
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, &long_branch, false),
        search_units(vec![]),
        missing_derived_review(),
        start_apply_for(HEAD, None, None, json!({})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "none"})
    );
    s.finish();

    // 6. start_run refused: review starts without author_run, why "session_refused".
    let (sr_id, _) = author_req_ids("owner/repo", branch, "lead-install-2", "opus", None, None);
    let cr_id = close_rid.clone();
    let mut start_refused = apply_with_actor(
        "start_run",
        sr_id.clone(),
        (None, None),
        json!({
            "role": "lead",
            "runtime": "claude",
            "model": "opus",
            "session": "lead-install-2",
            "trace_id": trace,
        }),
        "applied",
        json!([]),
        Some(5_000),
    );
    start_refused.success = false;
    start_refused.bytes =
        serde_json::to_vec(&json!({"status": "refused", "code": "not_granted"})).unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        missing_derived_review(),
        missing_author_runs(trace),
        start_refused,
        start_apply_for(HEAD, None, None, json!({})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": null, "matched": 0, "why": "session_refused"})
    );
    s.finish();

    // 7. close_run refused: the run is still named in start_unit_review, why "session".
    let mut close_refused = apply_with_actor(
        "close_run",
        cr_id,
        (None, None),
        json!({"run": run_id, "state": "ok"}),
        "applied",
        json!([]),
        Some(5_000),
    );
    close_refused.success = false;
    close_refused.bytes =
        serde_json::to_vec(&json!({"status": "refused", "code": "store_busy"})).unwrap();
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_branch(HEAD, branch, false),
        search_units(vec![]),
        missing_derived_review(),
        missing_author_runs(trace),
        apply_with_actor(
            "start_run",
            sr_id,
            (None, None),
            json!({
                "role": "lead",
                "runtime": "claude",
                "model": "opus",
                "session": "lead-install-2",
                "trace_id": trace,
            }),
            "applied",
            json!([{"change": "initial", "id": run_id}]),
            Some(5_000),
        ),
        close_refused,
        start_apply_for(HEAD, None, None, json!({"author_run": run_id})),
    ]);
    let (v, code) = execute(&mut s, "start", &req_base).unwrap();
    assert_eq!(code, 0);
    assert_eq!(
        v["author_run_search"],
        json!({"found": run_key, "matched": 0, "why": "session"})
    );
    s.finish();

    // 8. Malformed author_session values: never refuse the review; why "session_refused".
    for bad in [
        json!("not-an-object"),
        json!([]),
        json!({}),
        json!({"session": "", "model": "opus"}),
        json!({"session": "   ", "model": "opus"}),
        json!({"session": "x".repeat(201), "model": "opus"}),
        json!({"session": "s1", "model": ""}),
        json!({"session": "s1", "model": "m".repeat(81)}),
        json!({"session": "s1", "model": "opus", "effort": ""}),
        json!({"session": "s1", "model": "opus", "effort": "e".repeat(21)}),
        json!({"session": "s1", "model": "opus", "extra": true}),
    ] {
        let mut req_bad = start_request();
        req_bad["author_session"] = bad.clone();
        let mut s = Script::new(vec![
            search_reviews(vec![]),
            pr_branch(HEAD, branch, false),
            search_units(vec![]),
            missing_derived_review(),
            missing_author_runs(trace),
            start_apply_for(HEAD, None, None, json!({})),
        ]);
        let (v, code) = execute(&mut s, "start", &req_bad).unwrap();
        assert_eq!(code, 0, "{bad}");
        assert_eq!(
            v["author_run_search"],
            json!({"found": null, "matched": 0, "why": "session_refused"}),
            "{bad}"
        );
        s.finish();
    }

    // 9. Existing marker reuse (R23): earliest started_at (then key), closed or running.
    let marker = |k: &str, started: &str, status: &str, rec: Option<&str>| {
        let mut o = run_obj(k, trace, "lead", status, "ok", started, None);
        let f = o["head"]["fields"].as_object_mut().unwrap();
        f.insert(
            "runtime".into(),
            json!({"kind": "value", "value": "claude"}),
        );
        if status == "running" {
            f.remove("state");
        }
        if let Some(p) = rec {
            f.insert("record".into(), json!({"kind": "value", "value": p}));
        }
        o
    };
    let close_key = |k: &str| {
        let rid = format!("rv-author-close-{}", &hash(k.as_bytes())[..40]);
        let id = id_of("run", k);
        apply_with_actor(
            "close_run",
            rid,
            (None, None),
            json!({"run": id, "state": "ok"}),
            "applied",
            json!([{"change": "update", "id": id}]),
            Some(5_000),
        )
    };
    let m1 = marker("marker-1", "2026-11-14T08:00:00Z", "closed", None);
    let m2 = marker("marker-0", "2026-11-14T08:05:00Z", "closed", None);
    let m_tie = marker("marker-a", "2026-11-14T08:00:00Z", "closed", None);
    let m_run = marker("marker-run", "2026-11-14T08:00:00Z", "running", None);
    let r_rec = marker(
        "lead-rec",
        "2026-11-14T08:00:00Z",
        "closed",
        Some("/tmp/lead.run.json"),
    );
    let r_impl = run_obj(
        "r-impl-1",
        trace,
        "implementer",
        "closed",
        "ok",
        "2026-11-14T08:00:00Z",
        Some("2026-11-14T08:10:00Z"),
    );
    let (sr_e, _) = author_req_ids("owner/repo", branch, "lead-2", "opus", Some("high"), None);
    let new_id = id_of("run", "marker-new");
    let start_e = apply_with_actor(
        "start_run",
        sr_e,
        (None, None),
        json!({"role": "lead", "runtime": "claude", "model": "opus", "effort": "high", "session": "lead-2", "trace_id": trace}),
        "applied",
        json!([{"change": "initial", "id": new_id}]),
        Some(5_000),
    );
    let ses = |k: &str| json!({"found": k, "matched": 0, "why": "session"});
    // (a) new head, other effort; (b) other session, tie-break; (c) running marker closed;
    // (d) implementer wins; (e) lead run with record is ignored.
    for (h, sess, eff, runs, extra, ar, want) in [
        (
            head2,
            "lead-1",
            "low",
            vec![m2, m1.clone()],
            vec![],
            "marker-1",
            ses("marker-1"),
        ),
        (
            head2,
            "lead-2",
            "medium",
            vec![m_tie, m1.clone()],
            vec![],
            "marker-1",
            ses("marker-1"),
        ),
        (
            HEAD,
            "lead-2",
            "high",
            vec![m_run],
            vec![close_key("marker-run")],
            "marker-run",
            ses("marker-run"),
        ),
        (
            HEAD,
            "lead-2",
            "high",
            vec![m1, r_impl],
            vec![],
            "r-impl-1",
            json!({"found": "r-impl-1", "matched": 1, "why": null}),
        ),
        (
            HEAD,
            "lead-2",
            "high",
            vec![r_rec],
            vec![start_e, close_key("marker-new")],
            "marker-new",
            ses("marker-new"),
        ),
    ] {
        let mut r = start_request();
        r["head"] = json!(h);
        r["author_session"] = json!({"session": sess, "model": "opus", "effort": eff});
        let mut steps = vec![
            search_reviews(vec![]),
            pr_branch(h, branch, false),
            search_units(vec![]),
            missing_derived_review_for(h, None, ""),
            search_author_runs(trace, runs),
        ];
        steps.extend(extra);
        steps.push(start_apply_for(
            h,
            None,
            None,
            json!({"author_run": id_of("run", ar)}),
        ));
        let mut s = Script::new(steps);
        let (v, c) = execute(&mut s, "start", &r).unwrap();
        assert_eq!((c, &v["author_run_search"]), (0, &want));
        s.finish();
    }
}
/// A `Script` whose two reads of R24 answer from fixed values: GitHub's list and the store's reviews.
struct Waits {
    inner: Script,
    github: Option<Value>,
    reviews: Vec<Value>,
}
impl System for Waits {
    fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
        let answer = if program == "gh" && argv[1] == "graphql" {
            assert!(ms <= 5_000, "the read of GitHub is bounded: {ms}");
            self.github.clone()
        } else if program == "ont" && !body["where"]["all"][0]["in"].is_null() {
            Some(
                json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": self.reviews, "continuation": null}}),
            )
        } else {
            return self.inner.call(program, argv, body, ms);
        };
        let bytes = answer
            .as_ref()
            .map_or(b"HTTP 502".to_vec(), |v| serde_json::to_vec(v).unwrap());
        Ok(Reply {
            success: answer.is_some(),
            exit: None,
            stdout: bytes.clone(),
            bytes,
        })
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.inner.read(path)
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.inner.policy_file()
    }
    fn wall(&self) -> std::time::SystemTime {
        self.inner.wall()
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.inner.environment()
    }
}
/// Starts a review with these two answers; it has to start, and gives what was said before.
fn said_at_start(github: Option<Value>, reviews: Vec<Value>) -> String {
    let steps = vec![
        search_reviews(vec![]),
        pr(HEAD, "OPEN", "main"),
        missing_derived_review(),
        start_apply(),
    ];
    let mut s = Waits {
        inner: Script::new(steps).with_policy(&json!({"repositories": {"owner/repo": {}}})),
        github,
        reviews,
    };
    let mut err = vec![];
    let (v, code) = execute_saying(&mut s, "start", &start_request(), &mut err).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.inner.finish();
    String::from_utf8(err).unwrap()
}
/// An open pull request whose head is `head` and whose required check ended so at `at`.
fn open_pr(number: u64, head: &str, conclusion: &str, at: &str) -> Value {
    json!({"number": number, "title": format!("title {number}"), "headRefOid": head, "commits": {"nodes": [{"commit":
        {"statusCheckRollup": {"contexts": {"nodes": [
            {},
            {"name": "rust", "conclusion": "SKIPPED", "startedAt": "2026-11-14T09:00:00Z", "completedAt": "2026-11-14T09:00:00Z"},
            {"name": "rust", "conclusion": conclusion, "startedAt": at, "completedAt": at}]}}}}]}})
}
fn look(number: u64, head: &str, status: &str, verdict: &str, at: &str) -> Value {
    let v = |v: Value| json!({"kind": "value", "value": v});
    json!({"id": id("review"), "head": {"fields": {"repository": v(json!("owner/repo")), "pull_request": v(json!(number)),
        "head": v(json!(head)), "status": v(json!(status)), "verdict": v(json!(verdict)), "started_at": v(json!(at))}}})
}
// spec: specs/ap/review.md#R24
#[test]
fn r24_start_names_the_repaired_green_heads_nobody_looked_at_oldest_first() {
    let (early, late) = ("2026-11-13T00:30:00Z", "2026-11-14T09:00:00Z");
    let open = |prs: Vec<Value>| Some(json!({"data": {"r0": {"pullRequests": {"nodes": prs}}}}));
    let github = open(vec![
        open_pr(1, "new", "SUCCESS", late),
        open_pr(2, "new", "SUCCESS", early),
        open_pr(3, "new", "SUCCESS", early),
        open_pr(4, "new", "FAILURE", early),
        open_pr(5, "new", "SUCCESS", early),
        open_pr(6, "new", "SUCCESS", early),
        open_pr(7, "new", "SUCCESS", early),
        open_pr(12, "new", "SUCCESS", early),
    ]);
    let mut reviews: Vec<Value> = [1, 2, 3, 4, 5, 6, 12]
        .map(|n| look(n, "old", "closed", "repair", "2026-11-12T00:00:00Z"))
        .into();
    reviews.extend([
        // 2: a look that broke off is none. 3: looked at. 5: accepted after the repair. 6: a look runs. 7: never judged.
        look(2, "new", "closed", "abandoned", early),
        look(3, "new", "closed", "repair", early),
        look(5, "mid", "closed", "accept", early),
        look(6, "new", "running", "", late),
    ]);
    assert_eq!(
        said_at_start(github, reviews.clone()),
        "ap review: repaired, green and not looked at for 33h: owner/repo#2 title 2\n\
         ap review: repaired, green and not looked at for 30m: owner/repo#1 title 1\n"
    );
    // None waits: not a word.
    let github = open(vec![open_pr(3, "new", "SUCCESS", early)]);
    assert_eq!(said_at_start(github, reviews), "");
    // More than five: the rest are counted.
    let github = open(
        (20..27)
            .map(|n| open_pr(n, "new", "SUCCESS", early))
            .collect(),
    );
    let reviews = (20..27).map(|n| look(n, "old", "closed", "repair", early));
    let said = said_at_start(github, reviews.collect());
    assert_eq!(said.lines().count(), 6);
    assert!(said.ends_with("ap review: and 2 more\n"), "{said}");
}
// spec: specs/ap/review.md#R24
#[test]
fn r24_an_unreadable_github_gives_one_line_and_the_review_starts() {
    let line = "ap review: repaired heads that wait for a look were not read (github_unreadable)\n";
    for github in [None, Some(json!({"data": {"r0": null}}))] {
        assert_eq!(said_at_start(github, vec![]), line);
    }
}
