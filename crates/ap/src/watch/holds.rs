//! The detector `holds` of `ap watch` (`specs/ap/watch.md` R60): one search of the store for
//! active `hold` objects (every page). Any active hold whose `set_at` is more than 14 days before
//! the pass yields one `act` signal so a stale hold is judged by the Lead and owner; the detector
//! never lifts or changes a hold.
use super::{Read, Reading, Severity, Signal, cut, epoch};
use crate::host::{System, id};
use crate::store;
use serde_json::{Value, json};

/// Family prefix of the detector's signals (R7).
pub const FAMILIES: [&str; 1] = ["hold stale"];
/// A hold older than 14 days (strictly greater) signals `act` (R60).
pub const STALE_AFTER: u64 = 14 * 86_400;
/// Maximum bytes of `effect` preview kept in a signal summary (before R9's 600-byte cut).
const EFFECT_PREVIEW: usize = 80;

/// Normalize whitespace and keep the first words fitting within `max_bytes` on a UTF-8 boundary.
fn first_words(text: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        let sep = usize::from(!out.is_empty());
        if out.len() + sep + word.len() > max_bytes {
            if out.is_empty() {
                return cut(word, max_bytes);
            }
            break;
        }
        if sep == 1 {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Collapse ASCII/Unicode whitespace runs into single spaces for one-line evidence.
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
        let effect = fields
            .get("effect")
            .and_then(Value::as_str)
            .map(|e| first_words(e, EFFECT_PREVIEW))
            .unwrap_or_default();
        let until = fields
            .get("until")
            .and_then(Value::as_str)
            .map(one_line)
            .unwrap_or_default();
        let signature = format!("hold stale {key}");
        let what = if effect.is_empty() {
            format!("{age_days} days old (set {set_at_str})")
        } else {
            format!("{age_days} days old (set {set_at_str}): {effect}")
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
    fn first_words_respects_word_and_utf8_boundaries() {
        assert_eq!(
            first_words("  stop   all\nmerges   until   verified ", 20),
            "stop all merges"
        );
        assert_eq!(first_words("가나다라마바사", 9), "가나다");
        assert_eq!(first_words("   ", 80), "");
    }
}
