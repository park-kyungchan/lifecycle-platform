//! The `checks.jsonl` ingest of `ap measure sessions` (`specs/ap/measure.md` R8, R20): reads
//! `AP_CHECKS_LOG` (default `/var/lib/agent-platform/checks.jsonl`) from the earlier of `--since`
//! and the latest `check_run.ended_at` minus one hour, and applies one `record_check_run` per
//! parsed line under role `measure` with a deterministic line-digest request id.
use super::sessions::{cut, variable};
use crate::host::{Failure, System, digest, id};
use crate::run::parse_rfc3339;
use crate::store::{self, Actor};
use crate::watch::utc;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// The default checks log (`specs/ap/check.md` R15, `specs/ap/measure.md` R20).
const CHECKS_LOG: &str = "/var/lib/agent-platform/checks.jsonl";
/// Lookback subtracted from the latest stored `check_run.ended_at` (one hour, in seconds).
const CURSOR_LOOKBACK: u64 = 3_600;
/// Maximum byte lengths of `record_check_run` string parameters in `ontology/work.schema.json`.
const MAX_COMMAND_BYTES: usize = 400;
const MAX_REASON_BYTES: usize = 100;
const MAX_REPORTED_BY_BYTES: usize = 40;

#[derive(Default)]
pub(super) struct ChecksTally {
    pub read: u64,
    pub recorded: u64,
    pub already_applied: u64,
    pub unparsed: u64,
    pub failed: u64,
}

/// Reads the latest `check_run.ended_at` (as Unix seconds) from the store before any effect of
/// the pass (`specs/ap/measure.md` R8, R20). A store read failure ends the pass with R8's error.
pub(super) fn latest_ended_at(
    s: &mut impl System,
    st: Option<&str>,
) -> Result<Option<u64>, Failure> {
    let (runs, _) = store::search_every(s, st, "check_run", store::BULK_PAGE)?;
    Ok(runs
        .iter()
        .filter_map(|(_, f)| f["ended_at"].as_str())
        .filter_map(parse_rfc3339)
        .max())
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

/// Ingests `checks.jsonl` lines whose `end` is at or after the earlier of `since_epoch` and
/// `latest_end - 1 hour` (`since_epoch` when `latest_end` is `None`). Absent or unreadable log is
/// zero lines and no failure; refused applies increment `failed["record_check_run"]`.
pub(super) fn ingest(
    s: &mut impl System,
    st: Option<&str>,
    actor_session: &str,
    since_epoch: u64,
    latest_end: Option<u64>,
    failed: &mut BTreeMap<String, u64>,
) -> ChecksTally {
    let mut tally = ChecksTally::default();
    let path = variable(s, "AP_CHECKS_LOG").unwrap_or_else(|| CHECKS_LOG.into());
    let Ok(bytes) = std::fs::read(path) else {
        return tally;
    };
    let actor = Actor {
        agent: "ap-measure",
        session: actor_session,
        role: "measure",
    };
    let cursor = match latest_end {
        Some(latest) => since_epoch.min(latest.saturating_sub(CURSOR_LOOKBACK)),
        None => since_epoch,
    };
    for raw in String::from_utf8_lossy(&bytes).lines() {
        tally.read += 1;
        let Ok(Value::Object(o)) = serde_json::from_str::<Value>(raw) else {
            tally.unparsed += 1;
            continue;
        };
        let (Some(start_epoch), Some(end_epoch)) = (
            o.get("start")
                .and_then(Value::as_str)
                .and_then(parse_rfc3339),
            o.get("end").and_then(Value::as_str).and_then(parse_rfc3339),
        ) else {
            tally.unparsed += 1;
            continue;
        };
        if end_epoch < cursor {
            continue;
        }
        let Some(p) = params_of(&o, start_epoch, end_epoch) else {
            tally.unparsed += 1;
            continue;
        };
        let rid = format!("measure-check-{}", &digest(raw.as_bytes())[..32]);
        match store::unit_action(s, st, &actor, "record_check_run", rid, p) {
            Ok(a) if a.outcome == "applied" => tally.recorded += 1,
            Ok(_) => tally.already_applied += 1,
            Err(_) => {
                tally.failed += 1;
                *failed.entry("record_check_run".into()).or_default() += 1;
            }
        }
    }
    tally
}
