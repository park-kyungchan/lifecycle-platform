//! The merge train (`specs/ap/merge.md`): `ap merge request|run|status|withdraw|approve|break-glass`.
//!
//! `ap merge request` validates a pull request and its newest closed accepting packet review,
//! applies `request_merge`, and starts `ap-merge@<key>.service` best-effort for a plain trunk key.
//! `ap merge run` without a flag is the dispatcher: it reads the open merges once and starts
//! `ap-merge@<key>.service` without waiting for each trunk that has one, then queues the accepted
//! heads that are ready and that nobody queued (R26). `ap merge run --trunk <key>`
//! serves one merge of that trunk under a lock file of its own (derived from `AP_MERGE_LOCK`,
//! default `/var/lib/agent-platform/merge.lock`, and the trunk's key) and exits 13 when another
//! merge waits first after it closed so systemd restarts it. It builds deterministic merge
//! candidates via `accept::merge_tree_kept` and `git commit-tree`, runs required checks, applies
//! `permit_landing`, lands without bypass or force push, reads the real branch back before
//! `close_merge`, runs `merge_unit`, starts `ap-deliver.service` best-effort, and recovers started
//! merges across restarts.
mod break_glass;
mod github;

use crate::accept::{self, MergeTree, Tree};
use crate::host::{
    Answer, Failure, Host, LIMIT, System, args, digest, error, fail, id, new_session_id,
    print_json, refusal_json, require, text,
};
use crate::policy;
use crate::review::{self, GIT_SAFE};
use crate::store::{
    self, Actor, Found, Seen, at,
    work::{
        Id, actions,
        interfaces::SubjectRef,
        objects,
        values::{
            CommitOrDigest, FindingKind, FindingSeverity, MergeMode, MergeOutcome, NonemptyText,
        },
    },
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    process::ExitCode,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use github::{CheckOutcome, PullRequest};

const DEFAULT_LOCK: &str = "/var/lib/agent-platform/merge.lock";
const DEFAULT_REQUESTS_LOG: &str = "/var/lib/agent-platform/merge-requests.jsonl";
const ENV_BIN: &str = "/usr/bin/env";
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const DEFAULT_HOME: &str = "/nonexistent";
/// The detector of the finding the train opens when its post of `lead-review` fails (R22).
const LEAD_REVIEW_POST_FAILED: &str = "lead_review_post_failed";
const MAX_START_RETRIES: usize = 5;
/// R26: how old an accepting review may be that queues its head, how many heads one pass of the
/// dispatcher asks GitHub about, and after how long it begins no further one.
const READY_WINDOW: u64 = 7 * 86_400;
const READY_PER_PASS: usize = 10;
const READY_TIME: Duration = Duration::from_secs(60);
/// The values one `in` filter of the engine may hold (engine `filter_too_large`).
const IN_VALUES: usize = 100;

const REQUEST_MEMBERS: [&str; 7] = [
    "repository",
    "pull_request",
    "head",
    "agent",
    "session",
    "unit",
    "intent",
];
const WITHDRAW_MEMBERS: [&str; 3] = ["merge", "agent", "session"];
const APPROVE_MEMBERS: [&str; 4] = ["merge", "agent", "session", "reason"];

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);
static RID_SEQ: AtomicU64 = AtomicU64::new(0);

/// Exit codes of `ap merge` (`specs/ap/merge.md` R1, R2, R3):
/// 0 done/busy/queued, 2 usage/invalid_input, 10 refusal, 11 run tried and none landed,
/// 12 external/dispatch failure, 13 run --trunk closed with another merge waiting.
fn refusal_status(f: &Failure) -> u8 {
    match f.code {
        "usage" | "invalid_input" | "policy_invalid" | "input_too_large" | "io_error" => 2,
        "git_failed"
        | "process_failed"
        | "store_answer_unreadable"
        | "store_answer_unqualified"
        | "post_failed"
        | "finding_failed" => 12,
        _ => 10,
    }
}

fn store_refusal(f: Failure) -> Failure {
    if f.code == store::REFUSED {
        let code = store::code(&f);
        Failure {
            code: leak_or_static_store_code(&code),
            field: f.field,
            detail: f.detail,
        }
    } else {
        f
    }
}

/// Maps well-known store refusal codes to `'static` strings so `{"error":{"code":...}}` prints the
/// exact store code (`specs/ap/merge.md` R2, R13).
fn leak_or_static_store_code(code: &str) -> &'static str {
    match code {
        "merge_open" => "merge_open",
        "already_landed" => "already_landed",
        "held" => "held",
        "unit_held" => "unit_held",
        "unit_not_accepted" => "unit_not_accepted",
        "not_approved" => "not_approved",
        "head_not_reviewed" => "head_not_reviewed",
        "unit_intent_required" => "unit_intent_required",
        "review_same_family" => "review_same_family",
        "review_not_accepting" => "review_not_accepting",
        "unknown_trunk" => "unknown_trunk",
        "trunk_busy" => "trunk_busy",
        "base_moved" => "base_moved",
        "not_first" => "not_first",
        "overlap_needs_approval" => "overlap_needs_approval",
        "approval_not_the_leads" => "approval_not_the_leads",
        "merge_not_queued" => "merge_not_queued",
        "merge_not_started" => "merge_not_started",
        "not_the_requester" => "not_the_requester",
        "not_the_train" => "not_the_train",
        "not_granted" => "not_granted",
        "role_not_admitted" => "role_not_admitted",
        "unavailable" => "unavailable",
        "revision_conflict" => "revision_conflict",
        "word_not_granted" => "word_not_granted",
        "word_other_act" => "word_other_act",
        "word_other_target" => "word_other_target",
        _ => store::REFUSED,
    }
}

fn hex40(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn valid_repo(repository: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with(['-', '@', '.'])
            && p.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    let parts: Vec<&str> = repository.split('/').collect();
    parts.len() == 2 && parts.iter().all(|p| part(p))
}

fn nonempty_text(v: &Value, key: &str, max: usize) -> Result<String, Failure> {
    let s = text(v, key)?;
    require!(
        s.len() <= max && !s.trim().is_empty() && !s.chars().any(char::is_control)
            => "invalid_input",
        key
    );
    Ok(s.to_owned())
}

fn optional_key(v: &Value, key: &str) -> Result<Option<String>, Failure> {
    let Some(val) = v.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let s = nonempty_text(v, key, 200)?;
    require!(!s.contains(char::is_whitespace) => "invalid_input", key);
    Ok(Some(s))
}

fn env_var(s: &impl System, key: &str) -> Option<String> {
    s.environment()
        .into_iter()
        .rev()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| v)
}

fn caller_role(s: &impl System) -> String {
    env_var(s, "ONT_ROLE").unwrap_or_else(|| "lead".to_owned())
}

fn lock_path(s: &impl System) -> String {
    env_var(s, "AP_MERGE_LOCK").unwrap_or_else(|| DEFAULT_LOCK.to_owned())
}

fn requests_log_path(s: &impl System) -> String {
    env_var(s, "AP_MERGE_REQUESTS_LOG").unwrap_or_else(|| DEFAULT_REQUESTS_LOG.to_owned())
}

fn new_rid(s: &impl System, prefix: &str) -> String {
    if let Ok(uuid) = new_session_id(s) {
        return format!("{prefix}-{uuid}");
    }
    let seq = RID_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let h = digest(format!("{prefix}-{}-{nanos}-{seq}", std::process::id()).as_bytes());
    format!("{prefix}-{}", &h[..24])
}

fn wall_secs(s: &impl System) -> u64 {
    s.wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Parses an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SS[.fff]Z`) into Unix seconds.
fn parse_utc_secs(ts: &str) -> Option<u64> {
    let ts = ts.strip_suffix('Z')?;
    let (date, time) = ts.split_once('T')?;
    let time = time.split('.').next()?;
    let mut dp = date.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut tp = time.split(':');
    let hour: u64 = tp.next()?.parse().ok()?;
    let min: u64 = tp.next()?.parse().ok()?;
    let sec: u64 = tp.next()?.parse().ok()?;
    if tp.next().is_some() || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Howard Hinnant's civil_from_days inverse (days since 1970-01-01).
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + min * 60 + sec)
}

fn clamp_detail(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        if out.len() + ch.len_utf8() > 100 {
            break;
        }
        out.push(ch);
    }
    out
}

/// Whether a trunk key may be used verbatim as the instance of `ap-merge@<key>.service`
/// (only ASCII letters, digits, `_`, `.` and `-`).
fn valid_instance_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn trunk_unit(key: &str) -> String {
    format!("ap-merge@{key}.service")
}

fn start_service_best_effort(s: &mut impl System, service: &str) -> &'static str {
    match s.call(
        "systemctl",
        &args(&["start", "--no-block", service]),
        &Value::Null,
        15_000,
    ) {
        Ok(r) if r.success => "started",
        _ => "not_started",
    }
}

fn start_trunk_best_effort(s: &mut impl System, trunk_key: &str) -> &'static str {
    if !valid_instance_key(trunk_key) {
        return "not_started";
    }
    start_service_best_effort(s, &trunk_unit(trunk_key))
}

/// Checks that `repository` is listed in the host policy's `repositories` object (`specs/ap/merge.md` R2).
fn verify_policy_repository(s: &impl System, repository: &str) -> Result<(), Failure> {
    let policy = crate::policy::policy(s)?;
    let Some(policy) = policy else {
        return Err(error("invalid_input", "repository"));
    };
    let Some(repos) = policy.get("repositories").and_then(Value::as_object) else {
        return Err(error("invalid_input", "repository"));
    };
    if policy::member_of(repos, repository).is_none() {
        return Err(error("invalid_input", "repository"));
    }
    Ok(())
}

/// Returns the newest closed `packet` review of `(repository, pull_request, head)` in the store
/// (`specs/ap/merge.md` R2, R4), or `None` if there is none.
fn newest_closed_packet_review(
    s: &mut impl System,
    store: Option<&str>,
    repository: &str,
    pull_request: u64,
    head: &str,
) -> Result<Option<Found>, Failure> {
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let found = store::search_bulk(
        s,
        store,
        "review",
        vec![
            eq("kind", json!("packet")),
            eq("head", json!(head)),
            eq("status", json!("closed")),
        ],
    )?;
    let chosen = found
        .into_iter()
        .filter(|(_, f)| {
            f["repository"]
                .as_str()
                .is_some_and(|r| r == repository || policy::same_repository(r, repository))
                && f["pull_request"].as_u64() == Some(pull_request)
        })
        .max_by(|(k1, f1), (k2, f2)| {
            let t1 = f1["closed_at"].as_str().unwrap_or("");
            let t2 = f2["closed_at"].as_str().unwrap_or("");
            (t1, k1.as_str()).cmp(&(t2, k2.as_str()))
        });
    Ok(chosen)
}

/// Searches for a declared trunk of `repository`.
fn find_trunk_for_repo(
    s: &mut impl System,
    store: Option<&str>,
    repository: &str,
) -> Result<Option<Found>, Failure> {
    let trunks = store::search_bulk(
        s,
        store,
        "trunk",
        vec![json!({"eq": ["repository", repository]})],
    )?;
    Ok(trunks.into_iter().next())
}

/// Computes the 1-based position of `merge_key` among open merges (`started`, then `queued` by
/// `(queued_at, native_key)`) of `trunk_key`.
fn queue_position(
    s: &mut impl System,
    store: Option<&str>,
    trunk_key: &str,
    merge_key: &str,
) -> Result<usize, Failure> {
    let mut open = open_merges_of_trunk(s, store, trunk_key)?;
    sort_open_merges(&mut open);
    Ok(open
        .iter()
        .position(|(k, _)| k == merge_key)
        .map_or(1, |i| i + 1))
}

fn open_merges_of_trunk(
    s: &mut impl System,
    store: Option<&str>,
    trunk_key: &str,
) -> Result<Vec<Found>, Failure> {
    let trunk_id = id("trunk", trunk_key);
    let mut out = store::search_bulk(
        s,
        store,
        "merge",
        vec![
            json!({"eq": ["trunk", trunk_id]}),
            json!({"in": ["status", ["queued", "started"]]}),
        ],
    )?;
    sort_open_merges(&mut out);
    Ok(out)
}

fn sort_open_merges(merges: &mut [Found]) {
    merges.sort_by(|(k1, f1), (k2, f2)| {
        let rank = |f: &Value| usize::from(f["status"] != "started");
        let t1 = f1["queued_at"].as_str().unwrap_or("");
        let t2 = f2["queued_at"].as_str().unwrap_or("");
        (rank(f1), t1, k1.as_str()).cmp(&(rank(f2), t2, k2.as_str()))
    });
}

// ---- Subcommand: request (R2) ------------------------------------------------------------------

fn execute_request(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> Result<(Value, u8), Failure> {
    let role = caller_role(s);
    let mut result = request(s, store, r, &role, false);
    record_request(s, r, &result);
    // The answer names the one call that waits for the pull request (`specs/ap/status.md` R61).
    if let (Ok((v, _)), Some(n), Some(repository)) = (
        &mut result,
        r["pull_request"].as_u64(),
        r["repository"].as_str(),
    ) {
        v["wait"] = json!(format!("ap status --wait --pr {n} --repo {repository}"));
    }
    result
}

/// R21: appends one line to the ledger of requests for a request that passed input validation.
/// Best effort: a line that cannot be written is said on standard error and changes nothing else.
/// The line holds no `detail` (it may carry the hosting service's reply).
fn record_request(s: &impl System, r: &Value, result: &Result<(Value, u8), Failure>) {
    let (outcome, field, merge) = match result {
        Ok((v, _)) => ("queued", Value::Null, v["merge"].clone()),
        Err(f) if f.code == "invalid_input" => return,
        Err(f) => (
            f.code,
            Some(f.field.as_str())
                .filter(|x| !x.is_empty())
                .map_or(Value::Null, Value::from),
            Value::Null,
        ),
    };
    let line = json!({
        "at": crate::run::stamp(s.wall()),
        "repository": r["repository"],
        "pull_request": r["pull_request"],
        "head": r["head"],
        "agent": r["agent"],
        "session": r["session"],
        "outcome": outcome,
        "field": field,
        "merge": merge,
    });
    let written = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(requests_log_path(s))
        .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
    if written.is_err() {
        let _ = writeln!(
            std::io::stderr(),
            "{}",
            json!({"warning": "merge_requests_log_unwritable"})
        );
    }
}

/// R20, R21: the `(repository, outcome)` of the ledger lines at or after `since`; None when the
/// ledger cannot be read (unknown is not zero).
fn read_requests(s: &impl System, since: u64) -> Option<Vec<(String, String)>> {
    let bytes = s.read(&requests_log_path(s)).ok()?;
    Some(
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|l| {
                let v: Value = serde_json::from_str(l).ok()?;
                parse_utc_secs(v["at"].as_str()?).filter(|t| *t >= since)?;
                Some((
                    v["repository"].as_str()?.to_owned(),
                    v["outcome"].as_str()?.to_owned(),
                ))
            })
            .collect(),
    )
}

/// R20: the requests of one repository's trunk, `null` when the ledger was not read.
fn requests_summary(ledger: Option<&[(String, String)]>, repository: &str) -> Value {
    let Some(ledger) = ledger else {
        return Value::Null;
    };
    let mut queued = 0_u64;
    let mut refused: BTreeMap<&str, u64> = BTreeMap::new();
    for (_, outcome) in ledger.iter().filter(|(r, _)| r == repository) {
        if outcome == "queued" {
            queued += 1;
        } else {
            *refused.entry(outcome).or_default() += 1;
        }
    }
    json!({"queued": queued, "refused": refused})
}

/// Core of `ap merge request` (`specs/ap/merge.md` R2) and of the dispatcher's queueing (R26), with
/// an explicit store role. `unattended` is the dispatcher's form: it also refuses a `draft`, and
/// it validates `request_merge` before it applies it, because the engine records each refused apply
/// and the dispatcher would repeat a refusal every minute.
fn request(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
    role: &str,
    unattended: bool,
) -> Result<(Value, u8), Failure> {
    let obj = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    if let Some(k) = obj.keys().find(|k| !REQUEST_MEMBERS.contains(&k.as_str())) {
        return Err(error("invalid_input", k));
    }
    let repository = nonempty_text(r, "repository", 200)?;
    require!(valid_repo(&repository) => "invalid_input", "repository");
    let pull_request = r["pull_request"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| error("invalid_input", "pull_request"))?;
    let head = text(r, "head")?;
    require!(hex40(head) => "invalid_input", "head");
    let agent = nonempty_text(r, "agent", 200)?;
    let session = nonempty_text(r, "session", 200)?;
    let unit = optional_key(r, "unit")?;
    let intent = optional_key(r, "intent")?;

    // Check repository is mapped in host policy before any store or hosting-service call.
    verify_policy_repository(s, &repository)?;

    // Read pull request on GitHub (R2).
    let pr = github::read_pr(s, &repository, pull_request)?;
    if pr.state != "OPEN" {
        return Err(fail("closed", "pull_request", json!({"state": pr.state})));
    }
    if unattended && pr.is_draft {
        return Err(error("draft", "pull_request"));
    }
    if pr.is_cross_repository {
        return Err(error("cross_repository", "pull_request"));
    }
    if pr.head_oid != head {
        return Err(fail("head_differs", "head", json!({"head": pr.head_oid})));
    }
    if pr.head_ref.is_empty() || pr.head_ref.len() > 200 {
        return Err(fail("process_failed", "gh", json!("invalid_head_branch")));
    }
    let unresolved = github::count_unresolved_threads(s, &repository, pull_request)?;
    if unresolved > 0 {
        return Err(fail(
            "unresolved_review_threads",
            "pull_request",
            json!({"unresolved": unresolved}),
        ));
    }

    // Check PR base against the declared trunk branch (or fall through to store's unknown_trunk).
    let trunk_key = match find_trunk_for_repo(s, store, &repository)? {
        Some((tk, tf)) => {
            let trunk_branch = tf["branch"].as_str().unwrap_or("");
            if pr.base_ref != trunk_branch {
                return Err(fail(
                    "base_differs",
                    "pull_request",
                    json!({"base": pr.base_ref, "trunk_branch": trunk_branch}),
                ));
            }
            tk
        }
        None => format!("{repository}:{}", pr.base_ref),
    };

    // Only a head whose required check stands passed takes a turn of the train.
    let credential = github::require_head_check(s, &repository, pull_request, head)?;

    // Find newest closed packet review of (repository, pull_request, head).
    let Some((review_key, review_fields)) =
        newest_closed_packet_review(s, store, &repository, pull_request, head)?
    else {
        return Err(error("review_missing", "review"));
    };
    if review_fields["verdict"] != "accept" {
        return Err(fail(
            "review_missing",
            "review",
            json!({"review": review_key, "verdict": review_fields["verdict"]}),
        ));
    }

    // R25: the accepting review names the work of the head; a request cannot name another.
    let of_review = review_fields["intent"]["native_key"]
        .as_str()
        .filter(|k| !k.is_empty());
    if let (Some(given), Some(of_review)) = (intent.as_deref(), of_review)
        && given != of_review
    {
        return Err(fail(
            "review_intent_differs",
            "intent",
            json!({
                "intent": of_review,
                "review": review_key,
                "hint": "leave intent out, or have a new review name the intent you mean",
            }),
        ));
    }
    let intent = intent.or_else(|| of_review.map(str::to_owned));

    let (unit, intent) = match unit {
        Some(u) => (Some(u), intent),
        None => match review_fields["unit"]["native_key"]
            .as_str()
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
        {
            Some(uk) => {
                let u = store::get_of::<objects::Unit>(s, store, &uk)?.unwrap_or_default();
                // R26: nobody decided here to leave the unit out, so the store judges it.
                if unattended || (u["state"] == "accepted" && u["head"] == head) {
                    let intent = intent.or_else(|| {
                        u["intent"]["native_key"]
                            .as_str()
                            .filter(|k| !k.is_empty())
                            .map(str::to_owned)
                    });
                    (Some(uk), intent)
                } else {
                    (None, intent)
                }
            }
            None => (None, intent),
        },
    };

    let actor = Actor {
        agent: &agent,
        session: &session,
        role,
    };
    let action = actions::RequestMerge {
        trunk: Id::new(&trunk_key),
        repository: NonemptyText(repository),
        pull_request: store::integer(pull_request, "request_merge")?,
        head: CommitOrDigest(head.to_owned()),
        review: Id::new(&review_key),
        unit: unit.as_deref().map(Id::new),
        intent: intent.as_deref().map(Id::new),
        head_branch: NonemptyText(pr.head_ref),
        requested_by: NonemptyText(session.clone()),
        approved_by: None,
        approval_reason: None,
    };
    let rid = new_rid(s, "mreq");
    if unattended {
        let said = store::validate_action(s, store, &actor.call(rid.clone()), &action)
            .map_err(store_refusal)?;
        if said["result"]["valid"] != true {
            let code = said["result"]["criteria"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["passed"] == false)
                .and_then(|c| c["code"].as_str());
            return Err(error(
                leak_or_static_store_code(code.unwrap_or_default()),
                "request_merge",
            ));
        }
    }
    let applied =
        store::apply_action(s, store, &actor.call(rid), &action).map_err(store_refusal)?;
    let merge_key = applied
        .made("merge")
        .and_then(|v| v["native_key"].as_str())
        .ok_or_else(|| error("store_answer_unreadable", "request_merge"))?
        .to_owned();

    let position = queue_position(s, store, &trunk_key, &merge_key)?;
    let worker = start_trunk_best_effort(s, &trunk_key);
    Ok((
        json!({
            "merge": merge_key,
            "status": "queued",
            "position": position,
            "intent": intent,
            "worker": worker,
            "credential": credential,
        }),
        0,
    ))
}

// ---- Subcommand: withdraw (R13) ----------------------------------------------------------------

fn execute_withdraw(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> Result<(Value, u8), Failure> {
    let obj = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    if let Some(k) = obj.keys().find(|k| !WITHDRAW_MEMBERS.contains(&k.as_str())) {
        return Err(error("invalid_input", k));
    }
    let merge_key = nonempty_text(r, "merge", 200)?;
    require!(!merge_key.contains(char::is_whitespace) => "invalid_input", "merge");
    let agent = nonempty_text(r, "agent", 200)?;
    let session = nonempty_text(r, "session", 200)?;

    let role = caller_role(s);
    let actor = Actor {
        agent: &agent,
        session: &session,
        role: &role,
    };
    let action = actions::WithdrawMerge {
        merge: Id::new(&merge_key),
        requested_by: NonemptyText(session.clone()),
    };
    let rid = new_rid(s, "mwdr");
    store::apply_action(s, store, &actor.call(rid), &action).map_err(store_refusal)?;
    Ok((
        json!({
            "merge": merge_key,
            "status": "closed",
            "outcome": "withdrawn",
        }),
        0,
    ))
}

/// The session that holds the lease of the wave of the unit `u` (`specs/ap/merge.md` R17): the
/// wave's `lead_session` when its `lead_lease_until` is after the store's now. The wave is the one
/// `wave_ref` names, else the waves of the unit's intent (view `waves_of_intent`) with the unit's
/// number `wave`; a unit with neither reads nothing. None when no wave has a lease ahead: the
/// caller keeps its check of the intent's Lead.
fn wave_lease_holder(
    s: &mut impl System,
    store: Option<&str>,
    u: &Value,
) -> Result<Option<String>, Failure> {
    let mut seen = Seen::default();
    let waves = if let Some(key) = u["wave_ref"]["native_key"].as_str() {
        let read = at(store::head_now_of::<objects::Wave>(s, store, key), "wave")?;
        read.map(|(_, w, now)| {
            seen.now = now;
            w
        })
        .into_iter()
        .collect()
    } else if let (Some(number), Some(intent)) =
        (u["wave"].as_u64(), u["intent"]["native_key"].as_str())
    {
        let args = json!({ "intent": intent });
        let rows = at(store::view_rows(s, store, "waves_of_intent", args), "wave")?;
        let mut waves = vec![];
        for row in rows {
            let key = row.get("Key").and_then(Value::as_str).unwrap_or_default();
            let n = row.get("Number").and_then(Value::as_str);
            if key.is_empty() || n.and_then(|n| n.parse::<u64>().ok()) != Some(number) {
                continue;
            }
            let read = at(store::head_now_of::<objects::Wave>(s, store, key), "wave")?;
            if let Some((_, w, now)) = read {
                seen.now = seen.now.or(now);
                waves.push(w);
            }
        }
        waves
    } else {
        vec![]
    };
    let now = seen.now.unwrap_or_else(|| {
        let since = s.wall().duration_since(UNIX_EPOCH);
        since.map_or(0, |d| d.as_secs())
    });
    let ahead = |w: &Value| -> Option<String> {
        let until = w["lead_lease_until"].as_str().and_then(crate::watch::epoch);
        let holder = w["lead_session"].as_str().filter(|h| !h.is_empty());
        holder
            .filter(|_| until.is_some_and(|t| t > now))
            .map(str::to_owned)
    };
    Ok(waves.iter().find_map(ahead))
}

// ---- Subcommand: approve (R13) -----------------------------------------------------------------

fn execute_approve(
    s: &mut impl System,
    store: Option<&str>,
    r: &Value,
) -> Result<(Value, u8), Failure> {
    let obj = r
        .as_object()
        .ok_or_else(|| error("invalid_input", "stdin"))?;
    if let Some(k) = obj.keys().find(|k| !APPROVE_MEMBERS.contains(&k.as_str())) {
        return Err(error("invalid_input", k));
    }
    let merge_key = nonempty_text(r, "merge", 200)?;
    require!(!merge_key.contains(char::is_whitespace) => "invalid_input", "merge");
    let agent = nonempty_text(r, "agent", 200)?;
    let session = nonempty_text(r, "session", 200)?;
    let reason = nonempty_text(r, "reason", 600)?;

    let Some(m) = store::get_of::<objects::Merge>(s, store, &merge_key)? else {
        return Err(error("merge_not_found", "merge"));
    };
    if m["status"] != "closed" || m["outcome"] != "needs_approval" {
        return Err(fail(
            "merge_not_needs_approval",
            "merge",
            json!({"status": m["status"], "outcome": m["outcome"]}),
        ));
    }

    // R17: a unit whose wave has a lease ahead admits only the session that holds it.
    let mut holder = None;
    if let Some(unit_key) = m["unit"]["native_key"].as_str()
        && let Some(u) = store::get_of::<objects::Unit>(s, store, unit_key)?
    {
        holder = wave_lease_holder(s, store, &u)?;
    }
    // R13: without a wave lease (R17), an open intent naming a Lead admits only that session; no
    // intent, no Lead, or a closed (`met`/`retired`) intent admits role `lead` (`ONT_ROLE` absent
    // or `lead`); an unknown intent is refused naming it.
    let env_role = env_var(s, "ONT_ROLE");
    let role_not_lead = env_role.as_deref().is_some_and(|r| r != "lead");
    if let Some(holder) = holder {
        if holder != session {
            return Err(fail("not_the_lead", "session", json!(holder)));
        }
    } else if let Some(intent_key) = m["intent"]["native_key"].as_str() {
        let Some(intent_obj) = store::get_of::<objects::Intent>(s, store, intent_key)? else {
            return Err(fail(
                "not_the_lead",
                "session",
                json!({
                    "intent": intent_key,
                    "lead_session": Value::Null,
                    "status": Value::Null,
                    "hint": "A new review under an open intent is needed.",
                }),
            ));
        };
        let status = intent_obj["status"].as_str();
        let lead = intent_obj["lead_session"]
            .as_str()
            .filter(|l| !l.is_empty());
        let closed = matches!(status, Some("met" | "retired"));
        if closed || lead.is_none() {
            if role_not_lead {
                return Err(error("not_the_lead", "role"));
            }
        } else if let Some(lead_session) = lead
            && lead_session != session
        {
            return Err(fail(
                "not_the_lead",
                "session",
                json!({
                    "intent": intent_key,
                    "lead_session": lead_session,
                    "status": intent_obj["status"],
                    "hint": "Only this Lead approves it; name a new Lead first with `ap intent` op `lead`.",
                }),
            ));
        }
    } else if role_not_lead {
        return Err(error("not_the_lead", "role"));
    }

    let trunk_key = m["trunk"]["native_key"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let repository = m["repository"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let pull_request = m["pull_request"]
        .as_i64()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let head = m["head"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let review_key = m["review"]["native_key"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let head_branch = m["head_branch"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let unit_key = m["unit"]["native_key"].as_str();
    let intent_key = m["intent"]["native_key"].as_str();

    // R13: refuse an older refusal once a newer `needs_approval` refusal of the same trunk,
    // pull request and head exists, so an approval cannot cover a later overlap.
    let pull_request_u64 =
        u64::try_from(pull_request).map_err(|_| error("store_answer_unreadable", "merge"))?;
    if let Some((newest_key, _)) =
        newest_needs_approval(s, store, trunk_key, pull_request_u64, head, None)?
        && newest_key != merge_key
    {
        return Err(fail("merge_not_newest", "merge", json!(newest_key)));
    }

    let actor = Actor {
        agent: &agent,
        session: &session,
        role: "lead",
    };
    let action = actions::RequestMerge {
        trunk: Id::new(trunk_key),
        repository: NonemptyText(repository.to_owned()),
        pull_request,
        head: CommitOrDigest(head.to_owned()),
        review: Id::new(review_key),
        unit: unit_key.map(Id::new),
        intent: intent_key.map(Id::new),
        head_branch: NonemptyText(head_branch.to_owned()),
        requested_by: NonemptyText(session.clone()),
        approved_by: Some(NonemptyText(session.clone())),
        approval_reason: Some(NonemptyText(reason)),
    };
    let rid = new_rid(s, "mappr");
    let applied =
        store::apply_action(s, store, &actor.call(rid), &action).map_err(store_refusal)?;
    let new_merge_key = applied
        .made("merge")
        .and_then(|v| v["native_key"].as_str())
        .ok_or_else(|| error("store_answer_unreadable", "request_merge"))?
        .to_owned();
    let position = queue_position(s, store, trunk_key, &new_merge_key)?;
    let worker = start_trunk_best_effort(s, trunk_key);
    Ok((
        json!({
            "merge": new_merge_key,
            "approved_merge": merge_key,
            "status": "queued",
            "position": position,
            "worker": worker,
        }),
        0,
    ))
}

// ---- Subcommand: status (R12) ------------------------------------------------------------------

/// Read-only evaluation of the `start_merge` store criteria that could hold the first queued merge
/// of `trunk` (`specs/ap/merge.md` R12).
fn first_queued_waits_on(
    s: &mut impl System,
    store: Option<&str>,
    trunk_key: &str,
    trunk: &Value,
    merge: &Value,
    active_holds: &BTreeSet<(String, String)>,
) -> Result<Option<&'static str>, Failure> {
    if !trunk["active_merge"].is_null() {
        return Ok(Some("trunk_busy"));
    }
    if active_holds.contains(&("trunk".to_owned(), trunk_key.to_owned())) {
        return Ok(Some("held"));
    }
    if let Some(rev_key) = merge["review"]["native_key"].as_str() {
        match store::get_of::<objects::Review>(s, store, rev_key)? {
            Some(rv) if rv["status"] == "closed" && rv["verdict"] == "accept" => {}
            _ => return Ok(Some("review_not_accepting")),
        }
    }
    if let Some(u_key) = merge["unit"]["native_key"].as_str()
        && active_holds.contains(&("unit".to_owned(), u_key.to_owned()))
    {
        return Ok(Some("unit_held"));
    }
    if let Some(i_key) = merge["intent"]["native_key"].as_str()
        && active_holds.contains(&("intent".to_owned(), i_key.to_owned()))
    {
        return Ok(Some("unit_held"));
    }
    if let Some(u_key) = merge["unit"]["native_key"].as_str() {
        let head = merge["head"].as_str().unwrap_or("");
        match store::get_of::<objects::Unit>(s, store, u_key)? {
            Some(u) if u["state"] == "accepted" && u["head"].as_str() == Some(head) => {}
            _ => return Ok(Some("unit_not_accepted")),
        }
    }
    Ok(None)
}

fn execute_status(s: &mut impl System, store: Option<&str>) -> Result<(Value, u8), Failure> {
    let mut seen = Seen::default();
    let mut trunks = store::search_bulk_seen(s, store, "trunk", vec![], &mut seen)?;
    trunks.sort_by(|(a, _), (b, _)| a.cmp(b));

    let open = store::search_bulk_seen(
        s,
        store,
        "merge",
        vec![json!({"in": ["status", ["queued", "started"]]})],
        &mut seen,
    )?;
    let holds = store::search_bulk_seen(
        s,
        store,
        "hold",
        vec![json!({"eq": ["status", "active"]})],
        &mut seen,
    )?;
    let active_holds: BTreeSet<(String, String)> = holds
        .into_iter()
        .filter_map(|(_, h)| {
            let kind = h["subject"]["object_type"].as_str()?.to_owned();
            let key = h["subject"]["native_key"].as_str()?.to_owned();
            Some((kind, key))
        })
        .collect();

    let now = seen.now.unwrap_or_else(|| wall_secs(s));
    // R19, R20: the merges closed in the last 24 hours.
    let since = now.saturating_sub(HEALTH_WINDOW);
    let closed: Vec<(Found, u64)> = store::search_bulk_seen(
        s,
        store,
        "merge",
        vec![
            json!({"eq": ["status", "closed"]}),
            json!({"ge": ["closed_at", crate::run::stamp(UNIX_EPOCH + Duration::from_secs(since))]}),
        ],
        &mut seen,
    )?
    .into_iter()
    .filter_map(|m| {
        let at = parse_utc_secs(m.1["closed_at"].as_str()?).filter(|t| *t >= since)?;
        Some((m, at))
    })
    .collect();
    let mut awaiting: BTreeMap<String, Vec<(Found, u64)>> = BTreeMap::new();
    let mut closed_by_trunk: BTreeMap<String, Vec<&Found>> = BTreeMap::new();
    for (m, at) in &closed {
        let tk = m.1["trunk"]["native_key"].as_str().unwrap_or("").to_owned();
        closed_by_trunk.entry(tk.clone()).or_default().push(m);
        let followed = open
            .iter()
            .chain(closed.iter().map(|(c, _)| c))
            .any(|(k, f)| {
                *k != m.0
                    && ["repository", "pull_request", "head"]
                        .iter()
                        .all(|member| f[*member] == m.1[*member])
                    && f["queued_at"]
                        .as_str()
                        .and_then(parse_utc_secs)
                        .is_some_and(|q| q >= *at)
            });
        if m.1["outcome"] == "needs_approval" && !followed {
            awaiting.entry(tk).or_default().push((m.clone(), *at));
        }
    }
    let mut by_trunk: BTreeMap<String, Vec<Found>> = BTreeMap::new();
    for item in open {
        let tk = item.1["trunk"]["native_key"]
            .as_str()
            .unwrap_or("")
            .to_owned();
        by_trunk.entry(tk).or_default().push(item);
    }

    let ledger = read_requests(s, since);
    let mut trunk_rows = vec![];
    let mut queue_rows = vec![];
    for (tk, tf) in &trunks {
        let mut health = merge_health(closed_by_trunk.get(tk).map_or(&[][..], Vec::as_slice));
        health["requests"] =
            requests_summary(ledger.as_deref(), tf["repository"].as_str().unwrap_or(""));
        trunk_rows.push(json!({
            "trunk": tk,
            "repository": tf["repository"],
            "branch": tf["branch"],
            "tip": tf["tip"],
            "active_merge": tf["active_merge"]["native_key"],
            "health": health,
        }));
        let mut merges = by_trunk.remove(tk).unwrap_or_default();
        sort_open_merges(&mut merges);
        let mut checked_first_queued = false;
        for (mk, mf) in merges {
            let status = mf["status"].as_str().unwrap_or("");
            let queued_at = mf["queued_at"].as_str().unwrap_or("");
            let waited_seconds = parse_utc_secs(queued_at).map_or(0, |q| now.saturating_sub(q));
            let waits_on = if status == "queued" && !checked_first_queued {
                checked_first_queued = true;
                first_queued_waits_on(s, store, tk, tf, &mf, &active_holds)?
            } else {
                None
            };
            queue_rows.push(json!({
                "trunk": tk,
                "merge": mk,
                "pull_request": mf["pull_request"],
                "head": mf["head"],
                "status": status,
                "mode": mf["mode"],
                "queued_at": queued_at,
                "waited_seconds": waited_seconds,
                "waits_on": waits_on,
            }));
        }
        let mut waiting = awaiting.remove(tk).unwrap_or_default();
        waiting.sort_by(|a, b| (a.1, &a.0.0).cmp(&(b.1, &b.0.0)));
        for ((mk, mf), closed_at) in waiting {
            queue_rows.push(json!({
                "trunk": tk,
                "merge": mk,
                "pull_request": mf["pull_request"],
                "head": mf["head"],
                "status": "needs_approval",
                "mode": mf["mode"],
                "queued_at": mf["queued_at"],
                "waited_seconds": now.saturating_sub(closed_at),
                "waits_on": "lead_approve",
            }));
        }
    }

    Ok((
        json!({
            "trunks": trunk_rows,
            "queue": queue_rows,
        }),
        0,
    ))
}

/// The window of R19 and R20, in seconds.
const HEALTH_WINDOW: u64 = 86_400;

/// R20: the counts by outcome and the 95th percentile (nearest rank) of the seconds from `queued_at` to `closed_at`
/// over the merges of one trunk closed in the window.
fn merge_health(closed: &[&Found]) -> Value {
    const OUTCOMES: [&str; 10] = [
        "landed",
        "conflict",
        "check_failed",
        "head_moved",
        "review_missing",
        "base_moved",
        "needs_approval",
        "held",
        "withdrawn",
        "failed",
    ];
    let mut outcomes: BTreeMap<&str, u64> = OUTCOMES.iter().map(|o| (*o, 0)).collect();
    let mut seconds = vec![];
    for (_, f) in closed {
        if let Some(n) = f["outcome"].as_str().and_then(|o| outcomes.get_mut(o)) {
            *n += 1;
        }
        if let (Some(q), Some(c)) = (
            f["queued_at"].as_str().and_then(parse_utc_secs),
            f["closed_at"].as_str().and_then(parse_utc_secs),
        ) {
            seconds.push(c.saturating_sub(q));
        }
    }
    seconds.sort_unstable();
    let p95 = (seconds.len() * 95)
        .div_ceil(100)
        .checked_sub(1)
        .map(|i| seconds[i]);
    json!({
        "window_seconds": HEALTH_WINDOW,
        "closed": closed.len(),
        "landed": outcomes["landed"],
        "failed": outcomes["failed"] + outcomes["check_failed"],
        "outcomes": outcomes,
        "p95_seconds": p95,
    })
}

fn format_status_text(v: &Value) -> String {
    let mut out = String::new();
    let rows = v["queue"].as_array().map_or(&[][..], Vec::as_slice);
    if rows.is_empty() {
        out.push_str("merge queue: empty\n");
    }
    for row in rows {
        let trunk = row["trunk"].as_str().unwrap_or("");
        let merge = row["merge"].as_str().unwrap_or("");
        let pr = row["pull_request"].as_u64().unwrap_or(0);
        let status = row["status"].as_str().unwrap_or("");
        let mode = row["mode"].as_str().unwrap_or("-");
        let waited = row["waited_seconds"].as_u64().unwrap_or(0);
        let waits_on = row["waits_on"].as_str().unwrap_or("-");
        out.push_str(&format!(
            "{trunk} #{pr} {merge} {status} mode={mode} waited={waited}s waits_on={waits_on}\n"
        ));
    }
    for row in v["trunks"].as_array().map_or(&[][..], Vec::as_slice) {
        let h = &row["health"];
        let closed = h["closed"].as_u64().unwrap_or(0);
        let refused: Vec<(&str, u64)> = h["requests"]["refused"].as_object().map_or(vec![], |o| {
            o.iter()
                .map(|(code, n)| (code.as_str(), n.as_u64().unwrap_or(0)))
                .collect()
        });
        let refused_total: u64 = refused.iter().map(|(_, n)| n).sum();
        if closed > 0 || refused_total > 0 {
            out.push_str(&format!(
                "{} 24h: {} landed, {}/{closed} failed, p95 {}s",
                row["trunk"].as_str().unwrap_or(""),
                h["landed"].as_u64().unwrap_or(0),
                h["failed"].as_u64().unwrap_or(0),
                h["p95_seconds"]
                    .as_u64()
                    .map_or("-".to_owned(), |n| n.to_string()),
            ));
            if refused_total > 0 {
                let codes: Vec<String> = refused.iter().map(|(c, n)| format!("{c} {n}")).collect();
                out.push_str(&format!(", {refused_total} refused ({})", codes.join(", ")));
            }
            out.push('\n');
        }
    }
    out
}

// ---- Git helpers & Candidate Builder (R5, Decision 8) ------------------------------------------

struct ScratchDir(PathBuf);
impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn create_scratch(tag: &str) -> Result<ScratchDir, Failure> {
    let base = std::env::temp_dir();
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for _ in 0..16 {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("ap-merge-{tag}-{pid}-{nanos}-{seq}"));
        let mut b = std::fs::DirBuilder::new();
        b.mode(0o700);
        match b.create(&dir) {
            Ok(()) => return Ok(ScratchDir(dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(fail("git_failed", "scratch", json!("scratch_unwritable"))),
        }
    }
    Err(fail("git_failed", "scratch", json!("scratch_exhausted")))
}

fn git_call(
    s: &mut impl System,
    wt: Option<&str>,
    extra_config: &[&str],
    command: &[&str],
    ms: u64,
) -> Answer {
    let mut argv = args(&["--no-replace-objects"]);
    if let Some(dir) = wt {
        argv.extend(args(&["-C", dir]));
    }
    argv.extend(args(&GIT_SAFE));
    argv.extend(args(extra_config));
    argv.extend(args(command));
    s.call("git", &argv, &Value::Null, ms)
}

fn git_stdout(s: &mut impl System, wt: &str, command: &[&str], ms: u64) -> Result<String, Failure> {
    let reply = git_call(s, Some(wt), &[], command, ms)?;
    if !reply.success {
        return Err(fail(
            "git_failed",
            "git",
            json!(crate::host::redact(&reply.bytes)),
        ));
    }
    String::from_utf8(reply.stdout).map_err(|_| fail("git_failed", "git", json!("non_utf8")))
}

fn remote_url_for(repository: &str) -> String {
    format!("https://github.com/{repository}.git")
}

fn ls_remote_ref(
    s: &mut impl System,
    remote: &str,
    full_ref: &str,
) -> Result<Option<String>, Failure> {
    let reply = git_call(
        s,
        None,
        &[],
        &["ls-remote", "--heads", remote, full_ref],
        60_000,
    )?;
    if !reply.success {
        return Err(fail(
            "git_failed",
            "git",
            json!(crate::host::redact(&reply.bytes)),
        ));
    }
    let out = String::from_utf8_lossy(&reply.stdout);
    for line in out.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(oid), Some(refname)) = (parts.next(), parts.next())
            && refname == full_ref
            && hex40(oid)
        {
            return Ok(Some(oid.to_owned()));
        }
    }
    Ok(None)
}

struct TrunkClone {
    _scratch: ScratchDir,
    wt: String,
}

fn ensure_trunk_clone<'a>(
    s: &mut impl System,
    clones: &'a mut BTreeMap<String, TrunkClone>,
    repository: &str,
) -> Result<&'a str, Failure> {
    if !clones.contains_key(repository) {
        let safe_tag: String = repository
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let scratch = create_scratch(&safe_tag)?;
        let wt_path = scratch.0.join("wt");
        let wt_str = wt_path.to_string_lossy().into_owned();
        let remote = remote_url_for(repository);
        let reference = policy::clone_of(s, repository).ok();
        let mut cmd: Vec<&str> = vec!["clone", "--quiet"];
        if let Some(ref_path) = reference.as_deref() {
            cmd.extend(["--reference-if-able", ref_path]);
        }
        cmd.extend(["--", &remote, &wt_str]);
        let reply = git_call(s, None, &[], &cmd, 120_000)?;
        if !reply.success {
            return Err(fail(
                "git_failed",
                "git",
                json!(crate::host::redact(&reply.bytes)),
            ));
        }
        clones.insert(
            repository.to_owned(),
            TrunkClone {
                _scratch: scratch,
                wt: wt_str,
            },
        );
    }
    Ok(clones[repository].wt.as_str())
}

fn fetch_branch(s: &mut impl System, wt: &str, branch: &str) -> Result<String, Failure> {
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let reply = git_call(
        s,
        Some(wt),
        &[],
        &["fetch", "--quiet", "origin", &refspec],
        120_000,
    )?;
    if !reply.success {
        return Err(fail(
            "git_failed",
            "git",
            json!(crate::host::redact(&reply.bytes)),
        ));
    }
    let spec = format!("refs/remotes/origin/{branch}^{{commit}}");
    let out = git_stdout(s, wt, &["rev-parse", "--verify", "--quiet", &spec], 30_000)?;
    let oid = out.trim().to_owned();
    if !hex40(&oid) {
        return Err(fail("git_failed", "git", json!("invalid_tip_oid")));
    }
    Ok(oid)
}

fn commit_present(s: &mut impl System, wt: &str, commit: &str) -> bool {
    let spec = format!("{commit}^{{commit}}");
    git_call(s, Some(wt), &[], &["cat-file", "-e", &spec], 30_000).is_ok_and(|r| r.success)
}

fn ensure_commits_fetched(
    s: &mut impl System,
    wt: &str,
    trunk_branch: &str,
    head_branch: &str,
    pr_number: u64,
    merge_key: &str,
    required_commits: &[&str],
) -> Result<String, Failure> {
    let tip = fetch_branch(s, wt, trunk_branch)?;
    if required_commits.iter().all(|c| commit_present(s, wt, c)) {
        return Ok(tip);
    }
    // Try fetching the PR head branch, then PR head ref, then train branch.
    let head_refspec = format!("+refs/heads/{head_branch}:refs/remotes/origin/{head_branch}");
    let _ = git_call(
        s,
        Some(wt),
        &[],
        &["fetch", "--quiet", "origin", &head_refspec],
        120_000,
    );
    if required_commits.iter().all(|c| commit_present(s, wt, c)) {
        return Ok(tip);
    }
    let pr_ref = format!("refs/pull/{pr_number}/head");
    let _ = git_call(
        s,
        Some(wt),
        &[],
        &["fetch", "--quiet", "origin", &pr_ref],
        120_000,
    );
    if required_commits.iter().all(|c| commit_present(s, wt, c)) {
        return Ok(tip);
    }
    let train_ref = format!("refs/heads/train/{merge_key}");
    let _ = git_call(
        s,
        Some(wt),
        &[],
        &["fetch", "--quiet", "origin", &train_ref],
        120_000,
    );
    if required_commits.iter().all(|c| commit_present(s, wt, c)) {
        return Ok(tip);
    }
    Err(fail(
        "git_failed",
        "git",
        json!("commit_missing_after_fetch"),
    ))
}

fn is_ancestor(s: &mut impl System, wt: &str, ancestor: &str, descendant: &str) -> bool {
    git_call(
        s,
        Some(wt),
        &[],
        &["merge-base", "--is-ancestor", ancestor, descendant],
        30_000,
    )
    .is_ok_and(|r| r.success)
}

/// Result of building a deterministic merge candidate commit (`specs/ap/merge.md` R5, Decision 8).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltCandidate {
    pub mode: MergeMode,
    pub candidate: String,
    pub candidate_tree: String,
}

/// Outcome of candidate construction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CandidateBuild {
    Built(BuiltCandidate),
    Conflict,
}

/// Inputs to deterministic candidate commit creation (`specs/ap/merge.md` R5).
pub struct CandidateSpec<'a> {
    pub repository: &'a str,
    pub pull_request: u64,
    pub head_branch: &'a str,
    pub merge_key: &'a str,
    pub tip: &'a str,
    pub head: &'a str,
}

/// Builds the deterministic candidate commit of `(tip, head)` in `wt` using
/// `accept::merge_tree_kept` and `git commit-tree` under `/usr/bin/env -i` with no signature and
/// no global/system configuration, then checks it with `accept::check` (`specs/ap/merge.md` R5,
/// `specs/ap/deliver.md` R75).
pub fn build_candidate(
    s: &mut impl System,
    wt: &str,
    spec: &CandidateSpec<'_>,
) -> Result<CandidateBuild, Failure> {
    let CandidateSpec {
        repository,
        pull_request,
        head_branch,
        merge_key,
        tip,
        head,
    } = *spec;
    let mode = if is_ancestor(s, wt, tip, head) {
        MergeMode::UpToDate
    } else {
        MergeMode::MachineMerge
    };
    let tree = match accept::merge_tree_kept(s, wt, tip, head) {
        MergeTree::Tree(t) => t,
        MergeTree::Conflict => return Ok(CandidateBuild::Conflict),
        MergeTree::Unreadable => {
            return Err(fail("git_failed", "merge_tree", json!("unreadable")));
        }
    };
    let raw_date = git_stdout(
        s,
        wt,
        &["show", "-s", "--format=%cd", "--date=raw", head],
        30_000,
    )?;
    let raw_date = raw_date.trim();
    if raw_date.is_empty() {
        return Err(fail("git_failed", "commit_tree", json!("missing_date")));
    }
    let owner = repository.split_once('/').map_or(repository, |(o, _)| o);
    let message = format!(
        "Merge pull request #{pull_request} from {owner}/{head_branch}\n\nMerge-Attempt: {merge_key}"
    );
    let env = s.environment();
    let path = env
        .iter()
        .rev()
        .find(|(k, v)| k == "PATH" && !v.is_empty())
        .map_or(DEFAULT_PATH, |(_, v)| v.as_str());
    let home = env
        .iter()
        .rev()
        .find(|(k, v)| k == "HOME" && !v.is_empty())
        .map_or(DEFAULT_HOME, |(_, v)| v.as_str());
    let argv: Vec<String> = vec![
        "-i".to_owned(),
        format!("PATH={path}"),
        format!("HOME={home}"),
        "GIT_CONFIG_GLOBAL=/dev/null".to_owned(),
        "GIT_CONFIG_SYSTEM=/dev/null".to_owned(),
        "GIT_CONFIG_NOSYSTEM=1".to_owned(),
        "GIT_ATTR_NOSYSTEM=1".to_owned(),
        "GIT_AUTHOR_NAME=ap merge".to_owned(),
        "GIT_AUTHOR_EMAIL=ap-merge@localhost".to_owned(),
        format!("GIT_AUTHOR_DATE={raw_date}"),
        "GIT_COMMITTER_NAME=ap merge".to_owned(),
        "GIT_COMMITTER_EMAIL=ap-merge@localhost".to_owned(),
        format!("GIT_COMMITTER_DATE={raw_date}"),
        "git".to_owned(),
        "-C".to_owned(),
        wt.to_owned(),
        "--no-replace-objects".to_owned(),
        "-c".to_owned(),
        "core.hooksPath=/dev/null".to_owned(),
        "-c".to_owned(),
        "core.fsmonitor=false".to_owned(),
        "-c".to_owned(),
        "commit.gpgsign=false".to_owned(),
        "-c".to_owned(),
        "i18n.commitEncoding=utf-8".to_owned(),
        "commit-tree".to_owned(),
        tree.clone(),
        "-p".to_owned(),
        tip.to_owned(),
        "-p".to_owned(),
        head.to_owned(),
        "-m".to_owned(),
        message,
    ];
    let reply = s.call(ENV_BIN, &argv, &Value::Null, 60_000)?;
    if !reply.success {
        return Err(fail(
            "git_failed",
            "commit_tree",
            json!(crate::host::redact(&reply.bytes)),
        ));
    }
    let candidate = String::from_utf8(reply.stdout)
        .map_err(|_| fail("git_failed", "commit_tree", json!("non_utf8")))?
        .trim()
        .to_owned();
    if !hex40(&candidate) {
        return Err(fail("git_failed", "commit_tree", json!("invalid_oid")));
    }

    // Verify the built candidate passes the pinned tree test (`specs/ap/deliver.md` R75).
    let expected = match mode {
        MergeMode::UpToDate => Tree::SecondParent,
        MergeMode::MachineMerge => Tree::MachineMerge,
    };
    let (resolved, verdict) = accept::check(s, wt, &candidate);
    if resolved.as_deref() != Some(candidate.as_str()) || verdict != expected {
        return Err(fail(
            "git_failed",
            "accept",
            json!({"expected": expected.as_str(), "got": verdict.as_str()}),
        ));
    }

    Ok(CandidateBuild::Built(BuiltCandidate {
        mode,
        candidate,
        candidate_tree: tree,
    }))
}

/// Lists the paths whose tree entry differs between `from` and `to`.
fn diff_paths(
    s: &mut impl System,
    wt: &str,
    from: &str,
    to: &str,
) -> Result<BTreeSet<String>, Failure> {
    let mut cmd = vec!["diff"];
    cmd.extend_from_slice(&review::DIFF_OPTIONS);
    cmd.push(from);
    cmd.push(to);
    let reply = git_call(s, Some(wt), &[], &cmd, 60_000)?;
    if !reply.success {
        return Err(fail(
            "git_failed",
            "diff",
            json!(crate::host::redact(&reply.bytes)),
        ));
    }
    let mut set = BTreeSet::new();
    for raw in reply.stdout.split(|b| *b == 0) {
        if !raw.is_empty() {
            set.insert(String::from_utf8_lossy(raw).into_owned());
        }
    }
    Ok(set)
}

/// Counts re-level commits on `head`'s first-parent line since `tip`, files changed on both sides
/// from every merge base that differ between `tip` and `head`, and which of those match `guarded`
/// (`specs/ap/merge.md` R5).
fn count_relevels_and_overlap(
    s: &mut impl System,
    wt: &str,
    tip: &str,
    head: &str,
    guarded: &[String],
) -> Result<(i64, i64, Vec<String>), Failure> {
    // Re-level commits: merge commits on `tip..head` (first-parent line) whose non-first parent
    // is an ancestor of `tip`.
    let range = format!("{tip}..{head}");
    let rev_list = git_stdout(
        s,
        wt,
        &["rev-list", "--first-parent", "--parents", &range],
        30_000,
    )?;
    let mut relevels: i64 = 0;
    for line in rev_list.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 3
            && parts[2..]
                .iter()
                .any(|other| is_ancestor(s, wt, other, tip))
        {
            relevels += 1;
        }
    }

    let raw_bases = git_stdout(s, wt, &["merge-base", "--all", tip, head], 30_000)?;
    let bases: Vec<&str> = raw_bases
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if bases.is_empty() || bases.iter().any(|b| !hex40(b)) {
        return Err(fail("git_failed", "merge_base", json!("invalid_oid")));
    }
    if bases.contains(&tip) {
        return Ok((relevels, 0, vec![]));
    }

    let mut overlap: Option<BTreeSet<String>> = None;
    for mb in bases {
        let trunk_paths = diff_paths(s, wt, mb, tip)?;
        let pr_paths = diff_paths(s, wt, mb, head)?;
        let base_overlap: BTreeSet<String> = trunk_paths.intersection(&pr_paths).cloned().collect();
        overlap = Some(match overlap {
            None => base_overlap,
            Some(prev) => prev.intersection(&base_overlap).cloned().collect(),
        });
        if overlap.as_ref().is_some_and(BTreeSet::is_empty) {
            return Ok((relevels, 0, vec![]));
        }
    }
    let mut overlap = overlap.unwrap_or_default();
    let tip_head = diff_paths(s, wt, tip, head)?;
    overlap.retain(|p| tip_head.contains(p));
    let overlap_files = overlap.len() as i64;
    if guarded.is_empty() || overlap.is_empty() {
        return Ok((relevels, overlap_files, vec![]));
    }
    let all: Vec<&str> = overlap.iter().map(String::as_str).collect();
    let outside: BTreeSet<&str> = review::outside(guarded, &all).into_iter().collect();
    let guarded_overlap = all
        .into_iter()
        .filter(|p| !outside.contains(p))
        .map(str::to_owned)
        .collect();
    Ok((relevels, overlap_files, guarded_overlap))
}

/// Returns the newest closed `needs_approval` merge of `(trunk_key, pull_request, head)` in the
/// store, optionally excluding `exclude_key` (`specs/ap/merge.md` R5, R13).
fn newest_needs_approval(
    s: &mut impl System,
    store: Option<&str>,
    trunk_key: &str,
    pull_request: u64,
    head: &str,
    exclude_key: Option<&str>,
) -> Result<Option<Found>, Failure> {
    let found = store::search_bulk(
        s,
        store,
        "merge",
        vec![
            json!({"eq": ["trunk", id("trunk", trunk_key)]}),
            json!({"eq": ["head", head]}),
            json!({"eq": ["status", "closed"]}),
            json!({"eq": ["outcome", "needs_approval"]}),
        ],
    )?;
    let latest = found
        .into_iter()
        .filter(|(k, f)| {
            exclude_key != Some(k.as_str()) && f["pull_request"].as_u64() == Some(pull_request)
        })
        .max_by(|(k1, f1), (k2, f2)| {
            (
                f1["closed_at"].as_str().unwrap_or(""),
                f1["queued_at"].as_str().unwrap_or(""),
                k1.as_str(),
            )
                .cmp(&(
                    f2["closed_at"].as_str().unwrap_or(""),
                    f2["queued_at"].as_str().unwrap_or(""),
                    k2.as_str(),
                ))
        });
    Ok(latest)
}

/// Returns the trunk tip recorded in `detail` of the newest closed `needs_approval` merge
/// of `(trunk_key, pull_request, head)`, if that refusal recorded one (`specs/ap/merge.md` R5).
fn approved_overlap_tip(
    s: &mut impl System,
    store: Option<&str>,
    trunk_key: &str,
    pull_request: u64,
    head: &str,
    merge_key: &str,
) -> Result<Option<String>, Failure> {
    let latest = newest_needs_approval(s, store, trunk_key, pull_request, head, Some(merge_key))?;
    Ok(latest.and_then(|(_, f)| f["detail"].as_str().filter(|d| hex40(d)).map(str::to_owned)))
}

/// Finds the landing commit on the first-parent line from `base` to `tip` (`specs/ap/merge.md` R10):
/// - `MachineMerge`: `candidate` itself, passing `accept::check` as `Tree::MachineMerge`.
/// - `UpToDate`: the two-parent commit with first parent `base`, second parent `head`, passing
///   `accept::check` as `Tree::SecondParent`.
fn find_landing_commit(
    s: &mut impl System,
    wt: &str,
    mode: MergeMode,
    base: &str,
    head: &str,
    candidate: &str,
    tip: &str,
) -> Result<Option<String>, Failure> {
    if tip == base {
        return Ok(None);
    }
    let range = format!("{base}..{tip}");
    let out = git_stdout(
        s,
        wt,
        &["rev-list", "--first-parent", "--parents", &range],
        30_000,
    )?;
    // Walk and also verify `base` is actually reached as the first parent at the bottom of the walk.
    let mut chain: Vec<Vec<String>> = vec![];
    for line in out.lines().filter(|l| !l.trim().is_empty()) {
        chain.push(line.split_whitespace().map(str::to_owned).collect());
    }
    if chain.is_empty() {
        return Ok(None);
    }
    // Check that the last commit on the first-parent chain has `base` as its first parent.
    let reaches_base = chain
        .last()
        .and_then(|parts| parts.get(1))
        .is_some_and(|p1| p1 == base);
    if !reaches_base {
        return Ok(None);
    }
    match mode {
        MergeMode::MachineMerge => {
            for parts in &chain {
                if parts.first().map(String::as_str) == Some(candidate) {
                    let (_, verdict) = accept::check(s, wt, candidate);
                    if verdict == Tree::MachineMerge {
                        return Ok(Some(candidate.to_owned()));
                    }
                    return Ok(None);
                }
            }
            Ok(None)
        }
        MergeMode::UpToDate => {
            for parts in &chain {
                if parts.len() == 3 && parts[1] == base && parts[2] == head {
                    let commit = &parts[0];
                    let (_, verdict) = accept::check(s, wt, commit);
                    if verdict == Tree::SecondParent {
                        return Ok(Some(commit.clone()));
                    }
                }
            }
            Ok(None)
        }
    }
}

fn delete_train_branch_best_effort(s: &mut impl System, wt: &str, merge_key: &str) {
    let full_ref = format!("refs/heads/train/{merge_key}");
    let exists = git_call(
        s,
        Some(wt),
        &[],
        &["ls-remote", "--heads", "origin", &full_ref],
        30_000,
    )
    .is_ok_and(|r| r.success && !r.stdout.is_empty());
    if exists {
        let delete_spec = format!(":{full_ref}");
        let _ = git_call(s, Some(wt), &[], &["push", "origin", &delete_spec], 60_000);
    }
}

fn is_non_fast_forward(msg: &str) -> bool {
    msg.contains("non-fast-forward")
        || msg.contains("fetch first")
        || msg.contains("cannot lock ref")
}

// ---- Worker Store Helpers (role `train`) -------------------------------------------------------

fn train_actor() -> Actor<'static> {
    Actor {
        agent: "ap-merge",
        session: "ap-merge",
        role: "train",
    }
}

fn apply_sync_trunk(
    s: &mut impl System,
    store: Option<&str>,
    trunk_key: &str,
    tip: &str,
) -> Result<(), Failure> {
    let actor = train_actor();
    let action = actions::SyncTrunk {
        trunk: Id::new(trunk_key),
        tip: CommitOrDigest(tip.to_owned()),
    };
    let rid = new_rid(s, "msync");
    store::apply_action(s, store, &actor.call(rid), &action).map(drop)
}

fn apply_refuse_merge(
    s: &mut impl System,
    store: Option<&str>,
    merge_key: &str,
    outcome: MergeOutcome,
    overlap: Option<(i64, bool)>,
    detail: Option<&str>,
) -> Result<(), Failure> {
    let actor = train_actor();
    let action = actions::RefuseMerge {
        merge: Id::new(merge_key),
        outcome,
        overlap_files: overlap.map(|(n, _)| n),
        overlap_guarded: overlap.map(|(_, g)| g),
        detail: detail.map(clamp_detail),
    };
    let rid = new_rid(s, "mref");
    store::apply_action(s, store, &actor.call(rid), &action).map(drop)
}

struct CloseParams<'a> {
    merge_key: &'a str,
    trunk_key: &'a str,
    outcome: MergeOutcome,
    merged_commit: Option<&'a str>,
    check_conclusion: Option<&'a str>,
    check_seconds: Option<i64>,
    landing_seconds: i64,
    detail: Option<&'a str>,
}

fn apply_close_merge(
    s: &mut impl System,
    store: Option<&str>,
    p: &CloseParams<'_>,
) -> Result<(), Failure> {
    let actor = train_actor();
    let action = actions::CloseMerge {
        merge: Id::new(p.merge_key),
        trunk: Id::new(p.trunk_key),
        outcome: p.outcome,
        merged_commit: p.merged_commit.map(|c| CommitOrDigest(c.to_owned())),
        check_conclusion: p.check_conclusion.map(str::to_owned),
        check_seconds: p.check_seconds,
        landing_seconds: p.landing_seconds.max(0),
        detail: p.detail.map(clamp_detail),
    };
    let rid = new_rid(s, "mcls");
    store::apply_action(s, store, &actor.call(rid), &action).map(drop)
}

fn open_incident_finding_best_effort(
    s: &mut impl System,
    store: Option<&str>,
    tag: &str,
    subject: Option<SubjectRef>,
    summary: &str,
    evidence: Option<&str>,
) {
    let actor = train_actor();
    let h = digest(format!("{tag}:{summary}").as_bytes());
    let key = format!("merge-train-{tag}-{}", &h[..16]);
    let mut sum = String::new();
    for ch in summary.chars() {
        if sum.len() + ch.len_utf8() > 600 {
            break;
        }
        sum.push(ch);
    }
    let ev = evidence.map(|e| {
        let mut out = String::new();
        for ch in e.chars() {
            if out.len() + ch.len_utf8() > 2000 {
                break;
            }
            out.push(ch);
        }
        out
    });
    let action = actions::OpenFinding {
        finding: Id::new(&key),
        kind: FindingKind::Incident,
        detector: "merge-train".to_owned(),
        summary: sum,
        evidence: ev,
        severity: FindingSeverity::Act,
        subject,
    };
    let rid = new_rid(s, "mfnd");
    let _ = store::apply_action(s, store, &actor.call(rid), &action);
}

/// Opens the finding `key` as `actor` (R9, R22). A key used before is refused by the store
/// (`revision_conflict`), which is how a finding is opened once.
#[expect(
    clippy::too_many_arguments,
    reason = "one open_finding with its seven members and its caller"
)]
fn open_finding_as(
    s: &mut impl System,
    store: Option<&str>,
    actor: &Actor<'_>,
    key: &str,
    (kind, severity): (FindingKind, FindingSeverity),
    detector: &str,
    summary: &str,
    evidence: Option<&str>,
) -> Result<(), Failure> {
    let clip = |t: &str, max: usize| {
        let mut out = String::new();
        for ch in t.chars() {
            if out.len() + ch.len_utf8() > max {
                break;
            }
            out.push(ch);
        }
        out
    };
    let action = actions::OpenFinding {
        finding: Id::new(key),
        kind,
        detector: detector.to_owned(),
        summary: clip(summary, 600),
        evidence: evidence.map(|e| clip(e, 2000)),
        severity,
        subject: None,
    };
    let rid = new_rid(s, "mfnd");
    store::apply_action(s, store, &actor.call(rid), &action)
        .map(drop)
        .map_err(store_refusal)
}

/// R22: the train's post of `lead-review` `success` on `status_commit`. A post that fails while the
/// store answers is recorded once for the merge as one finding of the detector
/// `lead_review_post_failed`; the failure is then returned as it always was.
fn post_lead_review_success(
    s: &mut impl System,
    store: Option<&str>,
    sm: &StartedMerge,
    status_commit: &str,
) -> Result<(), Failure> {
    let target = json!({"repository": sm.repository, "head": status_commit});
    let Err(f) = review::post(
        s,
        &target,
        "success",
        &format!("review {} accept", sm.review_key),
    ) else {
        return Ok(());
    };
    let reply = crate::host::redact(f.detail.to_string().as_bytes());
    let key = format!(
        "lead-review-post-failed-{}",
        &digest(sm.key.as_bytes())[..16]
    );
    let _ = open_finding_as(
        s,
        store,
        &train_actor(),
        &key,
        (FindingKind::Incident, FindingSeverity::Act),
        LEAD_REVIEW_POST_FAILED,
        &format!(
            "merge {} on {}: the train could not post lead-review success on {}",
            sm.key, sm.trunk_key, status_commit
        ),
        Some(&reply),
    );
    Err(f)
}

fn post_lead_review_failure_best_effort(
    s: &mut impl System,
    repository: &str,
    status_commit: &str,
    merge_key: &str,
    outcome: &str,
) {
    let mut desc = format!("merge {merge_key} {outcome}");
    if desc.len() > 140 {
        desc.truncate(140);
    }
    let target = json!({"repository": repository, "head": status_commit});
    let _ = review::post(s, &target, "failure", &desc);
}

// ---- Worker State & Core Flow (R3-R11) ---------------------------------------------------------

struct StartedMerge {
    key: String,
    trunk_key: String,
    repository: String,
    trunk_branch: String,
    pull_request: u64,
    head: String,
    review_key: String,
    unit_key: Option<String>,
    intent_key: Option<String>,
    mode: MergeMode,
    base: String,
    candidate: String,
    started_at_secs: u64,
    permitted: bool,
    /// R18: `rerun_passed|rerun_failed|rerun_check_time:<first failed run id>:<failed jobs>`
    /// once the worker has asked GitHub to rerun the failed jobs of the candidate's run.
    flake: Option<String>,
}

impl StartedMerge {
    fn status_commit(&self) -> &str {
        match self.mode {
            MergeMode::UpToDate => &self.head,
            MergeMode::MachineMerge => &self.candidate,
        }
    }
}

struct WorkerConfig {
    check_minutes: u64,
    guarded: Vec<String>,
}

struct NonLanded<'a> {
    outcome: MergeOutcome,
    detail: Option<&'a str>,
    check_conclusion: Option<&'a str>,
    check_seconds: Option<i64>,
}

/// Closes a started merge with a non-landed outcome, posts `lead-review` `failure` on the status
/// commit whenever `sm.permitted` is true (Decision 5 / Notes), and deletes the train branch if
/// `machine_merge`.
fn finish_non_landed(
    s: &mut impl System,
    store: Option<&str>,
    wt: &str,
    sm: &StartedMerge,
    info: NonLanded<'_>,
) -> Result<Value, Failure> {
    let NonLanded {
        outcome,
        detail,
        check_conclusion,
        check_seconds,
    } = info;
    // R18: a close after a rerun keeps the first failed run and its jobs in its detail.
    let detail = detail.or(sm.flake.as_deref());
    let landing_seconds = wall_secs(s).saturating_sub(sm.started_at_secs) as i64;
    apply_close_merge(
        s,
        store,
        &CloseParams {
            merge_key: &sm.key,
            trunk_key: &sm.trunk_key,
            outcome,
            merged_commit: None,
            check_conclusion,
            check_seconds,
            landing_seconds,
            detail,
        },
    )?;
    if sm.permitted {
        post_lead_review_failure_best_effort(
            s,
            &sm.repository,
            sm.status_commit(),
            &sm.key,
            outcome.as_str(),
        );
    }
    if sm.mode == MergeMode::MachineMerge {
        delete_train_branch_best_effort(s, wt, &sm.key);
    }
    Ok(json!({
        "merge": sm.key,
        "trunk": sm.trunk_key,
        "pull_request": sm.pull_request,
        "mode": sm.mode.as_str(),
        "outcome": outcome.as_str(),
        "detail": detail.map(clamp_detail),
    }))
}

/// R10: Closes a merge as `landed` after reading the branch back, syncs trunk if tip moved past
/// the landing commit, applies `merge_unit` (opening an incident finding on refusal), starts
/// `ap-deliver.service` best-effort, and deletes the train branch.
fn finish_landed(
    s: &mut impl System,
    store: Option<&str>,
    wt: &str,
    sm: &StartedMerge,
    landed_commit: &str,
    new_tip: &str,
    check_seconds: Option<i64>,
) -> Result<Value, Failure> {
    let landing_seconds = wall_secs(s).saturating_sub(sm.started_at_secs) as i64;
    apply_close_merge(
        s,
        store,
        &CloseParams {
            merge_key: &sm.key,
            trunk_key: &sm.trunk_key,
            outcome: MergeOutcome::Landed,
            merged_commit: Some(landed_commit),
            check_conclusion: Some("success"),
            check_seconds,
            landing_seconds,
            detail: sm.flake.as_deref(),
        },
    )?;
    if new_tip != landed_commit {
        apply_sync_trunk(s, store, &sm.trunk_key, new_tip)?;
    }
    let mut unit_merged = Value::Null;
    if let Some(unit_key) = sm.unit_key.as_deref() {
        let actor = train_actor();
        let action = actions::MergeUnit {
            unit: Id::new(unit_key),
            head: CommitOrDigest(sm.head.clone()),
            merged_commit: CommitOrDigest(landed_commit.to_owned()),
            intent: sm.intent_key.as_deref().map(Id::new),
        };
        let rid = new_rid(s, "munit");
        match store::apply_action(s, store, &actor.call(rid), &action) {
            Ok(_) => unit_merged = json!(true),
            Err(f) => {
                let code = store::code(&f);
                open_incident_finding_best_effort(
                    s,
                    store,
                    "merge-unit",
                    Some(Id::<objects::Unit>::new(unit_key).into()),
                    &format!(
                        "merge {} landed commit {} but merge_unit for {} was refused ({})",
                        sm.key, landed_commit, unit_key, code
                    ),
                    Some(&f.detail.to_string()),
                );
                unit_merged = json!(false);
            }
        }
    }
    let deliver = start_service_best_effort(s, "ap-deliver.service");
    if sm.mode == MergeMode::MachineMerge {
        delete_train_branch_best_effort(s, wt, &sm.key);
    }
    let mut out = json!({
        "merge": sm.key,
        "trunk": sm.trunk_key,
        "pull_request": sm.pull_request,
        "mode": sm.mode.as_str(),
        "outcome": "landed",
        "merged_commit": landed_commit,
        "unit_merged": unit_merged,
        "deliver": deliver,
    });
    if let Some(flake) = &sm.flake {
        out["detail"] = json!(clamp_detail(flake));
    }
    Ok(out)
}

/// R10 read-back after a landing attempt (or on restart after permit).
fn read_back_and_close(
    s: &mut impl System,
    store: Option<&str>,
    wt: &str,
    sm: &StartedMerge,
    check_seconds: Option<i64>,
    fallback_detail: Option<&str>,
) -> Result<Value, Failure> {
    let new_tip = fetch_branch(s, wt, &sm.trunk_branch)?;
    if let Some(landed_commit) =
        find_landing_commit(s, wt, sm.mode, &sm.base, &sm.head, &sm.candidate, &new_tip)?
    {
        return finish_landed(s, store, wt, sm, &landed_commit, &new_tip, check_seconds);
    }
    if new_tip != sm.base {
        let out = finish_non_landed(
            s,
            store,
            wt,
            sm,
            NonLanded {
                outcome: MergeOutcome::BaseMoved,
                detail: None,
                check_conclusion: Some("success"),
                check_seconds,
            },
        )?;
        let _ = apply_sync_trunk(s, store, &sm.trunk_key, &new_tip);
        Ok(out)
    } else {
        finish_non_landed(
            s,
            store,
            wt,
            sm,
            NonLanded {
                outcome: MergeOutcome::Failed,
                detail: fallback_detail,
                check_conclusion: Some("success"),
                check_seconds,
            },
        )
    }
}

/// R7 -> R8 -> R9 -> R10 for a started merge.
fn drive_from_r7(
    s: &mut impl System,
    store: Option<&str>,
    wt: &str,
    mut sm: StartedMerge,
    remaining_check: Duration,
) -> Result<Value, Failure> {
    let check_start = s.now();
    let deadline = check_start + remaining_check;

    // R7: Required check
    let (check_outcome, rerun) = match sm.mode {
        MergeMode::UpToDate => (
            github::wait_pr_checks(s, &sm.repository, sm.pull_request, &sm.head, deadline)?,
            None,
        ),
        MergeMode::MachineMerge => {
            let train_ref = format!("refs/heads/train/{}", sm.key);
            let remote = remote_url_for(&sm.repository);
            let existing = ls_remote_ref(s, &remote, &train_ref)?;
            if existing.as_deref() != Some(sm.candidate.as_str()) {
                let push_spec = format!("{}:{train_ref}", sm.candidate);
                let reply = git_call(s, Some(wt), &[], &["push", "origin", &push_spec], 120_000)?;
                if !reply.success {
                    return Err(fail(
                        "git_failed",
                        "push_train",
                        json!(crate::host::redact(&reply.bytes)),
                    ));
                }
            }
            github::wait_commit_checks(s, &sm.repository, &sm.candidate, deadline)?
        }
    };
    if let Some(first) = rerun {
        let label = match &check_outcome {
            CheckOutcome::Passed => "rerun_passed",
            CheckOutcome::Failed { .. } => "rerun_failed",
            _ => "rerun_check_time",
        };
        sm.flake = Some(format!("{label}:{first}"));
    }
    let check_seconds = s.now().saturating_duration_since(check_start).as_secs() as i64;

    match check_outcome {
        CheckOutcome::Passed => {}
        CheckOutcome::Failed { conclusion, detail } => {
            return finish_non_landed(
                s,
                store,
                wt,
                &sm,
                NonLanded {
                    outcome: MergeOutcome::CheckFailed,
                    detail: detail.as_deref(),
                    check_conclusion: Some(&conclusion),
                    check_seconds: Some(check_seconds),
                },
            );
        }
        CheckOutcome::TimedOut => {
            return finish_non_landed(
                s,
                store,
                wt,
                &sm,
                NonLanded {
                    outcome: MergeOutcome::CheckFailed,
                    detail: sm.flake.as_deref().or(Some("check_time")),
                    check_conclusion: Some("timed_out"),
                    check_seconds: Some(check_seconds),
                },
            );
        }
        CheckOutcome::PrMerged => {
            // Merged outside the train before permit: never closed landed.
            let new_tip = fetch_branch(s, wt, &sm.trunk_branch)?;
            let out = finish_non_landed(
                s,
                store,
                wt,
                &sm,
                NonLanded {
                    outcome: MergeOutcome::BaseMoved,
                    detail: Some("external_merge"),
                    check_conclusion: None,
                    check_seconds: Some(check_seconds),
                },
            )?;
            if new_tip != sm.base {
                let _ = apply_sync_trunk(s, store, &sm.trunk_key, &new_tip);
            }
            open_incident_finding_best_effort(
                s,
                store,
                "external-merge",
                Some(Id::<objects::Trunk>::new(&sm.trunk_key).into()),
                &format!(
                    "merge {} pull request #{} merged outside the train before permit_landing",
                    sm.key, sm.pull_request
                ),
                Some(&format!("base={} tip={}", sm.base, new_tip)),
            );
            return Ok(out);
        }
        CheckOutcome::PrChanged(why) => {
            return finish_non_landed(
                s,
                store,
                wt,
                &sm,
                NonLanded {
                    outcome: MergeOutcome::Failed,
                    detail: Some(why),
                    check_conclusion: None,
                    check_seconds: Some(check_seconds),
                },
            );
        }
    }

    // R8: Validate merge_unit (when merge has a unit) and apply permit_landing.
    let actor = train_actor();
    if let Some(unit_key) = sm.unit_key.as_deref() {
        let merge_unit_action = actions::MergeUnit {
            unit: Id::new(unit_key),
            head: CommitOrDigest(sm.head.clone()),
            merged_commit: CommitOrDigest(sm.candidate.clone()),
            intent: sm.intent_key.as_deref().map(Id::new),
        };
        let rid = new_rid(s, "mval");
        let val = store::validate_action(s, store, &actor.call(rid), &merge_unit_action)?;
        if val["result"]["valid"] != true {
            let failed_code = val["result"]["criteria"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["passed"] == false)
                .and_then(|c| c["code"].as_str())
                .unwrap_or("unit_not_accepted");
            let (outcome, detail) = match failed_code {
                "held" => (MergeOutcome::Held, Some("unit_held")),
                other => (MergeOutcome::Failed, Some(other)),
            };
            return finish_non_landed(
                s,
                store,
                wt,
                &sm,
                NonLanded {
                    outcome,
                    detail,
                    check_conclusion: Some("success"),
                    check_seconds: Some(check_seconds),
                },
            );
        }
    }

    let permit = actions::PermitLanding {
        merge: Id::new(&sm.key),
        trunk: Id::new(&sm.trunk_key),
        review: Id::new(&sm.review_key),
        unit: sm.unit_key.as_deref().map(Id::new),
        intent: sm.intent_key.as_deref().map(Id::new),
    };
    let rid = new_rid(s, "mperm");
    if let Err(f) = store::apply_action(s, store, &actor.call(rid), &permit) {
        if f.code == store::REFUSED {
            let code = store::code(&f);
            let (outcome, detail) = match code.as_str() {
                "review_not_accepting" => (MergeOutcome::ReviewMissing, None),
                "held" | "unit_held" => (MergeOutcome::Held, None),
                other => (MergeOutcome::Failed, Some(other)),
            };
            return finish_non_landed(
                s,
                store,
                wt,
                &sm,
                NonLanded {
                    outcome,
                    detail,
                    check_conclusion: Some("success"),
                    check_seconds: Some(check_seconds),
                },
            );
        }
        return Err(f);
    }
    sm.permitted = true;

    // R9: Landing (Order per Decision 5: permit -> base re-sync [machine_merge only] ->
    // lead-review success -> push / merge button -> R10 read-back).
    match sm.mode {
        MergeMode::UpToDate => {
            post_lead_review_success(s, store, &sm, &sm.head)?;
            let (ok, reply) = github::pr_merge(s, &sm.repository, sm.pull_request, &sm.head)?;
            // A refused call keeps GitHub's redacted reply as the detail; a landing despite it still closes landed.
            let refusal = (!ok).then(|| format!("pr_merge:{reply}"));
            read_back_and_close(s, store, wt, &sm, Some(check_seconds), refusal.as_deref())
        }
        MergeMode::MachineMerge => {
            // R9 steps (1) & (2): read .base.sha and PATCH if stale, up to 3 reads 5s apart.
            let synced = github::sync_pr_base(
                s,
                &sm.repository,
                sm.pull_request,
                &sm.trunk_branch,
                &sm.base,
                false,
            )?;
            if !synced {
                return finish_non_landed(
                    s,
                    store,
                    wt,
                    &sm,
                    NonLanded {
                        outcome: MergeOutcome::Failed,
                        detail: Some("base_not_synced"),
                        check_conclusion: Some("success"),
                        check_seconds: Some(check_seconds),
                    },
                );
            }

            // Post lead-review success on candidate through the Lead's App.
            post_lead_review_success(s, store, &sm, &sm.candidate)?;

            // R9 step (3): fast-forward push of candidate to trunk branch (never force, no bypass).
            let push_spec = format!("{}:refs/heads/{}", sm.candidate, sm.trunk_branch);
            let mut retried_pr_rule = false;
            loop {
                let reply = git_call(s, Some(wt), &[], &["push", "origin", &push_spec], 120_000)?;
                let msg = String::from_utf8_lossy(&reply.bytes);
                if reply.success {
                    if msg.contains("Bypassed rule violations") {
                        open_incident_finding_best_effort(
                            s,
                            store,
                            "bypassed-rules",
                            Some(Id::<objects::Trunk>::new(&sm.trunk_key).into()),
                            &format!(
                                "merge {} push to {} reported Bypassed rule violations",
                                sm.key, sm.trunk_key
                            ),
                            Some(&crate::host::redact(&reply.bytes)),
                        );
                    }
                    return read_back_and_close(s, store, wt, &sm, Some(check_seconds), None);
                }

                // Decision (4): "required status checks are expected" wins even when both texts appear.
                if msg.contains("required status checks are expected") {
                    return finish_non_landed(
                        s,
                        store,
                        wt,
                        &sm,
                        NonLanded {
                            outcome: MergeOutcome::CheckFailed,
                            detail: Some("required_status_checks"),
                            check_conclusion: Some("failure"),
                            check_seconds: Some(check_seconds),
                        },
                    );
                }
                if msg.contains("Changes must be made through a pull request.") {
                    if !retried_pr_rule {
                        retried_pr_rule = true;
                        let resynced = github::sync_pr_base(
                            s,
                            &sm.repository,
                            sm.pull_request,
                            &sm.trunk_branch,
                            &sm.base,
                            true,
                        )?;
                        if !resynced {
                            return finish_non_landed(
                                s,
                                store,
                                wt,
                                &sm,
                                NonLanded {
                                    outcome: MergeOutcome::Failed,
                                    detail: Some("base_not_synced"),
                                    check_conclusion: Some("success"),
                                    check_seconds: Some(check_seconds),
                                },
                            );
                        }
                        continue;
                    }
                    return finish_non_landed(
                        s,
                        store,
                        wt,
                        &sm,
                        NonLanded {
                            outcome: MergeOutcome::Failed,
                            detail: Some("pull_request_rule"),
                            check_conclusion: Some("success"),
                            check_seconds: Some(check_seconds),
                        },
                    );
                }
                if is_non_fast_forward(&msg) {
                    return finish_non_landed(
                        s,
                        store,
                        wt,
                        &sm,
                        NonLanded {
                            outcome: MergeOutcome::BaseMoved,
                            detail: None,
                            check_conclusion: Some("success"),
                            check_seconds: Some(check_seconds),
                        },
                    );
                }
                // Unknown push failure: R10 read-back decides whether it actually landed.
                return read_back_and_close(
                    s,
                    store,
                    wt,
                    &sm,
                    Some(check_seconds),
                    Some("push_failed"),
                );
            }
        }
    }
}

/// R11: Recovers a started merge found when the worker begins.
fn recover_started_merge(
    s: &mut impl System,
    store: Option<&str>,
    clones: &mut BTreeMap<String, TrunkClone>,
    trunk_key: &str,
    trunk: &Value,
    merge_key: &str,
    cfg: &WorkerConfig,
) -> Result<Value, Failure> {
    let Some(m) = store::get_of::<objects::Merge>(s, store, merge_key)? else {
        return Err(error("store_answer_unreadable", "merge"));
    };
    let repository = m["repository"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?
        .to_owned();
    let trunk_branch = trunk["branch"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "trunk"))?
        .to_owned();
    let pull_request = m["pull_request"]
        .as_u64()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let head = m["head"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?
        .to_owned();
    let head_branch = m["head_branch"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?
        .to_owned();
    let review_key = m["review"]["native_key"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?
        .to_owned();
    let unit_key = m["unit"]["native_key"].as_str().map(str::to_owned);
    let intent_key = m["intent"]["native_key"].as_str().map(str::to_owned);
    let mode = m["mode"]
        .as_str()
        .and_then(MergeMode::parse)
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
    let base = m["base"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?
        .to_owned();
    let candidate = m["candidate"]
        .as_str()
        .ok_or_else(|| error("store_answer_unreadable", "merge"))?
        .to_owned();
    let started_at_secs = m["started_at"]
        .as_str()
        .and_then(parse_utc_secs)
        .unwrap_or_else(|| wall_secs(s));
    let permitted = !m["permitted_at"].is_null();

    let sm = StartedMerge {
        key: merge_key.to_owned(),
        trunk_key: trunk_key.to_owned(),
        repository: repository.clone(),
        trunk_branch: trunk_branch.clone(),
        pull_request,
        head: head.clone(),
        review_key,
        unit_key,
        intent_key,
        mode,
        base: base.clone(),
        candidate: candidate.clone(),
        started_at_secs,
        permitted,
        flake: None,
    };

    let wt = ensure_trunk_clone(s, clones, &repository)?.to_owned();
    let new_tip = ensure_commits_fetched(
        s,
        &wt,
        &trunk_branch,
        &head_branch,
        pull_request,
        merge_key,
        &[&base, &head],
    )?;

    // R11 step 1: Rebuild candidate and compare with recorded candidate.
    let rebuilt_matches = match build_candidate(
        s,
        &wt,
        &CandidateSpec {
            repository: &repository,
            pull_request,
            head_branch: &head_branch,
            merge_key,
            tip: &base,
            head: &head,
        },
    ) {
        Ok(CandidateBuild::Built(b)) => b.candidate == candidate && b.mode == mode,
        Ok(CandidateBuild::Conflict) => false,
        Err(_) => false,
    };
    if !rebuilt_matches {
        return finish_non_landed(
            s,
            store,
            &wt,
            &sm,
            NonLanded {
                outcome: MergeOutcome::Failed,
                detail: Some("candidate_differs"),
                check_conclusion: None,
                check_seconds: None,
            },
        );
    }

    // R11 step 2: Read the real branch.
    if sm.permitted {
        // Look for the landing on the first-parent line from base to tip as R10 says.
        if let Some(landed_commit) =
            find_landing_commit(s, &wt, sm.mode, &sm.base, &sm.head, &sm.candidate, &new_tip)?
        {
            return finish_landed(s, store, &wt, &sm, &landed_commit, &new_tip, None);
        }
        if new_tip != sm.base {
            let out = finish_non_landed(
                s,
                store,
                &wt,
                &sm,
                NonLanded {
                    outcome: MergeOutcome::BaseMoved,
                    detail: None,
                    check_conclusion: None,
                    check_seconds: None,
                },
            )?;
            let _ = apply_sync_trunk(s, store, &sm.trunk_key, &new_tip);
            return Ok(out);
        }
    } else if new_tip != sm.base {
        // Never permitted and trunk moved: NEVER closed landed, whatever the branch holds.
        let out = finish_non_landed(
            s,
            store,
            &wt,
            &sm,
            NonLanded {
                outcome: MergeOutcome::BaseMoved,
                detail: Some("external_merge"),
                check_conclusion: None,
                check_seconds: None,
            },
        )?;
        apply_sync_trunk(s, store, &sm.trunk_key, &new_tip)?;
        open_incident_finding_best_effort(
            s,
            store,
            "external-merge",
            Some(Id::<objects::Trunk>::new(&sm.trunk_key).into()),
            &format!(
                "started unpermitted merge {} found trunk {} moved from {} to {}",
                sm.key, sm.trunk_key, sm.base, new_tip
            ),
            None,
        );
        return Ok(out);
    }

    // Base is still the tip: check age against merge.check_minutes.
    let elapsed_secs = wall_secs(s).saturating_sub(sm.started_at_secs);
    let max_secs = cfg.check_minutes * 60;
    if elapsed_secs >= max_secs {
        return finish_non_landed(
            s,
            store,
            &wt,
            &sm,
            NonLanded {
                outcome: MergeOutcome::Failed,
                detail: Some("check_time"),
                check_conclusion: None,
                check_seconds: None,
            },
        );
    }
    let remaining = Duration::from_secs(max_secs.saturating_sub(elapsed_secs));
    drive_from_r7(s, store, &wt, sm, remaining)
}

/// R4 -> R5 -> R6 -> R7 -> R8 -> R9 -> R10 for the oldest queued merge of `trunk_key`.
fn process_queued_merge(
    s: &mut impl System,
    store: Option<&str>,
    clones: &mut BTreeMap<String, TrunkClone>,
    trunk_key: &str,
    merge_key: &str,
    cfg: &WorkerConfig,
) -> Result<Option<Value>, Failure> {
    for _attempt in 0..MAX_START_RETRIES {
        let Some(trunk) = store::get_of::<objects::Trunk>(s, store, trunk_key)? else {
            return Err(error("store_answer_unreadable", "trunk"));
        };
        if !trunk["active_merge"].is_null() {
            // Another merge became active; caller loop will handle it.
            return Ok(None);
        }
        let Some(m) = store::get_of::<objects::Merge>(s, store, merge_key)? else {
            return Ok(None);
        };
        if m["status"] != "queued" {
            return Ok(None);
        }
        let repository = m["repository"]
            .as_str()
            .ok_or_else(|| error("store_answer_unreadable", "merge"))?
            .to_owned();
        let trunk_branch = trunk["branch"]
            .as_str()
            .ok_or_else(|| error("store_answer_unreadable", "trunk"))?
            .to_owned();
        let recorded_tip = trunk["tip"]
            .as_str()
            .ok_or_else(|| error("store_answer_unreadable", "trunk"))?
            .to_owned();
        let pull_request = m["pull_request"]
            .as_u64()
            .ok_or_else(|| error("store_answer_unreadable", "merge"))?;
        let head = m["head"]
            .as_str()
            .ok_or_else(|| error("store_answer_unreadable", "merge"))?
            .to_owned();
        let head_branch = m["head_branch"]
            .as_str()
            .ok_or_else(|| error("store_answer_unreadable", "merge"))?
            .to_owned();
        let review_key = m["review"]["native_key"]
            .as_str()
            .ok_or_else(|| error("store_answer_unreadable", "merge"))?
            .to_owned();
        let unit_key = m["unit"]["native_key"].as_str().map(str::to_owned);
        let intent_key = m["intent"]["native_key"].as_str().map(str::to_owned);
        let approved = !m["approved_by"].is_null();
        let queued_at_secs = m["queued_at"]
            .as_str()
            .and_then(parse_utc_secs)
            .unwrap_or_else(|| wall_secs(s));

        // R4: Read real branch tip and sync trunk if it moved while no merge is started.
        let remote = remote_url_for(&repository);
        let trunk_ref = format!("refs/heads/{trunk_branch}");
        let real_tip = ls_remote_ref(s, &remote, &trunk_ref)?
            .ok_or_else(|| fail("git_failed", "ls_remote", json!("trunk_ref_missing")))?;
        if real_tip != recorded_tip {
            apply_sync_trunk(s, store, trunk_key, &real_tip)?;
        }

        // R4: Read pull request.
        let pr: PullRequest = github::read_pr(s, &repository, pull_request)?;
        if pr.state == "CLOSED" {
            apply_refuse_merge(
                s,
                store,
                merge_key,
                MergeOutcome::HeadMoved,
                None,
                Some("pr_closed"),
            )?;
            return Ok(Some(json!({
                "merge": merge_key,
                "trunk": trunk_key,
                "pull_request": pull_request,
                "outcome": "head_moved",
                "detail": "pr_closed",
            })));
        }
        if pr.state == "MERGED" {
            let wt = ensure_trunk_clone(s, clones, &repository)?.to_owned();
            let tip = fetch_branch(s, &wt, &trunk_branch)?;
            if tip != real_tip {
                apply_sync_trunk(s, store, trunk_key, &tip)?;
            }
            if commit_present(s, &wt, &head) && is_ancestor(s, &wt, &head, &tip) {
                apply_refuse_merge(
                    s,
                    store,
                    merge_key,
                    MergeOutcome::Failed,
                    None,
                    Some("head_in_trunk"),
                )?;
                return Ok(Some(json!({
                    "merge": merge_key,
                    "trunk": trunk_key,
                    "pull_request": pull_request,
                    "outcome": "failed",
                    "detail": "head_in_trunk",
                })));
            }
            apply_refuse_merge(
                s,
                store,
                merge_key,
                MergeOutcome::HeadMoved,
                None,
                Some("pr_merged"),
            )?;
            return Ok(Some(json!({
                "merge": merge_key,
                "trunk": trunk_key,
                "pull_request": pull_request,
                "outcome": "head_moved",
                "detail": "pr_merged",
            })));
        }
        if pr.state != "OPEN" || pr.head_oid != head {
            apply_refuse_merge(s, store, merge_key, MergeOutcome::HeadMoved, None, None)?;
            return Ok(Some(json!({
                "merge": merge_key,
                "trunk": trunk_key,
                "pull_request": pull_request,
                "outcome": "head_moved",
            })));
        }

        // R4: Verify newest closed packet review still accepts and the recorded review is still closed accept.
        let newest = newest_closed_packet_review(s, store, &repository, pull_request, &head)?;
        let recorded_rev = store::get_of::<objects::Review>(s, store, &review_key)?;
        let review_ok = newest.is_some_and(|(_, f)| f["verdict"] == "accept")
            && recorded_rev.is_some_and(|rv| rv["status"] == "closed" && rv["verdict"] == "accept");
        if !review_ok {
            apply_refuse_merge(s, store, merge_key, MergeOutcome::ReviewMissing, None, None)?;
            return Ok(Some(json!({
                "merge": merge_key,
                "trunk": trunk_key,
                "pull_request": pull_request,
                "outcome": "review_missing",
            })));
        }

        // R4: Ensure clone & fetch trunk and head, and check `head_in_trunk`.
        let wt = ensure_trunk_clone(s, clones, &repository)?.to_owned();
        let fetched_tip = ensure_commits_fetched(
            s,
            &wt,
            &trunk_branch,
            &head_branch,
            pull_request,
            merge_key,
            &[&real_tip, &head],
        )?;
        let tip = if fetched_tip != real_tip {
            apply_sync_trunk(s, store, trunk_key, &fetched_tip)?;
            fetched_tip
        } else {
            real_tip
        };

        if is_ancestor(s, &wt, &head, &tip) {
            apply_refuse_merge(
                s,
                store,
                merge_key,
                MergeOutcome::Failed,
                None,
                Some("head_in_trunk"),
            )?;
            return Ok(Some(json!({
                "merge": merge_key,
                "trunk": trunk_key,
                "pull_request": pull_request,
                "outcome": "failed",
                "detail": "head_in_trunk",
            })));
        }

        // R5: Build candidate via accept::merge_tree_kept + git commit-tree + accept::check.
        let built = match build_candidate(
            s,
            &wt,
            &CandidateSpec {
                repository: &repository,
                pull_request,
                head_branch: &head_branch,
                merge_key,
                tip: &tip,
                head: &head,
            },
        )? {
            CandidateBuild::Built(b) => b,
            CandidateBuild::Conflict => {
                apply_refuse_merge(s, store, merge_key, MergeOutcome::Conflict, None, None)?;
                return Ok(Some(json!({
                    "merge": merge_key,
                    "trunk": trunk_key,
                    "pull_request": pull_request,
                    "outcome": "conflict",
                })));
            }
        };

        // R5: Count re-levels and overlap files; refuse needs_approval on unapproved guarded
        // overlap, or when a guarded overlapping file changed on trunk after the approved tip.
        let (relevels, overlap_files, guarded_overlap) =
            count_relevels_and_overlap(s, &wt, &tip, &head, &cfg.guarded)?;
        let overlap_guarded = !guarded_overlap.is_empty();
        let approval_covers = if !overlap_guarded {
            true
        } else if !approved {
            false
        } else {
            match approved_overlap_tip(s, store, trunk_key, pull_request, &head, merge_key)? {
                Some(atip) if atip == tip => true,
                Some(atip) if commit_present(s, &wt, &atip) => {
                    let changed = diff_paths(s, &wt, &atip, &tip)?;
                    !guarded_overlap.iter().any(|p| changed.contains(p))
                }
                _ => false,
            }
        };
        if overlap_guarded && !approval_covers {
            apply_refuse_merge(
                s,
                store,
                merge_key,
                MergeOutcome::NeedsApproval,
                Some((overlap_files, true)),
                Some(&tip),
            )?;
            return Ok(Some(json!({
                "merge": merge_key,
                "trunk": trunk_key,
                "pull_request": pull_request,
                "outcome": "needs_approval",
                "overlap_files": overlap_files,
                "overlap_guarded": true,
                "detail": tip,
            })));
        }

        // R6: Apply start_merge.
        let queued_seconds = wall_secs(s).saturating_sub(queued_at_secs) as i64;
        let actor = train_actor();
        let start = actions::StartMerge {
            merge: Id::new(merge_key),
            trunk: Id::new(trunk_key),
            review: Id::new(&review_key),
            unit: unit_key.as_deref().map(Id::new),
            intent: intent_key.as_deref().map(Id::new),
            mode: built.mode,
            base: CommitOrDigest(tip.clone()),
            candidate: CommitOrDigest(built.candidate.clone()),
            candidate_tree: CommitOrDigest(built.candidate_tree.clone()),
            overlap_files,
            overlap_guarded,
            relevels,
            queued_seconds,
        };
        let rid = new_rid(s, "mstart");
        match store::apply_action(s, store, &actor.call(rid), &start) {
            Ok(_) => {
                let sm = StartedMerge {
                    key: merge_key.to_owned(),
                    trunk_key: trunk_key.to_owned(),
                    repository,
                    trunk_branch,
                    pull_request,
                    head,
                    review_key,
                    unit_key,
                    intent_key,
                    mode: built.mode,
                    base: tip,
                    candidate: built.candidate,
                    started_at_secs: wall_secs(s),
                    permitted: false,
                    flake: None,
                };
                let res = drive_from_r7(
                    s,
                    store,
                    &wt,
                    sm,
                    Duration::from_secs(cfg.check_minutes * 60),
                )?;
                return Ok(Some(res));
            }
            Err(f) if f.code == store::REFUSED => {
                let code = store::code(&f);
                match code.as_str() {
                    "trunk_busy" | "base_moved" | "not_first" => continue,
                    "review_not_accepting" => {
                        apply_refuse_merge(
                            s,
                            store,
                            merge_key,
                            MergeOutcome::ReviewMissing,
                            None,
                            None,
                        )?;
                        return Ok(Some(json!({
                            "merge": merge_key,
                            "trunk": trunk_key,
                            "pull_request": pull_request,
                            "outcome": "review_missing",
                        })));
                    }
                    "held" | "unit_held" => {
                        apply_refuse_merge(
                            s,
                            store,
                            merge_key,
                            MergeOutcome::Held,
                            None,
                            Some(&code),
                        )?;
                        return Ok(Some(json!({
                            "merge": merge_key,
                            "trunk": trunk_key,
                            "pull_request": pull_request,
                            "outcome": "held",
                            "detail": code,
                        })));
                    }
                    "unit_not_accepted" => {
                        apply_refuse_merge(
                            s,
                            store,
                            merge_key,
                            MergeOutcome::Failed,
                            None,
                            Some("unit_not_accepted"),
                        )?;
                        return Ok(Some(json!({
                            "merge": merge_key,
                            "trunk": trunk_key,
                            "pull_request": pull_request,
                            "outcome": "failed",
                            "detail": "unit_not_accepted",
                        })));
                    }
                    "overlap_needs_approval" => {
                        apply_refuse_merge(
                            s,
                            store,
                            merge_key,
                            MergeOutcome::NeedsApproval,
                            Some((overlap_files, true)),
                            Some(&tip),
                        )?;
                        return Ok(Some(json!({
                            "merge": merge_key,
                            "trunk": trunk_key,
                            "pull_request": pull_request,
                            "outcome": "needs_approval",
                            "detail": tip,
                        })));
                    }
                    _ => return Err(fail("process_failed", "start_merge", json!(code))),
                }
            }
            Err(f) => return Err(f),
        }
    }
    Err(fail(
        "process_failed",
        "start_merge",
        json!("retries_exhausted"),
    ))
}

// ---- Subcommand: run (R3) ----------------------------------------------------------------------

/// A trunk's lock file, held for one run. Dropping it releases the lock explicitly (`LOCK_UN`)
/// so the descriptor does not stay locked until any forked child closes its copy.
struct TrunkLock(File);

impl Drop for TrunkLock {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}

enum LockResult {
    Acquired(TrunkLock),
    Busy,
    Error(Failure),
}

fn try_lock(path: &str) -> LockResult {
    let _quiet = crate::host::LAUNCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let f = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
    {
        Ok(f) => f,
        Err(_) => return LockResult::Error(fail("process_failed", "lock", json!("open_failed"))),
    };
    match rustix::fs::flock(&f, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => LockResult::Acquired(TrunkLock(f)),
        Err(rustix::io::Errno::WOULDBLOCK) => LockResult::Busy,
        Err(_) => LockResult::Error(fail("process_failed", "lock", json!("flock_failed"))),
    }
}

/// The lock file of one trunk: the train's lock path, a dot and the trunk's key with every byte
/// outside letters, digits, `-` and `_` written `%XX`, so two keys never share a file.
fn trunk_lock_path(lpath: &str, trunk_key: &str) -> String {
    let mut name = String::new();
    for b in trunk_key.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
            name.push(char::from(b));
        } else {
            name.push_str(&format!("%{b:02X}"));
        }
    }
    format!("{lpath}.{name}")
}

/// What one trunk's part of a pass ended as.
enum TrunkPass {
    /// Another process holds the trunk's lock.
    Busy,
    /// Nothing queued or started on the trunk.
    Idle,
    /// One merge was tried: its answer (`outcome` says whether it landed).
    Tried(Value),
    /// The trunk's part ended in an error; `after_work` is true once a merge was in hand.
    Failed { error: Failure, after_work: bool },
}

/// Serves one trunk once under its own lock (`specs/ap/merge.md` R3): recovers its started
/// merge, else processes its first queued one.
fn serve_trunk(
    s: &mut impl System,
    store: Option<&str>,
    lpath: &str,
    trunk_key: &str,
    cfg: &WorkerConfig,
) -> TrunkPass {
    let _lock = match try_lock(&trunk_lock_path(lpath, trunk_key)) {
        LockResult::Acquired(f) => f,
        LockResult::Busy => return TrunkPass::Busy,
        LockResult::Error(error) => {
            return TrunkPass::Failed {
                error,
                after_work: false,
            };
        }
    };
    let before = |error| TrunkPass::Failed {
        error,
        after_work: false,
    };
    let mut clones: BTreeMap<String, TrunkClone> = BTreeMap::new();
    let trunk = match store::get_of::<objects::Trunk>(s, store, trunk_key) {
        Ok(Some(t)) => t,
        Ok(None) => return TrunkPass::Idle,
        Err(e) => return before(e),
    };
    let served = if let Some(active_key) = trunk["active_merge"]["native_key"].as_str() {
        recover_started_merge(s, store, &mut clones, trunk_key, &trunk, active_key, cfg).map(Some)
    } else {
        let open = match open_merges_of_trunk(s, store, trunk_key) {
            Ok(o) => o,
            Err(e) => return before(e),
        };
        match open.first() {
            None => return TrunkPass::Idle,
            Some((mk, mf)) if mf["status"] == "started" => {
                recover_started_merge(s, store, &mut clones, trunk_key, &trunk, mk, cfg).map(Some)
            }
            Some((mk, _)) => process_queued_merge(s, store, &mut clones, trunk_key, mk, cfg),
        }
    };
    match served {
        Ok(Some(v)) => TrunkPass::Tried(v),
        Ok(None) => TrunkPass::Idle,
        Err(error) => TrunkPass::Failed {
            error,
            after_work: true,
        },
    }
}

fn trunk_error_row(trunk_key: &str, e: &Failure) -> Value {
    json!({
        "trunk": trunk_key,
        "error": {"code": e.code, "field": e.field, "detail": e.detail},
    })
}

fn execute_run_trunk(
    s: &mut impl System,
    store: Option<&str>,
    lpath: &str,
    trunk_key: &str,
    cfg: &WorkerConfig,
) -> Result<(Value, u8), Failure> {
    let trunks = store::search_bulk(s, store, "trunk", vec![])?;
    if !trunks.iter().any(|(k, _)| k == trunk_key) {
        return Err(error("invalid_input", "trunk"));
    }
    let pass = serve_trunk(s, store, lpath, trunk_key, cfg);
    let (status, rows, exit) = match pass {
        TrunkPass::Idle => ("done", vec![], 0),
        TrunkPass::Busy => (
            "busy",
            vec![json!({"trunk": trunk_key, "status": "busy"})],
            0,
        ),
        TrunkPass::Tried(v) => {
            let base = if v["outcome"] == "landed" { 0 } else { 11 };
            let served = v["merge"].as_str();
            let more = match open_merges_of_trunk(s, store, trunk_key) {
                Ok(open) => open
                    .first()
                    .is_some_and(|(k, _)| Some(k.as_str()) != served),
                Err(_) => false,
            };
            let exit = if more { 13 } else { base };
            ("done", vec![v], exit)
        }
        TrunkPass::Failed { error, .. } => ("done", vec![trunk_error_row(trunk_key, &error)], 12),
    };
    Ok((json!({"status": status, "merges": rows}), exit))
}

/// A head of a pull request: its repository, its number and the commit.
type Head = (String, u64, String);

fn head_of_row(f: &Value) -> Option<Head> {
    Some((
        f["repository"].as_str()?.to_owned(),
        f["pull_request"].as_u64()?,
        f["head"].as_str()?.to_owned(),
    ))
}

/// R26, the store's part: the accepted heads of the declared trunks' repositories that have no
/// merge of any status, newest acceptance first. A pull request that landed at another head is
/// closed, so its other heads are left out before GitHub is asked.
fn ready_heads(s: &mut impl System, store: Option<&str>) -> Result<Vec<Head>, Failure> {
    let since = UNIX_EPOCH + Duration::from_secs(wall_secs(s).saturating_sub(READY_WINDOW));
    let trunks = store::search_bulk(s, store, "trunk", vec![])?;
    let repositories: BTreeSet<&str> = trunks
        .iter()
        .filter_map(|(_, t)| t["repository"].as_str())
        .collect();
    let reviews = store::search_selected(
        s,
        store,
        "review",
        vec![
            json!({"eq": ["kind", "packet"]}),
            json!({"eq": ["status", "closed"]}),
            json!({"ge": ["closed_at", crate::run::stamp(since)]}),
        ],
        &["repository", "pull_request", "head", "verdict", "closed_at"],
        store::BULK_PAGE,
    )?;
    // The newest review of each head by `(closed_at, key)`, as `newest_closed_packet_review` takes it.
    let mut newest: BTreeMap<Head, (String, String, bool)> = BTreeMap::new();
    for (key, f) in reviews {
        let Some(head) = head_of_row(&f).filter(|h| repositories.contains(h.0.as_str())) else {
            continue;
        };
        let closed_at = f["closed_at"].as_str().unwrap_or("").to_owned();
        let this = (closed_at, key, f["verdict"] == "accept");
        if newest.get(&head).is_none_or(|n| *n < this) {
            newest.insert(head, this);
        }
    }
    newest.retain(|_, (_, _, accepted)| *accepted);

    let numbers: BTreeSet<u64> = newest.keys().map(|h| h.1).collect();
    let numbers: Vec<u64> = numbers.into_iter().collect();
    for some in numbers.chunks(IN_VALUES) {
        let merges = store::search_selected(
            s,
            store,
            "merge",
            vec![json!({"in": ["pull_request", some]})],
            &["repository", "pull_request", "head", "outcome"],
            store::BULK_PAGE,
        )?;
        for (repository, number, head) in merges.iter().filter_map(|(_, f)| head_of_row(f)) {
            newest.remove(&(repository, number, head));
        }
        for (_, f) in merges.iter().filter(|(_, f)| f["outcome"] == "landed") {
            newest.retain(|h, _| f["repository"] != h.0.as_str() || f["pull_request"] != h.1);
        }
    }
    let mut ready: Vec<_> = newest.into_iter().collect();
    ready.sort_by(|(_, a), (_, b)| b.cmp(a));
    Ok(ready.into_iter().map(|(head, _)| head).collect())
}

/// R26: queues every accepted head that is ready, through `request`, with the role `dispatch` (the
/// role `train` holds no `request_merge`). A head that is not ready is only counted, by its code.
fn queue_ready(s: &mut impl System, store: Option<&str>) -> Result<Value, Failure> {
    let mut ready = ready_heads(s, store)?;
    let candidates = ready.len();
    if candidates > READY_PER_PASS {
        // The minute turns the list, so heads that stay not ready cannot keep the others out.
        let minute = usize::try_from(wall_secs(s) / 60).unwrap_or(0);
        ready.rotate_left((minute % candidates) * READY_PER_PASS % candidates);
        ready.truncate(READY_PER_PASS);
    }
    let end = s.now() + READY_TIME;
    let mut queued: Vec<Value> = vec![];
    let mut skipped: BTreeMap<&str, u64> = BTreeMap::new();
    for (repository, pull_request, head) in ready {
        if s.now() >= end {
            break;
        }
        let r = json!({
            "repository": repository,
            "pull_request": pull_request,
            "head": head,
            "agent": "ap-merge",
            "session": "ap-merge",
        });
        let result = request(s, store, &r, "dispatch", true);
        match &result {
            Ok((v, _)) => {
                record_request(s, &r, &result);
                queued.push(v["merge"].clone());
            }
            Err(f) => *skipped.entry(f.code).or_default() += 1,
        }
    }
    Ok(json!({"candidates": candidates, "queued": queued, "skipped": skipped}))
}

fn execute_dispatch(s: &mut impl System, store: Option<&str>) -> Result<(Value, u8), Failure> {
    let open = store::search_bulk(
        s,
        store,
        "merge",
        vec![json!({"in": ["status", ["queued", "started"]]})],
    )?;
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for (_, mf) in open {
        if let Some(tk) = mf["trunk"]["native_key"].as_str() {
            keys.insert(tk.to_owned());
        }
    }
    let mut started: Vec<String> = vec![];
    let mut not_started: Vec<Value> = vec![];
    for key in keys {
        if !valid_instance_key(&key) {
            not_started.push(json!({
                "trunk": key,
                "detail": "invalid_instance_key",
            }));
            continue;
        }
        let unit = trunk_unit(&key);
        match s.call(
            "systemctl",
            &args(&["start", "--no-block", &unit]),
            &Value::Null,
            15_000,
        ) {
            Ok(r) if r.success => started.push(key),
            Ok(r) => {
                let raw = crate::host::redact(&r.bytes);
                let detail = if raw.is_empty() {
                    "systemctl_failed".to_owned()
                } else {
                    clamp_detail(&raw)
                };
                not_started.push(json!({
                    "trunk": key,
                    "detail": detail,
                }));
            }
            Err(f) => not_started.push(json!({
                "trunk": key,
                "detail": clamp_detail(f.code),
            })),
        }
    }
    let exit = if not_started.is_empty() { 0 } else { 12 };
    // R26, after the starts and without a part in the exit code: what fails here delays no merge.
    let ready = queue_ready(s, store)
        .unwrap_or_else(|f| json!({"error": {"code": f.code, "field": f.field}}));
    Ok((
        json!({
            "status": "done",
            "started": started,
            "not_started": not_started,
            "ready": ready,
        }),
        exit,
    ))
}

fn execute_run(
    s: &mut (impl System + Send),
    store: Option<&str>,
    once: bool,
    trunk: Option<&str>,
) -> Result<(Value, u8), Failure> {
    if !once && trunk.is_none() {
        return execute_dispatch(s, store);
    }
    let policy_val = crate::policy::policy(s)?.unwrap_or_else(|| json!({}));
    let merge_policy = policy::merge(&policy_val)?;
    let guarded = policy::approval(&policy_val)?
        .map(|a| a.guarded)
        .unwrap_or_default();
    let cfg = WorkerConfig {
        check_minutes: merge_policy.check_minutes,
        guarded,
    };

    let lpath = lock_path(s);
    if let Some(trunk_key) = trunk {
        return execute_run_trunk(s, store, &lpath, trunk_key, &cfg);
    }
    let mut trunks = store::search_bulk(s, store, "trunk", vec![])?;
    trunks.sort_by(|(a, _), (b, _)| a.cmp(b));
    let keys: Vec<&str> = trunks.iter().map(|(k, _)| k.as_str()).collect();

    // `--once`: at most one merge in all, the trunks in key order, the first with work.
    let mut passes: Vec<TrunkPass> = vec![];
    for key in &keys {
        let pass = serve_trunk(s, store, &lpath, key, &cfg);
        let stop = match &pass {
            TrunkPass::Tried(_)
            | TrunkPass::Failed {
                after_work: true, ..
            } => true,
            TrunkPass::Busy | TrunkPass::Idle | TrunkPass::Failed { .. } => false,
        };
        passes.push(pass);
        if stop {
            break;
        }
    }

    let mut rows: Vec<Value> = vec![];
    let (mut tried, mut landed, mut failed, mut busy) = (0usize, 0usize, false, 0usize);
    for (key, pass) in keys.iter().zip(passes) {
        match pass {
            TrunkPass::Idle => {}
            TrunkPass::Busy => {
                busy += 1;
                rows.push(json!({"trunk": key, "status": "busy"}));
            }
            TrunkPass::Tried(v) => {
                tried += 1;
                if v["outcome"] == "landed" {
                    landed += 1;
                }
                rows.push(v);
            }
            TrunkPass::Failed { error, .. } => {
                failed = true;
                rows.push(trunk_error_row(key, &error));
            }
        }
    }
    let status_code = if failed {
        12
    } else if tried > 0 && landed == 0 {
        11
    } else {
        0
    };
    let status = if busy > 0 && busy == rows.len() {
        "busy"
    } else {
        "done"
    };
    Ok((json!({"status": status, "merges": rows}), status_code))
}

// ---- Public Entrypoints & CLI ------------------------------------------------------------------

/// Parsed CLI command of `ap merge` (`specs/ap/merge.md` R1).
enum Command {
    Request,
    Run { once: bool, trunk: Option<String> },
    Status { text: bool },
    Withdraw,
    Approve,
    BreakGlass,
}

fn parse_args(argv: &[OsString]) -> Result<Command, Failure> {
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    match words.as_deref() {
        Some(["request"]) => Ok(Command::Request),
        Some(["run"]) => Ok(Command::Run {
            once: false,
            trunk: None,
        }),
        Some(["run", "--once"]) => Ok(Command::Run {
            once: true,
            trunk: None,
        }),
        Some(["run", "--trunk", key]) if !key.is_empty() => Ok(Command::Run {
            once: false,
            trunk: Some((*key).to_owned()),
        }),
        Some(["status"]) => Ok(Command::Status { text: false }),
        Some(["status", "--text"]) => Ok(Command::Status { text: true }),
        Some(["withdraw"]) => Ok(Command::Withdraw),
        Some(["approve"]) => Ok(Command::Approve),
        Some(["break-glass"]) => Ok(Command::BreakGlass),
        _ => Err(error("usage", "args")),
    }
}

/// Output of `execute_in`: either JSON (`text: None`) or plain text (`text: Some(...)`), plus exit
/// code.
#[derive(Debug)]
pub struct Output {
    pub value: Value,
    pub text: Option<String>,
    pub exit: u8,
}

/// Executes one `ap merge` invocation against `s` (and optional `store` path for tests).
pub fn execute_in(
    s: &mut (impl System + Send),
    store: Option<&str>,
    argv: &[OsString],
    stdin: &[u8],
) -> Result<Output, Failure> {
    let cmd = parse_args(argv)?;
    match cmd {
        Command::Request => {
            if stdin.len() as u64 > LIMIT {
                return Err(error("input_too_large", "stdin"));
            }
            let r: Value =
                serde_json::from_slice(stdin).map_err(|_| error("invalid_input", "stdin"))?;
            let (value, exit) = execute_request(s, store, &r)?;
            Ok(Output {
                value,
                text: None,
                exit,
            })
        }
        Command::Run { once, trunk } => {
            let (value, exit) = execute_run(s, store, once, trunk.as_deref())?;
            Ok(Output {
                value,
                text: None,
                exit,
            })
        }
        Command::Status { text: as_text } => {
            let (value, exit) = execute_status(s, store)?;
            let text = as_text.then(|| format_status_text(&value));
            Ok(Output { value, text, exit })
        }
        Command::Withdraw => {
            if stdin.len() as u64 > LIMIT {
                return Err(error("input_too_large", "stdin"));
            }
            let r: Value =
                serde_json::from_slice(stdin).map_err(|_| error("invalid_input", "stdin"))?;
            let (value, exit) = execute_withdraw(s, store, &r)?;
            Ok(Output {
                value,
                text: None,
                exit,
            })
        }
        Command::Approve => {
            if stdin.len() as u64 > LIMIT {
                return Err(error("input_too_large", "stdin"));
            }
            let r: Value =
                serde_json::from_slice(stdin).map_err(|_| error("invalid_input", "stdin"))?;
            let (value, exit) = execute_approve(s, store, &r)?;
            Ok(Output {
                value,
                text: None,
                exit,
            })
        }
        Command::BreakGlass => {
            if stdin.len() as u64 > LIMIT {
                return Err(error("input_too_large", "stdin"));
            }
            let r: Value =
                serde_json::from_slice(stdin).map_err(|_| error("invalid_input", "stdin"))?;
            let (value, exit) = break_glass::execute(s, store, &r)?;
            Ok(Output {
                value,
                text: None,
                exit,
            })
        }
    }
}

/// Executes one `ap merge` invocation against `s` using the default store.
pub fn execute(
    s: &mut (impl System + Send),
    argv: &[OsString],
    stdin: &[u8],
) -> Result<Output, Failure> {
    execute_in(s, None, argv, stdin)
}

/// CLI entrypoint for `ap merge`.
pub fn cli(argv: &[OsString]) -> ExitCode {
    let cmd = match parse_args(argv) {
        Ok(c) => c,
        Err(e) => return print_json(&refusal_json(&e), false, refusal_status(&e)),
    };
    let mut stdin = vec![];
    if matches!(
        cmd,
        Command::Request | Command::Withdraw | Command::Approve | Command::BreakGlass
    ) {
        let read = std::io::stdin().take(LIMIT + 1).read_to_end(&mut stdin);
        if read.is_err() {
            let e = error("io_error", "stdin");
            return print_json(&refusal_json(&e), false, 2);
        }
        if stdin.len() as u64 > LIMIT {
            let e = error("input_too_large", "stdin");
            return print_json(&refusal_json(&e), false, 2);
        }
    }
    match execute(&mut Host, argv, &stdin) {
        Ok(out) => {
            if let Some(text) = out.text {
                let written = std::io::stdout().write_all(text.as_bytes());
                ExitCode::from(if written.is_ok() { out.exit } else { 4 })
            } else {
                print_json(&out.value, true, out.exit)
            }
        }
        Err(e) => {
            let code = refusal_status(&e);
            print_json(&refusal_json(&e), false, code)
        }
    }
}
