//! `ap watch --feed-quota` (`specs/ap/watch.md` R39): read live and observed quota the way
//! `ap status --quota` does and write `quota-agy`, `quota-codex`, `quota-claude` (plus retirement
//! of `agy-ultra-5h` when present and not yet retired) in one `ont action batch` claiming `watch`.
use super::{Severity, Signal, cut, epoch, refusal, replace_file};
use crate::host::{System, id, new_session_id};
use crate::policy;
use crate::run::stamp;
use crate::status::quota::{self, AccountSummary, RoutedWindow};
use crate::store::{self, work::Action};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

const RUNTIMES: [&str; 3] = ["agy", "codex", "claude"];
const RETIRE_KEY: &str = "agy-ultra-5h";
const NOTES_MAX: usize = 600;
/// A weekly window with less than this percentage left is `quota low` (`specs/ap/watch.md` R40).
const WEEKLY_LOW_PERCENT: f64 = 20.0;
/// The length of Codex's weekly window, in minutes.
const WEEK_MINUTES: u64 = 7 * 24 * 60;
/// The file of the watch directory in which the feed leaves the low weekly windows for the pass (R40).
const WEEKLY_FILE: &str = "quota-weekly.json";
/// The age, in seconds, after which that file is no reading: the hourly feed missed two runs.
const WEEKLY_MAX_AGE: u64 = 3 * 3_600;

fn window_label(w: &RoutedWindow) -> String {
    match (&w.pool, &w.limit_id) {
        (Some(pool), Some(limit_id)) if limit_id != pool => {
            format!("{pool}/{limit_id}/{}", w.window)
        }
        (Some(pool), _) => format!("{pool}/{}", w.window),
        (None, _) => w.window.clone(),
    }
}

/// The marker of notes cut at an entry boundary to fit [`NOTES_MAX`].
const CUT: &str = "; cut";

/// Every window of the row of `(runtime, account)` in `snapshot`, all pools, as the probe or the record gives it
/// (a disabled window reads no percentage).
fn all_windows(snapshot: &Value, runtime: &str, account: &str) -> Vec<RoutedWindow> {
    let Some(row) = account_row(snapshot, runtime, account) else {
        return Vec::new();
    };
    row["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|w| RoutedWindow {
            pool: w["pool"].as_str().map(str::to_owned),
            limit_id: w["limit_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            window: w["window"].as_str().unwrap_or("-").to_owned(),
            remaining_percent: if w["disabled"] == true {
                None
            } else {
                w["remaining_percent"].as_f64()
            },
            resets_at: w["resets_at"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            duration_minutes: w["duration_minutes"].as_u64(),
        })
        .collect()
}

/// One entry of the notes: `<account label> <pool>/<window> <floor pct> reset <time>`, `-` for a missing
/// percentage or reset.
fn note_entry(label: &str, w: &RoutedWindow) -> String {
    let pct = match w.remaining_percent {
        Some(p) => (p.floor() as i64).to_string(),
        None => "-".to_owned(),
    };
    let reset = w.resets_at.as_deref().unwrap_or("-");
    format!("{label} {} {pct} reset {reset}", window_label(w))
}

/// The entries of every window of every readable (`live` or `observed`) routed account of `runtime`, in policy
/// order (`specs/ap/watch.md` R39).
fn note_entries(policy: &Value, snapshot: &Value, runtime: &str) -> Vec<String> {
    let mut out = Vec::new();
    for account in quota::policy_runtime_accounts(policy, runtime) {
        let readable = account_row(snapshot, runtime, &account)
            .is_some_and(|r| matches!(r["status"].as_str(), Some("live" | "observed")));
        if !readable {
            continue;
        }
        let label = account_label(&account);
        out.extend(
            all_windows(snapshot, runtime, &account)
                .iter()
                .map(|w| note_entry(&label, w)),
        );
    }
    out
}

/// `head` and the `entries`, joined by `; `, then `tail`, within [`NOTES_MAX`] bytes: entries that do not fit
/// are left out at an entry boundary and [`CUT`] marks it.
fn bounded_notes(head: &str, entries: &[String], tail: &str) -> String {
    let join = |out: &mut String, part: &str| {
        if !out.is_empty() {
            out.push_str("; ");
        }
        out.push_str(part);
    };
    let mut full = head.to_owned();
    for entry in entries {
        join(&mut full, entry);
    }
    if full.len() + tail.len() <= NOTES_MAX {
        full.push_str(tail);
        return full;
    }
    let mut out = head.to_owned();
    for entry in entries {
        let sep = if out.is_empty() { 0 } else { 2 };
        if out.len() + sep + entry.len() + CUT.len() + tail.len() > NOTES_MAX {
            break;
        }
        join(&mut out, entry);
    }
    if out.is_empty() {
        out.push_str(CUT.trim_start_matches("; "));
    } else {
        out.push_str(CUT);
    }
    out.push_str(tail);
    cut(&out, NOTES_MAX)
}

fn account_row<'a>(snapshot: &'a Value, runtime: &str, account: &str) -> Option<&'a Value> {
    snapshot["accounts"].as_array()?.iter().find(|r| {
        r["runtime"].as_str() == Some(runtime)
            && r["account"].as_str().map(|a| a.trim_end_matches('/')) == Some(account)
    })
}

pub(crate) fn summarize_runtime(
    policy: &Value,
    snapshot: &Value,
    runtime: &str,
    read_at: &str,
) -> Option<Value> {
    let accounts = quota::policy_runtime_accounts(policy, runtime);
    if accounts.is_empty() {
        return None;
    }
    let mut best: Option<(f64, AccountSummary)> = None;
    let mut first_reason: Option<String> = None;
    for account in &accounts {
        let row = account_row(snapshot, runtime, account);
        let readable = matches!(
            row.and_then(|r| r["status"].as_str()),
            Some("live" | "observed")
        );
        if readable {
            if let Some(summary) = quota::account_summary(snapshot, runtime, account) {
                if row.and_then(|r| r["status"].as_str()) == Some("live")
                    && let Some(null_win) = summary
                        .windows
                        .iter()
                        .find(|w| w.remaining_percent.is_none())
                {
                    if first_reason.is_none() {
                        first_reason = Some(format!("{} null", window_label(null_win)));
                    }
                    continue;
                }
                if best
                    .as_ref()
                    .is_none_or(|(best_pct, _)| summary.min_pct > *best_pct)
                {
                    best = Some((summary.min_pct, summary));
                }
                continue;
            }
            if first_reason.is_none() {
                first_reason = Some("no_routed_window".to_owned());
            }
        } else if first_reason.is_none() {
            let reason = row
                .and_then(|r| r["reason"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("live_quota_unavailable");
            first_reason = Some(reason.to_owned());
        }
    }
    let credit_pool = id("credit_pool", &format!("quota-{runtime}"));
    let entries = note_entries(policy, snapshot, runtime);
    Some(if let Some((min_pct, summary)) = best {
        let reset_unknown = summary.resets_at.is_none();
        let resets_at = summary.resets_at.as_deref().unwrap_or(read_at);
        json!({
            "credit_pool": credit_pool,
            "provider": runtime,
            "pool_kind": "rolling_5h",
            "remaining_pct": min_pct.floor() as i64,
            "priority": 1,
            "resets_at": resets_at,
            "notes": bounded_notes(
                "",
                &entries,
                if reset_unknown { "; reset unknown" } else { "" },
            ),
        })
    } else {
        let reason = first_reason.unwrap_or_else(|| "live_quota_unavailable".to_owned());
        let notes = bounded_notes(&format!("unknown: {reason}; resets_at stale"), &entries, "");
        json!({
            "credit_pool": credit_pool,
            "provider": runtime,
            "pool_kind": "rolling_5h",
            "remaining_pct": -1,
            "priority": 99,
            "notes": notes,
        })
    })
}

pub(crate) fn retire_item(existing: Option<&Value>) -> Option<Value> {
    let fields = existing?;
    if fields["remaining_pct"] == -1 && fields["priority"] == 99 {
        return None;
    }
    let provider = fields["provider"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("agy");
    let pool_kind = fields["pool_kind"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("rolling_5h");
    Some(json!({
        "credit_pool": id("credit_pool", RETIRE_KEY),
        "provider": provider,
        "pool_kind": pool_kind,
        "remaining_pct": -1,
        "priority": 99,
        "notes": "retired: replaced by quota-agy",
    }))
}

pub(crate) struct FeedPlan {
    pub actions: Vec<Value>,
    pub pools: Vec<Value>,
    pub retired: bool,
}

pub(crate) fn plan_feed(
    policy: &Value,
    snapshot: &Value,
    existing_legacy: Option<&Value>,
    read_at: &str,
) -> FeedPlan {
    // A window whose reset has passed by the read time is dropped, never written (R39).
    let snapshot = &match epoch(read_at) {
        Some(secs) => quota::drop_passed(snapshot, UNIX_EPOCH + Duration::from_secs(secs)),
        None => snapshot.clone(),
    };
    let mut actions = Vec::new();
    let mut pools = Vec::new();
    for runtime in RUNTIMES {
        let Some(params) = summarize_runtime(policy, snapshot, runtime, read_at) else {
            continue;
        };
        let n = actions.len() + 1;
        pools.push(json!({
            "credit_pool": format!("quota-{runtime}"),
            "provider": runtime,
            "remaining_pct": params["remaining_pct"],
            "priority": params["priority"],
            "resets_at": params.get("resets_at").cloned().unwrap_or(Value::Null),
        }));
        actions.push(json!({
            "action_type": store::work::actions::UpsertCreditPool::NAME,
            "request_id": format!("{n}"),
            "parameters": params,
        }));
    }
    let retired = if let Some(params) = retire_item(existing_legacy) {
        let n = actions.len() + 1;
        actions.push(json!({
            "action_type": store::work::actions::UpsertCreditPool::NAME,
            "request_id": format!("{n}"),
            "parameters": params,
        }));
        true
    } else {
        false
    };
    FeedPlan {
        actions,
        pools,
        retired,
    }
}

/// The window of `windows` that is the account's weekly one: AGY's `weekly`, Claude's `seven_day`, and for
/// Codex the window of seven days (`duration_minutes`). Among several, the lowest known reading; a window
/// without a reading is never chosen.
fn weekly_window<'a>(runtime: &str, windows: &'a [RoutedWindow]) -> Option<&'a RoutedWindow> {
    windows
        .iter()
        .filter(|w| match runtime {
            "agy" => w.window == "weekly",
            "claude" => w.window == "seven_day",
            "codex" => w.duration_minutes == Some(WEEK_MINUTES),
            _ => false,
        })
        .filter(|w| w.remaining_percent.is_some())
        .min_by(|a, b| {
            let (pa, pb) = (
                a.remaining_percent.unwrap_or(0.0),
                b.remaining_percent.unwrap_or(0.0),
            );
            pa.total_cmp(&pb).then_with(|| {
                (a.resets_at.is_none(), &a.resets_at).cmp(&(b.resets_at.is_none(), &b.resets_at))
            })
        })
}

/// The label of an account path for a finding: its last component without a leading dot and without
/// a template prefix (`/root/.agy-accounts/b` gives `b`, `/root/.agy-template-c` gives `c`), cut to identifier characters; never a path.
pub(crate) fn account_label(account: &str) -> String {
    let last = account
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim_start_matches('.');
    let name = last.rsplit_once("template-").map_or(last, |(_, rest)| rest);
    let label: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if label.is_empty() {
        "account".to_owned()
    } else {
        label
    }
}

/// The routed accounts whose weekly window reads under [`WEEKLY_LOW_PERCENT`] (R40), each as
/// `{runtime, account, remaining_pct, resets_at}` with the account's label. An account this feed could
/// not read keeps its entry of `prior` until that entry's reset time.
fn weekly_low(policy: &Value, snapshot: &Value, prior: &Value, now: u64) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for runtime in RUNTIMES {
        for account in quota::policy_runtime_accounts(policy, runtime) {
            let label = account_label(&account);
            let is = |e: &&Value| e["runtime"] == runtime && e["account"] == label.as_str();
            if out.iter().any(|e| is(&e)) {
                continue;
            }
            let readable = account_row(snapshot, runtime, &account)
                .is_some_and(|r| matches!(r["status"].as_str(), Some("live" | "observed")));
            if !readable {
                let kept = prior["low"].as_array().into_iter().flatten().find(is);
                out.extend(kept.filter(|e| reset(e).is_some_and(|t| t > now)).cloned());
                continue;
            }
            let Some(summary) = quota::account_summary(snapshot, runtime, &account) else {
                continue;
            };
            let Some(window) = weekly_window(runtime, &summary.windows) else {
                continue;
            };
            let Some(pct) = window.remaining_percent.filter(|p| *p < WEEKLY_LOW_PERCENT) else {
                continue;
            };
            out.push(json!({"runtime": runtime, "account": label,
                "remaining_pct": pct.floor() as i64, "resets_at": window.resets_at}));
        }
    }
    out
}

/// The reset time of an entry of [`weekly_low`], when it is known.
fn reset(entry: &Value) -> Option<u64> {
    entry["resets_at"].as_str().and_then(epoch)
}

/// The JSON object of [`WEEKLY_FILE`]; null when it is absent or no JSON.
fn weekly_file(s: &impl System, dir: &Path) -> Value {
    s.read(&dir.join(WEEKLY_FILE).to_string_lossy())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}

/// `quota low` (R40), which the detector `accounts` yields from the feed's file: one signal for each
/// entry whose reset time is unknown or still ahead. None when the file is absent, malformed or old.
pub(crate) fn low_signals(s: &impl System, dir: &Path, now: u64) -> Option<Vec<Signal>> {
    let v = weekly_file(s, dir);
    let read_at = v["read_at"].as_str().and_then(epoch)?;
    if now.saturating_sub(read_at) > WEEKLY_MAX_AGE {
        return None;
    }
    let mut out = Vec::new();
    for e in v["low"].as_array()? {
        let (runtime, account) = (e["runtime"].as_str()?, e["account"].as_str()?);
        let left = e["remaining_pct"].as_i64()?;
        if reset(e).is_some_and(|t| t <= now) {
            continue;
        }
        let resets = e["resets_at"].as_str().unwrap_or("unknown");
        out.push(Signal::new(
            format!("quota low {runtime} {account}"),
            Severity::Info,
            &format!("the weekly window has less than {WEEKLY_LOW_PERCENT} percent left"),
            format!("{left} percent left, resets at {resets}"),
        ));
    }
    Some(out)
}

/// Read live and observed quota and apply `upsert_credit_pool` in one `ont action batch` (R39).
pub(crate) fn run(s: &mut impl System, dir: &Path) -> (Value, u8) {
    let policy = match policy::policy(s) {
        Ok(Some(p)) => p,
        Ok(None) => return refusal("policy_absent", "policy", Value::Null, 3),
        Err(f) => return refusal(f.code, &f.field, f.detail, 3),
    };
    let drawn = match new_session_id(s) {
        Ok(id) => id.replace('-', ""),
        Err(f) => return refusal(f.code, &f.field, f.detail, 3),
    };
    let snapshot = quota::report_with_store(s, &policy, None);
    let at = stamp(s.wall());
    let existing_legacy = match store::get(s, None, "credit_pool", RETIRE_KEY) {
        Ok(v) => v,
        Err(f) => return refusal(f.code, &f.field, f.detail, 1),
    };
    let plan = plan_feed(&policy, &snapshot, existing_legacy.as_ref(), &at);
    // A file that cannot be written changes nothing of the feed: the pass takes an old one for no reading.
    let now = epoch(&at).unwrap_or_default();
    let low = weekly_low(&policy, &snapshot, &weekly_file(s, dir), now);
    let bytes = format!("{}\n", json!({"read_at": at, "low": low}));
    let _ = replace_file(dir, WEEKLY_FILE, bytes.as_bytes());
    if plan.actions.is_empty() {
        return (
            json!({
                "at": at,
                "outcome": "none",
                "pools": plan.pools,
                "retired": false,
            }),
            0,
        );
    }
    let batch_id = format!("wf-{}", &drawn[..16]);
    let body = json!({
        "agent": "ap-watch",
        "session": batch_id,
        "role": "watch",
        "request_id": batch_id,
        "actions": plan.actions,
    });
    let reply = match store::batch(s, None, &body) {
        Ok(v) => v,
        Err(f) => return refusal(f.code, &f.field, f.detail, 1),
    };
    let outcome = reply["result"]["outcome"].as_str().unwrap_or("applied");
    (
        json!({
            "at": at,
            "outcome": outcome,
            "pools": plan.pools,
            "retired": plan.retired,
        }),
        0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ap/watch.md#R39
    #[test]
    fn plan_feed_handles_min_window_best_account_observed_unknown_notes_and_retirement() {
        let policy = json!({
            "accounts": {
                "agy": ["/agy-1", "/agy-2"],
                "codex": ["/codex-1"],
                "claude/sonnet": ["/claude-1", "/claude-2"]
            }
        });
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-1", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 99.0, "resets_at": "2026-12-08T20:00:00Z", "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 20.5, "resets_at": "2026-12-12T00:00:00Z", "disabled": false}
            ]},
            {"runtime": "agy", "account": "/agy-2", "status": "live", "reason": null, "windows": [
                {"pool": "Claude Models", "window": "5h", "remaining_percent": 0.0, "resets_at": "2026-12-08T19:00:00Z", "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 89.79, "resets_at": "2026-12-08T22:00:00Z", "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 70.10, "resets_at": "2026-12-12T00:00:00Z", "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-1", "status": "unavailable", "reason": "live_quota_unavailable", "windows": []},
            {"runtime": "claude", "account": "/claude-1", "status": "unavailable", "reason": "no_recent_observation", "windows": []},
            {"runtime": "claude", "account": "/claude-2", "status": "observed", "reason": null, "windows": [
                {"window": "five_hour", "remaining_percent": null, "resets_at": null},
                {"window": "seven_day", "remaining_percent": 42.9, "resets_at": "2026-12-13T00:00:00Z"},
                {"window": "seven_day_sonnet", "remaining_percent": 5.0, "resets_at": "2026-12-13T00:00:00Z"}
            ]}
        ]});
        let legacy = json!({
            "provider": "provider-a",
            "pool_kind": "rolling_5h",
            "remaining_pct": 80,
            "priority": 1
        });
        let plan = plan_feed(&policy, &snapshot, Some(&legacy), "2026-12-08T18:00:00Z");
        assert!(plan.retired);
        assert_eq!(plan.actions.len(), 4);

        let agy_p = &plan.actions[0]["parameters"];
        assert_eq!(agy_p["credit_pool"]["native_key"], "quota-agy");
        assert_eq!(agy_p["provider"], "agy");
        assert_eq!(agy_p["pool_kind"], "rolling_5h");
        assert_eq!(agy_p["remaining_pct"], 70);
        assert_eq!(agy_p["priority"], 1);
        assert_eq!(agy_p["resets_at"], "2026-12-12T00:00:00Z");
        assert_eq!(
            agy_p["notes"],
            "agy-1 Gemini Models/5h 99 reset 2026-12-08T20:00:00Z; agy-1 Gemini Models/weekly 20 reset 2026-12-12T00:00:00Z; agy-2 Claude Models/5h 0 reset 2026-12-08T19:00:00Z; agy-2 Gemini Models/5h 89 reset 2026-12-08T22:00:00Z; agy-2 Gemini Models/weekly 70 reset 2026-12-12T00:00:00Z"
        );

        let codex_p = &plan.actions[1]["parameters"];
        assert_eq!(codex_p["credit_pool"]["native_key"], "quota-codex");
        assert_eq!(codex_p["remaining_pct"], -1);
        assert_eq!(codex_p["priority"], 99);
        assert!(codex_p.get("resets_at").is_none());
        assert_eq!(
            codex_p["notes"],
            "unknown: live_quota_unavailable; resets_at stale"
        );

        let claude_p = &plan.actions[2]["parameters"];
        assert_eq!(claude_p["credit_pool"]["native_key"], "quota-claude");
        assert_eq!(claude_p["remaining_pct"], 42);
        assert_eq!(claude_p["priority"], 1);
        assert_eq!(claude_p["resets_at"], "2026-12-13T00:00:00Z");
        assert_eq!(
            claude_p["notes"],
            "claude-2 five_hour - reset -; claude-2 seven_day 42 reset 2026-12-13T00:00:00Z; claude-2 seven_day_sonnet 5 reset 2026-12-13T00:00:00Z"
        );

        let retire_p = &plan.actions[3]["parameters"];
        assert_eq!(retire_p["credit_pool"]["native_key"], "agy-ultra-5h");
        assert_eq!(retire_p["provider"], "provider-a");
        assert_eq!(retire_p["pool_kind"], "rolling_5h");
        assert_eq!(retire_p["remaining_pct"], -1);
        assert_eq!(retire_p["priority"], 99);
        assert_eq!(retire_p["notes"], "retired: replaced by quota-agy");

        // Absent or already-retired agy-ultra-5h yields no retirement action.
        assert!(retire_item(None).is_none());
        let already = json!({"provider": "agy", "pool_kind": "rolling_5h", "remaining_pct": -1, "priority": 99});
        assert!(retire_item(Some(&already)).is_none());
    }

    // spec: specs/ap/watch.md#R39
    #[test]
    fn plan_feed_reports_no_routed_window_in_policy_order_cuts_notes_and_skips_empty() {
        // First account in policy order is readable with no routed window; second is unavailable.
        let policy = json!({
            "accounts": {
                "claude/sonnet": ["/claude-z", "/claude-a"]
            }
        });
        let snapshot = json!({"accounts": [
            {"runtime": "claude", "account": "/claude-a", "status": "unavailable", "reason": "no_recent_observation", "windows": []},
            {"runtime": "claude", "account": "/claude-z", "status": "observed", "reason": null, "windows": [
                {"window": "seven_day_sonnet", "remaining_percent": 90.0, "resets_at": "2026-12-12T00:00:00Z"}
            ]}
        ]});
        let plan = plan_feed(&policy, &snapshot, None, "2026-12-08T18:00:00Z");
        assert!(!plan.retired);
        assert_eq!(plan.actions.len(), 1);
        let p = &plan.actions[0]["parameters"];
        assert_eq!(p["remaining_pct"], -1);
        assert_eq!(p["priority"], 99);
        assert_eq!(
            p["notes"],
            "unknown: no_routed_window; resets_at stale; claude-z seven_day_sonnet 90 reset 2026-12-12T00:00:00Z"
        );

        // Notes longer than 600 bytes are cut cleanly on a UTF-8 character boundary.
        let long_windows: Vec<RoutedWindow> = (0..10)
            .map(|i| RoutedWindow {
                pool: Some("Gemini Models".to_owned()),
                limit_id: None,
                window: format!("window-é-{i}-{}", "x".repeat(40)),
                remaining_percent: Some(50.0),
                resets_at: Some("2026-12-12T00:00:00Z".to_owned()),
                duration_minutes: None,
            })
            .collect();
        let entries: Vec<String> = long_windows.iter().map(|w| note_entry("a", w)).collect();
        let cut_notes = bounded_notes("", &entries, "");
        assert!(cut_notes.len() <= NOTES_MAX);
        assert!(cut_notes.ends_with("; cut"), "{cut_notes}");
        assert!(std::str::from_utf8(cut_notes.as_bytes()).is_ok());

        // Empty policy accounts and no unretired legacy row -> 0 actions.
        let empty = plan_feed(
            &json!({"accounts": {}}),
            &json!({"accounts": []}),
            None,
            "2026-12-08T18:00:00Z",
        );
        assert!(empty.actions.is_empty());
    }

    // spec: specs/ap/watch.md#R39
    #[test]
    fn plan_feed_writes_read_time_for_missing_reset_and_rejects_live_null_windows() {
        let policy = json!({
            "accounts": {
                "agy": ["/agy-1"],
                "codex": ["/codex-1"]
            }
        });
        // Known percentage with missing reset writes read_at and "reset unknown" in notes.
        let missing_reset = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-1", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 100.0, "resets_at": null, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-1", "status": "live", "reason": null, "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 50.0, "resets_at": null}
            ]}
        ]});
        let read_at = "2026-12-08T23:00:00Z";
        let plan = plan_feed(&policy, &missing_reset, None, read_at);
        let agy_p = &plan.actions[0]["parameters"];
        assert_eq!(agy_p["remaining_pct"], 100);
        assert_eq!(agy_p["resets_at"], read_at);
        assert_eq!(
            agy_p["notes"],
            "agy-1 Gemini Models/5h 100 reset -; reset unknown"
        );
        let codex_p = &plan.actions[1]["parameters"];
        assert_eq!(codex_p["remaining_pct"], 50);
        assert_eq!(codex_p["resets_at"], read_at);
        assert_eq!(
            codex_p["notes"],
            "codex-1 codex/primary 50 reset -; reset unknown"
        );

        // Long notes with missing reset keep "reset unknown" within the 600-byte bound.
        let long_windows: Vec<RoutedWindow> = (0..10)
            .map(|i| RoutedWindow {
                pool: Some("Gemini Models".to_owned()),
                limit_id: None,
                window: format!("window-é-{i}-{}", "x".repeat(40)),
                remaining_percent: Some(50.0),
                resets_at: None,
                duration_minutes: None,
            })
            .collect();
        let entries: Vec<String> = long_windows.iter().map(|w| note_entry("a", w)).collect();
        let long_notes = bounded_notes("", &entries, "; reset unknown");
        assert!(long_notes.len() <= NOTES_MAX);
        assert!(long_notes.ends_with("; cut; reset unknown"), "{long_notes}");

        // Live account with any routed window null is written unknown (-1, priority 99).
        let live_null = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-1", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": null, "resets_at": null, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-1", "status": "live", "reason": null, "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 99.0, "resets_at": "2026-12-09T00:00:00Z"},
                {"pool": "codex", "window": "secondary", "remaining_percent": null, "resets_at": null}
            ]}
        ]});
        let plan = plan_feed(&policy, &live_null, None, read_at);
        let agy_u = &plan.actions[0]["parameters"];
        assert_eq!(agy_u["remaining_pct"], -1);
        assert_eq!(agy_u["priority"], 99);
        assert!(agy_u.get("resets_at").is_none());
        assert_eq!(
            agy_u["notes"],
            "unknown: Gemini Models/5h null; resets_at stale; agy-1 Gemini Models/5h - reset -"
        );

        let codex_u = &plan.actions[1]["parameters"];
        assert_eq!(codex_u["remaining_pct"], -1);
        assert_eq!(codex_u["priority"], 99);
        assert!(codex_u.get("resets_at").is_none());
        assert_eq!(
            codex_u["notes"],
            "unknown: codex/secondary null; resets_at stale; codex-1 codex/primary 99 reset 2026-12-09T00:00:00Z; codex-1 codex/secondary - reset -"
        );
    }

    // spec: specs/ap/watch.md#R39
    #[test]
    fn plan_feed_includes_distinct_codex_limit_id_in_notes_and_unknown_reason() {
        let policy = json!({
            "accounts": {
                "codex": ["/codex-1"]
            }
        });
        let read_at = "2026-12-08T23:00:00Z";
        let two_limits = json!({"accounts": [
            {"runtime": "codex", "account": "/codex-1", "status": "live", "reason": null, "windows": [
                {"pool": "codex", "limit_id": "codex_a", "window": "primary", "remaining_percent": 90.0, "resets_at": "2026-12-09T00:00:00Z"},
                {"pool": "codex", "limit_id": "codex_b", "window": "primary", "remaining_percent": 60.0, "resets_at": "2026-12-09T01:00:00Z"}
            ]}
        ]});
        let plan = plan_feed(&policy, &two_limits, None, read_at);
        let p = &plan.actions[0]["parameters"];
        assert_eq!(p["remaining_pct"], 60);
        assert_eq!(
            p["notes"],
            "codex-1 codex/codex_a/primary 90 reset 2026-12-09T00:00:00Z; codex-1 codex/codex_b/primary 60 reset 2026-12-09T01:00:00Z"
        );

        let two_limits_null = json!({"accounts": [
            {"runtime": "codex", "account": "/codex-1", "status": "live", "reason": null, "windows": [
                {"pool": "codex", "limit_id": "codex_a", "window": "primary", "remaining_percent": 90.0, "resets_at": "2026-12-09T00:00:00Z"},
                {"pool": "codex", "limit_id": "codex_b", "window": "primary", "remaining_percent": null, "resets_at": null}
            ]}
        ]});
        let plan = plan_feed(&policy, &two_limits_null, None, read_at);
        let u = &plan.actions[0]["parameters"];
        assert_eq!(u["remaining_pct"], -1);
        assert_eq!(u["priority"], 99);
        assert_eq!(
            u["notes"],
            "unknown: codex/codex_b/primary null; resets_at stale; codex-1 codex/codex_a/primary 90 reset 2026-12-09T00:00:00Z; codex-1 codex/codex_b/primary - reset -"
        );
    }

    // spec: specs/ap/watch.md#R39
    #[test]
    fn notes_hold_every_pool_of_every_account() {
        let policy = json!({"accounts": {
            "agy": ["/invented/.agy-accounts/a", "/invented/.agy-accounts/b", "/invented/.agy-accounts/c"],
            "claude/opus": ["/invented/.claude"]
        }});
        let read_at = "2026-12-15T12:00:00Z";
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/invented/.agy-accounts/a", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 90.0, "resets_at": "2026-12-15T15:00:00Z", "disabled": false},
                {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": 40.5, "resets_at": "2026-12-15T14:00:00Z", "disabled": false},
                {"pool": "Claude and GPT models", "window": "weekly", "remaining_percent": 12.0, "resets_at": "2026-12-15T11:00:00Z", "disabled": false}
            ]},
            {"runtime": "agy", "account": "/invented/.agy-accounts/b", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 60.0, "resets_at": "2026-12-15T16:00:00Z", "disabled": false},
                {"pool": "Claude and GPT models", "window": "weekly", "remaining_percent": null, "resets_at": "2026-12-20T00:00:00Z", "disabled": true}
            ]},
            {"runtime": "agy", "account": "/invented/.agy-accounts/c", "status": "unavailable", "reason": "live_quota_unavailable", "windows": []},
            {"runtime": "claude", "account": "/invented/.claude", "status": "observed", "reason": null, "windows": [
                {"window": "seven_day", "remaining_percent": 17.0, "resets_at": "2026-12-20T07:00:00Z", "observed_at": "2026-12-15T11:00:00Z"},
                {"window": "five_hour", "remaining_percent": 80.0, "resets_at": "2026-12-15T12:00:00Z", "observed_at": "2026-12-15T11:00:00Z"}
            ]}
        ]});
        let plan = plan_feed(&policy, &snapshot, None, read_at);
        let agy = &plan.actions[0]["parameters"];
        // The route's pool chooses as before: a's Gemini floor 90 beats b's 60.
        assert_eq!(agy["remaining_pct"], 90);
        assert_eq!(agy["resets_at"], "2026-12-15T15:00:00Z");
        // Every pool of every readable account, by label; a's weekly reset at 11:00 has passed and is not carried.
        assert_eq!(
            agy["notes"],
            "a Gemini Models/5h 90 reset 2026-12-15T15:00:00Z; a Claude and GPT models/5h 40 reset 2026-12-15T14:00:00Z; b Gemini Models/5h 60 reset 2026-12-15T16:00:00Z; b Claude and GPT models/weekly - reset 2026-12-20T00:00:00Z"
        );
        let claude = &plan.actions[1]["parameters"];
        // The five_hour window reset at the read time: dropped; seven_day decides.
        assert_eq!(claude["remaining_pct"], 17);
        assert_eq!(
            claude["notes"],
            "claude seven_day 17 reset 2026-12-20T07:00:00Z"
        );

        // Too many entries: cut at an entry boundary, marked `; cut`, within 600 bytes.
        let many: Vec<Value> = (0..20)
            .map(|i| json!({"pool": "Claude and GPT models", "window": format!("w{i:02}"), "remaining_percent": 50.0, "resets_at": "2026-12-20T00:00:00Z"}))
            .collect();
        let crowded = json!({"accounts": [
            {"runtime": "agy", "account": "/invented/.agy-accounts/a", "status": "live", "reason": null, "windows": many}
        ]});
        let plan = plan_feed(&policy, &crowded, None, read_at);
        let notes = plan.actions[0]["parameters"]["notes"].as_str().unwrap();
        assert!(notes.len() <= NOTES_MAX, "{notes}");
        assert!(
            notes.ends_with(" reset 2026-12-20T00:00:00Z; cut"),
            "{notes}"
        );
        assert!(notes.starts_with(
            "unknown: no_routed_window; resets_at stale; a Claude and GPT models/w00 50"
        ));

        // Every window of the only account has reset: unknown, `reset_passed`.
        let passed = json!({"accounts": [
            {"runtime": "claude", "account": "/invented/.claude", "status": "observed", "reason": null, "windows": [
                {"window": "seven_day", "remaining_percent": 17.0, "resets_at": "2026-12-15T11:59:59Z"}
            ]}
        ]});
        let plan = plan_feed(&policy, &passed, None, read_at);
        let claude = &plan.actions[1]["parameters"];
        assert_eq!(claude["remaining_pct"], -1);
        assert_eq!(claude["notes"], "unknown: reset_passed; resets_at stale");
    }

    fn weekly_snapshot(windows: Value) -> (Value, Value) {
        (
            json!({"accounts": {"agy": ["/root/.agy-template-c"], "codex": ["/root/.codex-template"], "claude": ["/root/.claude"]}}),
            json!({"accounts": windows}),
        )
    }

    // spec: specs/ap/watch.md#R40
    #[test]
    fn weekly_low_follows_the_bound_and_the_window_names() {
        let (policy, snapshot) = weekly_snapshot(json!([
            {"runtime": "agy", "account": "/root/.agy-template-c", "status": "live", "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 1.0, "resets_at": "2026-11-19T05:00:00Z", "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 19.9, "resets_at": null, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/root/.codex-template", "status": "live", "windows": [
                {"pool": "codex", "limit_id": "codex", "window": "primary", "duration_minutes": 300, "remaining_percent": 3.0, "resets_at": "2026-11-19T05:00:00Z"},
                {"pool": "codex", "limit_id": "codex", "window": "secondary", "duration_minutes": 10080, "remaining_percent": 20.0, "resets_at": "2026-11-22T00:00:00Z"}
            ]},
            {"runtime": "claude", "account": "/root/.claude", "status": "observed", "windows": [
                {"window": "five_hour", "remaining_percent": null, "resets_at": "2026-11-19T05:00:00Z"},
                {"window": "seven_day", "remaining_percent": 7.5, "resets_at": "2026-11-22T00:00:00Z"}
            ]}
        ]));
        // Codex at exactly 20 is not under it; the 5h windows are not read.
        assert_eq!(
            weekly_low(&policy, &snapshot, &Value::Null, 0),
            [
                json!({"runtime": "agy", "account": "c", "remaining_pct": 19, "resets_at": null}),
                json!({"runtime": "claude", "account": "claude", "remaining_pct": 7,
                    "resets_at": "2026-11-22T00:00:00Z"}),
            ]
        );
    }

    // spec: specs/ap/watch.md#R40
    #[test]
    fn weekly_low_skips_unknown_and_disabled_windows_and_keeps_an_unread_account_until_its_reset() {
        let (policy, snapshot) = weekly_snapshot(json!([
            {"runtime": "agy", "account": "/root/.agy-template-c", "status": "live", "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": null, "resets_at": "2026-11-22T00:00:00Z", "disabled": true}
            ]},
            {"runtime": "codex", "account": "/root/.codex-template", "status": "unavailable", "windows": [
                {"pool": "codex", "limit_id": "codex", "window": "secondary", "duration_minutes": 10080, "remaining_percent": 1.0, "resets_at": "2026-11-22T00:00:00Z"}
            ]},
            {"runtime": "claude", "account": "/root/.claude", "status": "observed", "windows": [
                {"window": "seven_day_sonnet", "remaining_percent": 1.0, "resets_at": "2026-11-22T00:00:00Z"},
                {"window": "five_hour", "remaining_percent": 1.0, "resets_at": "2026-11-19T05:00:00Z"}
            ]}
        ]));
        assert!(weekly_low(&policy, &snapshot, &Value::Null, 0).is_empty());
        // Codex cannot be read here: its last entry stays until its reset time.
        let kept = json!({"runtime": "codex", "account": "codex-template", "remaining_pct": 1,
            "resets_at": "2026-11-22T00:00:00Z"});
        let prior = json!({"low": [kept]});
        let resets = epoch("2026-11-22T00:00:00Z").unwrap();
        assert_eq!(weekly_low(&policy, &snapshot, &prior, resets - 1), [kept]);
        assert!(weekly_low(&policy, &snapshot, &prior, resets).is_empty());
        // Codex without a window of 10080 minutes has no weekly window.
        let (policy, snapshot) = weekly_snapshot(json!([
            {"runtime": "codex", "account": "/root/.codex-template", "status": "live", "windows": [
                {"pool": "codex", "limit_id": "codex", "window": "secondary", "duration_minutes": null, "remaining_percent": 1.0, "resets_at": "2026-11-22T00:00:00Z"}
            ]}
        ]));
        assert!(weekly_low(&policy, &snapshot, &Value::Null, 0).is_empty());
        assert_eq!(account_label("/root/.agy-template-c/"), "c");
        assert_eq!(account_label("/root/.agy-accounts/b"), "b");
        assert_eq!(account_label("/root/.claude"), "claude");
        assert_eq!(account_label("/"), "account");
    }

    #[test]
    fn agy_picks_highest_readable_account_over_low_fallback() {
        let policy = json!({"accounts": {
            "agy": ["/invented/.agy-accounts/a", "/invented/.agy-accounts/b"]
        }});
        let read_at = "2026-12-19T19:33:00Z";
        let both_live = json!({"accounts": [
            {"runtime": "agy", "account": "/invented/.agy-accounts/a", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 81.2, "resets_at": "2026-12-20T00:00:00Z", "disabled": false}
            ]},
            {"runtime": "agy", "account": "/invented/.agy-accounts/b", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 2.9, "resets_at": "2026-12-19T23:00:00Z", "disabled": false}
            ]}
        ]});
        let plan = plan_feed(&policy, &both_live, None, read_at);
        let agy = &plan.actions[0]["parameters"];
        assert_eq!(agy["remaining_pct"], 81);
        assert_eq!(agy["priority"], 1);
        assert_eq!(agy["resets_at"], "2026-12-20T00:00:00Z");

        // When account a times out and only b responds, quota-agy falls back to b's 2%.
        let a_timeout = json!({"accounts": [
            {"runtime": "agy", "account": "/invented/.agy-accounts/a", "status": "unavailable", "reason": "live_quota_unavailable", "windows": []},
            {"runtime": "agy", "account": "/invented/.agy-accounts/b", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 2.9, "resets_at": "2026-12-19T23:00:00Z", "disabled": false}
            ]}
        ]});
        let plan_b = plan_feed(&policy, &a_timeout, None, read_at);
        assert_eq!(plan_b.actions[0]["parameters"]["remaining_pct"], 2);
        assert_eq!(plan_b.actions[0]["parameters"]["priority"], 1);

        // When both timeout, quota-agy records unknown (-1, priority 99).
        let both_timeout = json!({"accounts": [
            {"runtime": "agy", "account": "/invented/.agy-accounts/a", "status": "unavailable", "reason": "live_quota_unavailable", "windows": []},
            {"runtime": "agy", "account": "/invented/.agy-accounts/b", "status": "unavailable", "reason": "live_quota_unavailable", "windows": []}
        ]});
        let plan_none = plan_feed(&policy, &both_timeout, None, read_at);
        assert_eq!(plan_none.actions[0]["parameters"]["remaining_pct"], -1);
        assert_eq!(plan_none.actions[0]["parameters"]["priority"], 99);
    }
}
