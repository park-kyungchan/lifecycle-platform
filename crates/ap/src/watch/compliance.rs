//! The detector `compliance` of `ap watch` (zero-schema compliance checks on `work@54`):
//!   1. `review_unit_missing`: any `review` object started at or after the configured cutoff
//!      (default `2026-12-19T05:31:00Z`, post-`work@54` install; overridable via
//!      `AP_COMPLIANCE_REVIEW_CUTOFF`) whose `unit` reference is missing, null, or empty.
//!   2. `banned_model_run`: any `run` object started at or after the configured cutoff
//!      (default `2026-12-19T07:00:00Z`; overridable via `AP_COMPLIANCE_RUN_CUTOFF`, reusing
//!      `runs_cache` from `host`/`accounts` when already read) whose `model` matches the policy's
//!      `models.never` glob patterns (default `["*-contributor", "*-xhigh"]`).
use super::accounts::RunsCache;
use super::{Read, Reading, Severity, Signal, epoch};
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
pub const DEFAULT_BANNED_PATTERNS: [&str; 2] = ["*-contributor", "*-xhigh"];
/// Family prefixes of the detector's signals.
pub const FAMILIES: [&str; 2] = ["review_unit_missing", "banned_model_run"];
/// Maximum sample keys listed in evidence.
const SAMPLE_MAX: usize = 10;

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

fn sample_list(keys: &[String]) -> String {
    let shown: Vec<&str> = keys.iter().take(SAMPLE_MAX).map(String::as_str).collect();
    if keys.len() > SAMPLE_MAX {
        format!("{} (+{} more)", shown.join(", "), keys.len() - SAMPLE_MAX)
    } else {
        shown.join(", ")
    }
}

pub(crate) fn detect(
    s: &mut impl System,
    now: u64,
    policy: &Result<Option<Value>, String>,
    runs_cache: &mut RunsCache,
) -> Reading {
    let (review_cutoff_str, review_cutoff_ts) =
        env_cutoff(s, REVIEW_CUTOFF_ENV, DEFAULT_REVIEW_CUTOFF)?;
    let (run_cutoff_str, run_cutoff_ts) = env_cutoff(s, RUN_CUTOFF_ENV, DEFAULT_RUN_CUTOFF)?;
    let patterns = banned_patterns(policy);
    let mut r = Read::default();

    // 1. Check post-cutoff `review` objects for missing `unit` using bulk paging.
    let review_where = vec![json!({"ge": ["started_at", review_cutoff_str]})];
    match store::search_bulk(s, None, "review", review_where) {
        Ok(rows) => {
            let mut offenders: Vec<String> = rows
                .into_iter()
                .filter(|(_, fields)| {
                    fields
                        .get("started_at")
                        .and_then(Value::as_str)
                        .and_then(epoch)
                        .is_some_and(|ts| ts >= review_cutoff_ts)
                        && missing_unit(fields)
                })
                .map(|(key, _)| key)
                .collect();
            offenders.sort();
            if !offenders.is_empty() {
                let what = format!(
                    "{} review object(s) since {review_cutoff_str} have unit=NULL",
                    offenders.len()
                );
                let evidence = format!(
                    "cutoff={review_cutoff_str}; count={}; reviews={}",
                    offenders.len(),
                    sample_list(&offenders)
                );
                r.signals.push(Signal::new(
                    "review_unit_missing".into(),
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

    // 2. Check post-cutoff `run` objects for banned models (reusing `runs_cache` via `accounts::recent_runs`).
    let runs_result = runs_cache.get_or_insert_with(|| super::accounts::recent_runs(s, now));
    match runs_result {
        Ok(runs) => {
            let mut offenders: Vec<String> = Vec::new();
            let mut models: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            for (key, fields, ts) in runs {
                if *ts < run_cutoff_ts {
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
                if patterns.iter().any(|pat| matches_pattern(pat, model)) {
                    offenders.push(key.clone());
                    models.insert(model.to_owned());
                }
            }
            offenders.sort();
            if !offenders.is_empty() {
                let model_list = models.into_iter().collect::<Vec<_>>().join(", ");
                let what = format!(
                    "{} run object(s) since {run_cutoff_str} used banned model(s): {model_list}",
                    offenders.len()
                );
                let evidence = format!(
                    "cutoff={run_cutoff_str}; patterns={}; models={model_list}; count={}; runs={}",
                    patterns.join(","),
                    offenders.len(),
                    sample_list(&offenders)
                );
                r.signals.push(Signal::new(
                    "banned_model_run".into(),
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
