//! The detector `sessions` of `ap watch` (Phase 2c liveness blind-spot guard):
//!   1. `silent_adhoc_run`: any `.jsonl` run log under `AP_ADHOC_RUNS_DIR` (default
//!      `/var/lib/agent-platform/runs/adhoc`) untouched for >180s (and <30m old) without a
//!      `"event":"result"` tail line.
//!   2. `idle_lead_with_pending_work`: any `agent_session` in `idle` / `waiting` state while
//!      open `severity=act` findings remain.
//!   3. `host_state_stale`: any `host` row (`local`, `pc`) whose `observed_at` is older than 15m.
use super::{Read, Reading, Severity, Signal, epoch};
use crate::host::System;
use crate::store;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub const DEFAULT_ADHOC_DIR: &str = "/var/lib/agent-platform/runs/adhoc";
pub const ADHOC_DIR_ENV: &str = "AP_ADHOC_RUNS_DIR";
pub const SILENT_AFTER_SECONDS: u64 = 180;
pub const SILENT_WINDOW_SECONDS: u64 = 1800;
pub const HOST_STALE_SECONDS: u64 = 900;
pub const FAMILIES: [&str; 3] = [
    "silent_adhoc_run",
    "idle_lead_with_pending_work",
    "host_state_stale",
];

fn adhoc_dir(s: &impl System) -> String {
    s.environment()
        .into_iter()
        .find(|(k, _)| k == ADHOC_DIR_ENV)
        .map(|(_, v)| v)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_ADHOC_DIR.to_owned())
}

use std::io::{Read as IoRead, Seek, SeekFrom};

fn has_result_tail(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return true; // unreadable is handled separately; avoid false stall alerts.
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(4096);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return true;
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return true;
    }
    let text = String::from_utf8_lossy(&buf);
    text.lines().rev().take(5).any(|line| {
        line.contains("\"event\"")
            && line.contains("\"result\"")
            && serde_json::from_str::<Value>(line)
                .ok()
                .is_some_and(|v| v["event"] == "result")
    })
}

pub(crate) fn scan_silent_adhoc(dir: &Path, now: u64) -> Vec<(String, u64)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut silent = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) != Some("jsonl") || !p.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        let mtime_s = mtime.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let age_s = now.saturating_sub(mtime_s);
        if age_s > SILENT_AFTER_SECONDS && age_s < SILENT_WINDOW_SECONDS && !has_result_tail(&p) {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_owned();
            silent.push((name, age_s));
        }
    }
    silent.sort();
    silent
}

pub(crate) fn host_stale_severity(local_stale: bool) -> Severity {
    if local_stale {
        Severity::Act
    } else {
        Severity::Info
    }
}

pub(crate) fn detect(s: &mut impl System, now: u64) -> Reading {
    let mut r = Read::default();

    // 1. Silent adhoc headless logs (>180s without result event).
    let dir = adhoc_dir(s);
    let silent = scan_silent_adhoc(Path::new(&dir), now);
    if !silent.is_empty() {
        let preview = silent
            .iter()
            .take(5)
            .map(|(n, age)| format!("{n}({age}s)"))
            .collect::<Vec<_>>()
            .join(", ");
        r.signals.push(Signal::new(
            "silent_adhoc_run".into(),
            Severity::Act,
            &format!(
                "{} adhoc run log(s) silent >{SILENT_AFTER_SECONDS}s",
                silent.len()
            ),
            format!("dir={dir}; logs={preview}"),
        ));
    }

    // 2. Idle Lead agent_session rows while non-sessions open severity=act findings remain.
    // Query agent_session FIRST so we skip scanning `finding` completely when no Lead is idle
    // (and exclude watch:sessions findings so the alert auto-resolves once real act work clears).
    if let Ok(sessions) = store::search_bulk(s, None, "agent_session", vec![]) {
        let mut idle: Vec<String> = sessions
            .into_iter()
            .filter(|(_, f)| {
                matches!(
                    f.get("state").and_then(Value::as_str),
                    Some("idle" | "waiting")
                ) && f.get("unit").is_none_or(Value::is_null)
            })
            .map(|(k, _)| k)
            .collect();
        idle.sort();
        if !idle.is_empty()
            && let Ok(findings) = store::search_bulk(
                s,
                None,
                "finding",
                vec![
                    json!({"eq": ["state", "open"]}),
                    json!({"eq": ["severity", "act"]}),
                ],
            )
        {
            let real_act_count = findings
                .into_iter()
                .filter(|(_, f)| {
                    f.get("detector").and_then(Value::as_str) != Some("watch:sessions")
                })
                .count();
            if real_act_count > 0 {
                r.signals.push(Signal::new(
                    "idle_lead_with_pending_work".into(),
                    Severity::Act,
                    &format!(
                        "{} idle/waiting lead session(s) while {real_act_count} open act finding(s) remain",
                        idle.len()
                    ),
                    format!("sessions={}", idle.join(", ")),
                ));
            }
        }
    }

    // 3. Host observed_at freshness (local/pc >15m stale).
    // PG17 `finding_severity` allows only `info | act | urgent` (never `warn`).
    if let Ok(hosts) = store::search_bulk(s, None, "host", vec![]) {
        let mut stale = Vec::new();
        let mut local_stale = false;
        for (key, fields) in hosts {
            if !matches!(key.as_str(), "local" | "pc") {
                continue;
            }
            let obs_ts = fields
                .get("observed_at")
                .and_then(Value::as_str)
                .and_then(epoch);
            let age_s = obs_ts.map_or(u64::MAX, |t| now.saturating_sub(t));
            if age_s > HOST_STALE_SECONDS {
                if key == "local" {
                    local_stale = true;
                }
                stale.push(format!("{key}({}s)", age_s.min(99_999_999)));
            }
        }
        stale.sort();
        if !stale.is_empty() {
            let sev = host_stale_severity(local_stale);
            r.signals.push(Signal::new(
                "host_state_stale".into(),
                sev,
                &format!(
                    "{} host(s) observed_at older than {HOST_STALE_SECONDS}s",
                    stale.len()
                ),
                format!("hosts={}", stale.join(", ")),
            ));
        }
    }

    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    #[test]
    fn silent_adhoc_scan_flags_only_stale_logs_without_result() {
        let base = std::env::temp_dir().join(format!("ap-watch-sess-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // Silent log without result (400s old -> flagged).
        let p_silent = base.join("stalled.jsonl");
        let mut f = fs::File::create(&p_silent).unwrap();
        writeln!(f, "{{\"event\":\"step_update\"}}").unwrap();
        drop(f);
        let old = SystemTime::now() - Duration::from_secs(400);
        let _ = fs::File::options()
            .write(true)
            .open(&p_silent)
            .unwrap()
            .set_modified(old);

        // Finished log with result (400s old -> NOT flagged).
        let p_done = base.join("done.jsonl");
        let mut f2 = fs::File::create(&p_done).unwrap();
        writeln!(f2, "{{\"event\":\"result\",\"status\":\"SUCCESS\"}}").unwrap();
        drop(f2);
        let _ = fs::File::options()
            .write(true)
            .open(&p_done)
            .unwrap()
            .set_modified(old);

        let hits = scan_silent_adhoc(&base, now);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].0, "stalled.jsonl");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn host_stale_severity_uses_only_valid_finding_enum_values() {
        let allowed = ["info", "act", "urgent"];
        assert_eq!(host_stale_severity(true), Severity::Act);
        assert_eq!(host_stale_severity(false), Severity::Info);
        assert_eq!(host_stale_severity(false).as_str(), "info");
        assert!(allowed.contains(&host_stale_severity(true).as_str()));
        assert!(allowed.contains(&host_stale_severity(false).as_str()));
    }
}
