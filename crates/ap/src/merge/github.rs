//! GitHub calls of `ap merge` (`specs/ap/merge.md` R2, R4, R7, R9): pull-request views,
//! required-check polling (of the pull request's head in `up_to_date` mode and of the candidate commit
//! in `machine_merge` mode, both from the Actions API: `specs/ap/gate.md` R5), base SHA re-sync
//! (DRILL.md), and the merge button without bypass.
use crate::gate::{Of, REQUIRED_CHECK, Unread, required_check};
use crate::host::{Answer, Failure, System, args, fail};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(10);
const BASE_SYNC_PAUSE: Duration = Duration::from_secs(5);
const BASE_SYNC_TRIES: usize = 3;

const REVIEW_THREADS_QUERY: &str = "query($owner:String!,$name:String!,$n:Int!){repository(owner:$owner,name:$name){pullRequest(number:$n){reviewThreads(first:100){pageInfo{hasNextPage} nodes{isResolved}}}}}";

/// Pull-request fields read via `gh pr view`.
#[derive(Clone, Debug)]
pub(super) struct PullRequest {
    pub state: String,
    pub base_ref: String,
    pub head_ref: String,
    pub head_oid: String,
    pub is_cross_repository: bool,
    pub is_draft: bool,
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
    let policy = crate::policy::policy(s).ok().flatten().unwrap_or_default();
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
            "state,baseRefName,headRefName,headRefOid,isCrossRepository,isDraft",
        ]),
        30_000,
    )?;
    if !reply.success {
        return Err(gh_error(&crate::host::redact(&reply.bytes)));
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
    let is_draft = v["isDraft"]
        .as_bool()
        .ok_or_else(|| gh_error("missing_pr_draft"))?;
    Ok(PullRequest {
        state,
        base_ref,
        head_ref,
        head_oid,
        is_cross_repository,
        is_draft,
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
        return Err(gh_error(&crate::host::redact(&reply.bytes)));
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
        return Err(gh_error(&crate::host::redact(&reply.bytes)));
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
        return Err(gh_error(&crate::host::redact(&reply.bytes)));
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
    Ok((reply.success, crate::host::redact(&reply.bytes)))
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

/// Refuses `check_not_passed` (field `head`) unless the required check `rust` stands passed on `head`
/// as R7 judges it (R2, R22), and its workflow run was made after the last change of the pull request's
/// base. A run tests the merge into the base of the time it was made, and so does every rerun of it. An
/// entry without such a run does not stand for the check. Returns the credential of the reading.
pub(crate) fn require_head_check(
    s: &mut impl System,
    repository: &str,
    number: u64,
    head: &str,
) -> Result<&'static str, Failure> {
    let refuse = |detail: Value| Err(fail("check_not_passed", "head", detail));
    let view = crate::gate::read(s, repository, number)?.map_err(|said| gh_error(&said))?;
    if view.head != head {
        return Err(fail("head_differs", "head", json!({"head": view.head})));
    }
    let checks = view.checks;
    let passed = |c: &Value| c["state"] == "SUCCESS" && c["created"].is_string();
    if checks.is_empty() || !checks.iter().all(passed) {
        return refuse(json!({"checks": checks}));
    }
    let unread = || gh_error("missing_base_changes");
    if let Some(change) = view.base_changes.as_array().ok_or_else(unread)?.last() {
        // Both times are GitHub's RFC 3339 form in UTC, so their order as text is their order in time.
        let changed = change["createdAt"].as_str().ok_or_else(unread)?;
        if checks
            .iter()
            .any(|c| c["created"].as_str().is_none_or(|t| t <= changed))
        {
            return refuse(json!({"base_changed_at": changed}));
        }
    }
    Ok(view.credential)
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
        let view = match crate::gate::read(s, repository, number)? {
            Ok(v) => v,
            Err(said) => {
                if s.now() >= deadline {
                    return Err(gh_error(&said));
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
            let detail = if let Some(cause) = bad["cause"].as_str() {
                // The run may be another pull request's (`specs/ap/gate.md` R10).
                Some(format!("{cause}:{}", bad["pull_requests"][0]))
            } else if job_not_started(s, repository, bad) {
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

/// Reads the job `rust` of the newest push run of the candidate `commit` (`specs/ap/gate.md` R6), whose id is that of its
/// check run: null while there is none, and as inner error what `gh` said when GitHub gave no answer
/// this time. With `after_id`, only a job newer than that id is looked at (R18: the job of a rerun, not
/// the failed one it replaces).
fn read_commit_check_run(
    s: &mut impl System,
    repository: &str,
    commit: &str,
    after_id: Option<u64>,
) -> Result<Result<Value, String>, Failure> {
    let policy = crate::policy::policy(s).ok().flatten().unwrap_or_default();
    match required_check(s, &policy, repository, commit, Of::Candidate, 30_000) {
        Ok(found) => {
            let newer = |j: &Value| after_id.is_none_or(|a| j["id"].as_u64().unwrap_or(0) > a);
            Ok(Ok(found
                .and_then(|f| f.job)
                .filter(newer)
                .unwrap_or_default()))
        }
        Err(Unread::Transient(said)) => Ok(Err(said)),
        Err(u) => Err(u.failure()),
    }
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
                .filter(|j| j["conclusion"] == "failure" && j["name"] != REQUIRED_CHECK)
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
            Err(f) if after_id.is_some() => Err(f.code.to_owned()),
            Err(f) => return Err(f),
        };
        let run = match read {
            Ok(v) => v,
            Err(said) => {
                if s.now() >= deadline {
                    if after_id.is_some() {
                        // R18: no answer about the rerun before the time of the check is over closes
                        // check_failed (rerun_check_time), never an error that leaves the merge open.
                        return Ok((CheckOutcome::TimedOut, Value::Null));
                    }
                    return Err(gh_error(&said));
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
