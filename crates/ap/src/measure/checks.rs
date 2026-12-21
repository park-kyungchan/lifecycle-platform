//! The `checks.jsonl` and GitHub Actions ingests of `ap measure sessions` (`specs/ap/measure.md`
//! R8, R20, R21): reads `AP_CHECKS_LOG` (default `/var/lib/agent-platform/checks.jsonl`) from the
//! earlier of `--since` and the latest local `check_run.ended_at` minus one hour, and reads
//! completed GitHub Actions workflow runs and their jobs for every declared `trunk` repository
//! (host `github`, keyed by `external_id`), applying `record_check_run` under one `measure` actor.
use super::sessions::{cut, variable};
use crate::host::{Failure, System, args, digest, id};
use crate::run::parse_rfc3339;
use crate::store::{self, Actor};
use crate::watch::utc;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The default checks log (`specs/ap/check.md` R15, `specs/ap/measure.md` R20).
const CHECKS_LOG: &str = "/var/lib/agent-platform/checks.jsonl";
/// Lookback subtracted from the latest stored local `check_run.ended_at` (one hour, in seconds).
const CURSOR_LOOKBACK: u64 = 3_600;
/// Time bound for one `gh` API or PR list call (milliseconds).
const GH_TIMEOUT_MS: u64 = 120_000;
/// Maximum byte lengths of `record_check_run` string parameters in `ontology/work.schema.json`.
const MAX_COMMAND_BYTES: usize = 400;
const MAX_REASON_BYTES: usize = 100;
const MAX_REPORTED_BY_BYTES: usize = 40;
const MAX_REPOSITORY_BYTES: usize = 200;
const MAX_EVENT_BYTES: usize = 40;
const MAX_EXTERNAL_ID_BYTES: usize = 100;
const MAX_CONCLUSION_BYTES: usize = 40;
/// The `record_check_run` parameters the pass can send, compared with a stored `check_run`'s
/// properties of the same names (`specs/ap/measure.md` R29).
const SENT_FIELDS: [&str; 17] = [
    "host",
    "command",
    "exit_code",
    "duration_seconds",
    "lock_wait_seconds",
    "started_at",
    "ended_at",
    "reason",
    "reported_by",
    "repository",
    "head",
    "event",
    "external_id",
    "conclusion",
    "queued_seconds",
    "pull_request",
    "run_kind",
];
/// `jq` filter projecting only the fields R21 needs from `actions/runs`, keeping output small.
const RUNS_JQ: &str = ".workflow_runs[] | {id,name,event,conclusion,status,head_branch,head_sha,run_attempt,created_at,run_started_at,updated_at,pull_requests:[(.pull_requests // [])[] | {number}]}";
/// `jq` filter projecting only the fields R21 needs from `actions/runs/{id}/attempts/{n}/jobs`.
const JOBS_JQ: &str =
    ".jobs[] | {id,name,status,conclusion,head_sha,created_at,started_at,completed_at}";

#[derive(Default)]
pub(super) struct ChecksTally {
    pub read: u64,
    pub recorded: u64,
    pub already_applied: u64,
    pub unparsed: u64,
    pub failed: u64,
    pub local_recorded: u64,
    pub github_runs_recorded: u64,
    pub github_jobs_recorded: u64,
    pub deduped_in_pass: u64,
}

/// Store state read once before any effect of the pass (`specs/ap/measure.md` R8, R20, R21).
pub(super) struct ChecksStore {
    pub latest_local_end: Option<u64>,
    pub known_external_ids: BTreeSet<String>,
    pub repositories: Vec<String>,
    /// The digests of the sent fields of every stored `check_run` with an `external_id`, by that id
    /// (R29).
    pub held_by_external_id: BTreeMap<String, BTreeSet<String>>,
    /// The digests of the sent fields of every stored `check_run` without an `external_id` (R29).
    pub held_local: BTreeSet<String>,
}

/// One field's value as the comparison of R29 reads it: a reference by its type and native key
/// (the store may answer it with more members than the pass sends), anything else as it is.
fn held_value(v: &Value) -> Value {
    match v.get("native_key") {
        Some(key) => json!({"object_type": v["object_type"], "native_key": key}),
        None => v.clone(),
    }
}

/// The digest of the fields of R29 of a `record_check_run` parameter object or of a stored
/// `check_run`: each of `SENT_FIELDS` that is present and not null, in that order.
fn held_digest(fields: &Value) -> String {
    let mut held = Map::new();
    for name in SENT_FIELDS {
        match fields.get(name) {
            None | Some(Value::Null) => {}
            Some(v) => {
                held.insert(name.to_owned(), held_value(v));
            }
        }
    }
    digest(Value::Object(held).to_string().as_bytes())
}

/// Reads existing `check_run` objects (for R20's cursor and R21's held `external_id` set) and
/// declared `trunk` objects (for R21's repositories) before any effect of the pass (R8, R20, R21).
/// A store read failure ends the pass with R8's error.
pub(super) fn read_store(s: &mut impl System, st: Option<&str>) -> Result<ChecksStore, Failure> {
    let (runs, _) = store::search_every(s, st, "check_run", store::BULK_PAGE)?;
    let mut latest_local_end: Option<u64> = None;
    let mut known_external_ids = BTreeSet::new();
    let mut held_by_external_id: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut held_local = BTreeSet::new();
    for (_, f) in &runs {
        if let Some(ext) = f["external_id"].as_str().filter(|v| !v.is_empty()) {
            known_external_ids.insert(ext.to_owned());
            held_by_external_id
                .entry(ext.to_owned())
                .or_default()
                .insert(held_digest(f));
        } else {
            held_local.insert(held_digest(f));
            if let Some(end) = f["ended_at"].as_str().and_then(parse_rfc3339) {
                latest_local_end = Some(latest_local_end.map_or(end, |prev| prev.max(end)));
            }
        }
    }
    let (trunks, _) = store::search_every(s, st, "trunk", store::PAGE)?;
    let repositories: BTreeSet<String> = trunks
        .iter()
        .filter_map(|(_, f)| f["repository"].as_str())
        .filter(|r| !r.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(ChecksStore {
        latest_local_end,
        known_external_ids,
        repositories: repositories.into_iter().collect(),
        held_by_external_id,
        held_local,
    })
}

/// Rounds a non-negative finite number of seconds to the nearest whole second.
fn round_seconds(v: &Value) -> Option<i64> {
    let f = v.as_f64().filter(|x| x.is_finite() && *x >= 0.0)?;
    let r = f.round();
    if r > i64::MAX as f64 {
        return None;
    }
    Some(r as i64)
}

/// Whether `s` satisfies the schema value type `commit_or_digest` (40 or 64 lowercase hex digits).
fn is_commit_or_digest(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Whether a store apply failure is a `request_id_reused` refusal.
fn is_request_id_reused(f: &Failure) -> bool {
    f.code == "store_refused" && f.detail["code"] == "request_id_reused"
}

/// Builds the `record_check_run` parameters from one parsed `checks.jsonl` line object, given its
/// parsed `(start_epoch, end_epoch)`. Returns `None` when a required field is missing/malformed or
/// `command` is null/empty (counted `unparsed`, never applied).
fn params_of(o: &Map<String, Value>, start_epoch: u64, end_epoch: u64) -> Option<Value> {
    // `record_check_run.command` is required (`nonempty_text`, max 400 bytes), so null or an empty
    // array cannot be recorded without a command and is counted `unparsed`.
    let words = o.get("command")?.as_array()?;
    let mut joined = String::new();
    for (idx, w) in words.iter().enumerate() {
        let word = w.as_str()?;
        if idx > 0 {
            joined.push(' ');
        }
        joined.push_str(word);
    }
    let command = cut(&joined, MAX_COMMAND_BYTES);
    if command.is_empty() {
        return None;
    }

    let duration_seconds = match o.get("seconds") {
        None | Some(Value::Null) => i64::try_from(end_epoch.saturating_sub(start_epoch)).ok()?,
        Some(v) => round_seconds(v)?,
    };

    let mut p = json!({
        "command": command,
        "duration_seconds": duration_seconds,
        "started_at": utc(start_epoch),
        "ended_at": utc(end_epoch),
    });

    match o.get("host") {
        None | Some(Value::Null) => {}
        Some(Value::String(h)) if !h.is_empty() => {
            p["host"] = id("host", h);
        }
        _ => return None,
    }

    match o.get("exit") {
        None | Some(Value::Null) => {}
        Some(v) => {
            p["exit_code"] = json!(v.as_i64()?);
        }
    }

    match o.get("lock_wait_seconds") {
        None | Some(Value::Null) => {}
        Some(v) => {
            p["lock_wait_seconds"] = json!(round_seconds(v)?);
        }
    }

    match o.get("reason") {
        None | Some(Value::Null) => {}
        Some(Value::String(r)) if r.is_empty() => {}
        Some(Value::String(r)) => {
            p["reason"] = json!(cut(r, MAX_REASON_BYTES));
        }
        _ => return None,
    }

    match o.get("reported_by") {
        None | Some(Value::Null) => {}
        Some(Value::String(r)) if r.is_empty() => {}
        Some(Value::String(r)) => {
            p["reported_by"] = json!(cut(r, MAX_REPORTED_BY_BYTES));
        }
        _ => return None,
    }

    Some(p)
}

/// Reads the host policy file as JSON (`Value::Null` when absent, unreadable, or non-JSON).
fn policy_of(s: &impl System) -> Value {
    let file = s
        .policy_file()
        .and_then(|p| s.read(&p.to_string_lossy()).ok());
    file.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Runs `gh <argv>` for `repo` via `gate::call_gh` and returns stdout bytes on exit 0; any failure
/// returns `None` without failing the pass (`specs/ap/measure.md` R21).
fn gh_call(s: &mut impl System, policy: &Value, repo: &str, argv: &[&str]) -> Option<Vec<u8>> {
    let reply = crate::gate::call_gh(
        s,
        policy,
        Some(repo),
        &args(argv),
        &Value::Null,
        GH_TIMEOUT_MS,
    )
    .ok()?;
    reply.success.then_some(reply.stdout)
}

/// Parses a JSON stream (JSONL objects, JSON arrays of objects, or objects carrying `array_key`)
/// produced by `gh api --paginate` or `gh pr list`. Returns `None` on malformed JSON.
fn parse_objects(bytes: &[u8], array_key: &str) -> Option<Vec<Map<String, Value>>> {
    let mut out = Vec::new();
    for item in serde_json::Deserializer::from_slice(bytes).into_iter::<Value>() {
        match item.ok()? {
            Value::Array(arr) => {
                for v in arr {
                    if let Value::Object(m) = v {
                        out.push(m);
                    }
                }
            }
            Value::Object(mut m) => {
                if let Some(Value::Array(arr)) = m.remove(array_key) {
                    for v in arr {
                        if let Value::Object(inner) = v {
                            out.push(inner);
                        }
                    }
                } else {
                    out.push(m);
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Reads the pull-request `(headRefName, headRefOid) -> number` map for `repo` since `since_day`
/// (R21 fallback when a run's `pull_requests` array is empty).
fn fetch_pr_map(
    s: &mut impl System,
    policy: &Value,
    repo: &str,
    since_day: &str,
) -> BTreeMap<(String, String), i64> {
    let search = format!("updated:>={since_day}");
    let Some(bytes) = gh_call(
        s,
        policy,
        repo,
        &[
            "pr",
            "list",
            "-R",
            repo,
            "--state",
            "all",
            "--limit",
            "300",
            "--search",
            &search,
            "--json",
            "number,headRefName,headRefOid",
        ],
    ) else {
        return BTreeMap::new();
    };
    let Some(prs) = parse_objects(&bytes, "pull_requests") else {
        return BTreeMap::new();
    };
    let mut map = BTreeMap::new();
    for pr in prs {
        let Some(num) = pr.get("number").and_then(Value::as_i64) else {
            continue;
        };
        let Some(br) = pr.get("headRefName").and_then(Value::as_str) else {
            continue;
        };
        let Some(sha) = pr.get("headRefOid").and_then(Value::as_str) else {
            continue;
        };
        if !br.is_empty() && !sha.is_empty() {
            map.entry((br.to_owned(), sha.to_ascii_lowercase()))
                .or_insert(num);
        }
    }
    map
}

/// Extracts the first positive PR number from a workflow run's `pull_requests` array, if present.
fn run_pull_request_array(r: &Map<String, Value>) -> Option<i64> {
    r.get("pull_requests")?
        .as_array()?
        .iter()
        .find_map(|pr| pr.get("number").and_then(Value::as_i64))
}

/// Inputs for building `record_check_run` parameters for one GitHub Actions workflow run or job.
struct GithubRow<'a> {
    command_raw: Option<&'a str>,
    fallback_command: &'a str,
    started_epoch: u64,
    ended_epoch: u64,
    queued_seconds: Option<i64>,
    repo: &'a str,
    head_sha: Option<&'a str>,
    event: Option<&'a str>,
    external_id: &'a str,
    conclusion: Option<&'a str>,
    pull_request: Option<i64>,
    run_kind: &'a str,
}

/// Shared store context and counters for `checks.jsonl` and GitHub Actions ingests.
struct IngestCtx<'a> {
    st: Option<&'a str>,
    actor: &'a Actor<'a>,
    tally: ChecksTally,
    failed: &'a mut BTreeMap<String, u64>,
    /// The sent fields the store held before the pass (R29), plus rows recorded in this pass.
    held_by_external_id: &'a mut BTreeMap<String, BTreeSet<String>>,
    held_local: &'a mut BTreeSet<String>,
    /// Rows newly recorded during this pass (to report in-pass dedupe separately from pre-existing).
    seen_local_in_pass: BTreeSet<String>,
}

/// Builds `record_check_run` parameters for one completed GitHub Actions workflow run attempt or
/// job (`specs/ap/measure.md` R21).
fn github_params(row: &GithubRow<'_>) -> Option<Value> {
    let name = row
        .command_raw
        .filter(|s| !s.is_empty())
        .unwrap_or(row.fallback_command);
    let command = cut(name, MAX_COMMAND_BYTES);
    if command.is_empty() {
        return None;
    }
    let duration_seconds = i64::try_from(row.ended_epoch.saturating_sub(row.started_epoch)).ok()?;
    let mut p = json!({
        "host": id("host", "github"),
        "command": command,
        "duration_seconds": duration_seconds,
        "started_at": utc(row.started_epoch),
        "ended_at": utc(row.ended_epoch),
        "repository": cut(row.repo, MAX_REPOSITORY_BYTES),
        "external_id": cut(row.external_id, MAX_EXTERNAL_ID_BYTES),
        "run_kind": row.run_kind,
    });
    if let Some(q) = row.queued_seconds {
        p["queued_seconds"] = json!(q);
    }
    if let Some(sha) = row.head_sha {
        let lower = sha.to_ascii_lowercase();
        if is_commit_or_digest(&lower) {
            p["head"] = json!(lower);
        }
    }
    if let Some(ev) = row.event.filter(|s| !s.is_empty()) {
        p["event"] = json!(cut(ev, MAX_EVENT_BYTES));
    }
    if let Some(c) = row.conclusion.filter(|s| !s.is_empty()) {
        p["conclusion"] = json!(cut(c, MAX_CONCLUSION_BYTES));
    }
    if let Some(pr) = row.pull_request {
        p["pull_request"] = json!(pr);
    }
    Some(p)
}

/// Applies one GitHub Actions `record_check_run` row. A row whose `external_id` the store held
/// before the pass with the same sent fields is not sent and counts `already_applied` (R29); one
/// it held with other fields goes under request id `measure-gh-<first 32 hex of
/// SHA-256(external_id, newline, the fields' digest)>`, and one it did not hold under
/// `measure-gh-<first 32 hex of SHA-256(external_id)>`. Returns `true` when the row is now held
/// (`applied`, `already_applied`, not sent, or `request_id_reused` for an `external_id` already
/// held).
fn apply_github_row(
    s: &mut impl System,
    ctx: &mut IngestCtx<'_>,
    external_id: &str,
    run_kind: &str,
    params: Value,
    known_external_ids: &mut BTreeSet<String>,
) -> bool {
    let fields = held_digest(&params);
    let rid = match ctx.held_by_external_id.get(external_id) {
        Some(held) => {
            if held.contains(&fields) {
                ctx.tally.already_applied += 1;
                return true;
            }
            let changed = format!("{external_id}\n{fields}");
            format!("measure-gh-{}", &digest(changed.as_bytes())[..32])
        }
        None => format!("measure-gh-{}", &digest(external_id.as_bytes())[..32]),
    };
    match store::unit_action(s, ctx.st, ctx.actor, "record_check_run", rid, params) {
        Ok(a) if a.outcome == "applied" => {
            ctx.tally.recorded += 1;
            if run_kind == "job" {
                ctx.tally.github_jobs_recorded += 1;
            } else {
                ctx.tally.github_runs_recorded += 1;
            }
            known_external_ids.insert(external_id.to_owned());
            ctx.held_by_external_id
                .entry(external_id.to_owned())
                .or_default()
                .insert(fields);
            true
        }
        Ok(_) => {
            ctx.tally.already_applied += 1;
            known_external_ids.insert(external_id.to_owned());
            ctx.held_by_external_id
                .entry(external_id.to_owned())
                .or_default()
                .insert(fields);
            true
        }
        Err(e) if is_request_id_reused(&e) && known_external_ids.contains(external_id) => {
            ctx.tally.already_applied += 1;
            true
        }
        Err(_) => {
            ctx.tally.failed += 1;
            *ctx.failed.entry("record_check_run".into()).or_default() += 1;
            false
        }
    }
}

/// Ingests `checks.jsonl` lines whose `end` is at or after the earlier of `since_epoch` and
/// `latest_end - 1 hour` (`since_epoch` when `latest_end` is `None`). Absent or unreadable log is
/// zero lines and no failure; refused applies increment `failed["record_check_run"]`.
fn ingest_log(
    s: &mut impl System,
    ctx: &mut IngestCtx<'_>,
    since_epoch: u64,
    latest_end: Option<u64>,
) {
    let path = variable(s, "AP_CHECKS_LOG").unwrap_or_else(|| CHECKS_LOG.into());
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let cursor = match latest_end {
        Some(latest) => since_epoch.min(latest.saturating_sub(CURSOR_LOOKBACK)),
        None => since_epoch,
    };
    for raw in String::from_utf8_lossy(&bytes).lines() {
        ctx.tally.read += 1;
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(raw) else {
            ctx.tally.unparsed += 1;
            continue;
        };
        let (Some(start_epoch), Some(end_epoch)) = (
            o.get("start")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339),
            o.get("end").and_then(Value::as_str).and_then(parse_rfc3339),
        ) else {
            ctx.tally.unparsed += 1;
            continue;
        };
        if end_epoch < cursor {
            continue;
        }
        let Some(p) = params_of(&o, start_epoch, end_epoch) else {
            ctx.tally.unparsed += 1;
            continue;
        };
        // A run the store already holds (or this pass already recorded) with these fields is not
        // sent again (R29).
        let digest_p = held_digest(&p);
        if ctx.held_local.contains(&digest_p) {
            ctx.tally.already_applied += 1;
            if ctx.seen_local_in_pass.contains(&digest_p) {
                ctx.tally.deduped_in_pass += 1;
            }
            continue;
        }
        let rid = format!("measure-check-{}", &digest(raw.as_bytes())[..32]);
        match store::unit_action(s, ctx.st, ctx.actor, "record_check_run", rid, p) {
            Ok(a) if a.outcome == "applied" => {
                ctx.tally.recorded += 1;
                ctx.tally.local_recorded += 1;
                ctx.held_local.insert(digest_p.clone());
                ctx.seen_local_in_pass.insert(digest_p);
            }
            Ok(_) => {
                ctx.tally.already_applied += 1;
                ctx.held_local.insert(digest_p.clone());
                ctx.seen_local_in_pass.insert(digest_p);
            }
            Err(_) => {
                ctx.tally.failed += 1;
                *ctx.failed.entry("record_check_run".into()).or_default() += 1;
            }
        }
    }
}

/// Ingests completed GitHub Actions workflow runs and their jobs for each repository of the
/// declared trunks (`specs/ap/measure.md` R21).
fn ingest_github(
    s: &mut impl System,
    ctx: &mut IngestCtx<'_>,
    since_day: &str,
    known_external_ids: &mut BTreeSet<String>,
    repositories: &[String],
) {
    let policy = policy_of(s);
    for repo in repositories {
        let endpoint = format!("repos/{repo}/actions/runs?created=>={since_day}&per_page=100");
        let Some(bytes) = gh_call(
            s,
            &policy,
            repo,
            &["api", "--paginate", &endpoint, "--jq", RUNS_JQ],
        ) else {
            continue;
        };
        let Some(runs) = parse_objects(&bytes, "workflow_runs") else {
            continue;
        };
        let mut pr_map: Option<BTreeMap<(String, String), i64>> = None;
        for run in &runs {
            // Runs not yet completed are skipped (R21).
            if run.get("status").and_then(Value::as_str) != Some("completed") {
                continue;
            }
            let Some(run_id) = run.get("id").and_then(Value::as_u64) else {
                ctx.tally.read += 1;
                ctx.tally.unparsed += 1;
                continue;
            };
            let attempt = run
                .get("run_attempt")
                .and_then(Value::as_u64)
                .filter(|&a| a >= 1)
                .unwrap_or(1);
            let run_ext_id = cut(&format!("run:{run_id}/{attempt}"), MAX_EXTERNAL_ID_BYTES);
            let created_epoch = run
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339);
            let started_epoch = run
                .get("run_started_at")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339)
                .or(created_epoch);
            let ended_epoch = run
                .get("updated_at")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339);
            let (Some(run_start), Some(run_end)) = (started_epoch, ended_epoch) else {
                ctx.tally.read += 1;
                ctx.tally.unparsed += 1;
                continue;
            };
            let event = run.get("event").and_then(Value::as_str);
            let head_branch = run.get("head_branch").and_then(Value::as_str);
            let head_sha = run.get("head_sha").and_then(Value::as_str);
            let mut pr_num = run_pull_request_array(run);
            if pr_num.is_none()
                && event == Some("pull_request")
                && let (Some(br), Some(sha)) = (head_branch, head_sha)
                && !br.is_empty()
                && !sha.is_empty()
            {
                let map = pr_map.get_or_insert_with(|| fetch_pr_map(s, &policy, repo, since_day));
                pr_num = map.get(&(br.to_owned(), sha.to_ascii_lowercase())).copied();
            }
            let queued_seconds = if attempt == 1 {
                created_epoch.and_then(|c| i64::try_from(run_start.saturating_sub(c)).ok())
            } else {
                None
            };
            let Some(run_params) = github_params(&GithubRow {
                command_raw: run.get("name").and_then(Value::as_str),
                fallback_command: "workflow",
                started_epoch: run_start,
                ended_epoch: run_end,
                queued_seconds,
                repo,
                head_sha,
                event,
                external_id: &run_ext_id,
                conclusion: run.get("conclusion").and_then(Value::as_str),
                pull_request: pr_num,
                run_kind: "run",
            }) else {
                ctx.tally.read += 1;
                ctx.tally.unparsed += 1;
                continue;
            };

            // Jobs are read only for runs the store does not hold yet, and are recorded before
            // the run itself so a run is held only once all of its jobs are (R21).
            if !known_external_ids.contains(&run_ext_id) {
                let jobs_ep = format!(
                    "repos/{repo}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100"
                );
                let Some(job_bytes) = gh_call(
                    s,
                    &policy,
                    repo,
                    &["api", "--paginate", &jobs_ep, "--jq", JOBS_JQ],
                ) else {
                    continue;
                };
                let Some(jobs) = parse_objects(&job_bytes, "jobs") else {
                    continue;
                };
                if jobs
                    .iter()
                    .any(|j| j.get("status").and_then(Value::as_str) != Some("completed"))
                {
                    continue;
                }
                let mut all_jobs_ok = true;
                for job in &jobs {
                    ctx.tally.read += 1;
                    let Some(job_id) = job.get("id").and_then(Value::as_u64) else {
                        ctx.tally.unparsed += 1;
                        continue;
                    };
                    let job_ext_id = cut(&format!("job:{job_id}"), MAX_EXTERNAL_ID_BYTES);
                    let job_created = job
                        .get("created_at")
                        .and_then(Value::as_str)
                        .and_then(parse_rfc3339);
                    let job_start = job
                        .get("started_at")
                        .and_then(Value::as_str)
                        .and_then(parse_rfc3339)
                        .or(job_created)
                        .unwrap_or(run_start);
                    let job_end = job
                        .get("completed_at")
                        .and_then(Value::as_str)
                        .and_then(parse_rfc3339)
                        .unwrap_or(job_start);
                    let job_queued =
                        job_created.and_then(|c| i64::try_from(job_start.saturating_sub(c)).ok());
                    let job_head = job
                        .get("head_sha")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .or(head_sha);
                    let Some(job_params) = github_params(&GithubRow {
                        command_raw: job.get("name").and_then(Value::as_str),
                        fallback_command: "job",
                        started_epoch: job_start,
                        ended_epoch: job_end,
                        queued_seconds: job_queued,
                        repo,
                        head_sha: job_head,
                        event,
                        external_id: &job_ext_id,
                        conclusion: job.get("conclusion").and_then(Value::as_str),
                        pull_request: pr_num,
                        run_kind: "job",
                    }) else {
                        ctx.tally.unparsed += 1;
                        continue;
                    };
                    if !apply_github_row(s, ctx, &job_ext_id, "job", job_params, known_external_ids)
                    {
                        all_jobs_ok = false;
                    }
                }
                if !all_jobs_ok {
                    continue;
                }
            }

            ctx.tally.read += 1;
            apply_github_row(s, ctx, &run_ext_id, "run", run_params, known_external_ids);
        }
    }
}

/// Runs both the `checks.jsonl` ingest (R20) and the GitHub Actions ingest (R21) using this
/// module's single `measure` actor (`crates/ap/tests/roles.rs`).
pub(super) fn ingest(
    s: &mut impl System,
    st: Option<&str>,
    actor_session: &str,
    since_day: &str,
    since_epoch: u64,
    store: &mut ChecksStore,
    failed: &mut BTreeMap<String, u64>,
) -> ChecksTally {
    let actor = Actor {
        agent: "ap-measure",
        session: actor_session,
        role: "measure",
    };
    let mut ctx = IngestCtx {
        st,
        actor: &actor,
        tally: ChecksTally::default(),
        failed,
        held_by_external_id: &mut store.held_by_external_id,
        held_local: &mut store.held_local,
        seen_local_in_pass: BTreeSet::new(),
    };
    ingest_log(s, &mut ctx, since_epoch, store.latest_local_end);
    ingest_github(
        s,
        &mut ctx,
        since_day,
        &mut store.known_external_ids,
        &store.repositories,
    );
    ctx.tally
}

#[cfg(test)]
mod tests {
    use super::{gh_call, policy_of};
    use crate::host::{Answer, Reply, System};
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    type EnvCall = (String, Vec<String>, Value, Vec<(String, String)>);

    struct FakeChecksSys {
        policy_path: Option<PathBuf>,
        files: BTreeMap<String, Vec<u8>>,
        env_calls: Vec<EnvCall>,
        stdout: Vec<u8>,
    }

    impl System for FakeChecksSys {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            self.env_calls
                .push((program.into(), args.to_vec(), input.clone(), vec![]));
            Ok(Reply {
                success: true,
                exit: Some(0),
                bytes: self.stdout.clone(),
                stdout: self.stdout.clone(),
            })
        }

        fn call_env(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            _ms: u64,
            env: &[(&str, &str)],
        ) -> Answer {
            self.env_calls.push((
                program.into(),
                args.to_vec(),
                input.clone(),
                env.iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            ));
            Ok(Reply {
                success: true,
                exit: Some(0),
                bytes: self.stdout.clone(),
                stdout: self.stdout.clone(),
            })
        }

        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }

        fn policy_file(&self) -> Option<PathBuf> {
            self.policy_path.clone()
        }
    }

    #[test]
    fn gh_call_injects_stage_token_and_fails_closed() {
        let token = format!("github_pat_{}", "m".repeat(30));
        let policy_path = "/etc/agent-platform/policy.json";
        let token_path = "/secrets/widgets.token";
        let policy_json = json!({
            "units": {
                "github": {
                    "stage_tokens": {
                        "owner/widgets": token_path
                    }
                }
            }
        });
        let mut s = FakeChecksSys {
            policy_path: Some(PathBuf::from(policy_path)),
            files: BTreeMap::from([
                (
                    policy_path.into(),
                    serde_json::to_vec(&policy_json).unwrap(),
                ),
                (token_path.into(), format!("{token}\n").into_bytes()),
            ]),
            env_calls: vec![],
            stdout: br#"{"workflow_runs":[]}"#.to_vec(),
        };
        let policy = policy_of(&s);
        let out = gh_call(
            &mut s,
            &policy,
            "owner/widgets",
            &["api", "repos/owner/widgets/actions/runs"],
        )
        .expect("mapped token succeeds");
        assert_eq!(out, br#"{"workflow_runs":[]}"#);
        assert_eq!(s.env_calls.len(), 1);
        assert_eq!(s.env_calls[0].0, "gh");
        assert_eq!(s.env_calls[0].3, vec![("GH_TOKEN".into(), token.clone())]);
        assert!(!s.env_calls[0].1.iter().any(|w| w.contains(&token)));

        // Unreadable token fails closed with zero gh calls.
        s.files.remove(token_path);
        s.env_calls.clear();
        assert!(
            gh_call(
                &mut s,
                &policy,
                "owner/widgets",
                &["api", "repos/owner/widgets/actions/runs"]
            )
            .is_none()
        );
        assert!(s.env_calls.is_empty());

        // Malformed token fails closed with zero gh calls.
        let bad = format!("gho_{}", "x".repeat(36));
        s.files.insert(token_path.into(), bad.into_bytes());
        assert!(
            gh_call(
                &mut s,
                &policy,
                "owner/widgets",
                &["api", "repos/owner/widgets/actions/runs"]
            )
            .is_none()
        );
        assert!(s.env_calls.is_empty());

        // Unmapped repository delegates with empty env.
        assert!(
            gh_call(
                &mut s,
                &policy,
                "owner/other",
                &["api", "repos/owner/other/actions/runs"]
            )
            .is_some()
        );
        assert_eq!(s.env_calls.len(), 1);
        assert!(s.env_calls[0].3.is_empty());
    }
}
