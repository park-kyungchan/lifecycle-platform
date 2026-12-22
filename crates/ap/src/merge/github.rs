//! GitHub calls of `ap merge` (`specs/ap/merge.md` R2, R4, R7, R9): pull-request views,
//! required-check polling (both PR GraphQL rollup in `up_to_date` mode and commit check-runs
//! in `machine_merge` mode), base SHA re-sync (DRILL.md), and the merge button without bypass.
use crate::host::{Answer, Failure, System, args, fail};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const LEAD_REVIEW: &str = "lead-review";
const POLL: Duration = Duration::from_secs(30);
const BASE_SYNC_PAUSE: Duration = Duration::from_secs(5);
const BASE_SYNC_TRIES: usize = 3;
const GITHUB_ACTIONS_APP_ID: u64 = 15368;
const REQUIRED_CHECK_NAME: &str = "rust";

const PR_CHECKS_QUERY: &str = "query($owner:String!,$name:String!,$n:Int!,$after:String){repository(owner:$owner,name:$name){pullRequest(number:$n){state isDraft headRefOid
commits(last:1){nodes{commit{oid statusCheckRollup{contexts(first:100,after:$after){pageInfo{hasNextPage endCursor} nodes{__typename
... on CheckRun{name status conclusion startedAt isRequired(pullRequestNumber:$n) checkSuite{workflowRun{url}}}
... on StatusContext{context state targetUrl isRequired(pullRequestNumber:$n)}}}}}}}}}}";

const REVIEW_THREADS_QUERY: &str = "query($owner:String!,$name:String!,$n:Int!){repository(owner:$owner,name:$name){pullRequest(number:$n){reviewThreads(first:100){pageInfo{hasNextPage} nodes{isResolved}}}}}";

/// Pull-request fields read via `gh pr view`.
#[derive(Clone, Debug)]
pub(super) struct PullRequest {
    pub state: String,
    pub base_ref: String,
    pub head_ref: String,
    pub head_oid: String,
    pub is_cross_repository: bool,
}

/// Outcome of waiting for required checks (R7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CheckOutcome {
    Passed,
    Failed {
        conclusion: String,
        detail: Option<String>,
    },
    TimedOut,
    /// In `up_to_date` mode, the PR merged while waiting (before permit).
    PrMerged,
    /// In `up_to_date` mode, the PR closed or its head moved while waiting.
    PrChanged(&'static str),
}

fn gh_error(detail: &str) -> Failure {
    fail("process_failed", "gh", json!(detail))
}

fn call_gh(s: &mut impl System, repository: &str, argv: &[String], ms: u64) -> Answer {
    let policy = crate::work::policy(s).ok().flatten().unwrap_or_default();
    crate::gate::call_gh(s, &policy, Some(repository), argv, &Value::Null, ms)
}

/// Reads the pull request via `gh pr view`.
pub(super) fn read_pr(
    s: &mut impl System,
    repository: &str,
    number: u64,
) -> Result<PullRequest, Failure> {
    let num = number.to_string();
    let reply = call_gh(
        s,
        repository,
        &args(&[
            "pr",
            "view",
            &num,
            "--repo",
            repository,
            "--json",
            "state,baseRefName,headRefName,headRefOid,isCrossRepository",
        ]),
        30_000,
    )?;
    if !reply.success {
        return Err(gh_error(&crate::unit::redact(&reply.bytes)));
    }
    let v: Value =
        serde_json::from_slice(&reply.stdout).map_err(|_| gh_error("invalid_pr_json"))?;
    let state = v["state"]
        .as_str()
        .ok_or_else(|| gh_error("missing_pr_state"))?
        .to_owned();
    let base_ref = v["baseRefName"]
        .as_str()
        .ok_or_else(|| gh_error("missing_pr_base"))?
        .to_owned();
    let head_ref = v["headRefName"]
        .as_str()
        .ok_or_else(|| gh_error("missing_pr_head_ref"))?
        .to_owned();
    let head_oid = v["headRefOid"]
        .as_str()
        .ok_or_else(|| gh_error("missing_pr_head_oid"))?
        .to_owned();
    let is_cross_repository = v["isCrossRepository"].as_bool().unwrap_or(false);
    Ok(PullRequest {
        state,
        base_ref,
        head_ref,
        head_oid,
        is_cross_repository,
    })
}

/// Counts the unresolved review threads of the pull request by one GraphQL read (R2): the
/// unresolved among the first 100 read, plus one when a further page exists (its threads are not
/// read, so not known to be resolved).
pub(super) fn count_unresolved_threads(
    s: &mut impl System,
    repository: &str,
    number: u64,
) -> Result<usize, Failure> {
    let (owner, name) = repository
        .split_once('/')
        .ok_or_else(|| gh_error("invalid_repository"))?;
    let a = args(&[
        "api",
        "graphql",
        "-f",
        &format!("owner={owner}"),
        "-f",
        &format!("name={name}"),
        "-F",
        &format!("n={number}"),
        "-f",
        &format!("query={REVIEW_THREADS_QUERY}"),
    ]);
    let reply = call_gh(s, repository, &a, 30_000)?;
    if !reply.success {
        return Err(gh_error(&crate::unit::redact(&reply.bytes)));
    }
    let v: Value =
        serde_json::from_slice(&reply.stdout).map_err(|_| gh_error("invalid_threads_json"))?;
    let nodes = v
        .pointer("/data/repository/pullRequest/reviewThreads/nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| gh_error("missing_review_threads"))?;
    let more = v
        .pointer("/data/repository/pullRequest/reviewThreads/pageInfo/hasNextPage")
        .and_then(Value::as_bool)
        .ok_or_else(|| gh_error("missing_review_threads"))?;
    let unread = usize::from(more);
    Ok(nodes.iter().filter(|t| t["isResolved"] != true).count() + unread)
}

/// Reads REST `repos/<r>/pulls/<n>` `.base.sha` (DRILL.md, R9).
pub(super) fn read_pr_base_sha(
    s: &mut impl System,
    repository: &str,
    number: u64,
) -> Result<String, Failure> {
    let path = format!("repos/{repository}/pulls/{number}");
    let reply = call_gh(s, repository, &args(&["api", &path]), 30_000)?;
    if !reply.success {
        return Err(gh_error(&crate::unit::redact(&reply.bytes)));
    }
    let v: Value =
        serde_json::from_slice(&reply.stdout).map_err(|_| gh_error("invalid_pull_json"))?;
    let sha = v
        .pointer("/base/sha")
        .and_then(Value::as_str)
        .ok_or_else(|| gh_error("missing_base_sha"))?;
    Ok(sha.to_owned())
}

/// Sends `gh api --method PATCH repos/<r>/pulls/<n> -f base=<branch>` to re-sync GitHub's
/// recorded base SHA of the pull request (DRILL.md, R9).
pub(super) fn patch_pr_base(
    s: &mut impl System,
    repository: &str,
    number: u64,
    trunk_branch: &str,
) -> Result<(), Failure> {
    let path = format!("repos/{repository}/pulls/{number}");
    let base_arg = format!("base={trunk_branch}");
    let reply = call_gh(
        s,
        repository,
        &args(&["api", "--method", "PATCH", &path, "-f", &base_arg]),
        30_000,
    )?;
    if !reply.success {
        return Err(gh_error(&crate::unit::redact(&reply.bytes)));
    }
    Ok(())
}

/// Ensures GitHub's recorded `.base.sha` for pull request `number` equals `expected_base`
/// (DRILL.md, R9 steps (1) and (2)):
/// - When `force_patch` is false, reads `.base.sha` first and returns `Ok(true)` if already equal.
/// - Otherwise (or when `force_patch` is true after a GH013 refusal), PATCHes the pull request
///   with its own trunk branch and reads `.base.sha` up to 3 times, 5 seconds apart.
/// - Returns `Ok(true)` once synced, `Ok(false)` if still not equal after 3 reads.
pub(super) fn sync_pr_base(
    s: &mut impl System,
    repository: &str,
    number: u64,
    trunk_branch: &str,
    expected_base: &str,
    force_patch: bool,
) -> Result<bool, Failure> {
    if !force_patch {
        let sha = read_pr_base_sha(s, repository, number)?;
        if sha == expected_base {
            return Ok(true);
        }
    }
    patch_pr_base(s, repository, number, trunk_branch)?;
    for attempt in 0..BASE_SYNC_TRIES {
        if attempt > 0 {
            s.pause(BASE_SYNC_PAUSE);
        }
        let sha = read_pr_base_sha(s, repository, number)?;
        if sha == expected_base {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Calls `gh pr merge <n> --repo <repository> --merge --match-head-commit <head>` without any
/// bypass flag (R9, R14). Returns whether the command exited 0 and its redacted reply text.
pub(super) fn pr_merge(
    s: &mut impl System,
    repository: &str,
    number: u64,
    head: &str,
) -> Result<(bool, String), Failure> {
    let num = number.to_string();
    let reply = call_gh(
        s,
        repository,
        &args(&[
            "pr",
            "merge",
            &num,
            "--repo",
            repository,
            "--merge",
            "--match-head-commit",
            head,
        ]),
        60_000,
    )?;
    Ok((reply.success, crate::unit::redact(&reply.bytes)))
}

fn job_not_started(s: &mut impl System, repository: &str, check: &Value) -> bool {
    if check["state"] != "FAILURE" {
        return false;
    }
    let Some(name) = check["name"].as_str() else {
        return false;
    };
    let Some(run_id) = check["run"].as_str().and_then(crate::gate::workflow_run_id) else {
        return false;
    };
    let path = format!("repos/{repository}/actions/runs/{run_id}/jobs?per_page=100");
    let Ok(reply) = call_gh(s, repository, &args(&["api", &path]), 30_000) else {
        return false;
    };
    if !reply.success {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&reply.stdout) else {
        return false;
    };
    let Some(jobs) = v["jobs"].as_array() else {
        return false;
    };
    let Some(job) = jobs.iter().rev().find(|j| j["name"].as_str() == Some(name)) else {
        return false;
    };
    job["steps"].as_array().is_some_and(Vec::is_empty)
}

fn graphql_pr(
    s: &mut impl System,
    repository: &str,
    number: u64,
    after: Option<&str>,
) -> Result<Option<Value>, Failure> {
    let (owner, name) = repository
        .split_once('/')
        .ok_or_else(|| gh_error("invalid_repository"))?;
    let owner_arg = format!("owner={owner}");
    let name_arg = format!("name={name}");
    let n_arg = format!("n={number}");
    let mut a = args(&[
        "api", "graphql", "-f", &owner_arg, "-f", &name_arg, "-F", &n_arg,
    ]);
    if let Some(c) = after {
        a.extend(args(&["-f", &format!("after={c}")]));
    }
    a.extend(args(&["-f", &format!("query={PR_CHECKS_QUERY}")]));
    let reply = call_gh(s, repository, &a, 60_000)?;
    let v: Value = serde_json::from_slice(&reply.stdout).unwrap_or(Value::Null);
    if !reply.success {
        if v["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|e| e["type"] == "NOT_FOUND")
        {
            return Err(gh_error("not_found"));
        }
        if String::from_utf8_lossy(&reply.bytes).contains("gh auth login") {
            return Err(gh_error("no_login"));
        }
        return Ok(None);
    }
    Ok(v.pointer("/data/repository/pullRequest")
        .filter(|pr| pr.is_object())
        .cloned())
}

struct PrChecksView {
    state: String,
    head: String,
    checks: Vec<Value>,
}

fn read_pr_checks(
    s: &mut impl System,
    repository: &str,
    number: u64,
) -> Result<Option<PrChecksView>, Failure> {
    let Some(pr) = graphql_pr(s, repository, number, None)? else {
        return Ok(None);
    };
    let Some(state) = pr["state"].as_str() else {
        return Ok(None);
    };
    let Some(head) = pr["headRefOid"].as_str() else {
        return Ok(None);
    };
    let mut commit = pr["commits"]["nodes"][0]["commit"].clone();
    let mut checks = vec![];
    let mut pages = 0usize;
    while commit["oid"] == head {
        let contexts = &commit["statusCheckRollup"]["contexts"];
        for c in contexts["nodes"].as_array().into_iter().flatten() {
            let is_lead_status = c["__typename"] == "StatusContext" && c["context"] == LEAD_REVIEW;
            if c["isRequired"] != true || is_lead_status {
                continue;
            }
            let st = match (c["status"].as_str(), c["state"].as_str()) {
                (Some("COMPLETED"), _) => c["conclusion"].clone(),
                (Some(_), _) | (None, Some("PENDING" | "EXPECTED")) => json!("PENDING"),
                (None, _) => c["state"].clone(),
            };
            let name = c.get("name").unwrap_or(&c["context"]);
            let run = c["checkSuite"]["workflowRun"]["url"].clone();
            let run = if run.is_null() {
                c["targetUrl"].clone()
            } else {
                run
            };
            let mut entry = json!({"name": name, "state": st, "run": run});
            if c["__typename"] == "CheckRun" {
                entry["check_run"] = json!(true);
                if let Some(started) = c["startedAt"].as_str() {
                    entry["started"] = json!(started);
                }
            }
            checks.push(entry);
        }
        if contexts["pageInfo"]["hasNextPage"] != true {
            break;
        }
        let Some(cursor) = contexts["pageInfo"]["endCursor"].as_str() else {
            return Ok(None);
        };
        pages += 1;
        if pages == 50 {
            return Ok(None);
        }
        let Some(next) = graphql_pr(s, repository, number, Some(cursor))? else {
            return Ok(None);
        };
        commit = next["commits"]["nodes"][0]["commit"].clone();
        if commit["oid"] != head {
            return Ok(None);
        }
    }
    Ok(Some(PrChecksView {
        state: state.to_owned(),
        head: head.to_owned(),
        checks: crate::gate::latest_per_name(checks),
    }))
}

/// Waits for required checks on pull request `number` at commit `head` (`up_to_date` mode, R7).
pub(super) fn wait_pr_checks(
    s: &mut impl System,
    repository: &str,
    number: u64,
    head: &str,
    deadline: Instant,
) -> Result<CheckOutcome, Failure> {
    loop {
        let view = match read_pr_checks(s, repository, number)? {
            Some(v) => v,
            None => {
                if s.now() >= deadline {
                    return Err(gh_error("no_answer"));
                }
                s.pause(POLL);
                continue;
            }
        };
        match view.state.as_str() {
            "MERGED" => return Ok(CheckOutcome::PrMerged),
            "CLOSED" => return Ok(CheckOutcome::PrChanged("pr_closed")),
            _ if view.head != head => return Ok(CheckOutcome::PrChanged("head_moved")),
            _ => {}
        }
        if let Some(bad) = view
            .checks
            .iter()
            .find(|c| c["state"] != "SUCCESS" && c["state"] != "PENDING")
        {
            let conclusion = bad["state"]
                .as_str()
                .unwrap_or("failure")
                .to_ascii_lowercase();
            let detail = if job_not_started(s, repository, bad) {
                Some("check_not_started".to_owned())
            } else {
                None
            };
            return Ok(CheckOutcome::Failed { conclusion, detail });
        }
        if !view.checks.is_empty() && view.checks.iter().all(|c| c["state"] == "SUCCESS") {
            return Ok(CheckOutcome::Passed);
        }
        if s.now() >= deadline {
            return Ok(CheckOutcome::TimedOut);
        }
        s.pause(POLL);
    }
}

fn is_github_actions_app(run: &Value) -> bool {
    let Some(app) = run.get("app").and_then(Value::as_object) else {
        return false;
    };
    if let Some(id) = app.get("id").and_then(Value::as_u64) {
        id == GITHUB_ACTIONS_APP_ID
    } else {
        app.get("slug").and_then(Value::as_str) == Some("github-actions")
    }
}

/// Reads the latest GitHub Actions `rust` check run on `commit` via REST API.
/// With `after_id`, only check runs newer than that id are looked at (R18: the check run of a
/// rerun, not the failed one it replaces).
fn read_commit_check_run(
    s: &mut impl System,
    repository: &str,
    commit: &str,
    after_id: Option<u64>,
) -> Result<Option<Value>, Failure> {
    let path = format!("repos/{repository}/commits/{commit}/check-runs?per_page=100");
    let reply = call_gh(s, repository, &args(&["api", &path]), 30_000)?;
    if !reply.success {
        if String::from_utf8_lossy(&reply.bytes).contains("gh auth login") {
            return Err(gh_error("no_login"));
        }
        return Ok(None);
    }
    let Ok(v) = serde_json::from_slice::<Value>(&reply.stdout) else {
        return Ok(None);
    };
    let Some(runs) = v["check_runs"].as_array() else {
        return Ok(None);
    };
    let latest = runs
        .iter()
        .enumerate()
        .filter(|(_, r)| r["name"] == REQUIRED_CHECK_NAME && is_github_actions_app(r))
        .filter(|(_, r)| after_id.is_none_or(|a| r["id"].as_u64().unwrap_or(0) > a))
        .max_by(|(i1, r1), (i2, r2)| {
            fn key(i: usize, r: &Value) -> (&str, &str, u64, usize) {
                (
                    r["completed_at"].as_str().unwrap_or(""),
                    r["started_at"].as_str().unwrap_or(""),
                    r["id"].as_u64().unwrap_or(0),
                    i,
                )
            }
            key(*i1, r1).cmp(&key(*i2, r2))
        })
        .map(|(_, r)| r.clone());
    Ok(Some(latest.unwrap_or(Value::Null)))
}

/// The entries of the check `rust` of GitHub Actions among the REST check `runs` of a commit, as R7
/// orders them (`gate::latest_per_name`).
pub(crate) fn rust_checks(runs: &[Value]) -> Vec<Value> {
    let entries = runs
        .iter()
        .filter(|r| r["name"] == REQUIRED_CHECK_NAME && is_github_actions_app(r))
        .map(|r| {
            let state = match (r["status"].as_str(), r["conclusion"].as_str()) {
                (Some("completed"), Some(c)) => c.to_ascii_uppercase(),
                _ => "PENDING".to_owned(),
            };
            let mut e = json!({"name": REQUIRED_CHECK_NAME, "state": state, "run": r["html_url"],
                "check_run": true});
            if let Some(t) = r["started_at"].as_str() {
                e["started"] = json!(t);
            }
            e
        })
        .collect();
    crate::gate::latest_per_name(entries)
}
/// Whether the check `rust` of GitHub Actions stands passed on `head` (break-glass, R22): the check
/// runs of the head are read by REST, the `SKIPPED` ones are set aside and the newest by
/// `started_at` decides as R7 orders them (`gate::latest_per_name`); only completed `success`
/// entries pass, and no run at all is not passed. A failed read is `process_failed`.
pub(super) fn head_rust_passed(
    s: &mut impl System,
    repository: &str,
    head: &str,
) -> Result<bool, Failure> {
    let path = format!("repos/{repository}/commits/{head}/check-runs?per_page=100");
    let reply = call_gh(s, repository, &args(&["api", &path]), 30_000)?;
    if !reply.success {
        return Err(gh_error(&crate::unit::redact(&reply.bytes)));
    }
    let v: Value =
        serde_json::from_slice(&reply.stdout).map_err(|_| gh_error("invalid_check_runs_json"))?;
    let runs = v["check_runs"]
        .as_array()
        .ok_or_else(|| gh_error("missing_check_runs"))?;
    let latest = rust_checks(runs);
    Ok(!latest.is_empty() && latest.iter().all(|e| e["state"] == "SUCCESS"))
}

fn gh_json(s: &mut impl System, repository: &str, path: &str) -> Option<Value> {
    let reply = call_gh(s, repository, &args(&["api", path]), 30_000).ok()?;
    if !reply.success {
        return None;
    }
    serde_json::from_slice(&reply.stdout).ok()
}

/// R18: asks GitHub to rerun only the failed jobs of the workflow run of the failed check run
/// `failed`, once. Returns the id of the failed check run (the rerun's check run is newer) and
/// `<run id>:<names of the failed jobs>`; `None` when no rerun was asked (no run id, a run that
/// was already rerun and is done, GitHub refused, or the `deadline` passed), and the failure then
/// stands.
fn rerun_failed_jobs(
    s: &mut impl System,
    repository: &str,
    failed: &Value,
    deadline: Instant,
) -> Option<(u64, String)> {
    let check_id = failed["id"].as_u64()?;
    // The first of the two addresses that names a workflow run.
    let run_id = ["html_url", "details_url"]
        .iter()
        .find_map(|k| failed[k].as_str().and_then(crate::gate::workflow_run_id))?;
    if s.now() >= deadline {
        return None;
    }
    let run = gh_json(
        s,
        repository,
        &format!("repos/{repository}/actions/runs/{run_id}"),
    )?;
    let jobs = gh_json(
        s,
        repository,
        &format!("repos/{repository}/actions/runs/{run_id}/jobs?per_page=100"),
    )
    .and_then(|v| {
        v["jobs"].as_array().map(|jobs| {
            jobs.iter()
                .filter(|j| j["conclusion"] == "failure" && j["name"] != REQUIRED_CHECK_NAME)
                .filter_map(|j| j["name"].as_str())
                .collect::<Vec<_>>()
                .join(",")
        })
    })
    .unwrap_or_default();
    let note = format!("{run_id}:{jobs}");
    if run["run_attempt"].as_u64().unwrap_or(1) > 1 {
        // A rerun exists (a restart of the worker, or a person): never ask twice, but wait for
        // it while it runs.
        return (run["status"] != "completed").then_some((check_id, note));
    }
    let path = format!("repos/{repository}/actions/runs/{run_id}/rerun-failed-jobs");
    for attempt in 0..BASE_SYNC_TRIES {
        if attempt > 0 {
            // The run can still read as running for a moment after its last job ended.
            s.pause(BASE_SYNC_PAUSE);
        }
        if s.now() >= deadline {
            // No rerun is asked once the time of the check is over: the failure stands.
            return None;
        }
        let reply = crate::gate::call_gh_host_login(
            s,
            &args(&["api", "--method", "POST", &path]),
            &Value::Null,
            30_000,
        )
        .ok()?;
        if reply.success {
            return Some((check_id, note));
        }
    }
    None
}

/// Waits for the required GitHub Actions check (`rust`) on `candidate` (`machine_merge` mode, R7).
/// A check that concludes `failure` is rerun once (R18): the rerun is waited for within the same
/// `deadline` and decides; the second element is `<first failed run id>:<failed jobs>` when
/// a rerun was asked.
pub(super) fn wait_commit_checks(
    s: &mut impl System,
    repository: &str,
    candidate: &str,
    deadline: Instant,
) -> Result<(CheckOutcome, Option<String>), Failure> {
    let (first, run) = poll_commit_check(s, repository, candidate, deadline, None)?;
    let failed = matches!(
        &first,
        CheckOutcome::Failed { conclusion, .. } if conclusion == "failure"
    );
    if !failed {
        return Ok((first, None));
    }
    let Some((check_id, note)) = rerun_failed_jobs(s, repository, &run, deadline) else {
        return Ok((first, None));
    };
    let (second, _) = poll_commit_check(s, repository, candidate, deadline, Some(check_id))?;
    Ok((second, Some(note)))
}

/// Polls the `rust` check run of `candidate` until it completes or `deadline`; also returns the
/// check run it judged.
fn poll_commit_check(
    s: &mut impl System,
    repository: &str,
    candidate: &str,
    deadline: Instant,
    after_id: Option<u64>,
) -> Result<(CheckOutcome, Value), Failure> {
    loop {
        // R18: while a rerun is judged, a read that fails (an error or a timeout of gh) is no answer
        // yet: it is read again until the time of the check is over, which closes check_failed.
        let read = match read_commit_check_run(s, repository, candidate, after_id) {
            Ok(v) => v,
            Err(f) if f.code == "stage_token_unreadable" => return Err(f),
            Err(_) if after_id.is_some() => None,
            Err(f) => return Err(f),
        };
        let run = match read {
            Some(v) => v,
            None => {
                if s.now() >= deadline {
                    if after_id.is_some() {
                        // R18: no answer about the rerun before the time of the check is over closes
                        // check_failed (rerun_check_time), never an error that leaves the merge open.
                        return Ok((CheckOutcome::TimedOut, Value::Null));
                    }
                    return Err(gh_error("no_answer"));
                }
                s.pause(POLL);
                continue;
            }
        };
        if run.is_object() && run["status"] == "completed" {
            if after_id.is_some() && s.now() >= deadline {
                // R18: a rerun's result read after the time of the check is over is not judged.
                return Ok((CheckOutcome::TimedOut, Value::Null));
            }
            let conclusion = run["conclusion"]
                .as_str()
                .unwrap_or("failure")
                .to_ascii_lowercase();
            if conclusion == "success" {
                return Ok((CheckOutcome::Passed, run));
            }
            return Ok((
                CheckOutcome::Failed {
                    conclusion,
                    detail: None,
                },
                run,
            ));
        }
        if s.now() >= deadline {
            return Ok((CheckOutcome::TimedOut, Value::Null));
        }
        s.pause(POLL);
    }
}
