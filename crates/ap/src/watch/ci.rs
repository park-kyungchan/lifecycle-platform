//! The detector `ci` of `ap watch` (`specs/ap/watch.md` R61): reads successful pull-request
//! workflow runs and job durations from GitHub through the host's `gh` login (never a stage
//! token), keeps a bounded history and per-job levels in `ci-levels.json` (mode 0600) in the watch
//! directory, and emits one `act` incident signal per repository whose job slowed materially above
//! its level. No CI row is written to the store (`specs/ap/measure.md` R20).
use super::checks::parse_token_expiry;
use super::{Read, Reading, Severity, Signal, epoch, key, replace_file, utc};
use crate::gate::call_gh_host_login;
use crate::host::{Failure, Reply, System};
use crate::store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

/// Family prefix of the detector's signals (R7, R61).
pub const FAMILIES: [&str; 1] = ["ci level"];
/// File name inside the watch directory (R61).
pub const LEVELS_FILE: &str = "ci-levels.json";
/// Current schema version of `ci-levels.json`.
const VERSION: u64 = 1;
/// Minimum seconds between GitHub reads for a single repository (55 minutes).
const READ_EVERY: u64 = 55 * 60;
/// Maximum new runs queried for jobs per repository per pass.
const MAX_RUNS_PER_PASS: usize = 15;
/// Maximum stored run rows kept per repository (oldest dropped).
const MAX_RUNS_KEPT: usize = 200;
/// Per-call timeout for `gh api`.
const GH_MS: u64 = 10_000;
/// Slot width (seconds) used to rotate due repositories across passes: `(now / 300) % due.len()`.
const PASS_SLOT_SECS: u64 = 300;
/// Monotonic elapsed time limit after which no further run's jobs are queried in one pass.
const READ_BUDGET: Duration = Duration::from_secs(45);
/// Required jq filter for the workflow runs list.
const RUNS_JQ: &str = "[.workflow_runs[] | {id, run_attempt, created_at, name}]";
/// Required jq filter for one run's jobs list.
const JOBS_JQ: &str = "[.jobs[] | {name, conclusion, started_at, completed_at}]";
/// Maximum dismissed generations skipped before a generation's first signal in one pass.
const MAX_GEN_STEPS: usize = 100;
/// Fixed guidance sentence included in every finding's evidence (R61).
const ACCEPT_GUIDANCE: &str = "to accept the new level dismiss this finding with the reason; to undo it, change the job: the finding closes by itself";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LevelsFile {
    version: u64,
    repositories: BTreeMap<String, RepoState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RepoState {
    read_at: String,
    generation: u64,
    #[serde(default)]
    asked: bool,
    runs: Vec<RunRow>,
    levels: BTreeMap<String, Level>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RunRow {
    run: u64,
    at: String,
    jobs: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Level {
    base: u64,
    since: String,
    over: bool,
}

#[derive(Debug)]
struct RunCandidate {
    id: u64,
    created_at: String,
    at_secs: u64,
    name: String,
}

struct JobSeries<'a> {
    values: Vec<u64>,
    times: Vec<u64>,
    newest_at: &'a str,
    newest_ids: [Option<u64>; 3],
    at_40th: Option<&'a str>,
}

struct OverJob<'a> {
    name: &'a str,
    base: u64,
    since: &'a str,
    m20: u64,
    q25: u64,
    newest_ids: Vec<u64>,
}

fn parse_ts(raw: &str) -> Option<u64> {
    epoch(raw).or_else(|| parse_token_expiry(raw))
}

fn failure_cause(f: &Failure) -> &str {
    f.detail["cause"].as_str().unwrap_or(f.code)
}

fn exit_label(r: &Reply) -> String {
    match r.exit {
        Some(code) => format!("exit {code}"),
        None => "non-zero exit".to_owned(),
    }
}

fn median_lower(vals: &[u64]) -> u64 {
    debug_assert!(!vals.is_empty());
    let mut s = vals.to_vec();
    s.sort_unstable();
    s[(s.len() - 1) / 2]
}

fn q25_of_20(last20: &[u64]) -> u64 {
    debug_assert!(last20.len() == 20);
    let mut s = last20.to_vec();
    s.sort_unstable();
    s[5]
}

fn load_file(dir: &Path) -> Result<LevelsFile, String> {
    let path = dir.join(LEVELS_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Ok(LevelsFile {
                version: VERSION,
                repositories: BTreeMap::new(),
            });
        }
        Err(e) => return Err(format!("{LEVELS_FILE} cannot be read: {e}")),
    };
    let parsed: LevelsFile =
        serde_json::from_slice(&bytes).map_err(|_| format!("{LEVELS_FILE} malformed"))?;
    if parsed.version != VERSION {
        return Err(format!(
            "{LEVELS_FILE} unsupported version {}",
            parsed.version
        ));
    }
    for (repo, state) in &parsed.repositories {
        if parse_ts(&state.read_at).is_none() {
            return Err(format!("{LEVELS_FILE} malformed read_at for {repo}"));
        }
        for row in &state.runs {
            if parse_ts(&row.at).is_none() {
                return Err(format!(
                    "{LEVELS_FILE} malformed run timestamp for {repo} run {}",
                    row.run
                ));
            }
        }
        for (job, level) in &state.levels {
            if parse_ts(&level.since).is_none() {
                return Err(format!(
                    "{LEVELS_FILE} malformed level since for {repo} {job}"
                ));
            }
        }
    }
    Ok(parsed)
}

fn save_file(dir: &Path, file: &LevelsFile) -> Result<(), String> {
    let mut bytes =
        serde_json::to_vec(file).map_err(|e| format!("{LEVELS_FILE} serialize failed: {e}"))?;
    bytes.push(b'\n');
    replace_file(dir, LEVELS_FILE, &bytes)
        .map_err(|e| format!("{LEVELS_FILE} could not be written: {e}"))
}

fn sort_and_cap_runs(runs: &mut Vec<RunRow>) {
    runs.sort_by_key(|r| (parse_ts(&r.at).unwrap_or(0), r.run));
    if runs.len() > MAX_RUNS_KEPT {
        let drop_count = runs.len() - MAX_RUNS_KEPT;
        runs.drain(..drop_count);
    }
}

fn gh_api_jq(s: &mut impl System, endpoint: &str, jq: &str) -> Result<(Value, String), String> {
    let args = vec![
        "api".to_owned(),
        endpoint.to_owned(),
        "--jq".to_owned(),
        jq.to_owned(),
    ];
    let reply = call_gh_host_login(s, &args, &Value::Null, GH_MS)
        .map_err(|f| format!("gh api {endpoint} could not run ({})", failure_cause(&f)))?;
    let exit = exit_label(&reply);
    if !reply.success {
        return Err(format!("gh api {endpoint} failed ({exit})"));
    }
    let v: Value = serde_json::from_slice(&reply.stdout)
        .map_err(|_| format!("gh api {endpoint} ({exit}): malformed JSON"))?;
    Ok((v, exit))
}

fn parse_run_candidates(
    v: &Value,
    endpoint: &str,
    exit: &str,
) -> Result<Vec<RunCandidate>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("gh api {endpoint} ({exit}): expected array"))?;
    let mut out = Vec::new();
    for item in arr {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): expected object entry"))?;
        let id = obj
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): missing id"))?;
        let run_attempt = obj
            .get("run_attempt")
            .and_then(Value::as_u64)
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): missing run_attempt"))?;
        let created_at = obj
            .get("created_at")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): missing created_at"))?;
        let at_secs = parse_ts(created_at)
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): invalid created_at"))?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): missing name"))?;
        if run_attempt == 1 {
            out.push(RunCandidate {
                id,
                created_at: created_at.to_owned(),
                at_secs,
                name: name.to_owned(),
            });
        }
    }
    Ok(out)
}

fn parse_optional_ts(
    obj: &serde_json::Map<String, Value>,
    field: &str,
    endpoint: &str,
    exit: &str,
) -> Result<Option<u64>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => parse_ts(s)
            .map(Some)
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): invalid {field}")),
        Some(_) => Err(format!("gh api {endpoint} ({exit}): invalid {field}")),
    }
}

fn parse_jobs(
    v: &Value,
    workflow: &str,
    endpoint: &str,
    exit: &str,
) -> Result<BTreeMap<String, u64>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("gh api {endpoint} ({exit}): expected array"))?;
    let mut jobs = BTreeMap::new();
    for item in arr {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): expected object entry"))?;
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty())
            .ok_or_else(|| format!("gh api {endpoint} ({exit}): missing name"))?;
        let conclusion = match obj.get("conclusion") {
            None | Some(Value::Null) => None,
            Some(Value::String(c)) => Some(c.as_str()),
            Some(_) => {
                return Err(format!("gh api {endpoint} ({exit}): invalid conclusion"));
            }
        };
        let started_at = parse_optional_ts(obj, "started_at", endpoint, exit)?;
        let completed_at = parse_optional_ts(obj, "completed_at", endpoint, exit)?;
        if conclusion == Some("success")
            && let (Some(start), Some(end)) = (started_at, completed_at)
            && end > start
        {
            jobs.insert(format!("{workflow}/{name}"), end - start);
        }
    }
    Ok(jobs)
}

/// Reads due new runs for one repository into a new `RepoState` without mutating `existing`
/// on error: a failed or malformed `gh` call leaves the repository's rows, levels, and `read_at`
/// untouched. Stops before any job call once `READ_BUDGET` monotonic seconds have elapsed,
/// keeping the rows read so far and setting `read_at`.
fn read_repo(
    s: &mut impl System,
    repo: &str,
    now: u64,
    existing: Option<&RepoState>,
) -> Result<RepoState, String> {
    let started = Instant::now();
    read_repo_with(s, repo, now, existing, READ_BUDGET, || started.elapsed())
}

fn read_repo_with<F>(
    s: &mut impl System,
    repo: &str,
    now: u64,
    existing: Option<&RepoState>,
    budget: Duration,
    mut elapsed: F,
) -> Result<RepoState, String>
where
    F: FnMut() -> Duration,
{
    let runs_endpoint =
        format!("repos/{repo}/actions/runs?event=pull_request&status=success&per_page=100");
    let (runs_val, runs_exit) = gh_api_jq(s, &runs_endpoint, RUNS_JQ)?;
    let mut candidates = parse_run_candidates(&runs_val, &runs_endpoint, &runs_exit)?;

    let mut base_runs = existing.map(|r| r.runs.clone()).unwrap_or_default();
    sort_and_cap_runs(&mut base_runs);
    let existing_ids: BTreeSet<u64> = base_runs.iter().map(|r| r.run).collect();
    let oldest_key = (base_runs.len() >= MAX_RUNS_KEPT)
        .then(|| base_runs.first())
        .flatten()
        .map(|r| (parse_ts(&r.at).unwrap_or(0), r.run));

    candidates.sort_by_key(|c| (c.at_secs, c.id));
    let mut seen = BTreeSet::new();
    let selected: Vec<RunCandidate> = candidates
        .into_iter()
        .filter(|c| !existing_ids.contains(&c.id) && seen.insert(c.id))
        .filter(|c| oldest_key.is_none_or(|old| (c.at_secs, c.id) >= old))
        .take(MAX_RUNS_PER_PASS)
        .collect();

    let mut new_rows = Vec::with_capacity(selected.len());
    for cand in selected {
        if elapsed() >= budget {
            break;
        }
        let jobs_endpoint = format!("repos/{repo}/actions/runs/{}/jobs?per_page=100", cand.id);
        let (jobs_val, jobs_exit) = gh_api_jq(s, &jobs_endpoint, JOBS_JQ)?;
        let jobs = parse_jobs(&jobs_val, &cand.name, &jobs_endpoint, &jobs_exit)?;
        new_rows.push(RunRow {
            run: cand.id,
            at: cand.created_at,
            jobs,
        });
    }

    base_runs.extend(new_rows);
    sort_and_cap_runs(&mut base_runs);
    Ok(RepoState {
        read_at: utc(now),
        generation: existing.map_or(1, |r| r.generation),
        asked: existing.is_some_and(|r| r.asked),
        runs: base_runs,
        levels: existing.map(|r| r.levels.clone()).unwrap_or_default(),
    })
}

fn collect_series(runs: &[RunRow]) -> BTreeMap<String, JobSeries<'_>> {
    let mut out: BTreeMap<String, JobSeries<'_>> = BTreeMap::new();
    for row in runs {
        let row_ts = parse_ts(&row.at).unwrap_or(0);
        for (job, &secs) in &row.jobs {
            let entry = out.entry(job.clone()).or_insert_with(|| JobSeries {
                values: Vec::new(),
                times: Vec::new(),
                newest_at: row.at.as_str(),
                newest_ids: [None, None, None],
                at_40th: None,
            });
            entry.values.push(secs);
            entry.times.push(row_ts);
            entry.newest_at = row.at.as_str();
            entry.newest_ids[0] = entry.newest_ids[1];
            entry.newest_ids[1] = entry.newest_ids[2];
            entry.newest_ids[2] = Some(row.run);
            if entry.values.len() == 40 {
                entry.at_40th = Some(row.at.as_str());
            }
        }
    }
    out
}

fn pct_rise(base: u64, m20: u64) -> u64 {
    if base == 0 || m20 <= base {
        return 0;
    }
    let b = u128::from(base);
    let diff = u128::from(m20) - b;
    ((diff * 100 + b / 2) / b) as u64
}

fn compare_over_desc(a: &OverJob<'_>, b: &OverJob<'_>) -> std::cmp::Ordering {
    let a_diff = u128::from(a.m20.saturating_sub(a.base));
    let b_diff = u128::from(b.m20.saturating_sub(b.base));
    let a_base = u128::from(a.base);
    let b_base = u128::from(b.base);
    // Exact cross-multiplied comparison of (a_diff / a_base) vs (b_diff / b_base), descending.
    let lhs = b_diff * a_base;
    let rhs = a_diff * b_base;
    lhs.cmp(&rhs)
        .then_with(|| b_diff.cmp(&a_diff))
        .then_with(|| a.name.cmp(b.name))
}

fn finding_dismissed(s: &mut impl System, repo: &str, generation: u64) -> Result<bool, String> {
    let sig = format!("ci level {repo} #{generation}");
    let fkey = key("ci", &sig);
    let found = store::get(s, None, "finding", &fkey)
        .map_err(|f| format!("ont get finding {fkey} failed: {}", store::code(&f)))?;
    Ok(found
        .as_ref()
        .and_then(|f| f.get("state"))
        .and_then(Value::as_str)
        == Some("dismissed"))
}

fn judge_repo(
    s: &mut impl System,
    repo: &str,
    state: &mut RepoState,
) -> Result<(Option<Signal>, bool, bool), String> {
    let mut changed = false;
    let mut ordered: Vec<&RunRow> = state.runs.iter().collect();
    ordered.sort_by_key(|r| (parse_ts(&r.at).unwrap_or(0), r.run));
    let runs_ordered: Vec<RunRow> = ordered.into_iter().cloned().collect();

    let series = collect_series(&runs_ordered);

    // 1. Acceptance: a dismissal accepts only when `asked` was already true.
    if state.asked && finding_dismissed(s, repo, state.generation)? {
        for (job, level) in &mut state.levels {
            if level.over
                && let Some(ser) = series.get(job)
            {
                let len = ser.values.len();
                let new_base = if len >= 20 {
                    median_lower(&ser.values[len - 20..])
                } else {
                    median_lower(&ser.values)
                };
                level.base = new_base;
                level.since = ser.newest_at.to_owned();
                level.over = false;
            }
        }
        state.generation = state.generation.saturating_add(1);
        state.asked = false;
        changed = true;
    }

    // 2. A job that none of the newest 40 rows holds loses its level.
    let recent40_start = runs_ordered.len().saturating_sub(40);
    let present_in_40: BTreeSet<&str> = runs_ordered[recent40_start..]
        .iter()
        .flat_map(|r| r.jobs.keys().map(String::as_str))
        .collect();
    let before_len = state.levels.len();
    state
        .levels
        .retain(|job, _| present_in_40.contains(job.as_str()));
    if state.levels.len() != before_len {
        changed = true;
    }

    // 3. Assign baseline to any job present in the newest 40 rows without a level once it has 40.
    for (job, ser) in &series {
        if !state.levels.contains_key(job)
            && present_in_40.contains(job.as_str())
            && let Some(at_40) = ser.at_40th
        {
            state.levels.insert(
                job.clone(),
                Level {
                    base: median_lower(&ser.values[..40]),
                    since: at_40.to_owned(),
                    over: false,
                },
            );
            changed = true;
        }
    }

    // 4. Largest m20 across the repository's jobs that have a level.
    let mut largest_m20: u64 = 0;
    for job in state.levels.keys() {
        if let Some(ser) = series.get(job)
            && ser.values.len() >= 20
        {
            let m20 = median_lower(&ser.values[ser.values.len() - 20..]);
            if m20 > largest_m20 {
                largest_m20 = m20;
            }
        }
    }

    // 5. Judge each job with a level using exact integer arithmetic.
    let mut over_jobs: Vec<OverJob<'_>> = Vec::new();
    let mut repo_unknown = state.levels.is_empty()
        || (runs_ordered.len() < MAX_RUNS_KEPT
            && present_in_40.iter().any(|j| !state.levels.contains_key(*j)));
    for (job, level) in &mut state.levels {
        let Some(ser) = series.get(job) else {
            repo_unknown |= level.over;
            continue;
        };
        let len = ser.values.len();
        if len < 20 {
            repo_unknown |= level.over;
            continue;
        }
        let last20 = &ser.values[len - 20..];
        let m20 = median_lower(last20);
        let q25 = q25_of_20(last20);
        if !level.over {
            // Only lower `base` from `m60` once 60 values exist strictly after `level.since` so
            // pre-acceptance runs never undo a dismissed level on the same or next pass.
            let since_ts = parse_ts(&level.since).unwrap_or(0);
            if len >= 60 && ser.times[len - 60] > since_ts {
                let m60 = median_lower(&ser.values[len - 60..]);
                if m60 < level.base {
                    level.base = m60;
                    level.since = ser.newest_at.to_owned();
                    changed = true;
                }
            }
            let b = u128::from(level.base);
            let m = u128::from(m20);
            let q = u128::from(q25);
            let max_m = u128::from(largest_m20);
            if 10 * m >= 12 * b && m >= b + 30 && 20 * q > 21 * b && 2 * m >= max_m {
                level.over = true;
                changed = true;
            }
        } else {
            let b = u128::from(level.base);
            let m = u128::from(m20);
            if 10 * m < 11 * b {
                level.over = false;
                changed = true;
            }
        }
        if level.over {
            let newest_ids: Vec<u64> = ser.newest_ids.into_iter().flatten().collect();
            over_jobs.push(OverJob {
                name: job.as_str(),
                base: level.base,
                since: level.since.as_str(),
                m20,
                q25,
                newest_ids,
            });
        }
    }

    if over_jobs.is_empty() {
        return Ok((None, changed, repo_unknown));
    }

    if !state.asked {
        let mut steps = 0;
        while finding_dismissed(s, repo, state.generation)? {
            if steps >= MAX_GEN_STEPS {
                return Ok((None, changed || steps > 0, true));
            }
            state.generation = state.generation.saturating_add(1);
            steps += 1;
        }
        state.asked = true;
        changed = true;
    }
    over_jobs.sort_by(compare_over_desc);
    let signature = format!("ci level {repo} #{}", state.generation);
    let what = over_jobs
        .iter()
        .map(|j| {
            format!(
                "{} {} s to {} s (+{} %)",
                j.name,
                j.base,
                j.m20,
                pct_rise(j.base, j.m20)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut ev_parts: Vec<String> = over_jobs
        .iter()
        .map(|j| {
            let ids = j
                .newest_ids
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            format!(
                "{}: base={}s, since={}, m20={}s, q25={}s, runs={ids}",
                j.name, j.base, j.since, j.m20, j.q25
            )
        })
        .collect();
    ev_parts.push(ACCEPT_GUIDANCE.to_owned());
    let evidence = ev_parts.join("; ");
    Ok((
        Some(Signal::new(signature, Severity::Act, &what, evidence)),
        changed,
        repo_unknown,
    ))
}

/// `ci` (R61): GitHub pull-request job duration drift per repository.
pub(crate) fn detect(
    s: &mut impl System,
    dir: &Path,
    now: u64,
    policy: &Result<Option<Value>, String>,
) -> Reading {
    let policy = match policy {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Ok(Read {
                signals: vec![],
                unknown: vec!["ci level".into()],
                state: None,
            });
        }
        Err(cause) => return Err(cause.clone()),
    };
    let Some(repos_val) = policy.get("repositories") else {
        return Ok(Read {
            signals: vec![],
            unknown: vec!["ci level".into()],
            state: None,
        });
    };
    let repos_map = repos_val
        .as_object()
        .ok_or_else(|| "policy repositories is not an object".to_owned())?;
    let repos: BTreeSet<String> = repos_map.keys().cloned().collect();

    let mut file = load_file(dir)?;
    let mut changed = false;

    let due: Vec<&String> = repos
        .iter()
        .filter(|repo| {
            file.repositories.get(*repo).is_none_or(|state| {
                parse_ts(&state.read_at).is_none_or(|t| now.saturating_sub(t) >= READ_EVERY)
            })
        })
        .collect();
    if !due.is_empty() {
        let pick = due[((now / PASS_SLOT_SECS) % due.len() as u64) as usize];
        let existing = file.repositories.get(pick);
        let updated = read_repo(s, pick, now, existing)?;
        file.repositories.insert(pick.clone(), updated);
        changed = true;
    }

    let mut r = Read::default();
    for repo in &repos {
        if let Some(state) = file.repositories.get_mut(repo) {
            let (sig, repo_changed, repo_unknown) = judge_repo(s, repo, state)?;
            changed |= repo_changed;
            if repo_unknown {
                r.unknown.push(format!("ci level {repo}"));
            }
            if let Some(sig) = sig {
                r.signals.push(sig);
            }
        } else {
            r.unknown.push(format!("ci level {repo}"));
        }
    }

    if changed {
        save_file(dir, &file)?;
    }

    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_lower_and_q25_exact_integer_rules() {
        assert_eq!(median_lower(&[10]), 10);
        assert_eq!(median_lower(&[20, 10]), 10);
        assert_eq!(median_lower(&[30, 10, 20]), 20);
        assert_eq!(median_lower(&[40, 10, 30, 20]), 20);
        let twenty: Vec<u64> = (1..=20).collect();
        assert_eq!(median_lower(&twenty), 10);
        assert_eq!(q25_of_20(&twenty), 6);
    }

    #[test]
    fn pct_rise_rounds_half_up_without_zero_division() {
        assert_eq!(pct_rise(0, 50), 0);
        assert_eq!(pct_rise(100, 100), 0);
        assert_eq!(pct_rise(200, 250), 25);
        assert_eq!(pct_rise(145, 259), 79);
    }

    struct FakeGh {
        runs_reply: Value,
        jobs_reply: Value,
        endpoints: Vec<String>,
        timeouts: Vec<u64>,
    }

    impl System for FakeGh {
        fn call(
            &mut self,
            program: &str,
            args: &[String],
            _input: &Value,
            ms: u64,
        ) -> crate::host::Answer {
            assert_eq!(program, "gh");
            let endpoint = args[1].clone();
            self.timeouts.push(ms);
            self.endpoints.push(endpoint.clone());
            let body = if endpoint.contains("/jobs?") {
                &self.jobs_reply
            } else {
                &self.runs_reply
            };
            let bytes = serde_json::to_vec(body).expect("json");
            Ok(Reply {
                success: true,
                exit: Some(0),
                stdout: bytes.clone(),
                bytes,
            })
        }
    }

    #[test]
    fn r61_early_stop_keeps_read_rows_and_sets_read_at() {
        let now = 1_795_046_400;
        let t0 = now - 1_000;
        let runs_reply = serde_json::json!([
            {"id": 1, "run_attempt": 1, "created_at": utc(t0), "name": "ci"},
            {"id": 2, "run_attempt": 1, "created_at": utc(t0 + 60), "name": "ci"},
            {"id": 3, "run_attempt": 1, "created_at": utc(t0 + 120), "name": "ci"},
            {"id": 4, "run_attempt": 1, "created_at": utc(t0 + 180), "name": "ci"},
        ]);
        let jobs_reply = serde_json::json!([
            {"name": "build", "conclusion": "success", "started_at": utc(t0), "completed_at": utc(t0 + 60)}
        ]);
        let mut fake = FakeGh {
            runs_reply,
            jobs_reply,
            endpoints: Vec::new(),
            timeouts: Vec::new(),
        };
        let mut ticks = [
            Duration::from_secs(0),
            Duration::from_secs(20),
            Duration::from_secs(45),
            Duration::from_secs(50),
        ]
        .into_iter();
        let state = read_repo_with(
            &mut fake,
            "example-owner/r0",
            now,
            None,
            Duration::from_secs(45),
            || ticks.next().unwrap_or(Duration::from_secs(60)),
        )
        .expect("read_repo_with ok");

        let job_calls: Vec<&String> = fake
            .endpoints
            .iter()
            .filter(|e| e.contains("/jobs?"))
            .collect();
        assert_eq!(
            job_calls.len(),
            2,
            "expected stop before run 3 at 45s, got {job_calls:?}"
        );
        assert_eq!(
            state.runs.len(),
            2,
            "expected 2 kept rows: {:?}",
            state.runs
        );
        assert_eq!(state.runs[0].run, 1);
        assert_eq!(state.runs[1].run, 2);
        assert_eq!(state.read_at, utc(now));
        assert!(
            fake.timeouts.iter().all(|&ms| ms == 10_000),
            "expected 10s gh deadline, got {:?}",
            fake.timeouts
        );
    }

    #[test]
    fn repo_state_asked_defaults_false_and_survives_read_repo() {
        let raw = r#"{"read_at":"2026-11-19T00:00:00Z","generation":1,"runs":[],"levels":{}}"#;
        let parsed: RepoState = serde_json::from_str(raw).expect("deserialize without asked");
        assert!(!parsed.asked);

        let now = 1_795_046_400;
        let existing = RepoState {
            read_at: utc(now - 3600),
            generation: 2,
            asked: true,
            runs: Vec::new(),
            levels: BTreeMap::new(),
        };
        let mut fake = FakeGh {
            runs_reply: serde_json::json!([]),
            jobs_reply: serde_json::json!([]),
            endpoints: Vec::new(),
            timeouts: Vec::new(),
        };
        let updated = read_repo_with(
            &mut fake,
            "example-owner/r0",
            now,
            Some(&existing),
            Duration::from_secs(45),
            || Duration::ZERO,
        )
        .expect("read_repo_with ok");
        assert!(updated.asked);
        assert_eq!(updated.generation, 2);
    }
}
