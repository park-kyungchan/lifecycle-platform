//! `ap gate` against a fake GitHub: every `gh api graphql` reading is scripted, `gh pr ready` is
//! recorded, and the clock is virtual (a pause moves it). Each test names the case of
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

struct Gh {
    /// The readings in order; the last one repeats.
    views: Vec<Value>,
    threads: Vec<Value>,
    calls: Vec<Vec<String>>,
    base: Instant,
    clock: Duration,
    /// The next this many `gh pr ready` calls without `--undo` fail.
    ready_fails: usize,
    /// The readings of further pages of check entries, by cursor.
    pages: std::collections::BTreeMap<String, Value>,
    /// REST answers for `repos/{repo}/actions/runs/{id}/jobs?per_page=100`, keyed by endpoint path.
    jobs: std::collections::BTreeMap<String, Value>,
    /// `gh` cannot be started (also `gh --version`).
    missing: bool,
    /// The reading of the review threads fails.
    threads_fail: bool,
    /// The repository the arguments must name.
    repo: (&'static str, &'static str),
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
            pages: Default::default(),
            jobs: Default::default(),
            missing: false,
            threads_fail: false,
            repo: ("o", "r"),
        }
    }
    fn readies(&self) -> Vec<String> {
        let ready = self.calls.iter().filter(|c| c[0] == "pr");
        ready.map(|c| c[c.len() - 1].clone()).collect()
    }
}
impl System for Gh {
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
        if let Some(cursor) = args.iter().find_map(|a| a.strip_prefix("after=")) {
            return match self.pages.get(cursor) {
                Some(v) if !v.is_null() => Ok(ok(v.clone())),
                _ => failed(),
            };
        }
        let v = if self.views.len() > 1 {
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
           "checkSuite":{"workflowRun":{"url":format!("https://github.com/o/r/actions/runs/{name}")}}})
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

/// More than 100 entries: every page is read (a failure on page two ends `check_failed`), and a
/// page that cannot be read is no reading of passed checks.
#[test]
fn every_page_of_check_entries_is_read() {
    let first = |next: &str| {
        let mut v = green(vec![bot(H, "completed")]);
        let passed: Vec<Value> = (0..100)
            .map(|i| check(&format!("c{i}"), "COMPLETED", Some("SUCCESS"), true))
            .collect();
        v["data"]["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]
            ["contexts"] = json!({"pageInfo":{"hasNextPage":true,"endCursor":next},"nodes":passed});
        v
    };
    let mut gh = Gh::new(vec![first("p2")]);
    gh.pages.insert(
        "p2".into(),
        view(
            "OPEN",
            false,
            H,
            vec![check("late", "COMPLETED", Some("FAILURE"), true)],
            vec![],
        ),
    );
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    assert_eq!(v["failed_check"]["name"], "late");
    let mut gh = Gh::new(vec![first("gone")]);
    let (v, code) = gate(&mut gh, json!({"check_minutes": 1}));
    assert_eq!(
        (v["end"].as_str(), code, v["unreadable"].as_str()),
        (Some("github_unreadable"), 12, Some("no_answer"))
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
    assert!(
        gh.calls
            .iter()
            .all(|c| c[2..6] == ["-f", "owner=123", "-f", "name=true"])
    );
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

/// Only the STATUS `lead-review` is left out of the judgment: a required check run of that name
/// is judged like any other.
#[test]
fn a_check_run_named_lead_review_is_judged() {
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
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
    assert_eq!(v["failed_check"]["name"], "lead-review");
    assert!(v["failed_check"].get("judged").is_none());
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
               "isRequired":true,"checkSuite":{"workflowRun":{"url":format!("https://github.com/o/r/actions/runs/{run_id}")}}})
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

// ---- ap gate merge (specs/ap/gate.md) ----------------------------------------------------------

mod merge_loop {
    use super::*;
    use ap::gate::execute_merge;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct BareFixture {
        root: PathBuf,
        bare: PathBuf,
        work: PathBuf,
    }
    impl BareFixture {
        fn new(tag: &str) -> Self {
            let base = std::env::var_os("AP_S03_TEST_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = base.join(format!("gate-merge-{tag}-{}-{}", std::process::id(), seq));
            let _ = std::fs::remove_dir_all(&root);
            let bare = root.join("remote.git");
            let work = root.join("seed");
            std::fs::create_dir_all(&bare).unwrap();
            std::fs::create_dir_all(&work).unwrap();
            Self::run_git(&bare, &["init", "--quiet", "--bare", "-b", "main"]);
            Self::run_git(&work, &["init", "--quiet", "-b", "main"]);
            Self::run_git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
            std::fs::write(work.join("a.txt"), "base a\n").unwrap();
            std::fs::write(work.join("b.txt"), "base b\n").unwrap();
            Self::run_git(&work, &["add", "."]);
            Self::run_git(&work, &["commit", "--quiet", "-m", "initial"]);
            Self::run_git(&work, &["push", "--quiet", "origin", "main"]);
            Self { root, bare, work }
        }
        fn run_git(dir: &PathBuf, argv: &[&str]) -> String {
            let out = Command::new("git")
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
                "git {argv:?} in {dir:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
        }
        fn commit_on(&self, branch: &str, file: &str, content: &str, msg: &str) -> String {
            let exists = Command::new("git")
                .arg("-C")
                .arg(&self.work)
                .args(["rev-parse", "--verify", "--quiet", branch])
                .output()
                .unwrap()
                .status
                .success();
            if exists {
                Self::run_git(&self.work, &["checkout", "--quiet", branch]);
            } else {
                Self::run_git(&self.work, &["checkout", "--quiet", "-b", branch]);
            }
            std::fs::write(self.work.join(file), content).unwrap();
            Self::run_git(&self.work, &["add", file]);
            Self::run_git(&self.work, &["commit", "--quiet", "-m", msg]);
            Self::run_git(&self.work, &["push", "--quiet", "origin", branch]);
            Self::run_git(&self.work, &["rev-parse", "HEAD"])
        }
        fn remote_head(&self, branch: &str) -> String {
            Self::run_git(&self.bare, &["rev-parse", &format!("refs/heads/{branch}")])
        }
        fn remote_str(&self) -> String {
            self.bare.to_string_lossy().into_owned()
        }
        fn scratch_str(&self) -> String {
            self.root.to_string_lossy().into_owned()
        }
    }
    impl Drop for BareFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    enum MergeAction {
        Succeed,
        FailAndAdvanceMain {
            file: &'static str,
            content: &'static str,
            msg: &'static str,
        },
        FailWithoutMainMove,
    }

    struct MergeFake<'a> {
        fixture: &'a BareFixture,
        head_branch: &'static str,
        /// Per-round check conclusion (`SUCCESS` or `FAILURE`).
        check_conclusions: Vec<&'static str>,
        check_index: usize,
        /// `main` gets a commit while the checks of this read (0-based) are read.
        move_main_at_check: Option<usize>,
        merge_actions: std::collections::VecDeque<MergeAction>,
        reviews: Vec<Value>,
        next_review_seq: u64,
        posted_statuses: Vec<(String, String)>,
        lead_reviews: std::collections::BTreeMap<String, String>,
        cross_repo: bool,
        /// The status read fails (HTTP 502) this many times before it answers.
        status_read_failures: usize,
        /// After a push, `gh pr view` names the head before it this many more times.
        head_lag: usize,
        lag_left: Option<usize>,
        seen_head: String,
        merge_calls: Vec<Vec<String>>,
        base: Instant,
        clock: Duration,
    }
    impl<'a> MergeFake<'a> {
        fn new(
            fixture: &'a BareFixture,
            head_branch: &'static str,
            initial_head: &str,
            check_conclusions: Vec<&'static str>,
            merge_actions: Vec<MergeAction>,
        ) -> Self {
            let seed_review = Self::make_review_obj(
                "rev-seed",
                json!({
                    "status": "closed",
                    "kind": "packet",
                    "verdict": "accept",
                    "repository": "o/r",
                    "pull_request": 7,
                    "head": initial_head,
                    "model": "reviewer-model",
                    "effort": "high",
                    "prompt": "/root/workspace/work/ex/prompt.md",
                    "prompt_sha256": "1".repeat(64),
                    "report": "/root/workspace/work/ex/report.md",
                    "report_sha256": "2".repeat(64),
                    "closed_at": "2026-12-09T08:00:00Z",
                }),
            );
            Self {
                fixture,
                head_branch,
                check_conclusions,
                check_index: 0,
                move_main_at_check: None,
                merge_actions: merge_actions.into(),
                reviews: vec![seed_review],
                next_review_seq: 1,
                posted_statuses: vec![],
                lead_reviews: std::collections::BTreeMap::from([(
                    initial_head.to_owned(),
                    "success".to_owned(),
                )]),
                cross_repo: false,
                status_read_failures: 0,
                head_lag: 0,
                lag_left: None,
                seen_head: initial_head.to_owned(),
                merge_calls: vec![],
                base: Instant::now(),
                clock: Duration::ZERO,
            }
        }
        fn make_review_obj(key: &str, fields: Value) -> Value {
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
        fn ok_json(v: Value) -> Reply {
            let bytes = serde_json::to_vec(&v).unwrap();
            Reply {
                success: true,
                exit: Some(0),
                stdout: bytes.clone(),
                bytes,
            }
        }
        fn failed_reply() -> Reply {
            Reply {
                success: false,
                exit: Some(1),
                stdout: vec![],
                bytes: b"HTTP 502".to_vec(),
            }
        }
    }
    impl System for MergeFake<'_> {
        fn call(&mut self, program: &str, argv: &[String], input: &Value, ms: u64) -> Answer {
            if matches!(program, "git" | "bash") {
                return ap::host::Host.call(program, argv, input, ms);
            }
            if program == "ont" {
                if argv.first().map(String::as_str) == Some("search") {
                    return Ok(Self::ok_json(json!({
                        "status": "ok",
                        "result": {
                            "basis": {"qualified": true},
                            "objects": self.reviews,
                            "continuation": null,
                        }
                    })));
                }
                if argv.starts_with(&["action".into(), "apply".into()]) {
                    let action = input["action_type"].as_str().unwrap();
                    let params = &input["parameters"];
                    if action == "start_unit_review" {
                        let key = format!("rev-carried-{}", self.next_review_seq);
                        self.next_review_seq += 1;
                        let obj = Self::make_review_obj(
                            &key,
                            json!({
                                "status": "running",
                                "kind": params["kind"],
                                "repository": params["repository"],
                                "pull_request": params["pull_request"],
                                "head": params["head"],
                                "model": params["model"],
                                "effort": params["effort"],
                                "prompt": params["prompt"],
                                "prompt_sha256": params["prompt_sha256"],
                            }),
                        );
                        let id = obj["id"].clone();
                        self.reviews.push(obj);
                        return Ok(Self::ok_json(json!({
                            "status": "ok",
                            "result": {"outcome": "applied", "edits": [{"change": "initial", "id": id}]},
                        })));
                    }
                    if action == "close_unit_review" {
                        let target_id = &params["review"];
                        let rev = self
                            .reviews
                            .iter_mut()
                            .find(|r| r["id"] == *target_id)
                            .expect("review to close");
                        let fields = rev["head"]["fields"].as_object_mut().unwrap();
                        fields.insert("status".into(), json!({"kind": "value", "value": "closed"}));
                        fields.insert(
                            "verdict".into(),
                            json!({"kind": "value", "value": params["verdict"]}),
                        );
                        fields.insert(
                            "report".into(),
                            json!({"kind": "value", "value": params["report"]}),
                        );
                        fields.insert(
                            "report_sha256".into(),
                            json!({"kind": "value", "value": params["report_sha256"]}),
                        );
                        fields.insert(
                            "closed_at".into(),
                            json!({"kind": "value", "value": format!("2026-12-09T09:{:02}:00Z", self.next_review_seq)}),
                        );
                        return Ok(Self::ok_json(json!({
                            "status": "ok",
                            "result": {"outcome": "applied", "edits": [{"change": "update", "id": target_id}]},
                        })));
                    }
                }
                panic!("unexpected ont call: {argv:?} {input}");
            }
            if program == "gh" {
                if argv.starts_with(&["pr".into(), "view".into()]) {
                    let mut head_oid = self.fixture.remote_head(self.head_branch);
                    if head_oid != self.seen_head {
                        let left = self.lag_left.get_or_insert(self.head_lag);
                        if *left > 0 {
                            *left -= 1;
                            head_oid = self.seen_head.clone();
                        } else {
                            self.seen_head = head_oid.clone();
                            self.lag_left = None;
                        }
                    }
                    return Ok(Self::ok_json(json!({
                        "state": "OPEN",
                        "baseRefName": "main",
                        "headRefName": self.head_branch,
                        "headRefOid": head_oid,
                        "isCrossRepository": self.cross_repo,
                    })));
                }
                if argv.starts_with(&["pr".into(), "merge".into()]) {
                    self.merge_calls.push(argv.to_vec());
                    let action = self
                        .merge_actions
                        .pop_front()
                        .unwrap_or(MergeAction::Succeed);
                    return match action {
                        MergeAction::Succeed => Ok(Reply {
                            success: true,
                            exit: Some(0),
                            stdout: b"merged\n".to_vec(),
                            bytes: b"merged\n".to_vec(),
                        }),
                        MergeAction::FailAndAdvanceMain { file, content, msg } => {
                            self.fixture.commit_on("main", file, content, msg);
                            Ok(Reply {
                                success: false,
                                exit: Some(1),
                                stdout: vec![],
                                bytes: b"Pull request is not up to date with main".to_vec(),
                            })
                        }
                        MergeAction::FailWithoutMainMove => Ok(Reply {
                            success: false,
                            exit: Some(1),
                            stdout: vec![],
                            bytes: b"branch protection rejected merge".to_vec(),
                        }),
                    };
                }
                if argv.first().map(String::as_str) == Some("api")
                    && argv.get(1).map(String::as_str) == Some("--method")
                {
                    let endpoint = argv[3].clone();
                    let state = argv[5].clone();
                    if let (Some(h), Some(st)) =
                        (endpoint.rsplit('/').next(), state.strip_prefix("state="))
                    {
                        self.lead_reviews.insert(h.to_owned(), st.to_owned());
                    }
                    self.posted_statuses.push((endpoint, state));
                    return Ok(Self::ok_json(json!({"state": "success"})));
                }
                if argv.len() == 2
                    && argv[0] == "api"
                    && argv[1].contains("/commits/")
                    && argv[1].ends_with("/status")
                {
                    if self.status_read_failures > 0 {
                        self.status_read_failures -= 1;
                        return Ok(Self::failed_reply());
                    }
                    let head = argv[1]
                        .split("/commits/")
                        .nth(1)
                        .and_then(|rest| rest.strip_suffix("/status"))
                        .unwrap_or("");
                    let statuses = match self.lead_reviews.get(head) {
                        Some(st) => vec![json!({"context": "lead-review", "state": st})],
                        None => vec![],
                    };
                    return Ok(Self::ok_json(json!({"statuses": statuses})));
                }
                if argv.len() == 2 && argv[0] == "api" && argv[1].contains("/actions/runs/") {
                    return Ok(Self::ok_json(json!({
                        "jobs": [{"name": "rust", "conclusion": "failure", "steps": [{"name": "Run"}]}]
                    })));
                }
                if argv.starts_with(&["api".into(), "graphql".into()]) {
                    let query = argv.last().unwrap();
                    if query.contains("reviewThreads") {
                        return Ok(Self::ok_json(json!({
                            "data": {"repository": {"pullRequest": {"reviewThreads": {
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": [],
                            }}}}
                        })));
                    }
                    let head_oid = self.fixture.remote_head(self.head_branch);
                    let conclusion = self
                        .check_conclusions
                        .get(self.check_index)
                        .copied()
                        .unwrap_or("SUCCESS");
                    if self.move_main_at_check == Some(self.check_index) {
                        self.fixture.commit_on(
                            "main",
                            "m.txt",
                            "moved during checks\n",
                            "main moves",
                        );
                    }
                    self.check_index += 1;
                    let c = check("rust", "COMPLETED", Some(conclusion), true);
                    return Ok(Self::ok_json(view(
                        "OPEN",
                        false,
                        &head_oid,
                        vec![c],
                        vec![],
                    )));
                }
            }
            panic!("unexpected call: {program} {argv:?}");
        }
        fn now(&self) -> Instant {
            self.base + self.clock
        }
        fn pause(&mut self, d: Duration) {
            self.clock += d;
        }
    }

    // spec: specs/ap/gate.md#R1
    #[test]
    fn merge_invalid_input_refused_before_any_call() {
        let mut gh = Gh::new(vec![]);
        for (req, field) in [
            (json!({"repository": "o/r", "pull_request": 7}), "head"),
            (
                json!({"repository": "o/r", "pull_request": 7, "head": H, "max_rounds": 0}),
                "max_rounds",
            ),
            (
                json!({"repository": "o/r", "pull_request": 7, "head": H, "max_rounds": 11}),
                "max_rounds",
            ),
            (
                json!({"repository": "o/r", "pull_request": 7, "head": H, "bogus": true}),
                "bogus",
            ),
        ] {
            let e = execute_merge(&mut gh, &req).unwrap_err();
            assert_eq!((e.code, e.field.as_str()), ("invalid_input", field));
        }
        assert!(gh.calls.is_empty());
    }

    // spec: specs/ap/gate.md#R2
    // spec: specs/ap/gate.md#R3
    #[test]
    fn merge_main_moved_again_relevels_carries_and_lands_on_round_2() {
        let fx = BareFixture::new("main-moved-again");
        // PR branch changes a.txt -> H1.
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\npr change\n", "pr change");
        // Main advances on b.txt before round 1.
        fx.commit_on("main", "b.txt", "base b\nmain move 1\n", "main move 1");

        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS", "SUCCESS"],
            vec![
                // Round 1 merge fails because main moved AGAIN during CI!
                MergeAction::FailAndAdvanceMain {
                    file: "c.txt",
                    content: "main move 2\n",
                    msg: "main move 2",
                },
                // Round 2 merge succeeds!
                MergeAction::Succeed,
            ],
        );
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!((ans["end"].as_str(), code), (Some("merged"), 0), "{ans}");
        let rounds = ans["rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 2, "{ans}");
        assert_eq!(rounds[0]["round"], 1);
        assert_eq!(rounds[0]["releveled"], true);
        assert_eq!(rounds[0]["outcome"], "main_moved");
        assert_eq!(rounds[0]["carried_review"]["outcome"], "carried");
        assert_eq!(rounds[1]["round"], 2);
        assert_eq!(rounds[1]["releveled"], true);
        assert_eq!(rounds[1]["outcome"], "merged");
        assert_eq!(rounds[1]["carried_review"]["outcome"], "carried");
        let h2 = rounds[0]["head_after"].as_str().unwrap();
        let h3 = rounds[1]["head_after"].as_str().unwrap();
        assert_ne!(h1, h2);
        assert_ne!(h2, h3);
        assert_eq!(ans["head"], h3);
        assert_eq!(fake.posted_statuses.len(), 2);
        assert_eq!(fake.merge_calls.len(), 2);
        assert!(fake.merge_calls[1].ends_with(&["--match-head-commit".into(), h3.into()]));
    }

    // spec: specs/ap/gate.md#R2
    // spec: specs/ap/gate.md#R3
    #[test]
    fn merge_round_counting_stops_at_max_rounds_exceeded() {
        let fx = BareFixture::new("round-limit");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\npr change\n", "pr change");
        fx.commit_on("main", "b.txt", "base b\nmain move 1\n", "main move 1");

        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS", "SUCCESS"],
            vec![
                MergeAction::FailAndAdvanceMain {
                    file: "c.txt",
                    content: "move 2\n",
                    msg: "main move 2",
                },
                MergeAction::FailAndAdvanceMain {
                    file: "d.txt",
                    content: "move 3\n",
                    msg: "main move 3",
                },
            ],
        );
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "max_rounds": 2,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("max_rounds_exceeded"), 11),
            "{ans}"
        );
        let rounds = ans["rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 2);
        assert_eq!(rounds[0]["round"], 1);
        assert_eq!(rounds[0]["outcome"], "main_moved");
        assert_eq!(rounds[1]["round"], 2);
        assert_eq!(rounds[1]["outcome"], "main_moved");
        assert_eq!(fake.merge_calls.len(), 2);
    }

    // spec: specs/ap/gate.md#R3
    #[test]
    fn merge_conflict_stops_reports_files_and_never_pushes_or_merges() {
        let fx = BareFixture::new("conflict");
        // Both PR and main edit a.txt incompatibly.
        let h1 = fx.commit_on("feat/pr", "a.txt", "pr version of a\n", "pr edits a");
        fx.commit_on("main", "a.txt", "main version of a\n", "main edits a");

        let mut fake = MergeFake::new(&fx, "feat/pr", &h1, vec![], vec![]);
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!((ans["end"].as_str(), code), (Some("conflict"), 11), "{ans}");
        assert_eq!(ans["conflicts"], json!(["a.txt"]));
        assert_eq!(ans["head"], h1);
        assert_eq!(fx.remote_head("feat/pr"), h1, "must never push on conflict");
        assert!(fake.merge_calls.is_empty(), "must never call gh pr merge");
        assert!(fake.posted_statuses.is_empty());
        let rounds = ans["rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0]["outcome"], "conflict");
        assert_eq!(rounds[0]["conflicts"], json!(["a.txt"]));
    }

    // spec: specs/ap/gate.md#R3
    #[test]
    fn merge_check_failure_stops_without_calling_gh_pr_merge() {
        let fx = BareFixture::new("check-fail");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\npr change\n", "pr change");
        fx.commit_on("main", "b.txt", "base b\nmain move\n", "main move");

        let mut fake = MergeFake::new(&fx, "feat/pr", &h1, vec!["FAILURE"], vec![]);
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("check_failed"), 11),
            "{ans}"
        );
        assert_eq!(ans["failed_check"]["name"], "rust");
        assert!(
            fake.merge_calls.is_empty(),
            "must never merge when checks fail"
        );
        let rounds = ans["rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0]["releveled"], true);
        assert_eq!(rounds[0]["outcome"], "check_failed");
        assert_eq!(rounds[0]["carried_review"]["outcome"], "carried");
    }

    // spec: specs/ap/gate.md#R3
    #[test]
    fn merge_failure_without_main_move_stops_merge_failed() {
        let fx = BareFixture::new("merge-fail");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\npr change\n", "pr change");

        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::FailWithoutMainMove],
        );
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("merge_failed"), 12),
            "{ans}"
        );
        let rounds = ans["rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0]["releveled"], false);
        assert_eq!(rounds[0]["outcome"], "merge_failed");
    }

    // spec: specs/ap/gate.md#R2
    #[test]
    fn merge_rechecks_the_base_after_the_checks_and_relevels_instead_of_merging() {
        let fx = BareFixture::new("main-moves-during-checks");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\npr change\n", "pr change");
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS", "SUCCESS"],
            vec![MergeAction::Succeed],
        );
        // Another pull request lands while round 1 waits on its checks (PR #545 under #544).
        fake.move_main_at_check = Some(0);
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!((ans["end"].as_str(), code), (Some("merged"), 0), "{ans}");
        let rounds = ans["rounds"].as_array().unwrap();
        assert_eq!(rounds.len(), 2, "{ans}");
        assert_eq!(rounds[0]["releveled"], false, "{ans}");
        assert_eq!(rounds[0]["outcome"], "main_moved", "{ans}");
        assert_eq!(rounds[1]["releveled"], true, "{ans}");
        assert_eq!(rounds[1]["carried_review"]["outcome"], "carried", "{ans}");
        assert_eq!(rounds[1]["outcome"], "merged", "{ans}");
        // Only the re-levelled head was merged: its tree is the merge's tree.
        assert_eq!(fake.merge_calls.len(), 1, "{ans}");
        let merged = rounds[1]["head_after"].as_str().unwrap();
        assert!(fake.merge_calls[0].iter().any(|a| a == merged), "{ans}");
    }

    // spec: specs/ap/gate.md#R2
    #[test]
    fn merge_waits_for_github_to_name_the_pushed_head_before_it_carries() {
        let fx = BareFixture::new("head-lag");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\npr change\n", "pr change");
        fx.commit_on("main", "b.txt", "base b\nmain move\n", "main move");
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::Succeed],
        );
        // GitHub still names H1 for two reads after the re-level push (seen live on PR #542).
        fake.head_lag = 2;
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!((ans["end"].as_str(), code), (Some("merged"), 0), "{ans}");
        let round = &ans["rounds"][0];
        assert_eq!(round["releveled"], true, "{ans}");
        assert_eq!(round["head_reads"], 3, "{ans}");
        assert_eq!(round["carried_review"]["outcome"], "carried", "{ans}");
        assert!(fake.clock >= Duration::from_secs(6), "{ans}");
    }

    // spec: specs/ap/gate.md#R4
    #[test]
    fn merge_level_head_without_any_review_stops_review_missing() {
        let fx = BareFixture::new("probe-unreviewed");
        let h1 = fx.commit_on(
            "feat/pr",
            "a.txt",
            "base a\nunreviewed change\n",
            "unreviewed",
        );
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::Succeed],
        );
        fake.reviews.clear();
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("review_missing"), 11),
            "{ans}"
        );
        assert!(
            fake.merge_calls.is_empty(),
            "gh pr merge --admin called on an unreviewed head: {ans}"
        );
    }

    // spec: specs/ap/gate.md#R4
    #[test]
    fn merge_level_head_with_newer_repair_or_revoked_stops_review_missing() {
        let fx = BareFixture::new("probe-repair-revoked");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\nchange\n", "change");

        // 1. Newer repair verdict on h1.
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::Succeed],
        );
        fake.reviews.push(MergeFake::make_review_obj(
            "rev-repair",
            json!({
                "status": "closed",
                "kind": "packet",
                "verdict": "repair",
                "repository": "o/r",
                "pull_request": 7,
                "head": h1,
                "model": "reviewer-model",
                "effort": "high",
                "prompt": "/root/workspace/work/ex/prompt.md",
                "prompt_sha256": "1".repeat(64),
                "report": "/root/workspace/work/ex/report.md",
                "report_sha256": "2".repeat(64),
                "closed_at": "2026-12-09T09:00:00Z",
            }),
        ));
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("review_missing"), 11),
            "{ans}"
        );
        assert!(fake.merge_calls.is_empty(), "{ans}");

        // 2. Revoked review on h1.
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::Succeed],
        );
        fake.reviews.push(MergeFake::make_review_obj(
            "rev-revoked",
            json!({
                "status": "revoked",
                "kind": "packet",
                "verdict": "accept",
                "repository": "o/r",
                "pull_request": 7,
                "head": h1,
                "model": "reviewer-model",
                "effort": "high",
                "prompt": "/root/workspace/work/ex/prompt.md",
                "prompt_sha256": "1".repeat(64),
                "report": "/root/workspace/work/ex/report.md",
                "report_sha256": "2".repeat(64),
                "closed_at": "2026-12-09T09:00:00Z",
            }),
        ));
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("review_missing"), 11),
            "{ans}"
        );
        assert!(fake.merge_calls.is_empty(), "{ans}");
    }

    // spec: specs/ap/gate.md#R4
    #[test]
    fn merge_level_head_without_github_lead_review_posts_success_and_merges() {
        let fx = BareFixture::new("probe-no-gh-status");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\nchange\n", "change");
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::Succeed],
        );
        fake.lead_reviews.clear();
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!((ans["end"].as_str(), code), (Some("merged"), 0), "{ans}");
        assert_eq!(ans["rounds"][0]["posted_lead_review"], true, "{ans}");
        assert_eq!(fake.posted_statuses.len(), 1, "{ans}");
        assert!(fake.posted_statuses[0].0.ends_with(&h1), "{ans}");
        assert_eq!(fake.posted_statuses[0].1, "state=success", "{ans}");
        assert_eq!(fake.merge_calls.len(), 1, "{ans}");
    }

    // spec: specs/ap/gate.md#R4
    #[test]
    fn merge_level_head_with_failed_github_lead_review_stops_review_missing() {
        let fx = BareFixture::new("probe-failed-gh-status");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\nchange\n", "change");
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::Succeed],
        );
        fake.lead_reviews.insert(h1.clone(), "failure".into());
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("review_missing"), 11),
            "{ans}"
        );
        assert_eq!(ans["review_missing"]["reason"], "lead_review_not_success");
        assert!(fake.posted_statuses.is_empty(), "{ans}");
        assert!(fake.merge_calls.is_empty(), "{ans}");
    }

    // spec: specs/ap/gate.md#R4
    #[test]
    fn merge_with_unreadable_lead_review_never_posts_over_failure() {
        let fx = BareFixture::new("probe-unreadable-gh-status");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\nchange\n", "change");
        let mut fake = MergeFake::new(
            &fx,
            "feat/pr",
            &h1,
            vec!["SUCCESS"],
            vec![MergeAction::Succeed],
        );
        fake.lead_reviews.insert(h1.clone(), "failure".into());
        fake.status_read_failures = 1;
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("review_missing"), 11),
            "{ans}"
        );
        assert!(fake.posted_statuses.is_empty(), "{ans}");
        assert!(fake.merge_calls.is_empty(), "{ans}");
        assert_eq!(fake.lead_reviews[&h1], "failure");
    }

    // spec: specs/ap/gate.md#R4
    #[test]
    fn merge_posts_over_a_pending_lead_review_but_not_another_state() {
        for (state, merged) in [("pending", true), ("queued", false)] {
            let fx = BareFixture::new(&format!("probe-{state}-gh-status"));
            let h1 = fx.commit_on("feat/pr", "a.txt", "base a\nchange\n", "change");
            let mut fake = MergeFake::new(
                &fx,
                "feat/pr",
                &h1,
                vec!["SUCCESS"],
                vec![MergeAction::Succeed],
            );
            fake.lead_reviews.insert(h1.clone(), state.into());
            let req = json!({
                "repository": "o/r",
                "pull_request": 7,
                "head": h1,
                "remote": fx.remote_str(),
                "scratch_dir": fx.scratch_str(),
            });
            let (ans, _) = execute_merge(&mut fake, &req).unwrap();
            let want = if merged { "merged" } else { "review_missing" };
            assert_eq!(ans["end"], want, "{state}: {ans}");
            assert_eq!(
                fake.posted_statuses.len(),
                usize::from(merged),
                "{state}: {ans}"
            );
            assert_eq!(
                fake.merge_calls.len(),
                usize::from(merged),
                "{state}: {ans}"
            );
        }
    }

    // spec: specs/ap/gate.md#R2
    #[test]
    fn merge_refuses_cross_repository_fork_pr() {
        let fx = BareFixture::new("fork-pr");
        let h1 = fx.commit_on("feat/pr", "a.txt", "base a\nfork change\n", "fork change");
        let mut fake = MergeFake::new(&fx, "feat/pr", &h1, vec![], vec![]);
        fake.cross_repo = true;
        let req = json!({
            "repository": "o/r",
            "pull_request": 7,
            "head": h1,
            "remote": fx.remote_str(),
            "scratch_dir": fx.scratch_str(),
        });
        let (ans, code) = execute_merge(&mut fake, &req).unwrap();
        assert_eq!(
            (ans["end"].as_str(), code),
            (Some("cross_repository"), 11),
            "{ans}"
        );
        assert!(fake.merge_calls.is_empty(), "{ans}");
    }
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
    // A ready pull request whose only entry is SKIPPED still fails.
    let checks = vec![started("rust", "SKIPPED", "2026-12-10T14:09:38Z")];
    let mut gh = Gh::new(vec![view("OPEN", false, H, checks, vec![])]);
    let (v, code) = gate(&mut gh, json!({}));
    assert_eq!((v["end"].as_str(), code), (Some("check_failed"), 11), "{v}");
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
/// Only check runs are grouped, and nothing older or tied can hide a failure: a status context of
/// the same name, a run tied at the newest start, and a completed run without `startedAt` keep
/// every entry judged.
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
    // A queued run (pending, no startedAt) is newer than a started SKIPPED one: it is waited for.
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
