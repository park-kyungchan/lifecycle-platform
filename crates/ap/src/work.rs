//! `ap work`: the dispatch pass (`specs/ap/work.md`). One pass, under the lock `work.lock` of the units
//! directory, reads the units of the store and the run units of the service manager once, and starts
//! each unit that may start as `ap unit run <key>` in a transient unit of its own; a `ready` unit that
//! does not start gets what it waits on as its `waits_on`. When the policy has a writer, the pass also
//! starts the writer of each draft unit of a horizon that has no page (R23 to R25).
use crate::host::{Failure, Host, LIMIT, System, args, error, fail, id, new_session_id, require};
use crate::run::{self as stage, KEEP};
use crate::status;
use crate::store::{self, Actor};
use crate::unit::drive::{self, key_form};
use crate::unit::{object, page_write, render, risk, routing};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    ffi::OsString,
    fs::File,
    io::{ErrorKind, Read as _, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The longest wait for the pass's lock, and the step of that wait (R4).
const LOCK_WAIT: Duration = Duration::from_secs(120);
const LOCK_STEP: Duration = Duration::from_secs(1);
/// The schema's bound of `waits_on`.
const WAITS_ON: usize = 300;
/// The states of a run unit that is live (R5).
const LIVE: [&str; 4] = ["active", "activating", "deactivating", "reloading"];
/// The states of the units the pass reads (R5).
const READ: [&str; 4] = ["ready", "running", "accepted", "stopped"];
/// Delay in seconds before retrying a cut run or retryable merge refusal once per revision.
const RETRY_DELAY_SECS: u64 = 60;
/// Merge refusal codes eligible for one-shot delayed retry.
const RETRYABLE_MERGE_REFUSALS: [&str; 2] = ["merge_base_moved", "github_unreadable"];
/// The orphan runs one pass closes at most (R28).
const CLOSES: usize = 3;
/// The time after the sweep's first close within which it may begin another (R28).
const SWEEP: Duration = Duration::from_secs(60);

/// Maximum suppression window duration enforced on CLI emitters (72 hours, D4).
pub const MAX_SUPPRESSION_HOURS: u64 = 72;

/// Parse a strict RFC3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Unix epoch seconds.
fn parse_rfc3339_utc(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let slice = std::str::from_utf8(&b[r]).ok()?;
        if !slice.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        slice.parse().ok()
    };
    let (y, m, d, hh, mm, ss) = (
        num(0..4)?,
        num(5..7)?,
        num(8..10)?,
        num(11..13)?,
        num(14..16)?,
        num(17..19)?,
    );
    if !(1..=12).contains(&m)
        || !(1..=31).contains(&d)
        || !(0..=23).contains(&hh)
        || !(0..=59).contains(&mm)
        || !(0..=59).contains(&ss)
    {
        return None;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let dim = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        _ => 28,
    };
    if d > dim {
        return None;
    }
    // Howard Hinnant civil-from-days inverse.
    let y0 = if m <= 2 { y - 1 } else { y };
    let era = if y0 >= 0 { y0 } else { y0 - 399 } / 400;
    let yoe = y0 - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3_600 + mm * 60 + ss)
}

/// Guard suppression window duration: strict RFC3339 UTC, `until_at > starts_at`, and `<= 72h`.
pub fn check_suppression_window(starts_at: &str, until_at: &str) -> Result<(), Failure> {
    let s = parse_rfc3339_utc(starts_at)
        .ok_or_else(|| fail("invalid_input", "starts_at", json!("expected RFC3339 UTC")))?;
    let u = parse_rfc3339_utc(until_at)
        .ok_or_else(|| fail("invalid_input", "until_at", json!("expected RFC3339 UTC")))?;
    if u <= s {
        return Err(fail(
            "invalid_input",
            "until_at",
            json!("until_at must be strictly greater than starts_at"),
        ));
    }
    let max_secs = (MAX_SUPPRESSION_HOURS as i64) * 3_600;
    if u - s > max_secs {
        return Err(fail(
            "invalid_input",
            "until_at",
            json!("suppression window exceeds 72h maximum"),
        ));
    }
    Ok(())
}

/// Resolve a unit's effective priority using `sql_next_units` order: wave -> intent -> 99.
fn unit_priority(s: &mut impl System, store: Option<&str>, f: &Value) -> i64 {
    let has_wave_ref = f["wave_ref"]["native_key"]
        .as_str()
        .is_some_and(|t| !t.is_empty());
    if let Some(wk) = f["wave_ref"]["native_key"]
        .as_str()
        .filter(|t| !t.is_empty())
        && let Ok(Some(w)) = store::at(store::get(s, store, "wave", wk), "wave")
        && let Some(p) = w["priority"].as_i64()
    {
        return p;
    }
    if let Some(ik) = f["intent"]["native_key"].as_str().filter(|t| !t.is_empty()) {
        if !has_wave_ref
            && let Some(wnum) = f["wave"].as_i64()
            && let Ok(waves) = store::search(s, store, "wave", vec![])
            && let Some(p) = waves
                .iter()
                .find(|(_, wf)| {
                    wf["intent"]["native_key"].as_str() == Some(ik)
                        && wf["number"].as_i64() == Some(wnum)
                })
                .and_then(|(_, wf)| wf["priority"].as_i64())
        {
            return p;
        }
        if let Ok(Some(i)) = store::at(store::get(s, store, "intent", ik), "intent")
            && let Some(p) = i["priority"].as_i64()
        {
            return p;
        }
    }
    99
}

/// Query `sql_pace` on `work@56+` (`None` when the store predates `work@56`).
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors sql_pace parameter list directly"
)]
pub fn pace_check(
    s: &mut impl System,
    store: Option<&str>,
    pool: &str,
    intent: Option<&str>,
    wave: Option<&str>,
    unit: Option<&str>,
    priority: i64,
    base_in_flight: i64,
) -> Result<Option<(bool, i64, String, String)>, Failure> {
    let mut params = json!({
        "pool": pool,
        "priority": priority,
        "base_in_flight": base_in_flight,
    });
    if let Some(i) = intent.filter(|t| !t.is_empty()) {
        params["intent"] = json!(i);
    }
    if let Some(w) = wave.filter(|t| !t.is_empty()) {
        params["wave"] = json!(w);
    }
    if let Some(u) = unit.filter(|t| !t.is_empty()) {
        params["unit"] = json!(u);
    }
    let ans = match store::function(s, store, "sql_pace", &params) {
        Ok(v) => v,
        Err(ref e) if store::code(e) == "unknown_function" => return Ok(None),
        Err(e) => return Err(e),
    };
    let Some(row) = ans.as_array().and_then(|a| a.first()) else {
        return Err(error("store_answer_unreadable", "sql_pace"));
    };
    let allowed = row["start_allowed"].as_bool().unwrap_or(false);
    let max_if = row["in_flight_max"].as_i64().unwrap_or(0);
    let reason = row["reason"].as_str().unwrap_or("unknown").to_owned();
    let until = row["until"].as_str().unwrap_or("").to_owned();
    Ok(Some((allowed, max_if, reason, until)))
}

/// The member `work` of the policy file (R3).
pub(crate) struct Work {
    slots: usize,
    slice: String,
    pub(crate) prefix: String,
    /// The writers in flight a pass may reach (R24), and the prefix of their units.
    pages: usize,
    page_prefix: String,
    /// Optional `credit_pool` key gated via `sql_pace` (`work@56`).
    pacing_pool: Option<String>,
}
fn invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}
fn prefix_ok(p: &str) -> bool {
    (1..=16).contains(&p.len())
        && p.starts_with(|c: char| c.is_ascii_lowercase())
        && !p.ends_with('-')
        && p.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}
/// The member `work` as R3 reads it; None when the policy has none.
pub(crate) fn work(policy: &Value) -> Result<Option<Work>, Failure> {
    let Some(w) = policy.get("work") else {
        return Ok(None);
    };
    let w = w
        .as_object()
        .ok_or_else(|| invalid("work", "is not an object"))?;
    if let Some(k) = w.keys().find(|k| {
        ![
            "slots",
            "slice",
            "prefix",
            "pages",
            "page_prefix",
            "pacing_pool",
        ]
        .contains(&k.as_str())
    }) {
        return Err(invalid(
            "work",
            &format!("holds the member {k}, which is not read"),
        ));
    }
    let slots = match w.get("slots") {
        None => 3,
        Some(v) => v
            .as_u64()
            .filter(|n| (1..=16).contains(n))
            .ok_or_else(|| invalid("work.slots", "is not an integer from 1 to 16"))?
            as usize,
    };
    let text = |k: &str, ok: fn(&str) -> bool, default: &str, why: &str| match w.get(k) {
        None => Ok(default.to_owned()),
        Some(v) => v
            .as_str()
            .filter(|t| ok(t))
            .map(str::to_owned)
            .ok_or_else(|| invalid(&format!("work.{k}"), why)),
    };
    let form =
        "is not 1 to 16 characters of a-z0-9- that begin with a letter and do not end with -";
    let slice = text(
        "slice",
        slice_ok,
        "agents.slice",
        "is not a slice name of a-z0-9 and .slice",
    )?;
    let prefix = text("prefix", prefix_ok, "ap-unit", form)?;
    let pages = match w.get("pages") {
        None => 2,
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= 8)
            .ok_or_else(|| invalid("work.pages", "is not an integer from 0 to 8"))?
            as usize,
    };
    let page_prefix = text("page_prefix", prefix_ok, "ap-page", form)?;
    // The writers' units and the runs' units are told apart by their names (R3).
    let meets = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('-'));
    let clash =
        page_prefix == prefix || meets(&page_prefix, &prefix) || meets(&prefix, &page_prefix);
    if policy.get("writer").is_some() && clash {
        return Err(invalid(
            "work.page_prefix",
            "is the prefix, or one of the two begins with the other and -",
        ));
    }
    let pacing_pool = match w.get("pacing_pool") {
        None => None,
        Some(v) => {
            let p = v
                .as_str()
                .filter(|t| {
                    !t.is_empty()
                        && t.len() <= 80
                        && t.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                })
                .ok_or_else(|| {
                    invalid(
                        "work.pacing_pool",
                        "is not 1 to 80 bytes of A-Z, a-z, 0-9, -, _, .",
                    )
                })?;
            Some(p.to_owned())
        }
    };
    Ok(Some(Work {
        slots,
        slice,
        prefix,
        pages,
        page_prefix,
        pacing_pool,
    }))
}
/// The policy file as one JSON object; None when the host names none or it does not exist (R2).
pub(crate) fn policy(s: &impl System) -> Result<Option<Value>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    let Some(path) = file.to_str() else {
        return Err(invalid("file", "path is not valid UTF-8"));
    };
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(invalid("file", "is unreadable")),
    };
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| invalid("file", "is not JSON"))?;
    match v.is_object() {
        true => Ok(Some(v)),
        false => Err(invalid("file", "is not one JSON object")),
    }
}
/// A variable of this process, when set and not empty.
pub(crate) fn variable(s: &impl System, name: &str) -> Option<String> {
    let env = s.environment().into_iter();
    env.filter(|(k, v)| k == name && !v.is_empty())
        .map(|(_, v)| v)
        .next()
}

/// `--store <absolute path>`, or nothing (R1).
pub fn arguments(argv: &[OsString]) -> Result<Option<String>, Failure> {
    let words: Option<Vec<&str>> = argv.iter().map(|a| a.to_str()).collect();
    match words.as_deref() {
        Some([]) => Ok(None),
        Some(["--store", p]) if p.starts_with('/') => Ok(Some((*p).to_owned())),
        _ => Err(error("usage", "args")),
    }
}
/// A failure of a pass, with the starts it made before it.
#[derive(Debug)]
pub struct Refusal {
    pub failure: Failure,
    pub status: u8,
    /// None before the lock was taken.
    pub started: Option<Vec<String>>,
}
fn before(f: Failure) -> Box<Refusal> {
    let status = match f.code {
        "usage" | "role_in_environment" | "invalid_input" | "policy_invalid" => 2,
        _ => 3,
    };
    Box::new(Refusal {
        failure: f,
        status,
        started: None,
    })
}
pub fn cli(argv: &[OsString]) -> ExitCode {
    let result = arguments(argv)
        .map_err(before)
        .and_then(|store| execute(&mut Host, store.as_deref()));
    let (written, status) = match result {
        Ok(v) => (writeln!(std::io::stdout(), "{v}"), 0),
        Err(e) => {
            let f = &e.failure;
            let mut v = json!({"code": f.code, "field": f.field, "detail": f.detail});
            if let Some(started) = &e.started {
                v["started"] = json!(started);
            }
            (
                writeln!(std::io::stderr(), "{}", json!({ "error": v })),
                e.status,
            )
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}

const LOAD_GAP: Duration = Duration::from_secs(10);

/// Inline host CPU load configuration (`quota` member of policy.json) checked by `ap work`.
pub(crate) struct QuotaConfig {
    pub(crate) slice: String,
    pub(crate) busy_limit: i64,
    pub(crate) floor: i64,
    /// Per cent of one CPU: the slice's ceiling (R13).
    pub(crate) ceiling: i64,
    /// Per cent of all CPUs kept under the ceiling (R13).
    pub(crate) margin: i64,
}

/// What one reading of a slice and the host says, per cent.
pub struct Load {
    pub cpus: i64,
    pub busy: i64,
    pub slice_use: i64,
    pub outside: i64,
}

pub(crate) fn slice_ok(name: &str) -> bool {
    name.strip_suffix(".slice").is_some_and(|n| {
        (1..=32).contains(&n.len())
            && n.bytes()
                .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
    })
}

fn quota_number(
    o: &Map<String, Value>,
    key: &str,
    default: i64,
    range: (i64, i64),
) -> Result<i64, Failure> {
    let bad = || {
        invalid(
            &format!("quota.{key}"),
            &format!("is not an integer from {} to {}", range.0, range.1),
        )
    };
    o.get(key).map_or(Ok(default), |v| {
        v.as_i64()
            .filter(|n| (range.0..=range.1).contains(n))
            .ok_or_else(bad)
    })
}

/// The policy's `quota` member for host-load guarding in `ap work`: None without a file or member.
pub(crate) fn quota_config(s: &impl System) -> Result<Option<QuotaConfig>, Failure> {
    let Some(file) = s.policy_file() else {
        return Ok(None);
    };
    let path = file
        .to_str()
        .ok_or_else(|| invalid("file", "path is not valid UTF-8"))?;
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(invalid("file", "is unreadable")),
    };
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("file", "is not JSON"))?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid("file", "is not one JSON object"))?;
    let Some(q) = object.get("quota") else {
        return Ok(None);
    };
    let q = q
        .as_object()
        .ok_or_else(|| invalid("quota", "is not an object"))?;
    if let Some(key) = q
        .keys()
        .find(|k| !["slice", "busy_limit", "margin", "ceiling", "floor"].contains(&k.as_str()))
    {
        return Err(invalid(
            "quota",
            &format!("holds the member {key}, which is not read"),
        ));
    }
    let slice = q
        .get("slice")
        .and_then(Value::as_str)
        .filter(|n| slice_ok(n))
        .ok_or_else(|| invalid("quota.slice", "is not a slice name of a-z0-9 and .slice"))?;
    let ceiling = quota_number(q, "ceiling", 170, (10, 6_400))?;
    let margin = quota_number(q, "margin", 5, (0, 50))?;
    Ok(Some(QuotaConfig {
        slice: slice.to_owned(),
        busy_limit: quota_number(q, "busy_limit", 85, (10, 100))?,
        floor: quota_number(q, "floor", 60.min(ceiling), (10, ceiling))?,
        ceiling,
        margin,
    }))
}

fn reading(field: &str) -> Failure {
    error("reading_failed", field)
}

fn ratio(part: u64, whole: u64, scale: u64) -> i64 {
    (part as f64 * scale as f64 / whole as f64).round() as i64
}

fn sample_load(s: &mut impl System, slice: &str) -> Result<(u64, u64, i64, Option<u64>), Failure> {
    let stat = s.read("/proc/stat").map_err(|_| reading("proc_stat"))?;
    let stat = String::from_utf8(stat).map_err(|_| reading("proc_stat"))?;
    let line = stat
        .lines()
        .find(|l| l.starts_with("cpu "))
        .ok_or_else(|| reading("proc_stat"))?;
    let numbers: Option<Vec<u64>> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(|n| n.parse().ok())
        .collect();
    let numbers = numbers
        .filter(|n| n.len() == 8)
        .ok_or_else(|| reading("proc_stat"))?;
    let cpus = stat
        .lines()
        .filter(|l| {
            l.strip_prefix("cpu")
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
        })
        .count();
    require!(cpus > 0 => "reading_failed", "proc_stat");
    let reply = s.call(
        "systemctl",
        &args(&["show", "-p", "ControlGroup", "--value", slice]),
        &Value::Null,
        10_000,
    );
    let reply = reply
        .ok()
        .filter(|r| r.success)
        .ok_or_else(|| reading("control_group"))?;
    let usage = if reply.stdout == format!("/{slice}\n").as_bytes() {
        match s.read(&format!("/sys/fs/cgroup/{slice}/cpu.stat")) {
            Ok(file) => {
                let file = String::from_utf8_lossy(&file);
                let count = file
                    .lines()
                    .find_map(|l| l.strip_prefix("usage_usec "))
                    .and_then(|n| n.trim().parse().ok());
                Some(count.ok_or_else(|| reading("cpu_stat"))?)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(_) => return Err(reading("cpu_stat")),
        }
    } else {
        None
    };
    Ok((numbers[3], numbers.iter().sum(), cpus as i64, usage))
}

/// Two readings of host and slice CPU load, ten seconds apart.
pub fn quota_load(s: &mut impl System, slice: &str) -> Result<Load, Failure> {
    require!(slice_ok(slice) => "reading_failed", "slice");
    let first = sample_load(s, slice)?;
    let began = s.now();
    s.pause(LOAD_GAP);
    let second = sample_load(s, slice)?;
    let micros = s.now().duration_since(began).as_micros() as u64;
    let total = second
        .1
        .checked_sub(first.1)
        .filter(|t| *t > 0)
        .ok_or_else(|| reading("proc_stat"))?;
    let idle = second.0.saturating_sub(first.0).min(total);
    let (cpus, busy) = (second.2, ratio(total - idle, total, 100));
    let slice_use = match (first.3, second.3) {
        (Some(a), Some(b)) if b >= a && micros > 0 => ratio(b - a, micros, 100),
        _ => 0,
    };
    Ok(Load {
        cpus,
        busy,
        slice_use,
        outside: (busy * cpus - slice_use).max(0),
    })
}

/// With `--store` the policy names the scratch units directory, slice and prefix, and with a writer
/// the prefix of the writers' units and the pages directory (R3).
pub(crate) fn scratch(policy: &Value, store: Option<&str>) -> Result<(), Failure> {
    let named = |k: &str| policy["work"].get(k).is_some();
    let scratch = policy["units"].get("directory").is_some() && named("slice") && named("prefix");
    let pages = policy.get("writer").is_none()
        || (named("page_prefix") && policy["writer"].get("directory").is_some());
    if store.is_some() && !(scratch && pages) {
        return Err(error("invalid_input", "policy"));
    }
    Ok(())
}

/// One pass (R1 to R19): the answer, or the refusal.
pub fn execute(s: &mut impl System, store: Option<&str>) -> Result<Value, Box<Refusal>> {
    if object::lead_in_environment(s) {
        return Err(before(error("role_in_environment", "ONT_ROLE")));
    }
    match (store.is_some(), variable(s, "AP_POLICY_FILE").is_some()) {
        (false, true) => return Err(before(error("invalid_input", "store"))),
        (true, false) => return Err(before(error("invalid_input", "policy"))),
        _ => {}
    }
    let Some(policy) = policy(s).map_err(before)? else {
        return Ok(json!({"skipped": "no policy file"}));
    };
    let Some(w) = work(&policy).map_err(before)? else {
        return Ok(json!({"skipped": "no work"}));
    };
    // A writer of a wrong form refuses the pass before the lock, whatever `pages` (R24).
    let writer = page_write::writer(&policy).map_err(before)?;
    scratch(&policy, store).map_err(before)?;
    // A routing map of a wrong form refuses the pass before the lock (R27).
    let routing = routing::routing(&policy).map_err(before)?;
    let (directory, _) = drive::units(&policy).map_err(before)?;
    let guarded = drive::approval(&policy)
        .ok()
        .flatten()
        .map(|a| a.guarded)
        .unwrap_or_default();
    let cpu = quota_config(s).map_err(before)?;
    if !s.units() {
        return Ok(json!({"skipped": "no service manager"}));
    }
    let Some((root, _lock)) = pass_lock(s, &directory).map_err(before)? else {
        return Ok(json!({"skipped": "pass_running"}));
    };
    let drawn = new_session_id(s).map_err(before)?.replace('-', "");
    // Only with a writer and `pages` above 0 does the pass reach the writers (R24).
    let pages = writer
        .filter(|_| w.pages > 0)
        .map(|wr| PathBuf::from(wr.directory));
    let mut pass = Pass {
        store: store.map(str::to_owned),
        root,
        work: w,
        cpu,
        session: format!("w-{}", &drawn[..16]),
        prefix: format!("wk-{}", &drawn[..16]),
        count: 0,
        started: vec![],
        load: None,
        pages,
        guarded,
        delivery: None,
        routing,
        bars: None,
        policy,
        snapshot: None,
    };
    pass.run(s).map_err(|f| {
        Box::new(Refusal {
            failure: f,
            status: 3,
            started: Some(pass.started.clone()),
        })
    })
}
/// A key of R14's form: 1 to 64 bytes of `A-Za-z0-9._-` (R28).
fn run_key(k: &str) -> bool {
    (1..=64).contains(&k.len())
        && k.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}
/// A close whose store call failed (exit 3) as the pass's failure, field `close` (R28): the store
/// module's own code, an engine's refusal being `store_refused` with the engine's answer as detail.
fn close_failed(e: stage::Refused) -> Failure {
    let codes = [
        "process_failed",
        "io_error",
        "store_answer_unreadable",
        "store_answer_unqualified",
    ];
    let code = codes.into_iter().find(|c| *c == e.code);
    fail(code.unwrap_or(store::REFUSED), "close", e.detail)
}
/// The lock of the pass, let go by an explicit `LOCK_UN` before its descriptor closes: a child another
/// thread of the process forked holds a copy of the descriptor until its `exec`, and a close alone would
/// leave the lock held through that copy, so the next pass would wait for it.
struct Held(File);
impl Drop for Held {
    fn drop(&mut self) {
        let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
    }
}
/// The units directory made (mode 0700), then the lock `work.lock` taken within 120 seconds (R4):
/// the resolved directory and the open lock, or None when another pass held it all that time.
fn pass_lock(s: &mut impl System, directory: &str) -> Result<Option<(PathBuf, Held)>, Failure> {
    let io = |what: &str| fail("io_error", "directory", json!(what));
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true).mode(0o700);
    dirs.create(directory)
        .map_err(|_| io("the units directory cannot be made"))?;
    let root = std::fs::canonicalize(directory).map_err(|_| io("the units directory"))?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let lock = options
        .open(root.join("work.lock"))
        .map_err(|_| io("the lock"))?;
    let began = s.now();
    loop {
        match rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Some((root, Held(lock)))),
            Err(e) if e == rustix::io::Errno::WOULDBLOCK => {}
            Err(_) => return Err(io("the lock")),
        }
        if s.now().duration_since(began) >= LOCK_WAIT {
            return Ok(None);
        }
        s.pause(LOCK_STEP);
    }
}

/// The live run units of the service manager: each one's name, and its key when the rest of the name
/// has a key's form (R5, R6).
fn live_units(s: &mut impl System, prefix: &str) -> Result<Vec<(String, Option<String>)>, Failure> {
    let pattern = format!("{prefix}-*");
    let words = ["list-units", "--all", "--plain", "--no-legend", &pattern];
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let reply = s.call("systemctl", &words, &Value::Null, 30_000);
    let reply = reply
        .ok()
        .filter(|r| r.success)
        .ok_or_else(|| error("reading_failed", "list_units"))?;
    let text =
        String::from_utf8(reply.stdout).map_err(|_| error("reading_failed", "list_units"))?;
    let mut live = vec![];
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let columns: Vec<&str> = line.split_whitespace().take(3).collect();
        let [name, _, active] = columns[..] else {
            return Err(fail("reading_failed", "list_units", json!(line)));
        };
        let rest = name
            .strip_prefix(prefix)
            .and_then(|r| r.strip_prefix('-'))
            .and_then(|r| r.strip_suffix(".service"));
        if let Some(rest) = rest.filter(|_| LIVE.contains(&active)) {
            let key = key_form(rest).then(|| rest.to_owned());
            live.push((name.to_owned(), key));
        }
    }
    Ok(live)
}
/// Whether another process holds the lock of the unit `key` (of a checked form): the file, when it
/// exists, opened without create and without following a link, and one shared attempt that does not
/// wait, released at once (R6).
fn lock_held(root: &Path, key: &str) -> bool {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    let Ok(file) = options.open(root.join(key).join("lock")) else {
        return false;
    };
    let shared = rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockShared);
    match shared {
        Ok(()) => {
            let _ = rustix::fs::flock(&file, rustix::fs::FlockOperation::Unlock);
            false
        }
        Err(e) => e == rustix::io::Errno::WOULDBLOCK,
    }
}
/// Whether the file `started` of the unit `key` (of a checked form) holds exactly `revision` (R9).
fn started_at(root: &Path, key: &str, revision: &str) -> bool {
    let path = root.join(key).join("started");
    let is_file = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file());
    is_file && std::fs::read(&path).is_ok_and(|b| b == revision.as_bytes())
}
fn wall_epoch(wall: SystemTime) -> u64 {
    wall.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
struct LastRefusal {
    code: String,
    revision: String,
}
struct RetryState {
    revision: String,
    first_seen: u64,
    retried: bool,
}
fn read_json_no_link(path: &Path) -> Option<Value> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    options.custom_flags(flags.bits() as i32);
    let file = options.open(path).ok()?;
    let mut bytes = vec![];
    file.take(4096 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}
fn read_last_refusal(root: &Path, key: &str) -> Option<LastRefusal> {
    let v = read_json_no_link(&root.join(key).join("last_refusal.json"))?;
    Some(LastRefusal {
        code: v["code"].as_str()?.to_owned(),
        revision: v["revision"].as_str()?.to_owned(),
    })
}
fn read_retry(root: &Path, key: &str) -> Option<RetryState> {
    let v = read_json_no_link(&root.join(key).join("retry.json"))?;
    Some(RetryState {
        revision: v["revision"].as_str()?.to_owned(),
        first_seen: v["first_seen"].as_u64()?,
        retried: v["retried"].as_bool()?,
    })
}
fn write_retry(
    root: &Path,
    key: &str,
    revision: &str,
    first_seen: u64,
    retried: bool,
) -> std::io::Result<()> {
    let home = root.join(key);
    let mut dirs = std::fs::DirBuilder::new();
    dirs.mode(0o700);
    match dirs.create(&home) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ if !std::fs::symlink_metadata(&home).is_ok_and(|m| m.is_dir()) => {
            return Err(std::io::Error::other("not a directory"));
        }
        _ => {}
    }
    let new = home.join("retry.json.new");
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let body = json!({
        "revision": revision,
        "first_seen": first_seen,
        "retried": retried,
    });
    let bytes = serde_json::to_vec(&body).map_err(std::io::Error::other)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    options.open(&new)?.write_all(&bytes)?;
    std::fs::rename(&new, home.join("retry.json"))
}
/// What `observe` reads of given units.
#[derive(Debug, Default, PartialEq)]
pub struct Observed {
    /// The keys of the given units that are in flight.
    pub in_flight: Vec<String>,
    /// The keys of the given units whose file `started` equals their revision.
    pub started: Vec<String>,
    /// The names of the live run units whose keys are not among the given units.
    pub others: Vec<String>,
}
/// The reading `ap status --wait` needs (R20): of the units given as (key, revision), which are in
/// flight and which have a file `started` equal to their revision, under the units directory `root`
/// and the run units of `prefix`. It writes nothing and takes no `work.lock`.
pub fn observe(
    s: &mut impl System,
    root: &Path,
    prefix: &str,
    units: &[(String, String)],
) -> Result<Observed, Failure> {
    let live = live_units(s, prefix)?;
    let mut seen = Observed::default();
    for (key, revision) in units.iter().filter(|(k, _)| key_form(k)) {
        let running = live.iter().any(|(_, k)| k.as_deref() == Some(key.as_str()));
        if running || lock_held(root, key) {
            seen.in_flight.push(key.clone());
        }
        if started_at(root, key, revision) {
            seen.started.push(key.clone());
        }
    }
    let given = |k: &Option<String>| units.iter().any(|(u, _)| k.as_deref() == Some(u.as_str()));
    seen.others = live
        .into_iter()
        .filter(|(_, k)| !given(k))
        .map(|(n, _)| n)
        .collect();
    Ok(seen)
}

/// Two write-set patterns overlap (R11): the literal beginning of one, up to its first `*`, is a
/// prefix of the other, compared as path components.
pub fn overlap(a: &str, b: &str) -> bool {
    let within = |p: &str, other: &str| match p.split_once('*') {
        // The component a `*` cuts is a prefix of the other's component; whole components before it.
        Some((literal, _)) => other.starts_with(literal),
        None => other == p || other.strip_prefix(p).is_some_and(|r| r.starts_with('/')),
    };
    within(a, b) || within(b, a)
}
/// Two write-set patterns overlap (R11) somewhere other than a shared document of `shared_docs`: a
/// pattern that is itself a shared document meets the other only in that document.
pub fn overlap_beyond(a: &str, b: &str, shared_docs: &[String]) -> bool {
    let shared = |p: &str| shared_docs.iter().any(|d| d == p);
    overlap(a, b) && !shared(a) && !shared(b)
}
/// The first `max` bytes of `t`, cut back to a character boundary.
fn cut_to(t: &str, max: usize) -> String {
    let mut end = t.len().min(max);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].to_owned()
}
fn strings(v: &Value) -> Vec<String> {
    let all = v.as_array().into_iter().flatten();
    all.filter_map(Value::as_str).map(str::to_owned).collect()
}

/// One unit as the pass read it.
struct Read {
    key: String,
    f: Value,
    in_flight: bool,
}
/// One pass with the lock held.
struct Pass {
    store: Option<String>,
    root: PathBuf,
    work: Work,
    cpu: Option<QuotaConfig>,
    session: String,
    prefix: String,
    count: u32,
    started: Vec<String>,
    /// The one reading of the load: the busy share, the CPUs, `outside` and the slice's own use (R13).
    load: Option<(i64, i64, i64, i64)>,
    /// The pages directory, in a pass that reaches the writers (R24).
    pages: Option<PathBuf>,
    /// The policy's `units.approval.guarded` patterns for risk-tier classification (R24).
    guarded: Vec<String>,
    /// The delivery's files, read once by the first candidate with `depends_delivered` (R26).
    delivery: Option<status::DeliveryFiles>,
    /// The policy's routing map, and the live bars read once by the first candidate it tests (R27).
    routing: Option<routing::Routing>,
    bars: Option<BTreeSet<String>>,
    /// The policy as read, for R5's admission (`specs/ap/policy.md` R22).
    policy: Value,
    /// The one quota snapshot of the pass, taken by the first candidate whose admission is asked (R27).
    snapshot: Option<Value>,
}
/// A candidate's end in this pass.
enum End {
    Started,
    Waits(String),
    /// A wait after this pass cleared the stored `waits_on` (a start that failed): the store now
    /// holds the empty string.
    WaitsCleared(String),
    /// Nothing to note: a unit that moved meanwhile.
    Skipped,
}
impl Pass {
    fn store(&self) -> Option<&str> {
        self.store.as_deref()
    }
    /// A new request id `wk-<16 hex>-<counter>` (R17).
    fn rid(&mut self) -> String {
        self.count += 1;
        format!("{}-{}", self.prefix, self.count)
    }
    fn body(&mut self, action: &str, p: Value) -> Value {
        let rid = self.rid();
        let actor = Actor {
            agent: "ap-work",
            session: &self.session,
            role: "dispatch",
        };
        store::body(&actor, action, rid, p)
    }
    fn apply(
        &mut self,
        s: &mut impl System,
        action: &str,
        p: Value,
    ) -> Result<store::Applied, Failure> {
        let rid = self.rid();
        let actor = Actor {
            agent: "ap-work",
            session: &self.session,
            role: "dispatch",
        };
        store::unit_action(s, self.store.as_deref(), &actor, action, rid, p)
    }
    /// The codes an `ont action validate` failed; empty when it is valid.
    fn validate(
        &mut self,
        s: &mut impl System,
        action: &str,
        p: Value,
    ) -> Result<Vec<String>, Failure> {
        let body = self.body(action, p);
        let v = store::at(store::validate(s, self.store(), &body), action)?;
        if v["result"]["valid"] == true {
            return Ok(vec![]);
        }
        let criteria = v["result"]["criteria"].as_array().into_iter().flatten();
        let failed: Vec<String> = criteria
            .filter(|c| c["passed"] == false)
            .filter_map(|c| c["code"].as_str().map(str::to_owned))
            .collect();
        match failed.is_empty() {
            true => Err(fail("store_answer_unreadable", action, Value::Null)),
            false => Ok(failed),
        }
    }
    /// `note_unit_wait`: the unit's revision after it, or None when the unit is no longer `ready`
    /// (R14, R16).
    fn note(
        &mut self,
        s: &mut impl System,
        key: &str,
        waits_on: &str,
    ) -> Result<Option<String>, Failure> {
        let p = json!({"unit": id("unit", key), "waits_on": waits_on});
        let applied = match self.apply(s, "note_unit_wait", p) {
            Err(f) if store::code(&f) == "unit_not_ready" => return Ok(None),
            other => store::at(other, "note_unit_wait")?,
        };
        let edit = applied
            .edits
            .iter()
            .find(|e| e["id"]["object_type"] == "unit" && e["id"]["native_key"] == key);
        let revision = edit.and_then(|e| e["revision"].as_str());
        let revision =
            revision.ok_or_else(|| error("store_answer_unreadable", "note_unit_wait"))?;
        Ok(Some(revision.to_owned()))
    }

    fn run(&mut self, s: &mut impl System) -> Result<Value, Failure> {
        // R30: the compiled waves advance first, so a draft readied here may start in this pass.
        let waves = self.advance(s)?;
        let all = vec![json!({"in": ["state", READ]})];
        let found = store::at(store::search(s, self.store(), "unit", all), "units")?;
        let raw_live = live_units(s, &self.work.prefix)?;
        let state_by_key: BTreeMap<String, String> = found
            .iter()
            .filter(|(k, _)| key_form(k))
            .map(|(k, f)| {
                (
                    k.clone(),
                    f["state"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        // Stop any live transient unit whose store state is `stopped` or `dropped`.
        let mut live: Vec<(String, Option<String>)> = vec![];
        let mut stopped_units: Vec<String> = vec![];
        for (name, key_opt) in raw_live {
            let should_stop = match key_opt.as_deref() {
                Some(k) => match state_by_key.get(k).map(String::as_str) {
                    Some("stopped") => true,
                    Some("ready" | "running" | "accepted") => false,
                    Some(_) => false,
                    None => match store::at(store::get(s, self.store(), "unit", k), "unit")? {
                        Some(f) => matches!(f["state"].as_str(), Some("stopped" | "dropped")),
                        None => false,
                    },
                },
                None => false,
            };
            if should_stop {
                let called = s.call("systemctl", &args(&["stop", &name]), &Value::Null, 30_000);
                if called.is_ok_and(|r| r.success) {
                    if let Some(k) = key_opt {
                        stopped_units.push(k);
                    }
                    continue;
                }
            }
            live.push((name, key_opt));
        }
        let mut units: Vec<Read> = vec![];
        for (key, f) in found.into_iter().filter(|(k, _)| key_form(k)) {
            let running = live.iter().any(|(_, k)| k.as_deref() == Some(key.as_str()));
            let in_flight = running || lock_held(&self.root, &key);
            units.push(Read { key, f, in_flight });
        }
        let read: BTreeSet<&str> = units.iter().map(|u| u.key.as_str()).collect();
        let others: Vec<String> = live
            .iter()
            .filter(|(_, k)| !k.as_deref().is_some_and(|k| read.contains(k)))
            .map(|(n, _)| n.clone())
            .collect();
        let mut in_flight: Vec<String> = units
            .iter()
            .filter(|u| u.in_flight)
            .map(|u| u.key.clone())
            .collect();
        let flying = in_flight.len() + others.len();
        in_flight.extend(others);
        let cut_keys: Vec<String> = units
            .iter()
            .filter(|u| !u.in_flight && u.f["state"] == "running")
            .map(|u| u.key.clone())
            .collect();
        let mut cut: Vec<String> = vec![];
        let now_secs = wall_epoch(s.wall());
        for key in cut_keys {
            let Some((revision, f)) =
                store::at(store::head(s, self.store(), "unit", &key), "unit")?
            else {
                continue;
            };
            if f["state"] != "running" {
                continue;
            }
            match read_retry(&self.root, &key).filter(|r| r.revision == revision) {
                Some(r) if r.retried => {
                    cut.push(key.clone());
                    self.emit_unit_stalled(s, &key, "running", &revision, "cut");
                }
                Some(r) if now_secs.saturating_sub(r.first_seen) >= RETRY_DELAY_SECS => {
                    let _ = write_retry(&self.root, &key, &revision, r.first_seen, true);
                    let argv = self.command(s, &key, false);
                    let called = s.call("systemd-run", &argv, &Value::Null, 60_000);
                    if called.is_ok_and(|res| res.success) {
                        self.started.push(key);
                    } else {
                        let _ = write_retry(&self.root, &key, &revision, r.first_seen, false);
                        cut.push(key);
                    }
                }
                Some(_) => {
                    cut.push(key);
                }
                None => {
                    let _ = write_retry(&self.root, &key, &revision, now_secs, false);
                    cut.push(key);
                }
            }
        }
        let state = |u: &&Read, st: &str| u.f["state"] == st && !u.in_flight;
        let mut accepted: Vec<&Read> = units
            .iter()
            .filter(|u| state(u, "accepted") && merge_only(&u.f))
            .collect();
        accepted.sort_by(|a, b| a.key.cmp(&b.key));
        let mut ready: Vec<&Read> = units.iter().filter(|u| state(u, "ready")).collect();
        ready.sort_by_key(|u| {
            (
                u.f["ready_at"].as_str().unwrap_or_default().to_owned(),
                u.key.clone(),
            )
        });
        let (mut not_restarted, mut waiting) = (vec![], vec![]);
        for u in accepted.into_iter().chain(ready) {
            let Some((revision, f)) =
                store::at(store::head(s, self.store(), "unit", &u.key), "unit")?
            else {
                continue;
            };
            let is_ready = f["state"] == "ready";
            let merge = f["state"] == "accepted" && merge_only(&f);
            if !is_ready && !merge {
                continue;
            }
            if started_at(&self.root, &u.key, &revision) {
                let state_str = f["state"].as_str().unwrap_or_default();
                let refusal =
                    read_last_refusal(&self.root, &u.key).filter(|r| r.revision == revision);
                let retryable_code = refusal
                    .as_ref()
                    .filter(|r| merge && RETRYABLE_MERGE_REFUSALS.contains(&r.code.as_str()))
                    .map(|r| r.code.as_str());
                if let Some(code) = retryable_code {
                    match read_retry(&self.root, &u.key).filter(|r| r.revision == revision) {
                        Some(r) if r.retried => {
                            not_restarted.push(u.key.clone());
                            self.emit_unit_stalled(s, &u.key, state_str, &revision, code);
                        }
                        Some(r) if now_secs.saturating_sub(r.first_seen) >= RETRY_DELAY_SECS => {
                            match self.constraints(s, &u.key, &f, &units, flying)? {
                                Some(why) => {
                                    waiting.push(
                                        json!({"unit": u.key, "waits_on": cut_to(&why, WAITS_ON)}),
                                    );
                                }
                                None => {
                                    let _ = write_retry(
                                        &self.root,
                                        &u.key,
                                        &revision,
                                        r.first_seen,
                                        true,
                                    );
                                    let argv = self.command(s, &u.key, false);
                                    let called = s.call("systemd-run", &argv, &Value::Null, 60_000);
                                    if called.is_ok_and(|res| res.success) {
                                        self.started.push(u.key.clone());
                                    } else {
                                        let _ = write_retry(
                                            &self.root,
                                            &u.key,
                                            &revision,
                                            r.first_seen,
                                            false,
                                        );
                                        waiting.push(
                                            json!({"unit": u.key, "waits_on": "start failed"}),
                                        );
                                    }
                                }
                            }
                        }
                        Some(_) => {
                            not_restarted.push(u.key.clone());
                        }
                        None => {
                            let _ = write_retry(&self.root, &u.key, &revision, now_secs, false);
                            not_restarted.push(u.key.clone());
                        }
                    }
                } else {
                    let cause = refusal
                        .as_ref()
                        .map(|r| r.code.as_str())
                        .unwrap_or("not_restarted");
                    not_restarted.push(u.key.clone());
                    self.emit_unit_stalled(s, &u.key, state_str, &revision, cause);
                }
                continue;
            }
            let end = match self.constraints(s, &u.key, &f, &units, flying)? {
                Some(why) => End::Waits(why),
                None => self.start(s, &u.key, &f, revision)?,
            };
            let end_cleared = matches!(end, End::WaitsCleared(_));
            match end {
                End::Started | End::Skipped => {}
                End::Waits(why) | End::WaitsCleared(why) if is_ready => {
                    let why = cut_to(&why, WAITS_ON);
                    let stored = match end_cleared {
                        true => "",
                        false => f["waits_on"].as_str().unwrap_or_default(),
                    };
                    if stored != why {
                        self.note(s, &u.key, &why)?;
                    }
                    waiting.push(json!({"unit": u.key, "waits_on": why}));
                }
                End::Waits(why) | End::WaitsCleared(why) => {
                    waiting.push(json!({"unit": u.key, "waits_on": cut_to(&why, WAITS_ON)}))
                }
            }
        }
        let (busy, outside) = match self.load {
            Some((busy, _, outside, _)) => (json!(busy), json!(outside)),
            None => (Value::Null, Value::Null),
        };
        let mut answer = json!({"started": self.started, "cut": cut, "not_restarted": not_restarted,
            "waiting": waiting, "in_flight": in_flight, "busy": busy, "outside": outside});
        if !stopped_units.is_empty() {
            answer["stopped_units"] = json!(stopped_units);
        }
        if let Some(pages) = self.pages.clone() {
            answer["pages"] = self.writers(s, &pages)?;
        }
        answer["runs"] = self.orphans(s)?;
        answer["waves"] = waves;
        Ok(answer)
    }

    /// The wave-advance step (R30): each wave not `done` with a `plan_digest` (the store's search of the waves
    /// `planned` or `running`, by key), whose plan file `<units directory>/waves/<wave>.json` is read and its
    /// SHA-256 compared with the stored `plan_digest`. A wave with a lease ahead readies nothing (`held`); a plan
    /// file missing, of another digest or unreadable readies nothing and records one stall. Else each draft of the
    /// wave the plan names, in the plan's order, whose `depends_on` are all `merged` or `done`, whose
    /// `depends_delivered` are delivered on this host and whose `acceptance` is not empty, is readied by `ap unit
    /// ready` (the store's `ready_unit`) claiming `dispatch`; a refusal is kept and the pass goes on. The answer's
    /// member `waves`.
    fn advance(&mut self, s: &mut impl System) -> Result<Value, Failure> {
        let all = vec![json!({"in": ["state", ["planned", "running"]]})];
        let mut seen = store::Seen::default();
        let found = store::search_seen(s, self.store(), "wave", all, &mut seen);
        let mut waves = store::at(found, "waves")?;
        waves.sort_by(|a, b| a.0.cmp(&b.0));
        let now = seen.now.unwrap_or_else(|| wall_epoch(s.wall()));
        let (mut readied, mut held, mut stalled, mut refused) = (vec![], vec![], vec![], vec![]);
        for (wave, w) in &waves {
            let Some(digest) = w["plan_digest"].as_str().filter(|d| !d.is_empty()) else {
                continue;
            };
            if w["state"] == "done" {
                continue;
            }
            // A wave with a lease ahead is its Lead's (`specs/ap/unit.md` R67): the dispatcher readies none.
            let until = w["lead_lease_until"].as_str().and_then(crate::watch::epoch);
            let holder = w["lead_session"].as_str().is_some_and(|h| !h.is_empty());
            if holder && until.is_some_and(|t| t > now) {
                held.push(wave.clone());
                continue;
            }
            let plan = match plan_of(&self.root, wave, digest) {
                Ok(plan) => plan,
                Err(cause) => {
                    self.emit_wave_stalled(s, wave, digest, cause);
                    stalled.push(json!({"wave": wave, "cause": cause}));
                    continue;
                }
            };
            for key in plan {
                let u = store::at(store::get(s, self.store(), "unit", &key), "unit")?;
                let Some(u) = u.filter(|u| u["state"] == "draft" && of_wave(u, wave, w)) else {
                    continue;
                };
                if !u["acceptance"].as_array().is_some_and(|a| !a.is_empty()) {
                    continue;
                }
                let store = self.store.clone();
                if !crate::wave::deps_satisfied(s, store.as_deref(), &u, &mut self.delivery)? {
                    continue;
                }
                // `ready_unit` claiming `dispatch`, the one action of the grant (`specs/ap/roles.md` R2).
                let call = object::Call {
                    op: "ready",
                    store,
                    key: None,
                    role: None,
                    digest: false,
                    claim: "dispatch",
                };
                let req = json!({"request_id": self.rid(), "agent": "ap-work",
                    "session": self.session, "unit": key});
                match object::execute(s, &call, &req) {
                    Ok(_) => readied.push(key),
                    Err(e) => refused.push(json!({"wave": wave, "unit": key, "code": e.code})),
                }
            }
        }
        Ok(json!({"readied": readied, "held": held, "stalled": stalled, "refused": refused}))
    }

    /// Emit one `wave_stalled` event into `ap orchestrate` (R30), once per wave, cause and digest; as
    /// `emit_unit_stalled`, a failed emit neither ends nor fails the pass.
    fn emit_wave_stalled(&self, s: &impl System, wave: &str, digest: &str, cause: &str) {
        let dir = match variable(s, "AP_ORCHESTRATE_DIR") {
            Some(d) => d,
            None if self.store.is_none() => crate::orchestrate::DEFAULT_STATE_DIR.to_owned(),
            None => return,
        };
        let orch = crate::orchestrate::Orchestrator::new(dir);
        let short = &digest[..digest.len().min(16)];
        let req = crate::orchestrate::EmitRequest {
            id: Some(format!("wave_stalled:{wave}:{cause}:{short}")),
            event_kind: "wave_stalled".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({
                "wave": wave,
                "cause": cause,
                "plan_digest": digest,
                "text": format!("wave {wave} readies nothing: {cause}"),
            }),
        };
        let _ = orch.emit_event(&req, s.wall());
    }

    /// Emit one `unit_stalled` event into `ap orchestrate`; errors are ignored so emit failures
    /// never abort or fail a pass.
    fn emit_unit_stalled(
        &self,
        s: &impl System,
        key: &str,
        state: &str,
        revision: &str,
        cause: &str,
    ) {
        let dir = match variable(s, "AP_ORCHESTRATE_DIR") {
            Some(d) => d,
            None if self.store.is_none() => crate::orchestrate::DEFAULT_STATE_DIR.to_owned(),
            None => return,
        };
        let orch = crate::orchestrate::Orchestrator::new(dir);
        let req = crate::orchestrate::EmitRequest {
            id: Some(format!("unit_stalled:{key}:{revision}")),
            event_kind: "unit_stalled".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({
                "unit": key,
                "state": state,
                "revision": revision,
                "cause": cause,
            }),
        };
        let _ = orch.emit_event(&req, s.wall());
    }

    /// The orphan runs (R28): the `running` runs of the store, oldest first, each given to the close
    /// of `specs/ap/run-object.md` R14 until three closed or 60 seconds passed since the first; a
    /// refusal keeps the run, a failed store call ends the pass. The answer's member `runs`.
    fn orphans(&mut self, s: &mut impl System) -> Result<Value, Failure> {
        let all = vec![json!({"in": ["status", ["running"]]})];
        let found = store::at(store::search(s, self.store(), "run", all), "runs")?;
        let mut runs: Vec<(String, String)> = found
            .into_iter()
            .filter(|(k, _)| run_key(k))
            .map(|(k, f)| (f["started_at"].as_str().unwrap_or_default().to_owned(), k))
            .collect();
        runs.sort();
        let (mut closed, mut kept, mut tried) = (vec![], vec![], 0);
        let mut first = None;
        for (_, key) in &runs {
            let now = s.now();
            let late = first.is_some_and(|t| now.duration_since(t) >= SWEEP);
            if closed.len() >= CLOSES || late {
                break;
            }
            first.get_or_insert(now);
            tried += 1;
            let mut r = json!({"close": key});
            if let Some(path) = self.store() {
                r["store"] = json!(path);
            }
            match stage::close(s, &r) {
                Ok(v) if v["closed"] == true => closed.push(key.clone()),
                // Closed meanwhile: in neither list.
                Ok(_) => {}
                Err(e) if e.status == 2 => kept.push(json!({"run": key, "code": e.code})),
                Err(e) => return Err(close_failed(e)),
            }
        }
        Ok(json!({"closed": closed, "kept": kept, "left": runs.len() - tried}))
    }

    /// The writers (R24): every draft unit of a horizon whose page is `none`, or `written` with a
    /// file `started`, and with a write set, by `added_at`, then key, started up to `pages` in
    /// flight, once per revision; the answer's member `pages` (R25).
    fn writers(&mut self, s: &mut impl System, pages: &Path) -> Result<Value, Failure> {
        let all = vec![json!({"in": ["state", ["draft"]]})];
        let drafts = store::at(store::search(s, self.store(), "unit", all), "units")?;
        // Only a draft that can be a candidate is read further (R24): a draft left out could never
        // have page `none`, or `written` with a file `started`, with lane `objective`, a key of R6's
        // form and a write set. The path is built only after the key's form is checked.
        let drafts: Vec<store::Found> = drafts
            .into_iter()
            .filter(|(key, f)| {
                f["lane"] == "objective"
                    && key_form(key)
                    && f["write_set"].as_array().is_some_and(|w| !w.is_empty())
                    && (!f["acceptance"].as_array().is_some_and(|a| !a.is_empty())
                        || marked(pages, key))
                    && risk::classify(f, &self.guarded) == risk::RiskTier::High
            })
            .collect();
        let mut reads = Reads::default();
        let mut intents: Vec<String> = vec![];
        for (key, f) in &drafts {
            let intent = f["intent"]["native_key"].as_str();
            if let Some(i) = intent.filter(|_| f["lane"] == "objective" && key_form(key))
                && !intents.iter().any(|k| k == i)
            {
                intents.push(i.to_owned());
            }
        }
        let mut candidates: Vec<(String, String)> = vec![];
        for intent in &intents {
            for h in horizon_of(s, self.store(), intent, &drafts, &mut reads)? {
                let f = drafts.iter().find(|(k, _)| *k == h.key).map(|(_, f)| f);
                let written =
                    f.is_some_and(|f| f["write_set"].as_array().is_some_and(|w| !w.is_empty()));
                let objective = f.is_some_and(|f| f["lane"] == "objective");
                // An accepted page is never a candidate; a written one only with a file `started`.
                if key_form(&h.key)
                    && written
                    && objective
                    && (h.page == "none" || (h.page == "written" && marked(pages, &h.key)))
                {
                    candidates.push((h.added_at, h.key));
                }
            }
        }
        candidates.sort();
        candidates.dedup();
        let live = live_units(s, &self.work.page_prefix)?;
        let named = |k: &str| candidates.iter().any(|(_, c)| c == k);
        let others: Vec<String> = live
            .iter()
            .filter(|(_, k)| !k.as_deref().is_some_and(named))
            .map(|(n, _)| n.clone())
            .collect();
        let mut in_flight: Vec<String> = vec![];
        for (_, key) in &candidates {
            let running = live.iter().any(|(_, k)| k.as_deref() == Some(key.as_str()));
            if running || lock_held(pages, key) {
                in_flight.push(key.clone());
            }
        }
        let flying = in_flight.len() + others.len();
        let (mut started, mut not_restarted, mut waiting) = (vec![], vec![], vec![]);
        for (_, key) in &candidates {
            if in_flight.contains(key) {
                continue;
            }
            let home = pages.join(key);
            // The file `started`: absent, or its text; an entry not read so is not restarted.
            let Ok(held) = started_text(&home) else {
                not_restarted.push(key.clone());
                continue;
            };
            // An empty file costs no store read; else the unit's revision now, by one `ont get`.
            if held.as_deref() == Some("") {
                not_restarted.push(key.clone());
                continue;
            }
            let read = store::at(store::head(s, self.store(), "unit", key), "unit")?;
            let Some((revision, _)) = read.filter(|(_, u)| u["state"] == "draft") else {
                continue;
            };
            if held.as_deref() == Some(revision.as_str()) {
                not_restarted.push(key.clone());
                continue;
            }
            let n = flying + started.len();
            if n >= self.work.pages {
                waiting.push(
                    json!({"unit": key, "waits_on": format!("pages {n}/{}", self.work.pages)}),
                );
                continue;
            }
            // `<pages>/<key>` made when absent, then the unit's revision written first, by a write
            // and a rename.
            let mut dirs = std::fs::DirBuilder::new();
            dirs.recursive(true).mode(0o700);
            let made =
                dirs.create(&home).is_ok() && home.symlink_metadata().is_ok_and(|m| m.is_dir());
            if !made {
                return Err(fail("io_error", "started", json!(key)));
            }
            replace_started(&home, &revision)
                .map_err(|_| fail("io_error", "started", json!(key)))?;
            let path = home.join("started");
            let argv = self.command(s, key, true);
            let called = s.call("systemd-run", &argv, &Value::Null, 60_000);
            if called.is_ok_and(|r| r.success) {
                started.push(key.clone());
            } else {
                // No start: the file as it was before the pass.
                let _ = match &held {
                    None => std::fs::remove_file(&path),
                    Some(text) => replace_started(&home, text),
                };
                waiting.push(json!({"unit": key, "waits_on": "start failed"}));
            }
        }
        in_flight.extend(others);
        Ok(
            json!({"started": started, "not_restarted": not_restarted, "waiting": waiting,
            "in_flight": in_flight}),
        )
    }

    /// The first constraint that fails, as its `waits_on`; None when the unit may start. A `ready` unit
    /// meets R10 to R13; a merge candidate meets R10 only (R22): once the validate of `merge_unit`
    /// passes it starts, with no count against `slots` and no reading of the load.
    /// `flying` is the count of the units in flight before this pass's starts.
    fn constraints(
        &mut self,
        s: &mut impl System,
        key: &str,
        f: &Value,
        units: &[Read],
        flying: usize,
    ) -> Result<Option<String>, Failure> {
        let is_ready = f["state"] == "ready";
        // R29: nothing of a blocked wave starts or merges.
        if wave_state(s, self.store(), f)?.as_deref() == Some("blocked") {
            return Ok(Some("wave_blocked".into()));
        }
        let Some(repository) = f["repository"].as_str().filter(|r| !r.is_empty()) else {
            return Ok(Some("no repository".into()));
        };
        if let Err(refused) = drive::checked(s, key, f) {
            return Ok(Some(format!("run refused: {}", refused.code)));
        }
        let mut p = json!({"unit": id("unit", key)});
        if f["lane"] == "objective" {
            p["intent"] = f["intent"].clone();
        }
        if is_ready {
            let failed = self.validate(s, "start_unit", p)?;
            if failed.iter().any(|c| c == "dependency_not_merged") {
                for d in f["depends_on"].as_array().into_iter().flatten() {
                    let Some(d) = d["native_key"].as_str() else {
                        continue;
                    };
                    let dep = store::at(store::get(s, self.store(), "unit", d), "depends_on")?;
                    if dep.is_some_and(|dep| dep["state"] == "dropped") {
                        return Ok(Some(format!("dependency dropped: {d}")));
                    }
                }
            }
            if !failed.is_empty() {
                return Ok(Some(failed.join(", ")));
            }
            // R26: right after the validate of `start_unit`, the delivered dependencies.
            if let Some(why) = self.undelivered(s, f)? {
                return Ok(Some(why));
            }
            // R27: right after the delivered dependencies, the routing map's tests.
            if let Some(why) = self.routed(s, f)? {
                return Ok(Some(why));
            }
            // work@56: when `work.pacing_pool` is configured, gate starts through `sql_pace`.
            if let Some(pool) = self.work.pacing_pool.clone() {
                let intent = f["intent"]["native_key"].as_str();
                let wave = f["wave_ref"]["native_key"].as_str();
                let prio = unit_priority(s, self.store(), f);
                let base_cap = self.work.slots as i64;
                if let Some((allowed, max_if, reason, until)) = pace_check(
                    s,
                    self.store(),
                    &pool,
                    intent,
                    wave,
                    Some(key),
                    prio,
                    base_cap,
                )? {
                    if !allowed || max_if <= 0 {
                        let msg = if until.is_empty() {
                            format!("pace: {reason}")
                        } else {
                            format!("pace: {reason} until {until}")
                        };
                        return Ok(Some(msg));
                    }
                    let n_now = flying + self.started.len();
                    if n_now >= max_if as usize {
                        return Ok(Some(format!("pace: in_flight {n_now}/{max_if}")));
                    }
                }
            }
        } else {
            p["head"] = f["head"].clone();
            p["merged_commit"] = json!("0".repeat(40));
            let failed = self.validate(s, "merge_unit", p)?;
            if !failed.is_empty() {
                return Ok(Some(failed.join(", ")));
            }
            // R22: nothing after the validate of `merge_unit` holds a merge candidate.
            return Ok(None);
        }
        let mine = strings(&f["write_set"]);
        let others = units.iter().filter(|o| {
            let busy = o.in_flight
                || self.started.contains(&o.key)
                || o.f["state"] == "running"
                || o.f["state"] == "accepted"
                || o.f["state"] == "stopped";
            o.key != key && busy && o.f["repository"] == repository
        });
        // A pair whose only meeting is a shared document of the repository is no overlap (R11).
        let shared = crate::policy::resolvable_of(&self.policy, repository);
        let shared = shared.unwrap_or_default().shared_docs;
        for o in others {
            let theirs = strings(&o.f["write_set"]);
            if mine
                .iter()
                .any(|a| theirs.iter().any(|b| overlap_beyond(a, b, &shared)))
            {
                return Ok(Some(format!("write set overlaps {}", o.key)));
            }
        }
        let n = flying + self.started.len();
        if n >= self.work.slots {
            return Ok(Some(format!("slots {n}/{}", self.work.slots)));
        }
        let Some(c) = &self.cpu else {
            return Ok(None);
        };
        let (limit, floor, slice) = (c.busy_limit, c.floor, c.slice.clone());
        let (ceiling, margin) = (c.ceiling, c.margin);
        if self.load.is_none() {
            let l = quota_load(s, &slice)?;
            self.load = Some((l.busy, l.cpus, l.outside, l.slice_use));
        }
        let (busy, cpus, outside, slice_use) = self.load.unwrap_or_default();
        if busy > limit {
            return Ok(Some(format!("cpu over {limit}%")));
        }
        if limit * cpus - outside < floor {
            return Ok(Some("cpu outside".into()));
        }
        // The slice's own use over the ten seconds, per cent of one CPU, against its ceiling less the
        // margin of all CPUs.
        if slice_use > ceiling - margin * cpus {
            return Ok(Some("cpu slice full".into()));
        }
        Ok(None)
    }

    /// The routing map's tests of a `ready` candidate (R27), as its `waits_on`: nothing without the member
    /// `routing`; the effort test runs on every candidate and takes no search; the three tests skip a unit without a
    /// kind and both tiers; the live bars come from one search a pass.
    fn routed(&mut self, s: &mut impl System, f: &Value) -> Result<Option<String>, Failure> {
        let Some(r) = self.routing.clone() else {
            return Ok(None);
        };
        // R5's admission of a same-runtime pair reads one quota snapshot a pass, and only with a valid
        // `quota_routing` (`specs/ap/policy.md` R22).
        let (policy, store) = (&self.policy, self.store.as_deref());
        let snapshot = &mut self.snapshot;
        let admit = |family: &str| {
            if !matches!(status::quota::config(policy), Ok(Some(_))) {
                return false;
            }
            let snapshot =
                snapshot.get_or_insert_with(|| status::quota::report_with_store(s, policy, store));
            status::quota::others_short(policy, snapshot, family)
        };
        if let Err(e) = routing::effort(&r, f).and_then(|()| routing::family(&r, f, admit)) {
            return Ok(Some(routing::wait_text(&e)));
        }
        if !routing::checked(f) {
            return Ok(None);
        }
        if self.bars.is_none() {
            let r = self.store.clone();
            self.bars = Some(routing::live_bars(s, r.as_deref())?);
        }
        let live = self.bars.clone().unwrap_or_default();
        Ok(routing::map_tests(&r, &live, f)
            .err()
            .map(|e| routing::wait_text(&e)))
    }

    /// The first unit of `depends_delivered` that is not delivered, as its `waits_on` (R26). The
    /// delivery's files are read and Git runs only for a candidate that names one.
    fn undelivered(&mut self, s: &mut impl System, f: &Value) -> Result<Option<String>, Failure> {
        let all = f["depends_delivered"].as_array().into_iter().flatten();
        let keys: Vec<&str> = all.filter_map(|d| d["native_key"].as_str()).collect();
        if keys.is_empty() {
            return Ok(None);
        }
        let files = match self.delivery.take() {
            Some(d) => d,
            None => status::delivery_files(s),
        };
        let mut why = None;
        for key in keys {
            let dep = store::get(s, self.store(), "unit", key);
            let dep = match store::at(dep, "depends_delivered") {
                Ok(dep) => dep,
                Err(e) => {
                    self.delivery = Some(files);
                    return Err(e);
                }
            };
            if dep.as_ref().is_some_and(|d| d["state"] == "dropped") {
                why = Some(format!("dependency dropped: {key}"));
                break;
            }
            if !dep.is_some_and(|d| delivered(s, &files, &d)) {
                why = Some(format!("not delivered: {key}"));
                break;
            }
        }
        self.delivery = Some(files);
        Ok(why)
    }

    /// The start of one unit (R14, R15).
    fn start(
        &mut self,
        s: &mut impl System,
        key: &str,
        f: &Value,
        revision: String,
    ) -> Result<End, Failure> {
        let (mut revision, mut cleared) = (revision, false);
        let stored = f["waits_on"].as_str().unwrap_or_default();
        if f["state"] == "ready" && !stored.is_empty() {
            match self.note(s, key, "")? {
                Some(r) => (revision, cleared) = (r, true),
                None => return Ok(End::Skipped),
            }
        }
        let home = self.root.join(key);
        let mut dirs = std::fs::DirBuilder::new();
        dirs.mode(0o700);
        match dirs.create(&home) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => {
                return Err(fail("io_error", "started", json!(key)));
            }
            _ if !std::fs::symlink_metadata(&home).is_ok_and(|m| m.is_dir()) => {
                return Err(fail("io_error", "started", json!(key)));
            }
            _ => {}
        }
        let path = home.join("started");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
        let written = options
            .open(&path)
            .and_then(|mut file| file.write_all(revision.as_bytes()));
        written.map_err(|_| fail("io_error", "started", json!(key)))?;
        let argv = self.command(s, key, false);
        let called = s.call("systemd-run", &argv, &Value::Null, 60_000);
        if called.is_ok_and(|r| r.success) {
            self.started.push(key.to_owned());
            return Ok(End::Started);
        }
        // No start: the file this pass wrote goes, and the next pass tries again.
        let _ = std::fs::remove_file(&path);
        let why = "start failed".to_owned();
        Ok(if cleared {
            End::WaitsCleared(why)
        } else {
            End::Waits(why)
        })
    }
    /// The arguments of `systemd-run` for the unit `key` (R14): its run, or with `writer` its page's
    /// writer (R24).
    fn command(&self, s: &impl System, key: &str, writer: bool) -> Vec<String> {
        let prefix = match writer {
            true => &self.work.page_prefix,
            false => &self.work.prefix,
        };
        let unit = format!("{prefix}-{key}");
        let mut argv: Vec<String> = [
            "--unit",
            &unit,
            "--slice",
            &self.work.slice,
            "--collect",
            "--quiet",
            "--expand-environment=no",
        ]
        .iter()
        .map(|w| (*w).to_owned())
        .collect();
        for (k, v) in s.environment() {
            if KEEP.contains(&k.as_str()) || (k == "AP_POLICY_FILE" && !v.is_empty()) {
                argv.push("--setenv".into());
                argv.push(format!("{k}={v}"));
            }
        }
        // A run's function calls claim `dispatch`, whatever this process's own environment holds
        // (`specs/ap/roles.md` R3).
        argv.extend(["--setenv".into(), "ONT_ROLE=dispatch".into()]);
        argv.extend([
            "--".into(),
            this_ap(),
            "unit".into(),
            if writer { "write" } else { "run" }.into(),
            key.to_owned(),
        ]);
        if let Some(store) = self.store() {
            argv.extend(["--store".into(), store.to_owned()]);
        }
        argv
    }
}
/// An `accepted` unit that waits only for its merge run: class `plain`, or approved at its head (R8).
/// Whether the unit `d` of a `depends_delivered` is delivered (R26). In a repository the request of
/// delivery covers (its `repository`, or `etc.repository`): `merged` or `done`, the newest record
/// ended `current` or `installed` with the target of `ap` (and for the `etc` repository its member
/// `etc` ended `same` or `installed`), and the merged commit an ancestor of or equal to that record's
/// tip in delivery's own clone. Elsewhere its merge releases it, and without a repository its state
/// `done`. A request that cannot be read, and an ancestry that cannot be read, is not delivered.
fn delivered(s: &mut impl System, files: &status::DeliveryFiles, d: &Value) -> bool {
    let merged = d["state"] == "merged" || d["state"] == "done";
    let Some(repository) = d["repository"].as_str().filter(|r| !r.is_empty()) else {
        return d["state"] == "done";
    };
    let Some(request) = &files.request else {
        return false;
    };
    // An old name of the regroup reads as its new one, in the request and in the unit (R26).
    let named = |v: &Value| {
        v.as_str()
            .is_some_and(|r| object::same_repository(r, repository))
    };
    let main = named(&request["repository"]);
    let etc = !main && named(&request["etc"]["repository"]);
    if !main && !etc {
        return merged;
    }
    let Some(record) = files.record.as_ref().filter(|_| merged) else {
        return false;
    };
    let ended = matches!(
        record["end"].as_str(),
        Some("current" | "installed" | "ddl_activated")
    );
    if !ended || record["target"] != status::AP_TARGET {
        return false;
    }
    let tip = match etc {
        false => record["tip"].as_str(),
        true => {
            let e = &record["etc"];
            let done = e.is_object() && matches!(e["result"].as_str(), Some("same" | "installed"));
            e["tip"].as_str().filter(|_| done)
        }
    };
    let hex = |t: &&str| t.len() == 40 && t.bytes().all(|c| c.is_ascii_hexdigit());
    let (Some(tip), Some(commit)) = (tip.filter(hex), d["merged_commit"].as_str().filter(hex))
    else {
        return false;
    };
    let name = repository.split_once('/').map(|(_, n)| n);
    let name = name.filter(|n| !n.is_empty() && !n.contains('/') && *n != "." && *n != "..");
    let Some(name) = name else {
        return false;
    };
    let clone = format!("{}/{name}", files.state);
    let words = ["merge-base", "--is-ancestor", commit, tip];
    crate::review::git(s, &clone, &words).is_ok()
}
/// The longest plan file of a wave the pass reads (R30), the bound of `ap wave plan`.
const PLAN_MAX: u64 = LIMIT;
/// A wave key the plan file may be named by (R30): 1 to 64 bytes of `A-Za-z0-9._-`, not beginning with `.`.
pub(crate) fn wave_file_key(k: &str) -> bool {
    (1..=64).contains(&k.len())
        && !k.starts_with('.')
        && k.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}
/// The plan file of the wave `wave` under the units directory `root` (R30).
pub(crate) fn plan_path(root: &Path, wave: &str) -> PathBuf {
    root.join("waves").join(format!("{wave}.json"))
}
/// The unit keys of the plan file of `wave`, in the plan's order, once its SHA-256 is `digest` (R30); else the
/// cause of the stall: `plan_missing` (no regular file, a link, a key of another form), `plan_digest_mismatch`
/// or `plan_invalid` (not read, over 1 MiB, or no JSON object with a list `units` of objects with a text `unit`).
fn plan_of(root: &Path, wave: &str, digest: &str) -> Result<Vec<String>, &'static str> {
    if !wave_file_key(wave) {
        return Err("plan_missing");
    }
    let path = plan_path(root, wave);
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("plan_missing");
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    options
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
    let file = options.open(&path).map_err(|_| "plan_missing")?;
    let mut bytes = vec![];
    file.take(PLAN_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "plan_invalid")?;
    if bytes.len() as u64 > PLAN_MAX {
        return Err("plan_invalid");
    }
    if crate::host::digest(&bytes) != digest {
        return Err("plan_digest_mismatch");
    }
    let doc: Value = serde_json::from_slice(&bytes).map_err(|_| "plan_invalid")?;
    let units = doc["units"].as_array().ok_or("plan_invalid")?;
    units
        .iter()
        .map(|b| b["unit"].as_str().map(str::to_owned).ok_or("plan_invalid"))
        .collect()
}
/// Whether the unit `u` belongs to the wave `wave`, read as `w` (R30): its `wave_ref` names it, or it has none
/// and its integer `wave` and its intent are the wave's.
fn of_wave(u: &Value, wave: &str, w: &Value) -> bool {
    match u["wave_ref"]["native_key"].as_str() {
        Some(k) => k == wave,
        None => {
            u["wave"].as_u64().is_some()
                && u["wave"] == w["number"]
                && u["intent"]["native_key"].is_string()
                && u["intent"]["native_key"] == w["intent"]["native_key"]
        }
    }
}
/// The state of the wave of the unit `u` (R29): the wave its `wave_ref` names, else the wave of its intent
/// (view `waves_of_intent`) with its integer `wave`; a unit with neither reads nothing. None when it has no wave
/// object.
pub(crate) fn wave_state(
    s: &mut impl System,
    store: Option<&str>,
    u: &Value,
) -> Result<Option<String>, Failure> {
    let state = |w: Option<Value>| w.and_then(|w| w["state"].as_str().map(str::to_owned));
    if let Some(key) = u["wave_ref"]["native_key"].as_str() {
        return Ok(state(store::at(store::get(s, store, "wave", key), "wave")?));
    }
    let (Some(number), Some(intent)) = (u["wave"].as_u64(), u["intent"]["native_key"].as_str())
    else {
        return Ok(None);
    };
    let args = json!({ "intent": intent });
    let rows = store::at(store::view_rows(s, store, "waves_of_intent", args), "wave")?;
    for row in rows {
        let key = row.get("Key").and_then(Value::as_str).unwrap_or_default();
        let n = row.get("Number").and_then(Value::as_str);
        if key.is_empty() || n.and_then(|n| n.parse::<u64>().ok()) != Some(number) {
            continue;
        }
        return Ok(state(store::at(store::get(s, store, "wave", key), "wave")?));
    }
    Ok(None)
}
fn merge_only(f: &Value) -> bool {
    f["class"] == "plain" || (!f["head"].is_null() && f["approved_head"] == f["head"])
}
/// This program's path: `/proc/self/exe` as a link, a trailing ` (deleted)` cut (delivery replaces
/// the binary by a rename).
fn this_ap() -> String {
    let path = std::fs::read_link("/proc/self/exe").unwrap_or_default();
    let path = path.to_string_lossy();
    path.strip_suffix(" (deleted)").unwrap_or(&path).to_owned()
}

/// Whether `<pages>/<key>/started` has an entry, tested without following a link (R24). `key` has
/// R6's form.
fn marked(pages: &Path, key: &str) -> bool {
    pages.join(key).join("started").symlink_metadata().is_ok()
}
/// The most bytes of a writer's file `started` that the pass reads (R24).
const STARTED_MAX: u64 = 1024;
/// The text of `<home>/started` as the pass reads it (R24): `None` when `<home>` or its file is
/// absent; an error when `<home>` is no directory or a link, or the file cannot be read (a link, not
/// a regular file, over 1,024 bytes, not UTF-8).
fn started_text(home: &Path) -> Result<Option<String>, ()> {
    match home.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_dir() => {}
        _ => return Err(()),
    }
    let path = home.join("started");
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.is_file() => {}
        _ => return Err(()),
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
    options.custom_flags(flags.bits() as i32);
    let file = options.open(&path).map_err(|_| ())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(());
    }
    let mut bytes = vec![];
    file.take(STARTED_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 > STARTED_MAX {
        return Err(());
    }
    String::from_utf8(bytes).map(Some).map_err(|_| ())
}
/// `<home>/started` replaced with `text` (R24): a leftover `started.new` removed (no link followed),
/// `started.new` made new (mode 0600, never through a link) with the text's bytes, and renamed over
/// `started`.
fn replace_started(home: &Path, text: &str) -> std::io::Result<()> {
    let new = home.join("started.new");
    match std::fs::remove_file(&new) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    options.open(&new)?.write_all(text.as_bytes())?;
    std::fs::rename(&new, home.join("started"))
}
/// One unit of a horizon (R23).
pub struct Horizon {
    pub key: String,
    pub class: Value,
    pub page: &'static str,
    added_at: String,
}
/// The reads of one pass of the writers or of one call of `horizon` (R24): each dependency read at
/// most once, and each unit's reviews at most once. Made at the start of that one call and dropped at
/// its end; a failed read is not kept.
#[derive(Default)]
pub struct Reads {
    /// The answer of `ont get` of a unit read as a dependency, by key, `None` included.
    units: BTreeMap<String, Option<Value>>,
    /// By unit key: the keys of the view `reviews_of_unit`, and the reviews read so far, in that
    /// order (`None` for a review the store does not have).
    reviews: BTreeMap<String, (Vec<String>, Vec<Option<Value>>)>,
}
impl Reads {
    /// The unit `key` as a dependency: one `ont get` the first time.
    fn unit(
        &mut self,
        s: &mut impl System,
        store: Option<&str>,
        key: &str,
    ) -> Result<Option<Value>, Failure> {
        if let Some(found) = self.units.get(key) {
            return Ok(found.clone());
        }
        let found = store::at(store::get(s, store, "unit", key), "depends_on")?;
        self.units.insert(key.to_owned(), found.clone());
        Ok(found)
    }
}
/// Whether the unit `key`, read as `u`, has a review of kind `page`, `closed` with the verdict
/// `accept`, whose `head` is its page digest as read (R23). The reviews come from `reads`: the view
/// and each review are read once, in the view's order, and only as far as the first that accepts.
fn page_accepted(
    s: &mut impl System,
    store: Option<&str>,
    key: &str,
    u: &Value,
    reads: &mut Reads,
) -> Result<bool, Failure> {
    let digest = render::page_digest(key, u);
    let (keys, read) = match reads.reviews.entry(key.to_owned()) {
        Entry::Occupied(e) => e.into_mut(),
        Entry::Vacant(e) => {
            let keys = store::at(
                store::view_keys(s, store, "reviews_of_unit", json!({ "unit": key })),
                "reviews",
            )?;
            e.insert((keys, vec![]))
        }
    };
    for (n, k) in keys.iter().enumerate() {
        if n == read.len() {
            read.push(store::at(store::get(s, store, "review", k), "reviews")?);
        }
        let Some(v) = &read[n] else {
            continue;
        };
        if v["kind"] == "page"
            && v["status"] == "closed"
            && v["verdict"] == "accept"
            && v["head"] == digest
        {
            return Ok(true);
        }
    }
    Ok(false)
}
/// The horizon of the intent `intent` among the draft units `drafts` (R23): the drafts of that intent
/// whose every dependency counts, by `added_at`, then key, each with the state of its page.
pub fn horizon_of(
    s: &mut impl System,
    store: Option<&str>,
    intent: &str,
    drafts: &[store::Found],
    reads: &mut Reads,
) -> Result<Vec<Horizon>, Failure> {
    let mut found = vec![];
    for (key, f) in drafts {
        if f["state"] != "draft" || f["intent"]["native_key"] != intent {
            continue;
        }
        let mut counts = true;
        for d in f["depends_on"].as_array().into_iter().flatten() {
            let Some(d) = d["native_key"].as_str() else {
                counts = false;
                break;
            };
            let dep = reads.unit(s, store, d)?;
            let ok = match dep {
                None => false,
                Some(dep) => match dep["state"].as_str().unwrap_or_default() {
                    "merged" | "done" | "ready" | "running" | "accepted" | "stopped" => true,
                    "draft" => page_accepted(s, store, d, &dep, reads)?,
                    _ => false,
                },
            };
            if !ok {
                counts = false;
                break;
            }
        }
        if !counts {
            continue;
        }
        let page = if page_accepted(s, store, key, f, reads)? {
            "accepted"
        } else if f["acceptance"].as_array().is_some_and(|a| !a.is_empty()) {
            "written"
        } else {
            "none"
        };
        found.push(Horizon {
            key: key.clone(),
            class: f["class"].clone(),
            page,
            added_at: f["added_at"].as_str().unwrap_or_default().to_owned(),
        });
    }
    found.sort_by(|a, b| (&a.added_at, &a.key).cmp(&(&b.added_at, &b.key)));
    Ok(found)
}
/// The function `horizon` (R23): `{"intent": <key>}` against the store `store`; the answer, or the
/// refusal with its exit (2 a refusal, 3 a read that failed).
pub fn horizon(s: &mut impl System, store: &str, p: &Value) -> Result<Value, (Failure, u8)> {
    let refuse = |f: Failure| (f, 2);
    let failed = |f: Failure| (f, 3);
    let one = p.as_object().is_some_and(|o| o.len() == 1);
    let key = p["intent"]
        .as_str()
        .filter(|k| one && (1..=512).contains(&k.len()));
    let key = key.ok_or_else(|| refuse(error("invalid_input", "intent")))?;
    let read = store::at(store::get(s, Some(store), "intent", key), "intent").map_err(failed)?;
    if read.is_none() {
        return Err(refuse(error("unknown_intent", "intent")));
    }
    let all = vec![json!({"in": ["state", ["draft"]]})];
    let drafts = store::at(store::search(s, Some(store), "unit", all), "units").map_err(failed)?;
    let mut reads = Reads::default();
    let units = horizon_of(s, Some(store), key, &drafts, &mut reads).map_err(failed)?;
    let units: Vec<Value> = units
        .iter()
        .map(|h| json!({"unit": h.key, "class": h.class, "page": h.page}))
        .collect();
    Ok(json!({"intent": key, "units": units}))
}
/// `ap` with no argument and `ONT_FN_NAME=horizon` (R23): the parameters on standard input, the store
/// at `ONT_FN_STORE`; the answer on standard output, or the error object on standard error.
pub fn function() -> ExitCode {
    let result = (|| {
        let mut bytes = vec![];
        let read = std::io::stdin().take(LIMIT + 1).read_to_end(&mut bytes);
        if read.is_err() || bytes.len() as u64 > LIMIT {
            return Err((error("invalid_input", "stdin"), 2));
        }
        let p: Value =
            serde_json::from_slice(&bytes).map_err(|_| (error("invalid_input", "stdin"), 2))?;
        let store = std::env::var("ONT_FN_STORE")
            .or_else(|_| std::env::var("ONT_FN_SQL_STORE"))
            .ok()
            .filter(|v| v.starts_with('/'));
        let store = store.ok_or_else(|| (error("invalid_input", "ONT_FN_STORE"), 2))?;
        horizon(&mut Host, &store, &p)
    })();
    let (written, status) = match result {
        Ok(v) => (writeln!(std::io::stdout(), "{v}"), 0),
        Err((f, status)) => {
            let v =
                json!({"error": {"code": store::code(&f), "field": f.field, "detail": f.detail}});
            (writeln!(std::io::stderr(), "{v}"), status)
        }
    };
    ExitCode::from(if written.is_ok() { status } else { 4 })
}
