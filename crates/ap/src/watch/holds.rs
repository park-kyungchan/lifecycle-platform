//! The detector `holds` of `ap watch` (`specs/ap/watch.md` R60): one search of the store for
//! active `hold` objects (every page). Any active hold whose `set_at` is more than 14 days before
//! the pass yields one `act` signal so a stale hold is judged by the Lead and owner; the detector
//! never lifts or changes a hold.
use super::{Read, Reading, Severity, Signal, epoch};
use crate::host::{System, id};
use crate::store;
use serde_json::{Value, json};

/// Family prefix of the detector's signals (R7).
pub const FAMILIES: [&str; 1] = ["hold stale"];
/// A hold older than 14 days (strictly greater) signals `act` (R60).
pub const STALE_AFTER: u64 = 14 * 86_400;
/// Collapse ASCII/Unicode whitespace runs into single spaces for one-line summary and evidence.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `holds` (R60): one paged search of `hold` where `status == "active"`. Each hold with `set_at`
/// more than 14 days before `now` yields `hold stale <key>` [act]. Any search failure or invalid
/// `set_at` makes `holds` `unreadable` and closes nothing.
pub(crate) fn detect(s: &mut impl System, now: u64) -> Reading {
    let mut rows = store::search_bulk(s, None, "hold", vec![json!({"eq": ["status", "active"]})])
        .map_err(|f| format!("ont search hold failed: {}", store::code(&f)))?;
    rows.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut r = Read::default();
    for (key, fields) in rows {
        if fields.get("status").and_then(Value::as_str) != Some("active") {
            continue;
        }
        let set_at_str = fields
            .get("set_at")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("hold {key} has no set_at"))?;
        let set_at = epoch(set_at_str)
            .ok_or_else(|| format!("hold {key} has invalid set_at: {set_at_str}"))?;
        let age_s = now.saturating_sub(set_at);
        if age_s <= STALE_AFTER {
            continue;
        }
        let age_days = age_s / 86_400;
        let scope = fields
            .get("scope")
            .and_then(Value::as_str)
            .map(one_line)
            .unwrap_or_default();
        let until = fields
            .get("until")
            .and_then(Value::as_str)
            .map(one_line)
            .unwrap_or_default();
        let signature = format!("hold stale {key}");
        let what = if scope.is_empty() {
            format!("{age_days} days old (set {set_at_str})")
        } else {
            format!("{age_days} days old (set {set_at_str}): {scope}")
        };
        let read_cmd = format!("echo '{}' | ont get", json!({"id": id("hold", &key)}));
        let evidence = format!(
            "hold={key}; set_at={set_at_str}; age_days={age_days}; until={until}; read={read_cmd}"
        );
        r.signals
            .push(Signal::new(signature, Severity::Act, &what, evidence));
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_collapses_whitespace_and_trims() {
        assert_eq!(
            one_line("  stop   all\nmerges   until   verified "),
            "stop all merges until verified"
        );
        assert_eq!(one_line("   \n\t  "), "");
    }
}
