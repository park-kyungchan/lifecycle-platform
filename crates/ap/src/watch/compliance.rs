//! The detector `compliance` of `ap watch` (zero-schema compliance checks on `work@54`):
//!   1. `review_unit_missing <review>`: any `review` object started in the last 24 hours (and at
//!      or after the configured cutoff, default `2026-12-19T05:31:00Z`, overridable via
//!      `AP_COMPLIANCE_REVIEW_CUTOFF`) whose `unit` reference is missing, null, or empty.
//!   2. `banned_model_run <run>`: any `run` object started in the last 24 hours (and at or after
//!      the configured cutoff, default `2026-12-19T07:00:00Z`, overridable via
//!      `AP_COMPLIANCE_RUN_CUTOFF`, reusing `runs_cache` from `host`/`accounts` when already read)
//!      whose `model` (or composite `<model>-<effort>`) matches the policy's `models.never` glob
//!      patterns (default `["*-contributor", "*-xhigh", "*-max"]`).
use super::accounts::RunsCache;
use super::{Read, Reading, Severity, Signal, epoch, utc};
use crate::host::System;
use crate::store;
use serde_json::{Value, json};

/// Default cutoff for `review.unit` compliance (post-`work@54` install timestamp).
pub const DEFAULT_REVIEW_CUTOFF: &str = "2026-12-19T05:31:00Z";
/// Environment override for the `review.unit` compliance cutoff (UTC `YYYY-MM-DDTHH:MM:SSZ`).
pub const REVIEW_CUTOFF_ENV: &str = "AP_COMPLIANCE_REVIEW_CUTOFF";
/// Default cutoff for `banned_model_run` compliance so pre-cutover history does not alert forever.
pub const DEFAULT_RUN_CUTOFF: &str = "2026-12-19T07:00:00Z";
/// Environment override for the `banned_model_run` compliance cutoff (UTC `YYYY-MM-DDTHH:MM:SSZ`).
pub const RUN_CUTOFF_ENV: &str = "AP_COMPLIANCE_RUN_CUTOFF";
/// Fallback banned-model globs when policy is absent or has no `models.never`.
pub const DEFAULT_BANNED_PATTERNS: [&str; 3] = ["*-contributor", "*-xhigh", "*-max"];
/// Family prefixes of the detector's signals.
pub const FAMILIES: [&str; 2] = ["review_unit_missing", "banned_model_run"];
/// Lookback window in seconds (24 hours): older offences close so one old row does not stick open.
const WINDOW: u64 = 24 * 3_600;

/// ASCII case-insensitive wildcard match supporting `*` anywhere in `pattern`.
pub fn matches_pattern(pattern: &str, value: &str) -> bool {
    let p = pattern.to_ascii_lowercase();
    let v = value.to_ascii_lowercase();
    let pb = p.as_bytes();
    let vb = v.as_bytes();
    let (mut pi, mut vi) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while vi < vb.len() {
        if pi < pb.len() && pb[pi] == vb[vi] {
            pi += 1;
            vi += 1;
        } else if pi < pb.len() && pb[pi] == b'*' {
            star = Some((pi, vi));
            pi += 1;
        } else if let Some((si, sv)) = star {
            pi = si + 1;
            let next_v = sv + 1;
            star = Some((si, next_v));
            vi = next_v;
        } else {
            return false;
        }
    }
    while pi < pb.len() && pb[pi] == b'*' {
        pi += 1;
    }
    pi == pb.len()
}

/// Returns the banned label when `model` or composite `<model>-<effort>` matches any `never` glob.
pub fn banned_label(patterns: &[String], model: &str, effort: Option<&str>) -> Option<String> {
    let effort = effort.map(str::trim).filter(|e| !e.is_empty());
    if patterns.iter().any(|pat| matches_pattern(pat, model)) {
        return Some(model.to_owned());
    }
    if let Some(e) = effort {
        let composite = format!("{model}-{e}");
        if patterns.iter().any(|pat| matches_pattern(pat, &composite)) {
            return Some(composite);
        }
    }
    None
}

fn banned_patterns(policy: &Result<Option<Value>, String>) -> Vec<String> {
    let from_policy = policy
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .and_then(|p| p.get("models"))
        .and_then(|m| m.get("never"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());
    from_policy.unwrap_or_else(|| {
        DEFAULT_BANNED_PATTERNS
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    })
}

fn env_cutoff(s: &impl System, key: &str, default: &str) -> Result<(String, u64), String> {
    let raw = s
        .environment()
        .into_iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_owned());
    let ts = epoch(&raw).ok_or_else(|| format!("compliance: invalid {key} value: {raw}"))?;
    Ok((raw, ts))
}

fn missing_unit(fields: &Value) -> bool {
    let kind = fields.get("kind").and_then(Value::as_str);
    let has_intent = match fields.get("intent") {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Object(o)) => o
            .get("native_key")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty()),
        _ => false,
    };
    if matches!(kind, Some("plan" | "design" | "packet")) && has_intent {
        return false;
    }
    match fields.get("unit") {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(Value::Object(o)) => o.is_empty(),
        Some(_) => false,
    }
}

pub(crate) fn detect(
    s: &mut impl System,
    now: u64,
    policy: &Result<Option<Value>, String>,
    runs_cache: &mut RunsCache,
) -> Reading {
    let (_, review_cutoff_ts) = env_cutoff(s, REVIEW_CUTOFF_ENV, DEFAULT_REVIEW_CUTOFF)?;
    let (_, run_cutoff_ts) = env_cutoff(s, RUN_CUTOFF_ENV, DEFAULT_RUN_CUTOFF)?;
    let window_start = now.saturating_sub(WINDOW);
    let review_since_ts = review_cutoff_ts.max(window_start);
    let run_since_ts = run_cutoff_ts.max(window_start);
    let review_since_str = utc(review_since_ts);
    let run_since_str = utc(run_since_ts);
    let patterns = banned_patterns(policy);
    let mut r = Read::default();

    // 1. Check recent `review` objects for missing `unit` using bulk paging, one signal per row.
    let review_where = vec![json!({"ge": ["started_at", review_since_str]})];
    match store::search_bulk(s, None, "review", review_where) {
        Ok(rows) => {
            let mut offenders: Vec<(String, String)> = rows
                .into_iter()
                .filter_map(|(key, fields)| {
                    let started_at = fields.get("started_at").and_then(Value::as_str)?;
                    let ts = epoch(started_at)?;
                    (ts >= review_since_ts && missing_unit(&fields))
                        .then(|| (key, started_at.to_owned()))
                })
                .collect();
            offenders.sort();
            for (key, started_at) in offenders {
                let what = format!("review {key} has unit=NULL");
                let evidence =
                    format!("review={key}; started_at={started_at}; cutoff={review_since_str}");
                r.signals.push(Signal::new(
                    format!("review_unit_missing {key}"),
                    Severity::Act,
                    &what,
                    evidence,
                ));
            }
        }
        Err(f) => {
            return Err(format!(
                "compliance: review search failed: {}",
                store::code(&f)
            ));
        }
    }

    // 2. Check recent `run` objects for banned models (reusing `runs_cache`), one signal per row.
    let runs_result = runs_cache.get_or_insert_with(|| super::accounts::recent_runs(s, now));
    match runs_result {
        Ok(runs) => {
            let mut offenders: Vec<(String, String, String)> = Vec::new();
            for (key, fields, ts) in runs {
                if *ts < run_since_ts {
                    continue;
                }
                let Some(model) = fields
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                else {
                    continue;
                };
                let effort = fields.get("effort").and_then(Value::as_str);
                if let Some(label) = banned_label(&patterns, model, effort) {
                    let started_at = fields
                        .get("started_at")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    offenders.push((key.clone(), label, started_at));
                }
            }
            offenders.sort();
            for (key, model, started_at) in offenders {
                let what = format!("run {key} used banned model {model}");
                let evidence = format!(
                    "run={key}; model={model}; started_at={started_at}; cutoff={run_since_str}; patterns={}",
                    patterns.join(",")
                );
                r.signals.push(Signal::new(
                    format!("banned_model_run {key}"),
                    Severity::Act,
                    &what,
                    evidence,
                ));
            }
        }
        Err(cause) => {
            return Err(cause.clone());
        }
    }

    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_matching_covers_xhigh_and_contributor_case_insensitively() {
        assert!(matches_pattern("*-xhigh", "gemini-helium-xhigh"));
        assert!(matches_pattern("*-xhigh", "gemini-4-neon-XHIGH"));
        assert!(matches_pattern("*-contributor", "gpt-5-contributor"));
        assert!(!matches_pattern("*-xhigh", "gemini-helium-high"));
        assert!(!matches_pattern("*-contributor", "gpt-6.2-sol"));
        assert!(matches_pattern("foo*bar*baz", "foo-123-bar-456-baz"));
    }

    #[test]
    fn plan_and_design_reviews_with_intent_are_exempt_from_missing_unit() {
        assert!(!missing_unit(&json!({
            "kind": "plan",
            "intent": {"native_key": "forest-keeper-interaction"},
            "unit": null
        })));
        assert!(!missing_unit(&json!({
            "kind": "design",
            "intent": "forest-keeper-interaction",
            "unit": null
        })));
        // plan/design WITHOUT valid intent must still flag.
        assert!(missing_unit(&json!({
            "kind": "plan",
            "intent": null,
            "unit": null
        })));
        assert!(missing_unit(&json!({
            "kind": "plan",
            "intent": "",
            "unit": null
        })));
        assert!(missing_unit(&json!({
            "kind": "plan",
            "intent": {},
            "unit": null
        })));
        assert!(missing_unit(&json!({
            "kind": "plan",
            "intent": {"native_key": "  "},
            "unit": null
        })));
        assert!(missing_unit(&json!({
            "kind": "plan",
            "intent": [],
            "unit": null
        })));
        assert!(missing_unit(&json!({
            "kind": "plan",
            "intent": false,
            "unit": null
        })));
        assert!(missing_unit(&json!({
            "kind": "plan",
            "unit": null
        })));
        // missing kind with valid intent must still flag.
        assert!(missing_unit(&json!({
            "intent": {"native_key": "forest-keeper-interaction"},
            "unit": null
        })));
        // unit reviews without unit must still flag.
        assert!(missing_unit(&json!({
            "kind": "unit",
            "intent": {"native_key": "some-intent"},
            "unit": null
        })));
        assert!(!missing_unit(&json!({
            "kind": "unit",
            "unit": {"native_key": "u1"}
        })));
    }
}
