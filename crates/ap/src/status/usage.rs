//! The one usage reading that every consumer shares (`specs/ap/status.md` R60): the file that keeps
//! the last reading of each account, the rule for when an account is read again, the pace of a window,
//! and the short text an agent reads. No secret is ever written here.
use crate::{run::stamp, watch::epoch};
use rustix::fs::{FlockOperation, flock};
use serde_json::{Value, json};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant, UNIX_EPOCH},
};

/// A reading younger than this is given again without a new read, in seconds.
const FRESH: u64 = 120;
/// The longest wait after repeated failures, in seconds; the wait starts at [`FRESH`] and doubles.
const BACKOFF_MAX: u64 = 1_800;
/// How long the last good reading stands, named stale, while new reads fail, in seconds.
const STALE_MAX: u64 = 3_600;
/// How long a caller waits for the read another caller has started.
const LOCK_WAIT: Duration = Duration::from_secs(40);
/// The failure that costs no request and ends as soon as a Claude session renews the sign-in.
pub(super) const SIGN_IN_EXPIRED: &str = "sign_in_expired";

/// The kept rows, `{"accounts": [...]}`; empty when the file is absent or unreadable.
pub(super) fn load(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(|kept| kept["accounts"].is_array())
        .unwrap_or_else(|| json!({"accounts": []}))
}

/// The lock that lets one caller read at a time; `None` when it cannot be had, and then nothing is written.
pub(super) fn lock(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path.with_extension("json.lock"))
        .ok()?;
    let end = Instant::now() + LOCK_WAIT;
    while flock(&file, FlockOperation::NonBlockingLockExclusive).is_err() {
        if Instant::now() >= end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Some(file)
}

/// Replaces the file in one step; a file that cannot be written only means that the next caller reads again.
pub(super) fn save(path: &Path, kept: &Value) {
    let new = path.with_extension("json.new");
    let written = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&new)
        .and_then(|mut file| writeln!(file, "{kept}"))
        .and_then(|()| fs::rename(&new, path));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
}

fn time(row: &Value, key: &str) -> Option<u64> {
    row[key].as_str().and_then(epoch)
}

/// Whether an account must be read at `now`: it was never read, its reading is old, one of its windows has reset
/// since the reading, or the clock went back. After a failure the wait doubles, but no wait keeps a stale reading
/// beyond [`STALE_MAX`]: the read that is due then either renews it or ends it.
pub(super) fn due(row: Option<&Value>, now: u64) -> bool {
    let Some((row, read, tried)) =
        row.and_then(|row| Some((row, time(row, "read_at")?, time(row, "tried_at")?)))
    else {
        return true;
    };
    let failures = row["failures"].as_u64().unwrap_or(0);
    let wait = (FRESH << failures.saturating_sub(1).min(4)).min(BACKOFF_MAX);
    let reset_since = || {
        let windows = row["windows"].as_array();
        windows.into_iter().flatten().any(|window| {
            time(window, "resets_at").is_some_and(|reset| reset > read && reset <= now)
        })
    };
    let ended = || row["status"] == "stale" && now.saturating_sub(read) >= STALE_MAX;
    now.checked_sub(tried).is_none_or(|age| age >= wait)
        || ended()
        || (failures == 0 && reset_since())
}

/// What stands after a failed read: the last good reading of the last hour, named `stale`, with the reason of the
/// failure; or what the slow search of past runs gave within the longest wait. `None` when there is neither.
pub(super) fn stale(prior: Option<&Value>, reason: &str, now: u64) -> Option<Value> {
    let prior = prior?;
    let age = now.checked_sub(time(prior, "read_at")?)?;
    if prior["source"] == "claude_stage_record" {
        return (age < BACKOFF_MAX).then(|| prior.clone());
    }
    if age >= STALE_MAX || !matches!(prior["status"].as_str(), Some("live" | "stale")) {
        return None;
    }
    let mut row = prior.clone();
    row["status"] = json!("stale");
    row["reason"] = json!(reason);
    Some(row)
}

/// Notes on a row when it was read and how many reads in a row have failed, the last one for the reason `failure`.
pub(super) fn tried(row: &mut Value, prior: Option<&Value>, now: u64, failure: Option<&str>) {
    let before = prior.and_then(|p| p["failures"].as_u64()).unwrap_or(0);
    row["tried_at"] = json!(stamp(UNIX_EPOCH + Duration::from_secs(now)));
    row["failures"] = json!(match failure {
        None => 0,
        Some(SIGN_IN_EXPIRED) => 1,
        Some(_) => before + 1,
    });
}

/// The length of a window in seconds, when its name or the provider states it.
fn length(window: &Value) -> Option<u64> {
    if let Some(minutes) = window["duration_minutes"].as_u64() {
        return Some(minutes * 60);
    }
    match window["window"].as_str()? {
        "5h" | "five_hour" => Some(5 * 3_600),
        name if name == "weekly" || name.starts_with("seven_day") => Some(7 * 86_400),
        _ => None,
    }
}

/// Adds the pace to each window of a live row read at `at`: `samples` (the readings `[time, used]` of the last 24
/// hours for a window longer than a day, else of the last 90 minutes), `used_percent_per_hour` over them (over the
/// whole window while they span too little) and `full_at`, the time the limit is reached when that is before the reset.
pub(super) fn pace(row: &mut Value, prior: Option<&Value>, at: u64) {
    for window in row["windows"].as_array_mut().into_iter().flatten() {
        let Some(left) = window["remaining_percent"].as_f64() else {
            continue;
        };
        let used = 100.0 - left;
        let whole = length(window);
        let horizon = if whole > Some(86_400) { 86_400 } else { 5_400 };
        let before = prior
            .and_then(|row| row["windows"].as_array())
            .into_iter()
            .flatten()
            .find(|w| {
                ["pool", "limit_id", "window"]
                    .iter()
                    .all(|key| w[*key] == window[*key])
            })
            // The readings of a window that has reset since say nothing about the present one.
            .filter(|w| time(w, "resets_at").is_none_or(|reset| reset > at));
        let mut series: Vec<(u64, f64)> = before
            .and_then(|w| w["samples"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|point| Some((point[0].as_u64()?, point[1].as_f64()?)))
            .filter(|(time, _)| {
                at.checked_sub(*time)
                    .is_some_and(|age| age > 0 && age <= horizon)
            })
            .collect();
        // Less used than before: the window has reset, and the series starts again.
        if series.last().is_some_and(|(_, last)| used < last - 1.0) {
            series.clear();
        }
        // Readings that follow each other closely replace the newest one, so that the series stays short.
        if let [.., (before, _), _] = series[..]
            && at - before < horizon / 45
        {
            series.pop();
        }
        series.push((at, used));
        let reset = time(window, "resets_at");
        let since = |start: u64, first: f64| {
            let span = at.checked_sub(start).filter(|span| *span >= horizon / 9)?;
            Some((used - first).max(0.0) / span as f64)
        };
        let rate = since(series[0].0, series[0].1)
            .or_else(|| since(reset?.checked_sub(whole?)?, 0.0))
            .or_else(|| (used <= 0.0).then_some(0.0));
        let full = rate
            .filter(|rate| *rate > 0.0 && used < 100.0)
            .map(|rate| at.saturating_add((left / rate) as u64))
            // Without a reset time, a limit further away than the longest window is none.
            .filter(|full| *full < reset.unwrap_or(at + 7 * 86_400));
        window["samples"] = json!(series);
        window["used_percent_per_hour"] = json!(rate.map(|r| (r * 360_000.0).round() / 100.0));
        window["full_at"] = json!(full.map(|full| stamp(UNIX_EPOCH + Duration::from_secs(full))));
    }
}

/// `4d18h`, `2h05m` or `18m`.
fn span(seconds: u64) -> String {
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3_600 % 24, seconds / 60 % 60);
    match (days, hours) {
        (0, 0) => format!("{minutes}m"),
        (0, _) => format!("{hours}h{minutes:02}m"),
        _ => format!("{days}d{hours}h"),
    }
}

/// One window: `5h 81/19% 18m ok`, that is used and left, the time to the reset and the pace.
fn window_text(window: &Value, now: u64) -> String {
    let name = match (window["window"].as_str(), length(window)) {
        (Some(name), _) if name.starts_with("seven_day_") => name.replace("seven_day_", "7d-"),
        (_, Some(18_000)) => "5h".to_owned(),
        (_, Some(604_800)) => "7d".to_owned(),
        (name, _) => name.unwrap_or("-").to_owned(),
    };
    let Some(left) = window["remaining_percent"].as_f64() else {
        return format!("{name} none");
    };
    let used = (100.0 - left).round();
    let until = |key: &str| time(window, key).map(|time| span(time.saturating_sub(now)));
    let reset = until("resets_at").unwrap_or_else(|| "-".to_owned());
    let pace = match until("full_at") {
        _ if used >= 100.0 => "SPENT".to_owned(),
        Some(full) => format!("FULL in {full}"),
        None if window["used_percent_per_hour"].is_null() => "pace unknown".to_owned(),
        None => "ok".to_owned(),
    };
    format!("{name} {used}/{}% {reset} {pace}", 100.0 - used)
}

/// The answer of `ap status --quota --text`: a line of columns, then one line for each account and pool.
pub(super) fn text(report: &Value, now: u64) -> String {
    let rows: Vec<&Value> = report["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    let mut out = "usage: used/left, time to reset, pace\n".to_owned();
    for row in &rows {
        let runtime = row["runtime"].as_str().unwrap_or("-");
        let mut name = runtime.to_owned();
        if rows.iter().filter(|r| r["runtime"] == runtime).count() > 1 {
            let label =
                crate::watch::quota_feed::account_label(row["account"].as_str().unwrap_or("-"));
            name = format!("{name}-{label}");
        }
        let age = time(row, "read_at").map_or(0, |read| now.saturating_sub(read));
        let status = match (row["status"].as_str(), row["reason"].as_str()) {
            (Some("live"), _) => format!("({age}s ago)"),
            (Some("observed"), _) => "OBSERVED in a past run".to_owned(),
            (Some(status), why) => {
                format!(
                    "{} {} {}",
                    status.to_uppercase(),
                    span(age),
                    why.unwrap_or("-")
                )
            }
            _ => "UNAVAILABLE".to_owned(),
        };
        let mut pools: Vec<(&str, Vec<String>)> = Vec::new();
        let mut windows: Vec<&Value> = row["windows"].as_array().into_iter().flatten().collect();
        windows.sort_by_key(|window| length(window));
        for window in windows {
            let pool = match window["pool"].as_str() {
                Some("Gemini Models") => " gemini",
                Some("Claude and GPT models") => " claude+gpt",
                _ => "",
            };
            let text = window_text(window, now);
            match pools.iter_mut().find(|(name, _)| *name == pool) {
                Some((_, texts)) => texts.push(text),
                None => pools.push((pool, vec![text])),
            }
        }
        if pools.is_empty() {
            out.push_str(&format!("{name} {status}\n"));
        }
        for (pool, texts) in pools {
            out.push_str(&format!("{name}{pool} {status}: {}\n", texts.join(" | ")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_797_000_000; // 2026-12-11T14:40:00Z

    fn at(seconds: u64) -> String {
        stamp(UNIX_EPOCH + Duration::from_secs(seconds))
    }

    fn row(window: Value) -> Value {
        json!({"runtime": "claude", "account": "/c", "status": "live", "windows": [window]})
    }

    fn five_hour(used: f64, reset: u64) -> Value {
        json!({"window": "five_hour", "remaining_percent": 100.0 - used, "resets_at": at(reset)})
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn an_account_is_read_again_when_its_reading_is_old_reset_failed_long_ago_or_from_the_future() {
        let kept = |tried: u64, failures: u64, reset: u64| {
            json!({"read_at": at(NOW), "tried_at": at(tried), "failures": failures,
                "windows": [{"resets_at": at(reset)}]})
        };
        let far = NOW + 90_000;
        assert!(due(None, NOW));
        assert!(due(Some(&json!({"read_at": "not a time"})), NOW));
        assert!(!due(Some(&kept(NOW, 0, far)), NOW + 119));
        assert!(due(Some(&kept(NOW, 0, far)), NOW + 120));
        // A window reset since the reading: the reading no longer describes it.
        assert!(due(Some(&kept(NOW, 0, NOW + 30)), NOW + 30));
        // A provider that gives a reset of the past does not cause a read per call.
        assert!(!due(Some(&kept(NOW, 0, NOW - 5)), NOW + 30));
        // The clock went back.
        assert!(due(Some(&kept(NOW, 0, far)), NOW - 1));
        // Failures double the wait, to half an hour at most.
        for (failures, wait) in [(1, 120), (2, 240), (4, 960), (5, 1_800), (60, 1_800)] {
            let row = kept(NOW, failures, NOW + 30);
            assert!(!due(Some(&row), NOW + wait - 1), "{failures}");
            assert!(due(Some(&row), NOW + wait), "{failures}");
        }
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn a_stale_reading_is_read_again_after_an_hour_whatever_the_wait() {
        let row = json!({"status": "stale", "read_at": at(NOW), "tried_at": at(NOW + 3_540), "failures": 5,
            "windows": [{"resets_at": at(NOW + 90_000)}]});
        assert!(!due(Some(&row), NOW + 3_599));
        assert!(due(Some(&row), NOW + 3_600));
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn the_pace_starts_again_when_the_window_has_reset_even_if_more_is_used_than_before() {
        let mut before = row(five_hour(5.0, NOW + 600));
        pace(&mut before, None, NOW);
        let mut after = row(five_hour(20.0, NOW + 5 * 3_600));
        pace(&mut after, Some(&before), NOW + 1_200);
        assert_eq!(after["windows"][0]["samples"].as_array().unwrap().len(), 1);
        // A rate so small that the limit lies beyond any time is no limit, not an overflow.
        let mut slow =
            row(json!({"window": "other", "remaining_percent": 99.0, "resets_at": null}));
        pace(&mut slow, None, NOW);
        let mut next =
            row(json!({"window": "other", "remaining_percent": 99.0 - 1e-13, "resets_at": null}));
        pace(&mut next, Some(&slow), NOW + 1_200);
        assert!(next["windows"][0]["full_at"].is_null());
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn the_pace_says_whether_the_limit_comes_before_the_reset() {
        // One reading only: the average since the window began. 60% in two of five hours is full in 80 minutes.
        let mut first = row(five_hour(60.0, NOW + 3 * 3_600));
        pace(&mut first, None, NOW);
        assert_eq!(first["windows"][0]["used_percent_per_hour"], 30.0);
        assert_eq!(first["windows"][0]["full_at"], at(NOW + 4_800));
        // Twenty minutes later nothing more was used: the present rate is zero, and the limit is not reached.
        let mut later = row(five_hour(60.0, NOW + 3 * 3_600));
        pace(&mut later, Some(&first), NOW + 1_200);
        assert_eq!(later["windows"][0]["used_percent_per_hour"], 0.0);
        assert!(later["windows"][0]["full_at"].is_null());
        // The window reset: the series starts again, and minutes are too few for a pace.
        let mut reset = row(five_hour(1.0, NOW + 8 * 3_600));
        pace(&mut reset, Some(&later), NOW + 3 * 3_600 + 60);
        assert_eq!(reset["windows"][0]["samples"].as_array().unwrap().len(), 1);
        assert!(reset["windows"][0]["used_percent_per_hour"].is_null());
        // A window without a percentage has no pace.
        let mut none = row(json!({"window": "5h", "remaining_percent": null}));
        pace(&mut none, None, NOW);
        assert!(none["windows"][0].get("full_at").is_none());
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn the_series_of_a_window_stays_short() {
        for (name, reset) in [("five_hour", 7 * 86_400), ("seven_day", 7 * 86_400)] {
            let window = |used: f64| {
                let mut window = five_hour(used, NOW + reset);
                window["window"] = json!(name);
                row(window)
            };
            let mut kept = window(0.0);
            pace(&mut kept, None, NOW);
            for n in 1..900 {
                let mut next = window(n as f64 / 10.0);
                pace(&mut next, Some(&kept), NOW + n * FRESH);
                kept = next;
            }
            let series = kept["windows"][0]["samples"].as_array().unwrap();
            assert!((40..=50).contains(&series.len()), "{name} {}", series.len());
            // 0.1% in two minutes.
            assert_eq!(kept["windows"][0]["used_percent_per_hour"], 3.0);
        }
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn the_text_of_four_accounts_is_under_600_bytes_and_names_a_stale_reading() {
        let window = |pool: &str, window: &str, used: f64, reset: u64, full: Value| {
            json!({"pool": pool, "window": window, "remaining_percent": 100.0 - used,
                "resets_at": at(reset), "used_percent_per_hour": 1.0, "full_at": full})
        };
        let agy = |account: &str| {
            let full = json!(at(NOW + 200_000));
            json!({"runtime": "agy", "account": account, "status": "live", "read_at": at(NOW - 119), "windows": [
                window("Gemini Models", "weekly", 57.4, NOW + 320_000, full.clone()),
                window("Gemini Models", "5h", 18.0, NOW + 17_999, json!(null)),
                window("Claude and GPT models", "weekly", 92.0, NOW + 320_000, full),
                {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": null, "disabled": true}]})
        };
        let mut claude = row(five_hour(81.0, NOW + 1_500));
        claude["windows"][0]["used_percent_per_hour"] = json!(20.0);
        claude["status"] = json!("stale");
        claude["reason"] = json!(SIGN_IN_EXPIRED);
        claude["read_at"] = json!(at(NOW - 3_000));
        let codex = json!({"runtime": "codex", "account": "/x", "status": "live", "read_at": at(NOW - 119),
            "windows": [{"pool": "codex", "window": "secondary", "duration_minutes": 10_080,
                "remaining_percent": 0.0, "resets_at": at(NOW + 7_500), "used_percent_per_hour": 3.0}]});
        let report = json!({"accounts": [agy("/accounts/a"), agy("/accounts/b"), claude, codex]});
        let text = text(&report, NOW);
        assert!(text.len() < 600, "{} bytes\n{text}", text.len());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 7, "{text}");
        assert_eq!(
            lines[1],
            "agy-a gemini (119s ago): 5h 18/82% 4h59m ok | 7d 57/43% 3d16h FULL in 2d7h"
        );
        assert_eq!(
            lines[5],
            "claude STALE 50m sign_in_expired: 5h 81/19% 25m ok"
        );
        assert_eq!(lines[6], "codex (119s ago): 7d 100/0% 2h05m SPENT");
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn the_week_of_one_model_is_named_apart_from_the_account_s_week() {
        let window = |name: &str| json!({"window": name, "remaining_percent": 90.0, "used_percent_per_hour": 0.0});
        assert_eq!(window_text(&window("seven_day"), NOW), "7d 10/90% - ok");
        assert_eq!(
            window_text(&window("seven_day_sonnet"), NOW),
            "7d-sonnet 10/90% - ok"
        );
    }
}
