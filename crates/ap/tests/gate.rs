//! `ap gate` against a fake GitHub: every `gh api graphql` reading is scripted, the checks of a
//! reading are served as the workflow runs and jobs of its head, `gh pr ready` is recorded, and the clock is virtual (a pause moves it). Each test names the case of
//! `await-autoreview.sh` or of the gate part of `deliver.sh` it now holds.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::gate::execute;
use ap::host::{Answer, Failure, Reply, System};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const H: &str = "1111111111111111111111111111111111111111";
const H2: &str = "2222222222222222222222222222222222222222";
const OLD: &str = "0000000000000000000000000000000000000000";

const BRANCH: &str = "feat/x";

type EnvCall = (String, Vec<String>, Value, Vec<(String, String)>);

struct Gh {
    /// The readings in order; the last one repeats.
    views: Vec<Value>,
    threads: Vec<Value>,
    calls: Vec<Vec<String>>,
    base: Instant,
    clock: Duration,
    /// The next this many `gh pr ready` calls without `--undo` fail.
    ready_fails: usize,
    /// The head and the entries of the checks of the last reading, served by the Actions API.
    head: String,
    nodes: Vec<Value>,
    /// The workflow file the runs name.
    workflow: &'static str,
    /// How GitHub answers a read of the Actions API in place of the runs: its stdout and stderr.
    actions_say: Option<(&'static str, &'static str)>,
    /// The first page of a list that cannot be read, from 2.
    lost_page: Option<usize>,
    /// The status of the head cannot be read.
    status_fails: bool,
    /// A newer run of this status that lists a job `scope` and no job `rust`.
    newer_without_job: Option<&'static str>,
    /// Further runs of the head with their jobs, as the Actions API lists them.
    more_runs: Vec<(Value, Vec<Value>)>,
    /// The `run_attempt` of every run and that of its jobs.
    attempts: (Value, Value),
    /// The branch of the pull request, and the entries that the list of its pull requests has.
    branch: &'static str,
    pulls: Vec<Value>,
    /// REST answers for `repos/{repo}/actions/runs/{id}/jobs?per_page=100`, keyed by endpoint path.
    jobs: std::collections::BTreeMap<String, Value>,
    /// `gh` cannot be started (also `gh --version`).
    missing: bool,
    /// The reading of the review threads fails.
    threads_fail: bool,
    /// The repository the arguments must name.
    repo: (&'static str, &'static str),
    /// Optional policy file path for testing `units.github.stage_tokens`.
    policy_path: Option<std::path::PathBuf>,
    /// Virtual files read via `System::read`.
    files: std::collections::BTreeMap<String, Vec<u8>>,
    /// Recorded `call_env` invocations: `(program, args, input, env)`.
    env_calls: Vec<EnvCall>,
}
impl Gh {
    fn new(views: Vec<Value>) -> Self {
        Self {
            views,
            threads: vec![],
            calls: vec![],
            base: Instant::now(),
            clock: Duration::ZERO,
            ready_fails: 0,
            head: String::new(),
            nodes: vec![],
            workflow: ".github/workflows/rust.yml",
            actions_say: None,
            lost_page: None,
            status_fails: false,
            newer_without_job: None,
            more_runs: vec![],
            attempts: (json!(1), json!(1)),
            branch: BRANCH,
            pulls: vec![pull(7, "2026-12-01T00:00:00Z", None, H)],
            jobs: Default::default(),
            missing: false,
            threads_fail: false,
            repo: ("o", "r"),
            policy_path: None,
            files: Default::default(),
            env_calls: vec![],
        }
    }
    /// The workflow runs of the head with their jobs: one run for each entry `rust`, which the other
    /// entries are jobs of too. An entry without a workflow run has none.
    fn runs(&self) -> Vec<(Value, Vec<Value>)> {
        let lower = |v: &Value| v.as_str().map(str::to_ascii_lowercase);
        let job = |i: usize, n: &Value| {
            json!({"id": 5000 + i, "name": n["name"], "status": lower(&n["status"]),
                "conclusion": lower(&n["conclusion"]), "steps": [{"name": "Run ./check"}],
                "run_attempt": self.attempts.1})
        };
        let all = || {
            let nodes = self.nodes.iter().enumerate();
            nodes.filter(|(_, n)| n["__typename"] == "CheckRun")
        };
        let others: Vec<Value> = all()
            .filter(|(_, n)| n["name"] != "rust")
            .map(|(i, n)| job(i, n))
            .collect();
        all()
            .filter(|(_, n)| n["name"] == "rust")
            .filter(|(_, n)| n["checkSuite"]["workflowRun"].is_object())
            .map(|(i, n)| {
                let of = &n["checkSuite"]["workflowRun"];
                let made = [&of["createdAt"], &n["startedAt"]];
                let made = made.into_iter().find_map(Value::as_str);
                let run = json!({"id": 1000 + i, "head_sha": self.head, "path": self.workflow,
                    "event": of["event"], "html_url": of["url"], "status": lower(&n["status"]),
                    "conclusion": lower(&n["conclusion"]),
                    "run_attempt": self.attempts.0, "head_branch": self.branch,
                    "head_repository": {"full_name": format!("{}/{}", self.repo.0, self.repo.1)},
                    "created_at": made.unwrap_or("2026-12-10T00:00:00Z")});
                let jobs = others.iter().cloned().chain([job(i, n)]).collect();
                (run, jobs)
            })
            .chain(self.newer_without_job.map(|status| {
                let ended = (status == "COMPLETED").then_some("cancelled");
                let run = json!({"id": 9000, "head_sha": self.head, "path": self.workflow,
                    "event": "pull_request", "html_url": "https://github.com/o/r/actions/runs/9000",
                    "status": lower(&json!(status)), "conclusion": ended, "run_attempt": 1,
                    "head_branch": self.branch, "head_repository": {"full_name": "o/r"},
                    "created_at": "2026-12-11T00:00:00Z"});
                (
                    run,
                    vec![json!({"id": 9001, "name": "scope", "status": "completed",
                    "conclusion": "success", "steps": [], "run_attempt": 1})],
                )
            }))
            .chain(self.more_runs.iter().cloned())
            .collect()
    }
    /// What the REST API says at `path`; None for a path of `jobs`.
    fn rest(&self, path: &str) -> Option<Reply> {
        let reply = |success: bool, stdout: String, stderr: &str| Reply {
            success,
            exit: None,
            bytes: match stdout.is_empty() {
                true => stderr.as_bytes().to_vec(),
                false => stdout.as_bytes().to_vec(),
            },
            stdout: stdout.into_bytes(),
        };
        if let Some(sha) = path.strip_suffix("/status?per_page=100") {
            // The head the gate judged, also when the pull request has moved on.
            let of_head = sha.ends_with(&format!("/commits/{}", self.head));
            if self.status_fails {
                return Some(reply(false, String::new(), "HTTP 502"));
            }
            let statuses: Vec<Value> = self
                .nodes
                .iter()
                .filter(|n| of_head && n["__typename"] == "StatusContext")
                .map(|n| {
                    json!({"context": n["context"], "target_url": n["targetUrl"],
                        "state": n["state"].as_str().map(str::to_ascii_lowercase)})
                })
                .collect();
            let all = json!({"state": "success", "statuses": statuses});
            return Some(reply(true, all.to_string(), ""));
        }
        if let Some((_, asked)) = path.split_once("/pulls?") {
            let page: usize = asked.rsplit_once("&page=")?.1.parse().ok()?;
            if self.lost_page.is_some_and(|lost| page >= lost) {
                return Some(reply(false, String::new(), "HTTP 502"));
            }
            let shown: Vec<&Value> = self.pulls.iter().skip((page - 1) * 30).take(30).collect();
            return Some(reply(true, json!(shown).to_string(), ""));
        }
        let (member, all) = if let Some((_, asked)) = path.split_once("/actions/runs?head_sha=") {
            let of_head = asked.split('&').next() == Some(&self.head);
            let runs = self.runs().into_iter().filter(|_| of_head);
            ("workflow_runs", runs.map(|(run, _)| run).collect())
        } else {
            let (id, _) = path
                .split_once("/actions/runs/")?
                .1
                .split_once("/jobs?filter=latest&")?;
            let id: u64 = id.parse().ok()?;
            let mut runs = self.runs().into_iter();
            let found = runs.find(|(run, _)| run["id"] == id);
            ("jobs", found.expect("the run of the jobs").1)
        };
        if let Some((stdout, stderr)) = self.actions_say {
            return Some(reply(false, stdout.to_owned(), stderr));
        }
        let page: usize = path.rsplit_once("&per_page=30&page=")?.1.parse().ok()?;
        if self.lost_page.is_some_and(|lost| page >= lost) {
            return Some(reply(false, String::new(), "HTTP 502"));
        }
        let shown: Vec<&Value> = all.iter().skip((page - 1) * 30).take(30).collect();
        let answer = json!({"total_count": all.len(), member: shown});
        Some(reply(true, answer.to_string(), ""))
    }
    fn readies(&self) -> Vec<String> {
        let ready = self.calls.iter().filter(|c| c[0] == "pr");
        ready.map(|c| c[c.len() - 1].clone()).collect()
    }
}
impl System for Gh {
    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        self.env_calls.push((
            program.to_owned(),
            args.to_vec(),
            input.clone(),
            env.iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        ));
        self.call(program, args, input, ms)
    }
    fn policy_file(&self) -> Option<std::path::PathBuf> {
        self.policy_path.clone()
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    fn call(&mut self, program: &str, args: &[String], _: &Value, _: u64) -> Answer {
        assert_eq!(program, "gh");
        self.calls.push(args.to_vec());
        let failed = || {
            Err(Failure {
                code: "process_failed",
                field: "gh".into(),
                detail: Value::Null,
            })
        };
        if self.missing {
            return failed();
        }
        if args[0] == "--version" {
            return Ok(Reply {
                success: true,
                exit: None,
                bytes: vec![],
                stdout: b"gh version 2.102.0\n".to_vec(),
            });
        }
        let ok = |v: Value| Reply {
            success: true,
            exit: None,
            bytes: vec![],
            stdout: serde_json::to_vec(&v).unwrap(),
        };
        if args[0] == "pr" {
            assert_eq!(&args[..5], ["pr", "ready", "7", "-R", "o/r"]);
            let fails = args.last().unwrap() != "--undo" && self.ready_fails > 0;
            if fails {
                self.ready_fails -= 1;
            }
            return Ok(Reply {
                success: !fails,
                exit: None,
                bytes: vec![],
                stdout: vec![],
            });
        }
        if args.len() == 2 && args[0] == "api" && args[1].starts_with("repos/") {
            if let Some(said) = self.rest(&args[1]) {
                return Ok(said);
            }
            return match self.jobs.get(&args[1]) {
                Some(v) if !v.is_null() => Ok(ok(v.clone())),
                _ => Ok(Reply {
                    success: false,
                    exit: None,
                    bytes: b"not found".to_vec(),
                    stdout: vec![],
                }),
            };
        }
        let (owner, name) = (
            format!("owner={}", self.repo.0),
            format!("name={}", self.repo.1),
        );
        assert_eq!(
            &args[..8],
            ["api", "graphql", "-f", &owner, "-f", &name, "-F", "n=7"]
        );
        let query = args.last().unwrap();
        if query.contains("reviewThreads") {
            if self.threads_fail {
                return failed();
            }
            let page = if args.iter().any(|a| a == "after=c1") {
                1
            } else {
                0
            };
            return Ok(ok(self.threads.get(page).cloned().unwrap_or(json!({"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[]}}}}}))));
        }
        // A stage token cannot read these of a private repository (specs/ap/gate.md R5).
        for unreadable in ["statusCheckRollup", "checkSuite", "CheckRun"] {
            assert!(!query.contains(unreadable), "{query}");
        }
        let mut v = if self.views.len() > 1 {
            self.views.remove(0)
        } else {
            self.views[0].clone()
        };
        if v.is_null() {
            return failed();
        }
        // A reply of `gh` that failed: its exit, stdout and stderr as given.
        if let Some(r) = v.get("__reply") {
            let stdout = r["stdout"].as_str().unwrap().as_bytes().to_vec();
            let stderr = r["stderr"].as_str().unwrap().as_bytes().to_vec();
            return Ok(Reply {
                success: false,
                exit: None,
                bytes: if stdout.is_empty() {
                    stderr
                } else {
                    stdout.clone()
                },
                stdout,
            });
        }
        let pr = &mut v["data"]["repository"]["pullRequest"];
        let commits = pr.as_object_mut().and_then(|p| p.remove("commits"));
        let commits = commits.unwrap_or_default();
        let nodes = commits.pointer("/nodes/0/commit/statusCheckRollup/contexts/nodes");
        self.nodes = nodes.and_then(Value::as_array).cloned().unwrap_or_default();
        self.head = pr["headRefOid"].as_str().unwrap_or_default().to_owned();
        if pr.is_object() {
            pr["headRefName"] = json!(self.branch);
        }
        Ok(ok(v))
    }
    fn now(&self) -> Instant {
        self.base + self.clock
    }
    fn pause(&mut self, d: Duration) {
        self.clock += d;
    }
}

fn check(name: &str, status: &str, conclusion: Option<&str>, required: bool) -> Value {
    json!({"__typename":"CheckRun","name":name,"status":status,"conclusion":conclusion,"isRequired":required,
           "checkSuite":{"workflowRun":{"event":"pull_request","url":format!("https://github.com/o/r/actions/runs/{name}")}}})
}
/// An entry of the list of the branch's pull requests.
fn pull(number: u64, made: &str, closed: Option<&str>, head: &str) -> Value {
    json!({"number": number, "created_at": made, "closed_at": closed,
        "head": {"ref": BRANCH, "sha": head}})
}
/// A run of the head with one job `rust`, made at `made`, of a branch of a repository.
fn run_of(
    id: u64,
    made: &str,
    conclusion: &str,
    branch: &str,
    repository: Value,
) -> (Value, Vec<Value>) {
    let run = json!({"id": id, "head_sha": H, "path": ".github/workflows/rust.yml",
        "event": "pull_request", "html_url": format!("https://github.com/o/r/actions/runs/{id}"),
        "status": "completed", "conclusion": conclusion, "run_attempt": 1, "created_at": made,
        "head_branch": branch, "head_repository": repository});
    let job = json!({"id": id + 1, "name": "rust", "status": "completed",
        "conclusion": conclusion, "run_attempt": 1, "steps": [{}]});
    (run, vec![job])
}
fn marker(author: &str, kind: &str, commit: &str, status: &str) -> Value {
    let state = json!({"code_review":{"commit_sha":commit,"has_any_findings":false,"has_unresolved_findings":false,"status":status}});
    json!({"author":{"__typename":kind,"login":author},
           "body":format!("## Codex Review\nsummary\n<!-- codex-review-state:v1 {state} -->\n")})
}
fn bot(commit: &str, status: &str) -> Value {
    marker("chatgpt-codex-connector", "Bot", commit, status)
}
/// One reading: state, draft, head, the checks of the head, the comments.
fn view(state: &str, draft: bool, head: &str, checks: Vec<Value>, comments: Vec<Value>) -> Value {
    json!({"data":{"repository":{"pullRequest":{"state":state,"isDraft":draft,"headRefOid":head,
        "commits":{"nodes":[{"commit":{"oid":head,"statusCheckRollup":{"contexts":{"nodes":checks}}}}]},
        "comments":{"nodes":comments}}}}})
}
fn green(comments: Vec<Value>) -> Value {
    view(
        "OPEN",
        false,
        H,
        vec![check("rust", "COMPLETED", Some("SUCCESS"), true)],
        comments,
    )
}
fn gate(gh: &mut Gh, extra: Value) -> (Value, u8) {
    let mut r = json!({"repository":"o/r","pull_request":7,"head":H,
        "autoreview":"chatgpt-codex-connector[bot]"});
    for (k, v) in extra.as_object().unwrap() {
        r[k] = v.clone();
    }
    execute(gh, &r).unwrap()
}

/// deliver.sh step 2 "passed" and await-autoreview "reviewed": a passed head ends `passed`, exit 0,
/// with the reviewer's summary of that head; the gate writes nothing.
#[test]
fn a_passed_head() {
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(v["head"], H);
    assert_eq!(
        v["checks"],
        json!([{"name":"rust","state":"SUCCESS","run":"https://github.com/o/r/actions/runs/rust"}])
    );
    assert_eq!(
        v["autoreview"],
        json!({"login":"chatgpt-codex-connector[bot]","state":"completed",
        "commit":H,"has_unresolved_findings":false,"toggled":false,"threads_on_head":0})
    );
    assert!(gh.readies().is_empty() && gh.clock.is_zero());
    assert_eq!(v["threads"], json!([]));
}

/// deliver.sh "check_failed": a failed entry of a required check ends `check_failed`, naming the
/// check and its run; a failed check that is not required is not read.
#[test]
fn a_failed_check() {
    let checks = vec![
        check("lint", "COMPLETED", Some("FAILURE"), false),
        check("rust", "COMPLETED", Some("SUCCESS"), true),
        check("rust", "COMPLETED", Some("FAILURE"), true),
    ];
    let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11));
    assert_eq!(
        v["failed_check"],
        json!({"name":"rust","state":"FAILURE","run":"https://github.com/o/r/actions/runs/rust"})
    );
    assert_eq!(v["autoreview"]["state"], "waiting");
}

/// deliver.sh "wait" then "passed": no entry yet, then a pending one, then a pass. Every entry
/// must pass, and at least one must exist.
#[test]
fn a_pending_check_that_passes() {
    let pending = check("rust", "IN_PROGRESS", None, true);
    let mut gh = Gh::new(vec![
        view("OPEN", false, H, vec![], vec![]),
        view(
            "OPEN",
            false,
            H,
            vec![
                pending.clone(),
                check("rust", "COMPLETED", Some("SUCCESS"), true),
            ],
            vec![],
        ),
        green(vec![bot(H, "completed")]),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(gh.clock, Duration::from_secs(60));
}

/// deliver.sh "check_timeout": a check that never ends ends `check_timeout` at `check_minutes`.
#[test]
fn a_check_that_never_ends_times_out() {
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        vec![check("rust", "QUEUED", None, true)],
        vec![],
    )]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 2}));
    assert_eq!((v["end"].as_str(), code), (Some("check_timeout"), 11));
    assert_eq!(gh.clock, Duration::from_secs(120));
}

// spec: specs/ap/gate.md#R6
/// No run of the required workflow at any reading for three minutes ends `check_absent` (exit 11)
/// with a hint, instead of waiting to `check_minutes`.
#[test]
fn no_run_ends_check_absent_after_three_minutes() {
    let mut gh = Gh::new(vec![view("OPEN", false, H, vec![], vec![])]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 10}));
    assert_eq!((v["end"].as_str(), code), (Some("check_absent"), 11), "{v}");
    assert_eq!(
        v["hint"],
        "no run of the required workflow stood for this head for three minutes. Usual causes: the repository has no such workflow, the pull request has a conflict or comes from a fork. If you just pushed, ask again",
        "{v}"
    );
    assert_eq!(gh.clock, Duration::from_secs(180));
}

// spec: specs/ap/gate.md#R6
/// A run that waits past 180 s, followed by one empty reading and then a pass, ends `passed`:
/// the three-minute absent timer starts at the empty reading, not at the first reading.
#[test]
fn an_empty_reading_after_a_waiting_run_passes() {
    let pending = view(
        "OPEN",
        false,
        H,
        vec![check("rust", "IN_PROGRESS", None, true)],
        vec![],
    );
    let mut views = vec![pending; 7];
    views.push(view("OPEN", false, H, vec![], vec![]));
    views.push(green(vec![bot(H, "completed")]));
    let mut gh = Gh::new(views);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 10}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert!(v.get("hint").is_none(), "{v}");
    assert_eq!(gh.clock, Duration::from_secs(240));
}

// spec: specs/ap/gate.md#R6
/// An empty reading followed by failed readings for more than three minutes and another empty
/// reading stays waiting (a failed reading resets `absent_since`), then passes.
#[test]
fn failed_readings_reset_the_absent_timer() {
    let mut views = vec![view("OPEN", false, H, vec![], vec![])];
    views.extend(std::iter::repeat_n(Value::Null, 7));
    views.push(view("OPEN", false, H, vec![], vec![]));
    views.push(green(vec![bot(H, "completed")]));
    let mut gh = Gh::new(views);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 10}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert!(v.get("hint").is_none(), "{v}");
    assert_eq!(gh.clock, Duration::from_secs(270));
}

// spec: specs/ap/gate.md#R6
/// A run that appears one minute after the first successful reading and passes ends `passed`.
#[test]
fn a_run_that_appears_after_one_minute_passes() {
    let mut gh = Gh::new(vec![
        view("OPEN", false, H, vec![], vec![]),
        view("OPEN", false, H, vec![], vec![]),
        green(vec![bot(H, "completed")]),
    ]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 10}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert!(v.get("hint").is_none(), "{v}");
    assert_eq!(gh.clock, Duration::from_secs(60));
}

// spec: specs/ap/gate.md#R6
/// A run whose job is skipped is not an absent run: it still waits past three minutes to the bound.
#[test]
fn a_skipped_run_still_waits_past_three_minutes() {
    let checks = vec![started("rust", "SKIPPED", "2026-12-10T14:09:38Z")];
    let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 5}));
    assert_eq!(
        (v["end"].as_str(), code),
        (Some("check_timeout"), 11),
        "{v}"
    );
    assert!(v.get("hint").is_none(), "{v}");
    assert_eq!(gh.clock, Duration::from_secs(300));
}

/// await-autoreview took the last marker of any author: a marker in a user's comment does not
/// count, even one that names the head as completed (the review then times out).
#[test]
fn a_marker_of_another_author() {
    let forged = marker("chatgpt-codex-connector", "User", H, "completed");
    let other = marker("someone", "User", H, "completed");
    let mut gh = Gh::new(vec![green(vec![bot(OLD, "completed"), forged, other])]);
    let (v, code) = gate(&mut gh, json!({"autoreview_minutes": 1}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0));
    assert_eq!(v["autoreview"]["state"], "timeout", "{v}");
    assert_eq!(v["autoreview"]["commit"], Value::Null);
}

/// await-autoreview "summary names another commit": the marker of another head does not count;
/// the gate waits until the summary names this head as completed (in progress first).
#[test]
fn a_marker_for_another_head() {
    let mut gh = Gh::new(vec![
        green(vec![bot(OLD, "completed")]),
        green(vec![bot(H, "in_progress")]),
        green(vec![bot(H, "completed")]),
    ]);
    let (v, _) = gate(&mut gh, json!({}));
    assert_eq!(
        (v["end"].as_str(), v["autoreview"]["state"].as_str()),
        (Some("passed"), Some("completed"))
    );
    assert_eq!(gh.clock, Duration::from_secs(60));
}

/// await-autoreview "marks it draft and ready again, ONCE": the toggle happens once however long
/// the summary names another commit, and never when the summary already names the head.
#[test]
fn the_toggle_happens_once() {
    let mut gh = Gh::new(vec![green(vec![bot(OLD, "completed")])]);
    let (v, _) = gate(&mut gh, json!({"autoreview_minutes": 5}));
    assert_eq!(gh.readies(), ["--undo", "o/r"], "draft, then ready");
    assert_eq!(v["autoreview"]["toggled"], true);
    let mut gh = Gh::new(vec![
        green(vec![bot(H, "in_progress")]),
        green(vec![bot(H, "completed")]),
    ]);
    let (v, _) = gate(&mut gh, json!({}));
    assert!(gh.readies().is_empty() && v["autoreview"]["toggled"] == false);
    // No summary at all is another commit too (await-autoreview compared an empty field).
    let mut gh = Gh::new(vec![green(vec![]), green(vec![bot(H, "completed")])]);
    gate(&mut gh, json!({}));
    assert_eq!(gh.readies(), ["--undo", "o/r"]);
}

/// await-autoreview "autoreview_timeout" (exit 5) and deliver.sh "autoreview_unanswered": the time
/// limit passing is not a failure; the answer says so and the gate ends `passed`.
#[test]
fn the_time_limit_of_the_review() {
    let mut gh = Gh::new(vec![green(vec![bot(H, "in_progress")])]);
    let (v, code) = gate(&mut gh, json!({"autoreview_minutes": 3}));
    assert_eq!(
        (v["end"].as_str(), code, v["autoreview"]["state"].as_str()),
        (Some("passed"), 0, Some("timeout"))
    );
    assert_eq!(gh.clock, Duration::from_secs(180));
    // deliver.sh "autoreview_findings": the findings flag is reported, not decided.
    let mut done = bot(H, "completed");
    let body = done["body"].as_str().unwrap().replace(
        "\"has_unresolved_findings\":false",
        "\"has_unresolved_findings\":true",
    );
    done["body"] = json!(body);
    let (v, code) = gate(&mut Gh::new(vec![green(vec![done])]), json!({}));
    assert_eq!(
        (code, &v["autoreview"]["has_unresolved_findings"]),
        (0, &json!(true))
    );
}

/// await-autoreview "pr_is_draft" (exit 4) and deliver.sh "gh pr ready": a draft is marked ready by
/// the gate, once, and that mark asks for the review: no toggle follows. A failed mark is an end.
#[test]
fn a_draft() {
    let mut gh = Gh::new(vec![
        view(
            "OPEN",
            true,
            H,
            vec![check("rust", "COMPLETED", Some("SUCCESS"), true)],
            vec![bot(OLD, "completed")],
        ),
        green(vec![bot(OLD, "completed")]),
        green(vec![bot(H, "completed")]),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(gh.readies(), ["o/r"], "one ready mark, no undo");
    assert_eq!(
        (
            v["marked_ready"].as_bool(),
            v["autoreview"]["toggled"].as_bool()
        ),
        (Some(true), Some(false))
    );
    let mut gh = Gh::new(vec![view("OPEN", true, H, vec![], vec![])]);
    gh.ready_fails = 9;
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("ready_failed"), 12));
    // A draft with no checks yet (C4: workflows skip draft PRs) and no automatic reviewer is marked
    // ready once, waits through eventual consistency and pending checks, and passes.
    let mut gh = Gh::new(vec![
        view("OPEN", true, H, vec![], vec![]),
        view("OPEN", true, H, vec![], vec![]),
        view("OPEN", false, H, vec![], vec![]),
        view(
            "OPEN",
            false,
            H,
            vec![check("rust", "IN_PROGRESS", None, true)],
            vec![],
        ),
        view(
            "OPEN",
            false,
            H,
            vec![check("rust", "COMPLETED", Some("SUCCESS"), true)],
            vec![],
        ),
    ]);
    let (v, code) = gate(&mut gh, json!({"autoreview": false}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(v["marked_ready"], true);
    assert_eq!(gh.readies(), ["o/r"], "ready mark made once");
}

/// deliver.sh "head_moved_or_not_open" (not open): merged while waiting, and closed.
#[test]
fn merged_while_waiting_and_closed() {
    let pending = vec![check("rust", "IN_PROGRESS", None, true)];
    let mut gh = Gh::new(vec![
        view("OPEN", false, H, pending.clone(), vec![]),
        view("MERGED", false, H, pending.clone(), vec![]),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!(
        (v["end"].as_str(), code, v["head"].as_str()),
        (Some("merged"), 10, Some(H))
    );
    let (v, code) = gate(
        &mut Gh::new(vec![view("CLOSED", false, H, pending, vec![])]),
        json!({}),
    );
    assert_eq!((v["end"].as_str(), code), (Some("closed"), 10));
}

/// deliver.sh "head_moved_or_not_open" (moved) and await-autoreview "head_differs": the head GitHub
/// reports is the one waited on; a caller's head that differs is an end of its own, and a head that
/// moves while the gate waits (during the check or the review) is another.
#[test]
fn a_head_that_moves_while_waiting() {
    let pending = vec![check("rust", "IN_PROGRESS", None, true)];
    let mut gh = Gh::new(vec![
        view("OPEN", false, H, pending.clone(), vec![]),
        view("OPEN", false, H2, pending, vec![]),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("head_moved"), 10));
    assert_eq!(
        (v["head"].as_str(), v["head_now"].as_str()),
        (Some(H), Some(H2))
    );
    let mut gh = Gh::new(vec![green(vec![]), view("OPEN", false, H2, vec![], vec![])]);
    let (v, _) = gate(&mut gh, json!({}));
    assert_eq!(v["end"], "head_moved", "a push during the review");
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    let (v, code) = gate(&mut gh, json!({"head": H2}));
    assert_eq!(
        (
            v["end"].as_str(),
            code,
            v["expected"].as_str(),
            v["head"].as_str()
        ),
        (Some("head_differs"), 10, Some(H2), Some(H))
    );
    // Without a caller's head the gate takes GitHub's.
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    let (v, _) = execute(&mut gh, &json!({"repository":"o/r","pull_request":7})).unwrap();
    assert_eq!(
        (v["end"].as_str(), v["head"].as_str()),
        (Some("passed"), Some(H))
    );
}

/// Every unresolved thread, over two pages, with id, path, line, author and whether it is answered
/// (its last comment is not the automatic reviewer's); resolved threads are left out.
#[test]
fn unresolved_threads_answered_and_not() {
    let author =
        |kind: &str, login: &str| json!({"nodes":[{"author":{"__typename":kind,"login":login}}]});
    // `comments`: the number of comments of the thread (`totalCount`).
    let t = |id: &str, resolved: bool, last: Value| {
        let mut first = author("Bot", "chatgpt-codex-connector");
        first["totalCount"] = json!(if last == first { 1 } else { 2 });
        json!({"id":id,"isResolved":resolved,"path":"src/a.rs","line":4,
        "first":first,"last":last})
    };
    let page = |nodes: Vec<Value>, next: bool| {
        json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
        "pageInfo":{"hasNextPage":next,"endCursor":if next { json!("c1") } else { Value::Null }},"nodes":nodes}}}}})
    };
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    gh.threads = vec![
        page(
            vec![
                t("T1", false, author("User", "park-kyungchan")),
                t("T2", true, author("Bot", "chatgpt-codex-connector")),
            ],
            true,
        ),
        page(
            vec![t("T3", false, author("Bot", "chatgpt-codex-connector"))],
            false,
        ),
    ];
    let (v, _) = gate(&mut gh, json!({}));
    assert_eq!(
        v["threads"],
        json!([
        {"id":"T1","path":"src/a.rs","line":4,"author":"chatgpt-codex-connector[bot]","answered":true,"comments":2},
        {"id":"T3","path":"src/a.rs","line":4,"author":"chatgpt-codex-connector[bot]","answered":false,"comments":1}])
    );
}

/// `autoreview.threads_on_head` counts the review threads whose first comment is the reviewer's and
/// was made on the head commit (`originalCommit`), resolved or not, over every page; a thread of
/// another commit, of another author or without that field is not counted. `null` when the threads
/// could not be read or `autoreview` is `false`. The unresolved threads are listed as before.
#[test]
fn r3_gate_counts_the_reviewers_threads_on_the_head() {
    let first = |kind: &str, login: &str, commit: Option<&str>| {
        let c = commit.map_or(Value::Null, |c| json!({"oid": c}));
        json!({"nodes":[{"author":{"__typename":kind,"login":login},"originalCommit":c}]})
    };
    let t = |id: &str, resolved: bool, first: Value| json!({"id":id,"isResolved":resolved,"path":"src/a.rs","line":4,"first":first,"last":first});
    let page = |nodes: Vec<Value>, next: bool| {
        json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
        "pageInfo":{"hasNextPage":next,"endCursor":if next { json!("c1") } else { Value::Null }},"nodes":nodes}}}}})
    };
    let by_bot = |commit: Option<&str>| first("Bot", "chatgpt-codex-connector", commit);
    let threads = vec![
        page(
            vec![
                t("T1", true, by_bot(Some(H))),
                t("T2", false, by_bot(Some(H))),
                t("T3", true, by_bot(Some(H2))),
                t(
                    "T4",
                    false,
                    first("User", "chatgpt-codex-connector", Some(H)),
                ),
            ],
            true,
        ),
        page(
            vec![t("T5", true, by_bot(Some(H))), t("T6", true, by_bot(None))],
            false,
        ),
    ];
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    gh.threads = threads.clone();
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(v["autoreview"]["threads_on_head"], 3, "{v}");
    let unresolved: Vec<_> = v["threads"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].clone())
        .collect();
    assert_eq!(unresolved, [json!("T2"), json!("T4")]);
    // No automatic reviewer: nothing to count.
    let mut gh = Gh::new(vec![green(vec![])]);
    gh.threads = threads;
    let (v, _) = gate(&mut gh, json!({"autoreview": false}));
    assert_eq!(v["autoreview"]["threads_on_head"], Value::Null, "{v}");
    // Threads that cannot be read: null, and the gate still decides nothing more.
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    gh.threads_fail = true;
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(
        (&v["autoreview"]["threads_on_head"], &v["threads"]),
        (&Value::Null, &Value::Null)
    );
}

/// GitHub that cannot be read ends `github_unreadable` at the bound; a failed reading in between
/// is read again. `autoreview: false` (deliver.sh --no-autoreview) ends at the passed check.
#[test]
fn unreadable_github_and_no_automatic_reviewer() {
    let mut gh = Gh::new(vec![Value::Null]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 1}));
    assert_eq!((v["end"].as_str(), code), (Some("github_unreadable"), 12));
    let mut gh = Gh::new(vec![Value::Null, green(vec![])]);
    let (v, _) = gate(&mut gh, json!({"autoreview": false}));
    assert_eq!(
        (v["end"].as_str(), v["autoreview"]["state"].as_str()),
        (Some("passed"), Some("off"))
    );
    assert!(gh.readies().is_empty());
}

#[test]
fn refusals() {
    let mut gh = Gh::new(vec![green(vec![])]);
    for (r, field) in [
        (json!({"repository":"o","pull_request":7}), "repository"),
        (json!({"repository":"o/r/x","pull_request":7}), "repository"),
        (json!({"repository":"-o/r","pull_request":7}), "repository"),
        (json!({"repository":"o/r","pull_request":0}), "pull_request"),
        (
            json!({"repository":"o/r","pull_request":7,"head":"ABC"}),
            "head",
        ),
        (
            json!({"repository":"o/r","pull_request":7,"autoreview":true}),
            "autoreview",
        ),
        (
            json!({"repository":"o/r","pull_request":7,"check_minutes":0}),
            "check_minutes",
        ),
        (
            json!({"repository":"o/r","pull_request":7,"other":1}),
            "other",
        ),
    ] {
        let e = execute(&mut gh, &r).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("invalid_input", field));
    }
    assert!(gh.calls.is_empty(), "a refusal reads nothing");
}

// ---- closing fix -------------------------------------------------------------------------------

/// The reviewer's probe: the checks are judged at every reading, also during the review wait. A
/// failed entry then ends `check_failed`; a pending rerun is waited for and never answered
/// `passed`, even with the review completed on the head.
#[test]
fn a_check_that_fails_or_goes_pending_during_the_review_wait() {
    let failed = vec![check("rust", "COMPLETED", Some("FAILURE"), true)];
    let mut gh = Gh::new(vec![
        green(vec![bot(OLD, "completed")]),
        view("OPEN", false, H, failed, vec![bot(H, "completed")]),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    let pending = vec![check("rust", "IN_PROGRESS", None, true)];
    let mut gh = Gh::new(vec![
        green(vec![bot(OLD, "completed")]),
        view("OPEN", false, H, pending.clone(), vec![bot(H, "completed")]),
        view("OPEN", false, H, pending.clone(), vec![bot(H, "completed")]),
        green(vec![bot(H, "completed")]),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(gh.clock, Duration::from_secs(90), "it waited out the rerun");
    let mut gh = Gh::new(vec![
        green(vec![bot(OLD, "completed")]),
        view("OPEN", false, H, pending, vec![bot(H, "completed")]),
    ]);
    let (v, code) = gate(&mut gh, json!({"autoreview_minutes": 2}));
    assert_eq!(
        (v["end"].as_str(), code),
        (Some("check_timeout"), 11),
        "never passed while pending"
    );
}

// spec: specs/ap/gate.md#R6
/// More entries than one page holds: every page of the runs and of the jobs is read, and a list of which a page
/// cannot be read is no reading.
#[test]
fn every_page_of_runs_and_jobs_is_read() {
    // The job `rust` is on the last page of the jobs of its run.
    let mut checks: Vec<Value> = (0..120)
        .map(|i| check(&format!("c{i}"), "COMPLETED", Some("SUCCESS"), true))
        .collect();
    checks.push(check("rust", "COMPLETED", Some("FAILURE"), true));
    // The newest run is on the last page of the runs, behind older ones that passed.
    let mut runs: Vec<Value> = (0..120)
        .map(|_| started("rust", "SUCCESS", "2026-12-10T14:09:38Z"))
        .collect();
    runs.push(started("rust", "FAILURE", "2026-12-10T14:14:26Z"));
    for nodes in [checks, runs] {
        let one = view("OPEN", false, H, nodes, vec![]);
        let mut gh = Gh::new(vec![one.clone()]);
        let (v, code) = gate(&mut gh, json!({}));
        assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
        let mut gh = Gh::new(vec![one]);
        gh.lost_page = Some(2);
        let (v, code) = gate(&mut gh, json!({"check_minutes": 1}));
        assert_eq!(
            (v["end"].as_str(), code, v["unreadable"].as_str()),
            (Some("github_unreadable"), 12, Some("no_answer"))
        );
        assert_eq!(v["detail"], "HTTP 502");
        assert_eq!(gh.clock, Duration::from_secs(60), "read again to the bound");
    }
}

// spec: specs/ap/gate.md#R5
/// The required check is the job `rust` of the repository's own workflow file: the corpus has
/// another file, and a job `rust` of any other file passes nothing.
#[test]
fn the_required_check_is_a_job_of_one_workflow_file() {
    let (rust, other) = (".github/workflows/rust.yml", ".github/workflows/check.yml");
    for (repo, file, end) in [
        (("o", "r"), rust, "passed"),
        (("o", "r"), other, "check_timeout"),
        (("park-kyungchan", "lifecycle-corpus"), other, "passed"),
        (
            ("park-kyungchan", "lifecycle-corpus"),
            rust,
            "check_timeout",
        ),
    ] {
        let mut gh = Gh::new(vec![green(vec![])]);
        (gh.repo, gh.workflow) = (repo, file);
        let request = json!({"repository": format!("{}/{}", repo.0, repo.1), "pull_request": 7,
            "check_minutes": 1});
        let (v, _) = execute(&mut gh, &request).unwrap();
        assert_eq!(v["end"], end, "{repo:?} {file}: {v}");
    }
}

// spec: specs/ap/gate.md#R6
/// A newer run that has not ended wins over an older one that passed, also before it lists its job
/// `rust` (a job that needs others is listed late); a run that ended without the job passes nothing.
#[test]
fn a_newer_run_without_its_job_is_waited_for() {
    for status in ["IN_PROGRESS", "COMPLETED"] {
        // The newer run lists only `scope`.
        let mut gh = Gh::new(vec![green(vec![])]);
        gh.newer_without_job = Some(status);
        let (v, _) = gate(&mut gh, json!({"autoreview": false, "check_minutes": 1}));
        assert_eq!(v["end"], "check_timeout", "{status}: {v}");
        assert_eq!(v["checks"][0]["state"], "PENDING", "{status}: {v}");
    }
}

// spec: specs/ap/gate.md#R9
/// A run of a fork or of another branch that holds the same commit decides nothing: a newer green one
/// passes no red head, and a newer red one, or one that lists no job, holds no green head up.
#[test]
fn a_run_of_a_fork_or_of_another_branch_does_not_count() {
    let one = |conclusion: &str| {
        let checks = vec![check("rust", "COMPLETED", Some(conclusion), true)];
        view("OPEN", false, H, checks, vec![])
    };
    let none = view("OPEN", false, H, vec![], vec![]);
    let ours = json!({"full_name": "o/r"});
    let fork = json!({"full_name": "stranger/r"});
    for (branch, repository) in [(BRANCH, fork), (BRANCH, Value::Null), ("x", ours)] {
        for (view, theirs, end) in [
            (one("FAILURE"), "success", "check_failed"),
            (one("SUCCESS"), "failure", "passed"),
            (none.clone(), "success", "check_timeout"),
        ] {
            let mut gh = Gh::new(vec![view]);
            let made = "2026-12-11T00:00:00Z";
            let (run, jobs) = run_of(9100, made, theirs, branch, repository.clone());
            gh.more_runs = vec![(run.clone(), jobs)];
            let (v, _) = gate(&mut gh, json!({"autoreview": false, "check_minutes": 1}));
            assert_eq!(v["end"], end, "{branch} {repository} {theirs}: {v}");
            // The same run while it waits for an approval, with no job at all.
            if end == "passed" {
                let mut run = run;
                (run["status"], run["conclusion"]) = (json!("action_required"), Value::Null);
                gh.more_runs = vec![(run, vec![])];
                let (v, _) = gate(&mut gh, json!({"autoreview": false, "check_minutes": 1}));
                assert_eq!(v["end"], end, "waiting: {v}");
            }
        }
    }
}

// spec: specs/ap/gate.md#R10
/// Another pull request of the same branch may have made the deciding run: the head does not pass,
/// whatever the run concluded and also before it ends, and the answer says why and what to do.
#[test]
fn a_run_that_another_pull_request_may_have_made_does_not_pass() {
    let (red, green) = ("2026-12-10T10:00:00Z", "2026-12-10T12:00:00Z");
    let before = "2026-12-10T11:59:57Z";
    let ambiguous = [
        ("open", pull(9, before, None, H)),
        (
            "closed after the run",
            pull(9, before, Some("2026-12-10T13:00:00Z"), OLD),
        ),
        ("closed with the run", pull(9, before, Some(green), OLD)),
        // Opened and closed at once: GitHub made its run three seconds later.
        (
            "closed before its run was made",
            pull(9, before, Some("2026-12-10T11:59:58Z"), H),
        ),
    ];
    for (label, other) in ambiguous {
        for newest in ["SUCCESS", "FAILURE", "pending"] {
            let last = match newest {
                "pending" => {
                    let mut c = check("rust", "IN_PROGRESS", None, true);
                    c["checkSuite"]["workflowRun"]["createdAt"] = json!(green);
                    c
                }
                _ => started("rust", newest, green),
            };
            for first in ["FAILURE", "SUCCESS"] {
                let checks = vec![started("rust", first, red), last.clone()];
                let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
                gh.pulls.push(other.clone());
                let (v, code) = gate(&mut gh, json!({}));
                let end = (v["end"].as_str(), code);
                assert_eq!(end, (Some("check_failed"), 11), "{label} {newest}: {v}");
                let entry = &v["failed_check"];
                assert_eq!(entry["state"], "AMBIGUOUS", "{label} {newest}: {v}");
                assert_eq!(entry["cause"], "other_pull_request");
                assert_eq!(entry["pull_requests"], json!([9]));
                let hint = entry["hint"].as_str().unwrap();
                assert!(
                    hint.contains("close") && hint.contains("push a new commit"),
                    "{hint}"
                );
                assert!(
                    gh.clock.is_zero(),
                    "{label} {newest}: it cannot pass by waiting"
                );
            }
        }
    }
    // One made after the run, and an old one of a branch name that is used again, made no such run.
    let clear = [
        pull(9, "2026-12-10T12:00:01Z", None, H),
        pull(3, "2026-12-01T00:00:00Z", Some("2026-12-02T00:00:00Z"), OLD),
    ];
    for other in clear {
        let checks = vec![started("rust", "SUCCESS", green)];
        let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
        gh.pulls.insert(0, other.clone());
        let (v, _) = gate(&mut gh, json!({"autoreview": false}));
        assert_eq!(v["end"], "passed", "{other}: {v}");
    }
}

// spec: specs/ap/gate.md#R10
/// The list of the branch's pull requests is read whole, by the encoded name of the branch; a list
/// that is not whole, does not hold the pull request itself or holds a broken entry passes nothing.
#[test]
fn the_pull_requests_of_the_branch_are_read_whole_or_not_at_all() {
    let old = |n: u64| pull(n, "2026-12-01T00:00:00Z", Some("2026-12-02T00:00:00Z"), OLD);
    let many = || {
        (100..220)
            .map(old)
            .chain([pull(7, "2026-12-01T00:00:00Z", None, H)])
    };
    let without = |member: &str| {
        let mut entry = pull(9, "2026-12-01T00:00:00Z", None, H);
        entry.as_object_mut().unwrap().remove(member);
        vec![pull(7, "2026-12-01T00:00:00Z", None, H), entry]
    };
    let mut on_last_page: Vec<Value> = many().collect();
    on_last_page.push(pull(9, "2026-12-01T00:00:00Z", None, H));
    for (label, pulls, lost, end) in [
        ("many pages", many().collect(), None, "passed"),
        (
            "the other on the last page",
            on_last_page,
            None,
            "check_failed",
        ),
        (
            "page two lost",
            many().collect(),
            Some(2),
            "github_unreadable",
        ),
        ("not itself", vec![old(3)], None, "github_unreadable"),
        ("empty", vec![], None, "github_unreadable"),
        ("no number", without("number"), None, "github_unreadable"),
        ("no time", without("created_at"), None, "github_unreadable"),
        (
            "no closing time",
            without("closed_at"),
            None,
            "github_unreadable",
        ),
        ("no head", without("head"), None, "github_unreadable"),
        (
            "too many",
            (100..1200).map(old).collect(),
            None,
            "github_unreadable",
        ),
    ] {
        let mut gh = Gh::new(vec![green(vec![])]);
        (gh.pulls, gh.lost_page) = (pulls, lost);
        let (v, _) = gate(&mut gh, json!({"autoreview": false, "check_minutes": 1}));
        assert_eq!(v["end"], end, "{label}: {v}");
        assert!(gh.clock <= Duration::from_secs(60), "{label}: bounded");
    }
    let mut gh = Gh::new(vec![green(vec![])]);
    // `gh api` puts the name of the repository in the place of a bare `:repo`.
    gh.branch = "repo/b&state=open#é+%";
    gh.pulls[0]["head"]["ref"] = json!(gh.branch);
    let (v, _) = gate(&mut gh, json!({"autoreview": false}));
    assert_eq!(v["end"], "passed", "{v}");
    let asked = gh.calls.iter().find(|c| c[1].contains("/pulls?")).unwrap();
    assert_eq!(
        asked[1],
        "repos/o/r/pulls?state=all&head=o%3Arepo/b%26state%3Dopen%23%C3%A9%2B%25&per_page=30&page=1"
    );
}

// spec: specs/ap/gate.md#R11
/// The runs and the jobs are two calls: a job of another attempt than the run's is not the job of
/// that run, so the green job of the former attempt passes nothing while the rerun begins.
#[test]
fn a_job_of_another_attempt_does_not_count() {
    for (attempts, end) in [
        ((json!(2), json!(2)), "passed"),
        ((json!(2), json!(1)), "check_timeout"),
        ((json!(1), json!(2)), "check_timeout"),
        ((json!(2), Value::Null), "github_unreadable"),
        ((Value::Null, Value::Null), "github_unreadable"),
    ] {
        let mut gh = Gh::new(vec![green(vec![])]);
        gh.attempts = attempts.clone();
        let (v, _) = gate(&mut gh, json!({"autoreview": false, "check_minutes": 1}));
        assert_eq!(v["end"], end, "{attempts:?}: {v}");
        if end == "check_timeout" {
            assert_eq!(v["checks"][0]["state"], "PENDING", "{v}");
        }
    }
}

// spec: specs/ap/gate.md#R7
/// GitHub refuses the credential the read: the gate ends at once with what GitHub said, tries no
/// other credential, and never passes. Another failure is read again and says at the bound what
/// `gh` said, without a token and without a word of the rest of the answer.
#[test]
fn a_reading_that_github_refuses_ends_at_once_with_its_text() {
    let text = "Resource not accessible by personal access token";
    let rest = r#"{"message":"Resource not accessible by personal access token","status":"403"}"#;
    let mut gh = Gh::new(vec![green(vec![])]);
    gh.actions_say = Some((rest, "gh: Resource not accessible (HTTP 403)"));
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!(
        (v["end"].as_str(), code, v["unreadable"].as_str()),
        (Some("github_unreadable"), 12, Some("forbidden")),
        "{v}"
    );
    assert_eq!(v["detail"], text);
    assert!(gh.clock.is_zero(), "no retry");
    // The same when the answer lists errors that hold no message of their own.
    let listed =
        r#"{"message":"Resource not accessible by personal access token","errors":[{"code":"x"}]}"#;
    let mut gh = Gh::new(vec![green(vec![])]);
    gh.actions_say = Some((listed, "gh: failed"));
    let (v, _) = gate(&mut gh, json!({"check_minutes": 1}));
    assert_eq!(
        (v["unreadable"].as_str(), v["detail"].as_str()),
        (Some("forbidden"), Some(text))
    );
    for (_, _, _, env) in &gh.env_calls {
        assert!(!env.iter().any(|(k, _)| k == "GH_CONFIG_DIR"), "{env:?}");
    }
    // The same of a GraphQL answer, whose data is kept out of the detail.
    let graphql = r#"{"data":{"repository":{"pullRequest":{"comments":{"nodes":[{"body":"private words"}]}}}},"errors":[{"type":"FORBIDDEN","message":"Resource not accessible by personal access token"}]}"#;
    let said = |stdout: &str| json!({"__reply": {"stdout": stdout, "stderr": "gh: failed"}});
    let (v, _) = gate(&mut Gh::new(vec![said(graphql)]), json!({}));
    assert_eq!(
        (v["unreadable"].as_str(), v["detail"].as_str()),
        (Some("forbidden"), Some(text))
    );
    // A comment that quotes the text is no refusal, and is not shown.
    let quoted = graphql.replace("private words", text).replace(
        r#"{"type":"FORBIDDEN","message":"Resource not accessible by personal access token"}"#,
        r#"{"type":"INTERNAL","message":"went wrong with Bearer abc.def"}"#,
    );
    let (v, _) = gate(
        &mut Gh::new(vec![said(&quoted)]),
        json!({"check_minutes": 1}),
    );
    assert_eq!(v["unreadable"], "no_answer", "{v}");
    assert_eq!(v["detail"], "went wrong with Bearer <redacted>");
}

// spec: specs/ap/gate.md#R8
/// The status `lead-review` that cannot be read has no state, and decides nothing.
#[test]
fn a_lead_review_that_cannot_be_read_has_no_state() {
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    gh.status_fails = true;
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(
        v["checks"][1],
        json!({"name": "lead-review", "state": null, "run": null, "judged": false})
    );
}

/// The automatic reviewer's thread: the owner and the name are raw strings (`-f`), so a
/// repository named `123/true` is read as such.
#[test]
fn owner_and_name_are_passed_as_strings() {
    let mut gh = Gh::new(vec![green(vec![bot(H, "completed")])]);
    gh.repo = ("123", "true");
    let (v, _) = execute(&mut gh, &json!({"repository":"123/true","pull_request":7})).unwrap();
    assert_eq!(v["end"], "passed");
    let mut graphql = gh.calls.iter().filter(|c| c[1] == "graphql").peekable();
    assert!(graphql.peek().is_some());
    assert!(graphql.all(|c| c[2..6] == ["-f", "owner=123", "-f", "name=true"]));
}

/// A failure that is permanent at the first reading ends `github_unreadable` at once and names its
/// cause; one that can pass is read again.
#[test]
fn a_permanent_failure_ends_at_once_with_its_cause() {
    let reply =
        |stdout: &str, stderr: &str| json!({"__reply": {"stdout": stdout, "stderr": stderr}});
    let not_found = r#"{"data":{"repository":{"pullRequest":null}},"errors":[{"type":"NOT_FOUND","path":["repository","pullRequest"]}]}"#;
    let no_login = "To get started with GitHub CLI, please run:  gh auth login\n";
    for (v, cause) in [
        (reply(not_found, "gh: Could not resolve"), "not_found"),
        (reply("", no_login), "no_login"),
    ] {
        let mut gh = Gh::new(vec![v]);
        let (a, code) = gate(&mut gh, json!({}));
        assert_eq!(
            (a["end"].as_str(), code, a["unreadable"].as_str()),
            (Some("github_unreadable"), 12, Some(cause))
        );
        assert!(
            gh.clock.is_zero() && gh.calls.len() == 1,
            "no retry, no threads call"
        );
    }
    let mut gh = Gh::new(vec![Value::Null]);
    gh.missing = true;
    let (a, _) = gate(&mut gh, json!({}));
    assert_eq!(
        (a["unreadable"].as_str(), gh.clock),
        (Some("gh_not_started"), Duration::ZERO)
    );
    // `gh` that started and failed for another reason is read again.
    let mut gh = Gh::new(vec![
        Value::Null,
        reply("", "HTTP 502"),
        green(vec![bot(H, "completed")]),
    ]);
    let (a, _) = gate(&mut gh, json!({}));
    assert_eq!(
        (a["end"].as_str(), gh.clock),
        (Some("passed"), Duration::from_secs(60))
    );
}

/// After `--undo`, ready is tried three times; when it still fails the answer says the gate left
/// the pull request a draft. Two failures and a success is a toggle.
#[test]
fn a_toggle_whose_ready_fails_says_it_left_a_draft() {
    let mut gh = Gh::new(vec![green(vec![bot(OLD, "completed")])]);
    gh.ready_fails = 3;
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!(
        (v["end"].as_str(), code, &v["left_draft"]),
        (Some("ready_failed"), 12, &json!(true))
    );
    assert_eq!(gh.readies(), ["--undo", "o/r", "o/r", "o/r"]);
    let mut gh = Gh::new(vec![
        green(vec![bot(OLD, "completed")]),
        green(vec![bot(H, "completed")]),
    ]);
    gh.ready_fails = 2;
    let (v, _) = gate(&mut gh, json!({}));
    assert_eq!(
        (
            v["end"].as_str(),
            &v["autoreview"]["toggled"],
            v.get("left_draft")
        ),
        (Some("passed"), &json!(true), None)
    );
}

/// The reviewer's probe: a reviewer's comment that names the marker again after its real one still
/// counts by the last occurrence that parses.
#[test]
fn the_last_marker_that_parses_counts() {
    let mut c = bot(H, "completed");
    let body = format!(
        "{}\nThe line `codex-review-state:v1` above is machine-read.\n",
        c["body"].as_str().unwrap()
    );
    c["body"] = json!(body);
    let mut gh = Gh::new(vec![green(vec![c])]);
    let (v, _) = gate(&mut gh, json!({}));
    assert_eq!(
        (v["autoreview"]["state"].as_str(), gh.readies().len()),
        (Some("completed"), 0),
        "{v}"
    );
}

/// A commit status entry (`StatusContext`), as the rollup lists `lead-review`.
fn status(context: &str, state: &str) -> Value {
    json!({"__typename":"StatusContext","context":context,"state":state,"isRequired":true,
           "targetUrl":null})
}

/// The required status `lead-review` is the output of the accept, not a check before the review:
/// failed (a revoked acceptance) or pending, it does not stop the phase of the checks.
#[test]
fn lead_review_failed_or_pending_does_not_block_the_checks() {
    for state in ["FAILURE", "PENDING"] {
        let checks = vec![
            check("rust", "COMPLETED", Some("SUCCESS"), true),
            status("lead-review", state),
        ];
        let mut gh = Gh::new(vec![view(
            "OPEN",
            false,
            H,
            checks,
            vec![bot(H, "completed")],
        )]);
        let (v, code) = gate(&mut gh, json!({}));
        assert_eq!(
            (v["end"].as_str(), code),
            (Some("passed"), 0),
            "{state}: {v}"
        );
        assert_eq!(
            v["checks"],
            json!([{"name":"rust","state":"SUCCESS","run":"https://github.com/o/r/actions/runs/rust"},
                   {"name":"lead-review","state":state,"run":null,"judged":false}])
        );
    }
}

// spec: specs/ap/gate.md#R5
/// Only the job `rust` is judged: another job that failed, whatever its name, decides nothing by itself.
#[test]
fn only_the_job_rust_is_judged() {
    let checks = vec![
        check("rust", "COMPLETED", Some("SUCCESS"), true),
        check("lead-review", "COMPLETED", Some("FAILURE"), true),
    ];
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        checks,
        vec![bot(H, "completed")],
    )]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(v["checks"].as_array().unwrap().len(), 1, "{v}");
}

/// Leaving out `lead-review` changes nothing for the other checks: a failed `rust` still ends
/// `check_failed`, and `lead-review` alone is no required check (`check_timeout`).
#[test]
fn lead_review_does_not_stand_for_a_required_check() {
    let checks = vec![
        check("rust", "COMPLETED", Some("FAILURE"), true),
        status("lead-review", "SUCCESS"),
    ];
    let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    assert_eq!(v["failed_check"]["name"], "rust");

    let checks = vec![status("lead-review", "SUCCESS")];
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        checks,
        vec![bot(H, "completed")],
    )]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 1}));
    assert_eq!(
        (v["end"].as_str(), code),
        (Some("check_timeout"), 11),
        "{v}"
    );
}

/// The default since 2026-11-17: a request that names no reviewer waits for none. The passed check
/// ends the gate at once, with no toggle and no read of a marker, even where a reviewer comments.
#[test]
fn no_reviewer_named_waits_for_none() {
    let r = json!({"repository":"o/r","pull_request":7,"head":H});
    let mut gh = Gh::new(vec![green(vec![bot(
        "0000000000000000000000000000000000000000",
        "running",
    )])]);
    let (v, code) = execute(&mut gh, &r).unwrap();
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(
        v["autoreview"],
        json!({"login":null,"state":"off","commit":null,"has_unresolved_findings":null,
        "toggled":false,"threads_on_head":null})
    );
    assert!(gh.readies().is_empty() && gh.clock.is_zero());
}

/// Replay of a 0-step GitHub Actions failure (runner outage / billing cap): REST jobs endpoint
/// returns `steps: []` for the required check, so the gate classifies `check_not_started` (exit 11)
/// with `run_id` rather than `check_failed`. A job with steps or an unreadable REST reply stays `check_failed`.
#[test]
fn failed_workflow_job_with_zero_steps_ends_check_not_started() {
    let run_check = |run_id: &str| {
        json!({"__typename":"CheckRun","name":"rust","status":"COMPLETED","conclusion":"FAILURE",
               "isRequired":true,"checkSuite":{"workflowRun":{"event":"pull_request","url":format!("https://github.com/o/r/actions/runs/{run_id}")}}})
    };
    // 0-step job -> check_not_started with run_id.
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        vec![run_check("9001")],
        vec![],
    )]);
    gh.jobs.insert(
        "repos/o/r/actions/runs/9001/jobs?per_page=100".into(),
        json!({"jobs": [{"name": "rust", "conclusion": "failure", "steps": []}]}),
    );
    let (v, code) = execute(
        &mut gh,
        &json!({"repository":"o/r","pull_request":7,"head":H}),
    )
    .unwrap();
    assert_eq!(
        (v["end"].as_str(), code),
        (Some("check_not_started"), 11),
        "{v}"
    );
    assert_eq!(v["run_id"], "9001");
    assert_eq!(v["failed_check"]["name"], "rust");
    assert!(
        gh.calls
            .iter()
            .any(|c| c == &["api", "repos/o/r/actions/runs/9001/jobs?per_page=100"])
    );

    // Non-empty steps -> real test/build failure stays check_failed with no run_id.
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        vec![run_check("9002")],
        vec![],
    )]);
    gh.jobs.insert(
        "repos/o/r/actions/runs/9002/jobs?per_page=100".into(),
        json!({"jobs": [{"name": "rust", "conclusion": "failure", "steps": [{"name": "Run ./check"}]}]}),
    );
    let (v, code) = execute(
        &mut gh,
        &json!({"repository":"o/r","pull_request":7,"head":H}),
    )
    .unwrap();
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    assert!(v.get("run_id").is_none(), "{v}");

    // Unreadable REST response -> falls back safely to check_failed.
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        vec![run_check("9003")],
        vec![],
    )]);
    let (v, code) = execute(
        &mut gh,
        &json!({"repository":"o/r","pull_request":7,"head":H}),
    )
    .unwrap();
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    assert!(v.get("run_id").is_none(), "{v}");
}

fn started(name: &str, conclusion: &str, at: &str) -> Value {
    let mut c = check(name, "COMPLETED", Some(conclusion), true);
    c["startedAt"] = json!(at);
    c
}

// spec: specs/ap/merge.md#R7
/// The rollup of PR 588 (2026-12-10): the draft run's `rust` SKIPPED (14:09:38Z) beside the ready
/// run's `rust` SUCCESS (14:14:26Z) on one head. Only the newest run decides: the gate passes.
#[test]
fn gate_judges_the_newest_run_of_a_check() {
    let checks = vec![
        started("rust", "SKIPPED", "2026-12-10T14:09:38Z"),
        started("rust", "SUCCESS", "2026-12-10T14:14:26Z"),
    ];
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        checks,
        vec![bot(H, "completed")],
    )]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(
        v["checks"],
        json!([{"name":"rust","state":"SUCCESS","run":"https://github.com/o/r/actions/runs/rust"}])
    );
    // The newer run failing still fails, whatever an older run said.
    let checks = vec![
        started("rust", "SUCCESS", "2026-12-10T14:09:38Z"),
        started("rust", "FAILURE", "2026-12-10T14:14:26Z"),
    ];
    let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    // A ready pull request whose only entry is SKIPPED is no evidence: it waits to the bound.
    let checks = vec![started("rust", "SKIPPED", "2026-12-10T14:09:38Z")];
    let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 1}));
    assert_eq!(
        (v["end"].as_str(), code),
        (Some("check_timeout"), 11),
        "{v}"
    );
}

// spec: specs/ap/merge.md#R7
/// A SKIPPED check run is no evidence either way: a newer one does not hide an older SUCCESS nor an
/// older FAILURE, and a name with only SKIPPED runs waits to the bound, in a draft and in a ready pull request.
#[test]
fn skipped_run_is_no_evidence() {
    // The newest run is SKIPPED, an older one SUCCESS: passed.
    let checks = vec![
        started("rust", "SUCCESS", "2026-12-10T14:09:38Z"),
        started("rust", "SKIPPED", "2026-12-10T14:14:26Z"),
    ];
    let mut gh = Gh::new(vec![view(
        "OPEN",
        false,
        H,
        checks,
        vec![bot(H, "completed")],
    )]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(
        v["checks"],
        json!([{"name":"rust","state":"SUCCESS","run":"https://github.com/o/r/actions/runs/rust"}])
    );
    // The same in a draft, where the gate marks the pull request ready.
    let checks = vec![
        started("rust", "SKIPPED", "2026-12-10T14:14:26Z"),
        started("rust", "SUCCESS", "2026-12-10T14:09:38Z"),
    ];
    let mut gh = Gh::new(vec![view(
        "OPEN",
        true,
        H,
        checks.clone(),
        vec![bot(H, "completed")],
    )]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    // A newer SKIPPED run does not hide an older FAILURE.
    let checks = vec![
        started("rust", "FAILURE", "2026-12-10T14:09:38Z"),
        started("rust", "SKIPPED", "2026-12-10T14:14:26Z"),
    ];
    let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    // Only SKIPPED runs: waiting to the bound, never passed and never check_failed.
    for draft in [true, false] {
        let checks = vec![
            started("rust", "SKIPPED", "2026-12-10T14:09:38Z"),
            started("rust", "SKIPPED", "2026-12-10T14:14:26Z"),
        ];
        let mut gh = Gh::new(vec![
            view("OPEN", draft, H, checks.clone(), vec![]),
            view("OPEN", false, H, checks, vec![]),
        ]);
        let (v, code) = gate(&mut gh, json!({"check_minutes": 1}));
        assert_eq!(
            (v["end"].as_str(), code),
            (Some("check_timeout"), 11),
            "draft {draft}: {v}"
        );
    }
}

// spec: specs/ap/merge.md#R7
/// After the gate's own ready mark, a check whose only entry is the draft run's SKIPPED one is
/// waited for, and the run the mark starts decides.
#[test]
fn gate_waits_for_the_check_after_its_ready_mark() {
    let skipped = started("rust", "SKIPPED", "2026-12-10T14:09:38Z");
    let mut gh = Gh::new(vec![
        view("OPEN", true, H, vec![skipped.clone()], vec![]),
        view("OPEN", false, H, vec![skipped.clone()], vec![]),
        view(
            "OPEN",
            false,
            H,
            vec![skipped, started("rust", "SUCCESS", "2026-12-10T14:14:26Z")],
            vec![bot(H, "completed")],
        ),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert_eq!(v["marked_ready"], true);
}

// spec: specs/ap/merge.md#R7
/// Nothing hides the failure of the newest run: not a commit status of the same name, not a run made at the
/// same time before it (the lower id), and not an older run.
#[test]
fn gate_never_hides_a_failed_run_behind_another_entry() {
    let status = json!({"__typename":"StatusContext","context":"rust","state":"SUCCESS",
        "isRequired":true,"targetUrl":"https://example.invalid/status"});
    let cases = vec![
        vec![status, started("rust", "FAILURE", "2026-12-10T14:14:26Z")],
        vec![
            started("rust", "SUCCESS", "2026-12-10T14:14:26Z"),
            started("rust", "FAILURE", "2026-12-10T14:14:26Z"),
        ],
        vec![
            check("rust", "COMPLETED", Some("SUCCESS"), true),
            started("rust", "FAILURE", "2026-12-10T14:09:38Z"),
        ],
    ];
    for checks in cases {
        let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
        let (v, code) = gate(&mut gh, json!({}));
        assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    }
    // A queued run beside a SKIPPED one is waited for.
    let mut gh = Gh::new(vec![
        view(
            "OPEN",
            false,
            H,
            vec![
                started("rust", "SKIPPED", "2026-12-10T14:09:38Z"),
                check("rust", "QUEUED", None, true),
            ],
            vec![],
        ),
        green(vec![bot(H, "completed")]),
    ]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
}

// spec: specs/ap/merge.md#R7
/// A run started by hand has no base and leaves gates out: passed or failed, and however new, it is
/// not judged, and only the runs of the event `pull_request` decide.
#[test]
fn gate_judges_only_the_runs_of_the_event_pull_request() {
    let manual = |conclusion: &str| {
        let mut c = started("rust", conclusion, "2026-12-10T14:14:26Z");
        c["checkSuite"]["workflowRun"]["event"] = json!("workflow_dispatch");
        c
    };
    let own = |conclusion: &str| started("rust", conclusion, "2026-12-10T14:09:38Z");
    for (checks, end) in [
        (vec![manual("SUCCESS")], "check_timeout"),
        (vec![own("SKIPPED"), manual("SUCCESS")], "check_timeout"),
        (vec![own("FAILURE"), manual("SUCCESS")], "check_failed"),
        (vec![own("SUCCESS"), manual("FAILURE")], "passed"),
    ] {
        let comments = vec![bot(H, "completed")];
        let mut gh = Gh::new(vec![view("OPEN", false, H, checks.clone(), comments)]);
        let (v, _) = gate(&mut gh, json!({"check_minutes": 1}));
        assert_eq!(v["end"], end, "{checks:?}: {v}");
    }
}

// spec: specs/ap/merge.md#R7
/// After the ready mark, a SKIPPED entry that no new run follows ends at the bound: check_timeout.
#[test]
fn gate_ends_at_the_bound_when_no_run_follows_its_ready_mark() {
    let skipped = started("rust", "SKIPPED", "2026-12-10T14:09:38Z");
    let mut gh = Gh::new(vec![
        view("OPEN", true, H, vec![skipped.clone()], vec![]),
        view("OPEN", false, H, vec![skipped], vec![]),
    ]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 1}));
    assert_eq!(
        (v["end"].as_str(), code),
        (Some("check_timeout"), 11),
        "{v}"
    );
    assert_eq!(v["marked_ready"], true);
}

// spec: specs/ap/gate.md#R7
#[test]
fn gate_uses_stage_token_env_when_mapped_and_fails_closed_otherwise() {
    let token = format!("github_pat_{}", "g".repeat(30));
    let policy_path = "/etc/agent-platform/policy.json";
    let token_path = "/secrets/o-r.token";
    let policy = json!({
        "units": {
            "github": {
                "stage_tokens": {
                    "o/r": token_path
                }
            }
        }
    });

    // Mapped valid stage token injects GH_TOKEN via call_env on GraphQL and pr ready, with zero token in argv.
    let mut gh = Gh::new(vec![
        view(
            "OPEN",
            true,
            H,
            vec![check("rust", "COMPLETED", Some("SUCCESS"), true)],
            vec![],
        ),
        green(vec![bot(H, "completed")]),
    ]);
    gh.policy_path = Some(policy_path.into());
    gh.files
        .insert(policy_path.into(), serde_json::to_vec(&policy).unwrap());
    gh.files
        .insert(token_path.into(), format!("{token}\r\n").into_bytes());
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("passed"), 0), "{v}");
    assert!(!gh.env_calls.is_empty());
    for (prog, argv, _, env) in &gh.env_calls {
        assert_eq!(prog, "gh");
        assert_eq!(env, &vec![("GH_TOKEN".to_owned(), token.clone())]);
        assert!(!argv.iter().any(|w| w.contains(&token)));
    }
    assert_eq!(v["credential"], "token", "{v}");
    let (v, _) = gate(
        &mut Gh::new(vec![green(vec![bot(H, "completed")])]),
        json!({}),
    );
    assert_eq!(v["credential"], "host", "{v}");

    // Missing token file fails closed with stage_token_unreadable (reason: read) and zero gh calls.
    let mut gh_missing = Gh::new(vec![green(vec![])]);
    gh_missing.policy_path = Some(policy_path.into());
    gh_missing
        .files
        .insert(policy_path.into(), serde_json::to_vec(&policy).unwrap());
    let err = execute(
        &mut gh_missing,
        &json!({"repository": "o/r", "pull_request": 7}),
    )
    .unwrap_err();
    assert_eq!(err.code, "stage_token_unreadable");
    assert_eq!(err.detail, json!({"reason": "read"}));
    assert!(gh_missing.calls.is_empty());

    // Malformed token (ghp_ login) fails closed with stage_token_unreadable (reason: form) and zero gh calls.
    let bad = format!("ghp_{}", "x".repeat(36));
    let mut gh_bad = Gh::new(vec![green(vec![])]);
    gh_bad.policy_path = Some(policy_path.into());
    gh_bad
        .files
        .insert(policy_path.into(), serde_json::to_vec(&policy).unwrap());
    gh_bad
        .files
        .insert(token_path.into(), format!("{bad}\n").into_bytes());
    let err = execute(
        &mut gh_bad,
        &json!({"repository": "o/r", "pull_request": 7}),
    )
    .unwrap_err();
    assert_eq!(err.code, "stage_token_unreadable");
    assert_eq!(err.detail, json!({"reason": "form"}));
    assert!(gh_bad.calls.is_empty());
}
