//! The required check of a commit (`specs/ap/gate.md` R5, R6, R9 to R11): the job `rust` of the repository's own
//! workflow file, read from the Actions API. A stage token cannot read the check runs of a private
//! repository; it holds `Actions: read-only`, and a job there is the check run of the same id.
use super::{Unread, get, malformed};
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
/// An entry is about 20 KB and an answer of `gh` is bounded at 1 MiB (`host.rs`).
const PER_PAGE: usize = 30;
const MOST_PAGES: u32 = 10;

/// What a commit is to its runs: which events count, and whether a skipped job is set aside.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Of<'a> {
    /// The head of this pull request, whose branch has this name.
    Head { number: u64, branch: &'a str },
    /// A candidate of the train, judged by the run of its push alone.
    Candidate,
    /// The tip of the trunk.
    Tip,
}
impl Of<'_> {
    fn events(self) -> &'static [&'static str] {
        match self {
            Of::Head { .. } => &["pull_request"],
            Of::Candidate => &["push"],
            Of::Tip => &["push", "workflow_dispatch", "schedule"],
        }
    }
    /// A run of a head is one of its own branch in the repository itself (R9).
    fn holds(self, run: &Value, repository: &str) -> bool {
        match self {
            Of::Head { branch, .. } => {
                let from = run["head_repository"]["full_name"].as_str();
                run["head_branch"] == branch
                    && from.is_some_and(|from| same_repository(from, repository))
            }
            Of::Candidate | Of::Tip => true,
        }
    }
}

/// The run that decides, and its job; None for a run that lists no such job (yet).
pub(crate) struct Found {
    pub run: Value,
    pub job: Option<Value>,
    /// The other pull requests of the branch that may have made the run of a head (R10): with any,
    /// it does not pass.
    pub others: Vec<u64>,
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
    id.ok_or_else(malformed)
}

/// The newest run of the required check on `sha`, with its job. For a head a skipped job is no
/// evidence and an older run decides; only when every job was skipped is the newest of them returned.
pub(crate) fn required_check(
    s: &mut impl System,
    policy: &Value,
    repository: &str,
    sha: &str,
    of: Of<'_>,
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
        if !of.holds(&run, repository) {
            continue;
        }
        let made = run["created_at"].as_str().map(str::to_owned);
        let made = made.ok_or_else(malformed)?;
        runs.push((made, id(&run)?, run));
    }
    // GitHub's times are RFC 3339 in UTC, so their order as text is their order in time.
    runs.sort_by(|a, b| (&b.0, b.1).cmp(&(&a.0, a.1)));
    let mut set_aside = None;
    for (made, run_id, run) in runs {
        let attempt = run["run_attempt"].as_u64().ok_or_else(malformed)?;
        let path = format!("repos/{repository}/actions/runs/{run_id}/jobs?filter=latest");
        let mut job: Option<(bool, u64, Value)> = None;
        for j in list(s, policy, repository, &path, "jobs", ms)? {
            if j["name"] != REQUIRED_CHECK {
                continue;
            }
            // The runs and the jobs are two calls, between which a rerun can start (R11).
            if j["run_attempt"].as_u64().ok_or_else(malformed)? != attempt {
                continue;
            }
            // Two jobs of the name in one run: the one that did not pass decides.
            let next = (j["conclusion"] != "success", id(&j)?, j);
            if job.as_ref().is_none_or(|j| (j.0, j.1) < (next.0, next.1)) {
                job = Some(next);
            }
        }
        let mut found = Found {
            run,
            job: job.map(|(_, _, job)| job),
            others: vec![],
        };
        let Of::Head { number, branch } = of else {
            return Ok(Some(found));
        };
        if !found.skipped() {
            // After the runs, so that the list holds every pull request that made one of them.
            let pulls = pulls(s, policy, repository, branch, ms)?;
            found.others = others(&pulls, number, branch, sha, &made)?;
            return Ok(Some(found));
        }
        set_aside.get_or_insert(found);
    }
    Ok(set_aside)
}

/// The numbers of the other pull requests in `pulls` that may have made the run of `sha` made at `made`
/// (R10): open then, or closed with that head, since a run is made seconds after the event it is for.
fn others(
    pulls: &[Value],
    number: u64,
    branch: &str,
    sha: &str,
    made: &str,
) -> Result<Vec<u64>, Unread> {
    let (mut itself, mut others) = (false, vec![]);
    for p in pulls {
        let n = p["number"].as_u64().ok_or_else(malformed)?;
        let opened = p["created_at"].as_str().ok_or_else(malformed)?;
        let closed = match p.get("closed_at") {
            Some(Value::Null) => None,
            Some(Value::String(closed)) => Some(closed.as_str()),
            _ => return Err(malformed()),
        };
        let (Some(of), Some(head)) = (p["head"]["ref"].as_str(), p["head"]["sha"].as_str()) else {
            return Err(malformed());
        };
        if n == number {
            itself = true;
        } else if of == branch
            && opened <= made
            && (head == sha || closed.is_none_or(|closed| closed >= made))
        {
            others.push(n);
        }
    }
    // A list without the pull request itself is not the list of its branch.
    itself.then_some(others).ok_or_else(malformed)
}

/// Every pull request, open or closed, whose head is `branch` of the repository itself.
fn pulls(
    s: &mut impl System,
    policy: &Value,
    repository: &str,
    branch: &str,
    ms: u64,
) -> Result<Vec<Value>, Unread> {
    let (owner, _) = repository.split_once('/').ok_or_else(malformed)?;
    let mut name = String::new();
    for b in branch.bytes() {
        match b {
            b if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) => name.push(char::from(b)),
            b => name.push_str(&format!("%{b:02X}")),
        }
    }
    let mut all = vec![];
    for page in 1..=MOST_PAGES {
        // `gh api` would replace a bare `:repo`, `:owner` or `:branch` at the start of the name.
        let path = format!(
            "repos/{repository}/pulls?state=all&head={owner}%3A{name}&per_page={PER_PAGE}&page={page}"
        );
        let answer = get(s, policy, repository, &path, ms)?;
        let shown = answer.as_array().ok_or_else(malformed)?;
        all.extend(shown.iter().cloned());
        if shown.len() < PER_PAGE {
            return Ok(all);
        }
    }
    Err(Unread::Transient("truncated_answer".to_owned()))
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
        let path = format!("{path}&per_page={PER_PAGE}&page={page}");
        let answer = get(s, policy, repository, &path, ms)?;
        let (Some(total), Some(shown)) =
            (answer["total_count"].as_u64(), answer[member].as_array())
        else {
            return Err(malformed());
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
