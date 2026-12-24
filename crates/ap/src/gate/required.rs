//! The required check of a commit (`specs/ap/gate.md` R5, R6): the job `rust` of the repository's own
//! workflow file, read from the Actions API. A stage token cannot read the check runs of a private
//! repository; it holds `Actions: read-only`, and a job there is the check run of the same id.
use super::{Unread, get};
use crate::host::System;
use crate::policy::same_repository;
use serde_json::Value;

/// The job every repository requires (`github/ruleset-main-checks.json`).
pub(crate) const REQUIRED_CHECK: &str = "rust";
/// The workflow file whose job it is, and the one repository that names its file otherwise.
const WORKFLOW: &str = ".github/workflows/rust.yml";
const CORPUS: (&str, &str) = (
    "park-kyungchan/lifecycle-corpus",
    ".github/workflows/check.yml",
);
const MOST_PAGES: u32 = 10;

/// What a commit is to its runs: which events count, and whether a skipped job is set aside.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Of {
    /// The head of a pull request.
    Head,
    /// A commit itself: a candidate of the train or the tip of the trunk.
    Commit,
}
impl Of {
    fn events(self) -> &'static [&'static str] {
        match self {
            Of::Head => &["pull_request"],
            Of::Commit => &["push", "workflow_dispatch", "schedule"],
        }
    }
}

/// The run that decides, and its job; None for a run that lists no such job (yet).
pub(crate) struct Found {
    pub run: Value,
    pub job: Option<Value>,
}
impl Found {
    pub(crate) fn skipped(&self) -> bool {
        self.job.as_ref().is_some_and(skipped)
    }
}
fn skipped(job: &Value) -> bool {
    job["status"] == "completed" && job["conclusion"] == "skipped"
}
fn id(v: &Value) -> Result<u64, Unread> {
    let id = v["id"].as_u64().filter(|id| *id > 0);
    id.ok_or_else(|| Unread::Transient("malformed_answer".to_owned()))
}

/// The newest run of the required check on `sha`, with its job. For a head a skipped job is no
/// evidence and an older run decides; only when every job was skipped is the newest of them returned.
pub(crate) fn required_check(
    s: &mut impl System,
    policy: &Value,
    repository: &str,
    sha: &str,
    of: Of,
    ms: u64,
) -> Result<Option<Found>, Unread> {
    let workflow = match same_repository(repository, CORPUS.0) {
        true => CORPUS.1,
        false => WORKFLOW,
    };
    let path = format!("repos/{repository}/actions/runs?head_sha={sha}");
    let mut runs = vec![];
    for run in list(s, policy, repository, &path, "workflow_runs", ms)? {
        let event = run["event"].as_str().unwrap_or_default();
        if run["head_sha"] != sha || run["path"] != workflow || !of.events().contains(&event) {
            continue;
        }
        let made = run["created_at"].as_str().map(str::to_owned);
        let made = made.ok_or_else(|| Unread::Transient("malformed_answer".to_owned()))?;
        runs.push((made, id(&run)?, run));
    }
    // GitHub's times are RFC 3339 in UTC, so their order as text is their order in time.
    runs.sort_by(|a, b| (&b.0, b.1).cmp(&(&a.0, a.1)));
    let mut set_aside = None;
    for (_, run_id, run) in runs {
        let path = format!("repos/{repository}/actions/runs/{run_id}/jobs?filter=latest");
        let mut job: Option<(bool, u64, Value)> = None;
        for j in list(s, policy, repository, &path, "jobs", ms)? {
            if j["name"] != REQUIRED_CHECK {
                continue;
            }
            // Two jobs of the name in one run: the one that did not pass decides.
            let next = (j["conclusion"] != "success", id(&j)?, j);
            if job.as_ref().is_none_or(|j| (j.0, j.1) < (next.0, next.1)) {
                job = Some(next);
            }
        }
        let found = Found {
            run,
            job: job.map(|(_, _, job)| job),
        };
        if of == Of::Commit || !found.skipped() {
            return Ok(Some(found));
        }
        set_aside.get_or_insert(found);
    }
    Ok(set_aside)
}

/// Every entry of `member` over the pages of `path`, which has a query: a list whose pages hold fewer
/// entries than it names is no reading.
fn list(
    s: &mut impl System,
    policy: &Value,
    repository: &str,
    path: &str,
    member: &str,
    ms: u64,
) -> Result<Vec<Value>, Unread> {
    let mut all = vec![];
    for page in 1..=MOST_PAGES {
        let path = format!("{path}&per_page=100&page={page}");
        let answer = get(s, policy, repository, &path, ms)?;
        let (Some(total), Some(shown)) =
            (answer["total_count"].as_u64(), answer[member].as_array())
        else {
            return Err(Unread::Transient("malformed_answer".to_owned()));
        };
        all.extend(shown.iter().cloned());
        if all.len() as u64 >= total {
            return Ok(all);
        }
        if shown.is_empty() {
            break;
        }
    }
    Err(Unread::Transient("truncated_answer".to_owned()))
}
