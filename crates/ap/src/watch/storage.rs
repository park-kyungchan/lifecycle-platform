//! The detector `storage` of `ap watch` (`specs/ap/watch.md` R52): the newest line of the storage
//! check's record (`scripts/ap-storage-check --record`) and its ADR-001 Stage 3 triggers, one signal
//! per met trigger. It reads one file through `System` and changes nothing.
use super::{Read, Reading, Severity, Signal, epoch};
use crate::host::System;
use serde_json::Value;
use std::io::ErrorKind;

/// The record `ap-storage-check.service` appends to (`deploy/README.md`, "Storage telemetry").
pub const STORAGE_CHECK: &str = "/var/lib/agent-platform/storage-check.jsonl";
/// A newest line older than this before the pass makes the detector `unreadable` (seconds).
const FRESH: u64 = 48 * 3_600;
/// The family of every signal of the detector.
const FAMILY: &str = "stage3";

/// The record's path: the policy's `measure.storage_check` when the pass's one reading of the
/// policy parses and names an absolute path there, else `STORAGE_CHECK`.
pub fn path(policy: &Result<Option<Value>, String>) -> String {
    policy
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .and_then(|p| p["measure"]["storage_check"].as_str())
        .filter(|p| p.starts_with('/'))
        .map_or_else(|| STORAGE_CHECK.to_owned(), str::to_owned)
}

/// A measured value or a threshold as the evidence shows it.
fn shown(v: &Value) -> String {
    match v {
        Value::Number(n) => n.to_string(),
        Value::String(t) if !t.is_empty() => t.clone(),
        _ => "-".to_owned(),
    }
}

/// Map an `unknown_metrics` metric name to the `stage3_triggers` metric name it freezes
/// (`scripts/ap-storage-check` writes `latency_p95` in `unknown_metrics` and `latency_p95_ms` in
/// `stage3_triggers`).
fn unknown_trigger_metric(metric: &str) -> &str {
    match metric {
        "latency_p95" => "latency_p95_ms",
        other => other,
    }
}

/// `storage` (R52): no record, or a record without a line, makes the family `stage3` unknown; a
/// record that cannot be read, a newest line that is not one JSON object with an `at` of the form
/// `YYYY-MM-DDTHH:MM:SSZ` no more than 48 hours before the pass and an array `stage3_triggers` of
/// objects each with a `metric`, is `unreadable`; else one signal `stage3 <metric> <target>` [act]
/// per trigger.
pub(crate) fn detect(
    s: &mut impl System,
    now: u64,
    policy: &Result<Option<Value>, String>,
) -> Reading {
    let path = path(policy);
    let unknown = || Read {
        unknown: vec![FAMILY.to_owned()],
        ..Read::default()
    };
    let bytes = match s.read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(unknown()),
        Err(_) => return Err(format!("{path} cannot be read")),
    };
    let text = String::from_utf8_lossy(&bytes);
    let Some(line) = text.lines().rev().find(|l| !l.trim().is_empty()) else {
        return Ok(unknown());
    };
    let last: Value = serde_json::from_str(line)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| format!("{path}: the newest line is not one JSON object"))?;
    let at_text = last["at"].as_str().unwrap_or_default();
    let at = epoch(at_text).ok_or_else(|| format!("{path}: the newest line has no at"))?;
    if now.saturating_sub(at) > FRESH {
        return Err(format!(
            "{path}: the newest line is from {at_text}, over 48 hours before the pass"
        ));
    }
    let triggers = last["stage3_triggers"]
        .as_array()
        .ok_or_else(|| format!("{path}: the newest line has no stage3_triggers"))?;
    let mut r = Read::default();
    if let Some(items) = last["unknown_metrics"].as_array() {
        for item in items {
            let fam = match item["metric"].as_str().filter(|m| !m.is_empty()) {
                Some(metric) => format!("{FAMILY} {}", unknown_trigger_metric(metric)),
                None => FAMILY.to_owned(),
            };
            if !r.unknown.contains(&fam) {
                r.unknown.push(fam);
            }
        }
    }
    for t in triggers {
        let metric = t["metric"]
            .as_str()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| format!("{path}: a trigger of the newest line has no metric"))?;
        let name = match t["target"].as_str().filter(|x| !x.is_empty()) {
            Some(target) => format!("{metric} {target}"),
            None => metric.to_owned(),
        };
        let signature = format!("{FAMILY} {name}");
        if r.signals.iter().any(|sig| sig.signature == signature) {
            continue;
        }
        let (value, threshold) = (shown(&t["value"]), shown(&t["threshold"]));
        let what = format!(
            "local-first storage SLO trigger {metric} is met ({value}, threshold {threshold}): inspect local PG17 capacity, growth, or paging"
        );
        let evidence =
            format!("{path}: at {at_text}; {name}: value {value}, threshold {threshold}");
        r.signals
            .push(Signal::new(signature, Severity::Act, &what, evidence));
    }
    Ok(r)
}
