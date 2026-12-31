//! The detectors `delivery`, `services`, `host` and `records` of `ap watch` (`specs/ap/watch.md` R10 to
//! R13), and the reads every detector shares. Each reads through `System` only and changes nothing.
use super::{Read, Reading, Severity, Signal, epoch, utc};
use crate::host::{System, digest};
use serde_json::{Value, json};

/// Delivery's record (`deploy/deliver.json`'s `state`).
pub const DELIVERY: &str = "/var/lib/agent-platform/deliver/last.json";
/// The backup's record (`scripts/backup-store.sh`'s `state`).
pub const BACKUP: &str = "/var/lib/agent-platform/backup/last.json";
/// The record of the second store's backup, by the same script; a host without it has no second store.
pub const SECOND_BACKUP: &str = "/var/lib/agent-platform/backup-academy/last.json";
/// The signature of a second store whose copy off the host is old.
pub(crate) const SECOND_COPY_STALE: &str = "backup copy stale academy";
/// The age of the newest copy off the host after which two hourly copies in a row are missing (R13).
const COPY_LIMIT: u64 = 125 * 60;
/// The directory whose file system `disk floor` reads.
pub const DISK: &str = "/var/lib/agent-platform";
/// The checks log (`specs/ap/check.md` R15) `check fallback` reads (R58), at this default path only.
pub const CHECKS_LOG: &str = "/var/lib/agent-platform/checks.jsonl";
/// The units `services` leaves to `delivery` and `records`.
const COVERED: [&str; 4] = [
    "ap-deliver.service",
    "ont-backup.service",
    "ap-pg-dump.service",
    "ap-pg-dump-hot.service",
];
/// The dump units `services` delegates to `records`, falling back to `failed <unit>` whenever
/// `records` cannot read its sources or yields no signal for that unit in this pass.
const DUMP_COVERED: [&str; 2] = ["ap-pg-dump.service", "ap-pg-dump-hot.service"];
/// The timers `services` reads, each with its interval in seconds (R11). `ap-deliver`, `ont-backup`
/// and `ap-watch` are always read; every other timer is read only once installed (`LoadState` not
/// `not-found`). `ci/test_systemd_timers.py` holds that no timer of `deploy/` is missing.
pub const TIMERS: [(&str, u64); 30] = [
    ("ap-deliver", 600),
    ("ont-backup", 3_600),
    ("ap-watch", 300),
    ("ap-watch-settings", 3_600),
    ("ap-quota-feed", 3_600),
    ("ap-storage-check", 86_400),
    ("ap-disk-series", 86_400),
    ("ap-disk-auto-prune", 7_200),
    ("ap-restore-drill", 2_678_400),
    ("ap-restore-drill-academy", 2_678_400),
    ("ap-pg-dump", 86_400),
    ("ap-credit-feed", 3_600),
    ("ap-cloud-cost", 3_600),
    ("ap-merge", 60),
    ("ap-measure-sessions", 14_400),
    ("ap-load-series", 60),
    ("ap-pc-memory", 120),
    ("ap-bypass-audit", 3_600),
    ("ap-pg-dump-hot", 900),
    ("ap-live-copy", 86_400),
    ("ap-private-copy", 86_400),
    ("ap-record-triage", 3_600),
    ("ap-pupil-terms", 86_400),
    ("ap-pupil-texts", 3_600),
    ("ap-observatory-record", 300),
    ("ap-login-alarm", 300),
    ("ap-morning", 86_400),
    ("ap-place", 86_400),
    ("ap-shelf", 86_400),
    ("ap-wall-count", 86_400),
];
/// Delivery's refusals that signal only after 30 minutes of the same end and code.
const PASSING: [&str; 4] = [
    "build_busy",
    "busy",
    "attempt_running",
    "deliver_ci_pending",
];
/// Delivery's refusals that yield no signal while an `end failed` is kept.
const AFTER_FAILED: [&str; 3] = ["pair_differs", "suppressed", "held_by_rollback"];
const MS: u64 = 10_000;

/// The standard output of one call that ran and succeeded, as text; else the cause.
pub(crate) fn output(s: &mut impl System, program: &str, words: &[&str]) -> Result<String, String> {
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let shown = format!("{program} {}", words.join(" "));
    match s.call(program, &words, &Value::Null, MS) {
        Ok(r) if r.success => {
            String::from_utf8(r.stdout).map_err(|_| format!("{shown}: not UTF-8"))
        }
        Ok(_) => Err(format!("{shown} failed")),
        Err(_) => Err(format!("{shown} could not run")),
    }
}
/// The type `stat -c %F` prints for `path` (a link is not followed); None when `stat` does not find
/// the path; the cause when the call cannot run or fails otherwise.
pub(crate) fn kind(s: &mut impl System, path: &str) -> Result<Option<String>, String> {
    let words = ["-c".to_owned(), "%F".to_owned(), path.to_owned()];
    match s.call("stat", &words, &Value::Null, MS) {
        Ok(r) if r.success => match String::from_utf8(r.stdout) {
            Ok(t) if !t.trim().is_empty() => Ok(Some(t.trim().to_owned())),
            _ => Err(format!("stat {path}: no type")),
        },
        Ok(r) => {
            let said = String::from_utf8_lossy(&r.bytes);
            let absent = ["No such file or directory", "Not a directory"];
            match absent.iter().any(|a| said.contains(a)) {
                true => Ok(None),
                false => Err(format!("stat {path} failed")),
            }
        }
        Err(_) => Err(format!("stat {path} could not run")),
    }
}
/// Whether a type `stat` printed is a regular file (`regular empty file` included).
pub(crate) fn regular(t: &str) -> bool {
    t == "regular file" || t == "regular empty file"
}
/// The SHA-256 of a regular file's bytes; the cause when it cannot be read.
pub(crate) fn file_digest(s: &impl System, path: &str) -> Result<String, String> {
    s.read(path)
        .map(|b| digest(&b))
        .map_err(|_| format!("{path} cannot be read"))
}
/// A file's bytes as text: None when it does not exist; the cause when it cannot be read.
fn text(s: &impl System, path: &str) -> Result<Option<String>, String> {
    match s.read(path) {
        Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(format!("{path} cannot be read")),
    }
}
/// A JSON record's object; the cause when it is absent, unreadable or not one object.
fn record(s: &impl System, path: &str) -> Result<Value, String> {
    let t = text(s, path)?.ok_or_else(|| format!("{path} is absent"))?;
    serde_json::from_str::<Value>(&t)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| format!("{path} is not one JSON object"))
}
/// The interval of `service` from [`TIMERS`], in seconds.
fn timer_interval(service: &str) -> u64 {
    let name = service.strip_suffix(".service").unwrap_or(service);
    TIMERS.iter().find(|(n, _)| *n == name).map_or_else(
        || unreachable!("service {service} missing from TIMERS"),
        |(_, secs)| *secs,
    )
}
fn word(v: &Value) -> String {
    v.as_str().map_or_else(|| "-".to_owned(), str::to_owned)
}

/// `delivery` (R10): `last.json`'s age, its `end`, its `checkouts`, and `ap-deliver.service` passes.
pub(crate) fn delivery(
    s: &mut impl System,
    now: u64,
    prior: Option<&Value>,
    pass_failed: &mut Vec<Value>,
) -> Reading {
    let mtime = output(s, "stat", &["-c", "%Y", DELIVERY])?;
    let mtime: u64 = mtime
        .trim()
        .parse()
        .map_err(|_| "stat -c %Y: not a time".to_owned())?;
    let last = record(s, DELIVERY)?;
    let mut r = Read::default();
    let at = word(&last["at"]);
    if now.saturating_sub(mtime) > 30 * 60 {
        let what = format!(
            "delivery's last.json is {} minutes old (the limit is 30)",
            (now - mtime) / 60
        );
        let evidence = format!(
            "{DELIVERY} modified at {}; the pass at {}",
            utc(mtime),
            utc(now)
        );
        r.signals
            .push(Signal::new("stale".into(), Severity::Act, &what, evidence));
    }
    let (end, code) = (word(&last["end"]), word(&last["code"]));
    let evidence = format!(
        "last.json at {at}: end {end}, code {code}, outcome {}, tip {}, from {}, to {}",
        word(&last["outcome"]),
        word(&last["tip"]),
        word(&last["from"]),
        word(&last["to"])
    );
    let ended = end == "installed" || end == "current" || end == "ddl_activated";
    // An `end failed` is kept until an end `installed` or `current`. Whether one is kept is unknown
    // (None) after a baseline that read another end, until one of those three ends is read: the
    // member `failed` is then left out of `state.json`.
    let known: Option<Option<String>> = match end.as_str() {
        "failed" => Some(Some(code.clone())),
        _ if ended => Some(None),
        _ => prior
            .and_then(|p| p.get("failed"))
            .map(|v| v.as_str().map(str::to_owned)),
    };
    let kept = known.clone().flatten();
    if known.is_none() {
        r.unknown.push("end".into());
    }
    if let Some(k) = &kept {
        let what = "delivery ended failed: a rollback that did not restore; a person acts";
        r.signals.push(Signal::new(
            format!("end failed {k}"),
            Severity::Urgent,
            what,
            evidence.clone(),
        ));
    }
    let mut refusal = Value::Null;
    if !ended && end != "failed" {
        let passing = PASSING.contains(&code.as_str());
        if passing {
            let same = prior
                .map(|p| &p["refusal"])
                .filter(|f| f["end"] == end.as_str() && f["code"] == code.as_str());
            let since = same.and_then(|f| f["since"].as_u64()).unwrap_or(now);
            refusal = json!({"end": end, "code": code, "since": since});
            if same.is_some() && now.saturating_sub(since) > 30 * 60 {
                let what = format!("delivery has ended {end} with {code} since {}", utc(since));
                r.signals.push(Signal::new(
                    format!("end {end} {code}"),
                    Severity::Act,
                    &what,
                    evidence.clone(),
                ));
            } else {
                r.unknown.push("end".into());
            }
        } else if known == Some(None) || !AFTER_FAILED.contains(&code.as_str()) {
            let what = format!("the last delivery ended {end} with {code}");
            // A release that is another than GitHub or its manifest says (`specs/ap/deliver.md` R88).
            let urgent = code == "release_differs";
            r.signals.push(Signal::new(
                format!("end {end} {code}"),
                if urgent {
                    Severity::Urgent
                } else {
                    Severity::Act
                },
                &what,
                evidence,
            ));
        }
    }
    match last["checkouts"].as_array() {
        None => r.unknown.push("checkout".into()),
        Some(rows) => {
            for c in rows {
                let (path, result) = (word(&c["path"]), word(&c["result"]));
                if result != "forwarded" && result != "current" {
                    let what =
                        format!("delivery did not bring the checkout {path} to main ({result})");
                    let evidence = format!(
                        "last.json at {at}: checkout {path} from {} to {} result {result}",
                        word(&c["from"]),
                        word(&c["to"])
                    );
                    r.signals.push(Signal::new(
                        format!("checkout {path} {result}"),
                        Severity::Act,
                        &what,
                        evidence,
                    ));
                }
            }
        }
    }
    let prior_pc_blocked = prior
        .and_then(|p| p.get("pc_blocked"))
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(Value::Null);
    let mut pc_blocked = Value::Null;
    match last["pc"].as_object() {
        None => {
            r.unknown.push("pc".into());
            pc_blocked = prior_pc_blocked;
        }
        Some(pc) => {
            let host = word(&pc.get("host").cloned().unwrap_or(Value::Null));
            let result = word(&pc.get("result").cloned().unwrap_or(Value::Null));
            let pc_code = word(&pc.get("code").cloned().unwrap_or(Value::Null));
            match result.as_str() {
                "same" | "installed" => {}
                "unreachable" => {
                    // Intermittent spoke offline: preserve prior blocked state and findings without
                    // falsely closing them; `pc down` (R30) is retired.
                    r.unknown.push("pc".into());
                    pc_blocked = prior_pc_blocked;
                }
                _ => {
                    let same = prior_pc_blocked.as_object().filter(|p| {
                        p.get("host").and_then(Value::as_str) == Some(host.as_str())
                            && p.get("result").and_then(Value::as_str) == Some(result.as_str())
                            && p.get("code").and_then(Value::as_str) == Some(pc_code.as_str())
                    });
                    let since = same
                        .and_then(|p| p.get("since"))
                        .and_then(Value::as_u64)
                        .unwrap_or(now);
                    pc_blocked = json!({
                        "host": host,
                        "result": result,
                        "code": pc_code,
                        "since": since,
                    });
                    let severity = if now.saturating_sub(since) > 60 * 60 {
                        Severity::Urgent
                    } else {
                        Severity::Act
                    };
                    let what =
                        format!("delivery PC engine sync for {host} ended {result} ({pc_code})");
                    let evidence = format!(
                        "last.json at {at}: pc {host} target {} from {} to {} result {result} code {pc_code}",
                        word(&pc.get("target").cloned().unwrap_or(Value::Null)),
                        word(&pc.get("from").cloned().unwrap_or(Value::Null)),
                        word(&pc.get("to").cloned().unwrap_or(Value::Null)),
                    );
                    r.signals.push(Signal::new(
                        format!("pc {host} {result} {pc_code}"),
                        severity,
                        &what,
                        evidence,
                    ));
                }
            }
        }
    }
    let mut state = json!({"refusal": refusal});
    if let Some(kept) = known {
        state["failed"] = json!(kept);
    }
    if !pc_blocked.is_null() {
        state["pc_blocked"] = pc_blocked;
    }
    let mut end_codes: Vec<&str> = Vec::new();
    if !ended && code != "-" {
        end_codes.push(code.as_str());
    }
    if let Some(ref k) = kept
        && k != "-"
        && !end_codes.contains(&k.as_str())
    {
        end_codes.push(k.as_str());
    }
    let ingested = ingest_pass(
        s,
        now,
        prior,
        "ap-deliver.service",
        "deliver",
        "",
        timer_interval("ap-deliver.service"),
        &end_codes,
        &mut r,
        &mut state,
        pass_failed,
    );
    if !ingested.observed {
        mark_pass_unknown(&mut r);
    }
    r.state = Some(state);
    Ok(r)
}

/// The properties `systemctl show` prints for each unit, one block per unit, keyed by `Id`.
fn show(s: &mut impl System, units: &[&str], props: &[&str]) -> Result<Vec<Value>, String> {
    let mut words = vec!["show"];
    for p in props {
        words.extend(["-p", p]);
    }
    words.push("--");
    words.extend(units);
    let out = output(s, "systemctl", &words)?;
    let blocks: Vec<Value> = out
        .split("\n\n")
        .filter(|b| !b.trim().is_empty())
        .map(|b| {
            b.lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.to_owned(), json!(v)))
                .collect()
        })
        .collect();
    let all = units.iter().all(|u| blocks.iter().any(|b| b["Id"] == *u));
    all.then_some(blocks)
        .ok_or_else(|| "systemctl show: a unit's block is missing".into())
}
/// A timestamp of `systemctl show` (`Thu 2026-11-19 02:03:01 UTC`); None when empty or `n/a`.
fn timestamp(t: &str) -> Result<Option<u64>, String> {
    let words: Vec<&str> = t.split_whitespace().collect();
    match words[..] {
        [] | ["n/a"] => Ok(None),
        [_, date, time, "UTC"] => epoch(&format!("{date}T{time}Z"))
            .map(Some)
            .ok_or_else(|| format!("{t}: not a time")),
        _ => Err(format!("{t}: not a UTC time")),
    }
}
/// `services` (R11): the failed units and the timers that did not fire.
/// Returns the reading alongside fallback `failed <unit>` signals for `DUMP_COVERED` units so
/// `pass` can emit them when `records` fails or yields no signal for that unit in this pass.
pub(crate) fn services(s: &mut impl System, now: u64) -> (Reading, Vec<(String, Signal)>) {
    let mut dump_fallback = Vec::new();
    let reading = services_read(s, now, &mut dump_fallback);
    (reading, dump_fallback)
}
fn services_read(
    s: &mut impl System,
    now: u64,
    dump_fallback: &mut Vec<(String, Signal)>,
) -> Reading {
    let mut r = Read::default();
    let failed = output(
        s,
        "systemctl",
        &["--failed", "--plain", "--no-legend", "--no-pager"],
    )?;
    for unit in failed.lines().filter_map(|l| l.split_whitespace().next()) {
        let is_dump = DUMP_COVERED.contains(&unit);
        if COVERED.contains(&unit) && !is_dump {
            continue;
        }
        let props = [
            "Id",
            "Result",
            "ExecMainStatus",
            "StateChangeTimestamp",
            "InactiveEnterTimestamp",
        ];
        let b = show(s, &[unit], &props)?.remove(0);
        let evidence = props[1..]
            .iter()
            .map(|p| format!("{p}={}", word(&b[*p])))
            .collect::<Vec<_>>()
            .join("; ");
        let what = format!("the unit {unit} is failed");
        let sig = Signal::new(format!("failed {unit}"), Severity::Act, &what, evidence);
        if is_dump {
            dump_fallback.push((unit.to_owned(), sig));
        } else {
            r.signals.push(sig);
        }
    }
    let uptime = text(s, "/proc/uptime")?.ok_or("/proc/uptime is absent")?;
    let uptime: f64 = uptime
        .split_whitespace()
        .next()
        .and_then(|u| u.parse().ok())
        .ok_or("/proc/uptime: no number")?;
    let mut units = vec![];
    let names: Vec<(String, String)> = TIMERS
        .iter()
        .map(|(n, _)| (format!("{n}.timer"), format!("{n}.service")))
        .collect();
    for (t, u) in &names {
        units.extend([t.as_str(), u.as_str()]);
    }
    let blocks = show(
        s,
        &units,
        &[
            "Id",
            "LoadState",
            "ActiveState",
            "LastTriggerUSec",
            "ActiveEnterTimestamp",
            "InactiveEnterTimestamp",
        ],
    )?;
    let of = |u: &str| {
        blocks
            .iter()
            .find(|b| b["Id"] == u)
            .cloned()
            .unwrap_or_default()
    };
    let env = s.environment();
    let store_dir = env
        .iter()
        .find(|(k, _)| k == "ONT_STORE_DIR")
        .map(|(_, v)| v.as_str())
        .unwrap_or(crate::deliver::DEFAULT_STORE_DIR);
    let backend = crate::deliver::detect_store_backend(s, store_dir);
    for ((name, interval), (t, u)) in TIMERS.iter().zip(&names) {
        let (timer, service) = (of(t), of(u));
        if matches!(
            (*name, backend),
            ("ap-pg-dump", crate::deliver::StoreBackend::Sqlite)
        ) {
            continue;
        }
        if !matches!(*name, "ap-deliver" | "ont-backup" | "ap-watch")
            && timer["LoadState"] == "not-found"
        {
            continue;
        }
        let trigger = timestamp(timer["LastTriggerUSec"].as_str().unwrap_or_default())?;
        let ended = timestamp(
            service["InactiveEnterTimestamp"]
                .as_str()
                .unwrap_or_default(),
        )?;
        let last = trigger.max(ended);
        let active = ["active", "activating", "deactivating", "reloading"]
            .contains(&service["ActiveState"].as_str().unwrap_or_default());
        // A timer that never fired is measured from when it became active (its install or the
        // boot), not from the boot alone: a timer installed today is not three intervals late.
        let since = timestamp(timer["ActiveEnterTimestamp"].as_str().unwrap_or_default())?
            .map_or(uptime as u64, |at| now.saturating_sub(at));
        let late = match last {
            None => since > 3 * interval,
            Some(at) => now.saturating_sub(at) > 3 * interval && !active,
        };
        if late {
            let what =
                format!("the timer {t} did not fire within three intervals of {interval} seconds");
            let evidence = format!(
                "{t} LoadState={} LastTriggerUSec={} ActiveEnterTimestamp={}; {u} ActiveState={} InactiveEnterTimestamp={}; uptime {} seconds",
                word(&timer["LoadState"]),
                word(&timer["LastTriggerUSec"]),
                word(&timer["ActiveEnterTimestamp"]),
                word(&service["ActiveState"]),
                word(&service["InactiveEnterTimestamp"]),
                uptime as u64
            );
            r.signals.push(Signal::new(
                format!("timer {name}"),
                Severity::Act,
                &what,
                evidence,
            ));
        }
    }
    r.state = None;
    Ok(r)
}

/// `host` (R12): the disk floor and checks without a worker (R58).
pub(crate) fn host(
    s: &mut impl System,
    now: u64,
    policy: &Result<Option<Value>, String>,
) -> Reading {
    let mut r = Read::default();
    let df = output(s, "df", &["-BM", "--output=avail", DISK])?;
    let free: u64 = df
        .lines()
        .last()
        .map(|l| l.trim().trim_end_matches('M'))
        .and_then(|n| n.parse().ok())
        .ok_or("df: no number")?;
    if free < 10_240 {
        let what = format!("the file system of {DISK} has {free} MiB free (the floor is 10240)");
        r.signals.push(Signal::new(
            "disk floor".into(),
            Severity::Act,
            &what,
            format!("df {DISK}: {free} MiB available"),
        ));
    }
    check_fallback(s, now, policy, &mut r)?;
    Ok(r)
}

/// `check fallback` (R58): more than two checks of the last 24 hours were taken by no worker, by the
/// rows of the checks log: `not_run`, or `local` in a row of an `ap` that still ran them here. A hold
/// (`pc_held`) is the owner's word and does not count.
fn check_fallback(
    s: &mut impl System,
    now: u64,
    policy: &Result<Option<Value>, String>,
    r: &mut Read,
) -> Result<(), String> {
    let Ok(Some(p)) = policy else {
        r.unknown.push("check fallback".into());
        return Ok(());
    };
    if !p["hosts"]["pc"].is_object() {
        return Ok(());
    }
    let log = text(s, CHECKS_LOG)?.unwrap_or_default();
    let since = now.saturating_sub(86_400);
    let mut reasons: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut newest = 0;
    // Rows stand in the order of their ends, so the newest are read and no older day is parsed.
    for line in log.lines().rev() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(end) = row["end"].as_str().and_then(epoch) else {
            continue;
        };
        if end < since {
            break;
        }
        // The first word of a reason: a floor's row names its pool and amount after it.
        let word = row["reason"].as_str().and_then(|w| w.split(' ').next());
        let Some(word) = word.filter(|_| row["host"] == "not_run" || row["host"] == "local") else {
            continue;
        };
        let untaken = ["pc_", "cloud_", "budget_floor", "floor_invalid"]
            .iter()
            .any(|p| word.starts_with(p));
        if untaken && word != "pc_held" {
            *reasons.entry(clean_token(word, 40, "-")).or_default() += 1;
            newest = newest.max(end);
        }
    }
    let count: u64 = reasons.values().sum();
    if count > 2 {
        let by: Vec<String> = reasons.iter().map(|(w, n)| format!("{w} {n}")).collect();
        r.signals.push(Signal::new(
            "check fallback".into(),
            Severity::Act,
            "no worker took these checks, so they did not run; repair what the reasons name \
             (`specs/ap/check.md` R4, R47)",
            format!(
                "{count} in 24 hours: {}; the newest at {}",
                by.join(", "),
                utc(newest)
            ),
        ));
    }
    Ok(())
}

/// `records` (R13): the store's newest backup, the copy off the host, and backup/dump service passes.
pub(crate) fn records(
    s: &mut impl System,
    now: u64,
    prior: Option<&Value>,
    pass_failed: &mut Vec<Value>,
    dump_signaled: &mut Vec<&'static str>,
) -> Reading {
    let mut r = Read::default();
    let last = record(s, BACKUP)?;
    let at = last["at"]
        .as_str()
        .and_then(epoch)
        .ok_or("backup last.json: no at")?;
    let kept = |k: &str| prior.and_then(|p| p[k].as_str()).and_then(epoch);
    let backup_at = match (last["backup"].is_string(), kept("backup_at")) {
        (true, _) => at,
        (false, Some(t)) => t,
        (false, None) => now,
    };
    let copied_at = |last: &Value, kept: Option<u64>| {
        let copied = matches!(
            last["remote"].as_str(),
            Some("copied" | "unchanged" | "none")
        );
        let at = last["at"].as_str().and_then(epoch).filter(|_| copied);
        at.or(kept).unwrap_or(now)
    };
    let mut copies = vec![(
        "backup copy stale",
        BACKUP,
        "copied_at",
        copied_at(&last, kept("copied_at")),
        last.clone(),
    )];
    // Once the second record was read, a record that is gone ages like a copy that failed.
    let second = record(s, SECOND_BACKUP).ok();
    let second_kept = kept("second_copied_at");
    if second.is_some() || second_kept.is_some() {
        let second = second.unwrap_or(Value::Null);
        copies.push((
            SECOND_COPY_STALE,
            SECOND_BACKUP,
            "second_copied_at",
            copied_at(&second, second_kept),
            second,
        ));
    }
    if now.saturating_sub(backup_at) > 2 * 3_600 {
        let since = utc(backup_at + 1);
        let body = json!({"outcome": "applied", "since": since, "limit": 1});
        let reply = crate::host::ont_within(s, &json!({}), &["log"], &body, 30_000)
            .map_err(|_| "ont log could not run".to_owned())?;
        let v: Value =
            serde_json::from_slice(&reply.bytes).map_err(|_| "ont log: no answer".to_owned())?;
        let rows = v["result"]["rows"]
            .as_array()
            .filter(|_| reply.success && v["status"] == "ok")
            .ok_or("ont log failed")?;
        if !rows.is_empty() || v["result"]["withheld"].as_u64().unwrap_or(0) > 0 {
            let what = format!(
                "the store's newest backup is from {}, over two hours ago, and actions were applied since",
                utc(backup_at)
            );
            let evidence = format!(
                "{BACKUP}: at {}, backup {}, code {}; an applied action since {since}",
                word(&last["at"]),
                word(&last["backup"]),
                word(&last["code"])
            );
            r.signals.push(Signal::new(
                "backup stale".into(),
                Severity::Act,
                &what,
                evidence,
            ));
        }
    }
    let mut state = json!({"backup_at": utc(backup_at)});
    for (signature, path, member, copied_at, last) in copies {
        state[member] = json!(utc(copied_at));
        if now.saturating_sub(copied_at) <= COPY_LIMIT {
            continue;
        }
        let what = format!(
            "the last copy off the host is from {}: two hourly copies in a row are missing",
            utc(copied_at)
        );
        let evidence = format!(
            "copied_at {}; {path}: at {}, remote {}, code {}",
            utc(copied_at),
            word(&last["at"]),
            word(&last["remote"]),
            word(&last["code"])
        );
        r.signals.push(Signal::new(
            signature.into(),
            Severity::Act,
            &what,
            evidence,
        ));
    }
    let mut observed = false;
    for (service, short, prefix) in [
        ("ont-backup.service", "backup", ""),
        ("ap-pg-dump-hot.service", "pg-dump-hot", "pg_dump_hot_"),
        ("ap-pg-dump.service", "pg-dump", "pg_dump_"),
    ] {
        let ingested = ingest_pass(
            s,
            now,
            prior,
            service,
            short,
            prefix,
            timer_interval(service),
            &[],
            &mut r,
            &mut state,
            pass_failed,
        );
        observed |= ingested.observed;
        if ingested.signaled && DUMP_COVERED.contains(&service) {
            dump_signaled.push(service);
        }
    }
    if !observed {
        mark_pass_unknown(&mut r);
    }
    r.state = Some(state);
    Ok(r)
}

/// Systemd journal MESSAGE_ID constants for unit lifecycle events.
const MSG_STARTING: &str = "7d4958e842da4a758f6c1cdc7b36dcc5";
const MSG_STARTED: &str = "39f53479d3a045ac8e11786248231fbf";
const MSG_STOPPED: &str = "7ad2d189f7e94e70a38c781354912448";
const MSG_UNIT_FAILED_RESULT: &str = "d9b373ed55a64feb8242e02dbe79a49c";
const MSG_FAILED_TO_START: &str = "be02cf6855d2428ba40df7e9d022f03d";
const PASS_PREFIX: &str = "AP_PASS ";
const PASS_BOOTSTRAP_SECS: u64 = 6 * 3_600;
const PASS_SEEN_MAX: usize = 32;
const PASS_JOURNAL_LIMIT: &str = "+250";
const PASS_OUTPUT_FIELDS: &str = "MESSAGE,MESSAGE_ID,UNIT,INVOCATION_ID,UNIT_RESULT,RESULT,_SYSTEMD_INVOCATION_ID,_SYSTEMD_UNIT,__CURSOR,__REALTIME_TIMESTAMP";

struct JournalInvocation {
    id: String,
    first_ts: Option<u64>,
    start_ts: Option<u64>,
    pass_members: Option<Vec<Value>>,
    pass_ts: Option<u64>,
    fail_result: Option<String>,
    fail_ts: Option<u64>,
    finish_ts: Option<u64>,
    last_cursor: Option<String>,
}

fn pass_member_always_covered(service: &str, member: &str) -> bool {
    service == "ap-deliver.service"
        && (member == "deliver"
            || member == "spoke:pc"
            || member == "checkouts"
            || member.starts_with("checkout:"))
}

fn pass_member_covered_by_end(
    service: &str,
    member: &str,
    reason: &str,
    end_codes: &[&str],
) -> bool {
    service == "ap-deliver.service"
        && !reason.is_empty()
        && (matches!(member, "roles" | "schema" | "units") || member.starts_with("installer:"))
        && end_codes.contains(&reason)
}

fn is_unreachable_reason(reason: &str) -> bool {
    reason == "unreachable"
        || reason == "cloud_unreachable"
        || reason == "pc_unreachable"
        || reason.ends_with("_unreachable")
}

fn normalize_member_result(raw: Option<&str>) -> &'static str {
    match raw {
        Some("ok") => "ok",
        Some("failed") => "failed",
        Some("skipped") => "skipped",
        Some("expected_offline") => "expected_offline",
        _ => "failed",
    }
}

fn pass_outcome_of(members: &[Value]) -> &'static str {
    let mut failed = 0usize;
    let mut ok = 0usize;
    for m in members {
        match m["member_result"].as_str() {
            Some("failed") => failed += 1,
            Some("ok") => ok += 1,
            _ => {}
        }
    }
    if failed > 0 && ok == 0 {
        "failed"
    } else if failed > 0 && ok > 0 {
        "degraded"
    } else {
        "ok"
    }
}

fn clean_token(s: &str, max: usize, fallback: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !c.is_whitespace() {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = super::cut(cleaned.trim(), max);
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed
    }
}

fn parse_ap_pass_members(service: &str, msg: &str) -> Option<(Option<String>, Vec<Value>)> {
    let body = msg.strip_prefix(PASS_PREFIX)?;
    let obj: Value = serde_json::from_str(body).ok().filter(Value::is_object)?;
    if let Some(svc) = obj.get("service").and_then(Value::as_str)
        && svc != service
    {
        return None;
    }
    let arr = obj.get("members").and_then(Value::as_array)?;
    if arr.is_empty() {
        return None;
    }
    let mut members = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(m) = item.as_object() else {
            continue;
        };
        let Some(member) = m
            .get("member")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let res = normalize_member_result(m.get("member_result").and_then(Value::as_str));
        let reason = m.get("reason_code").and_then(Value::as_str).unwrap_or("");
        let detail = m.get("detail").and_then(Value::as_str).unwrap_or("");
        members.push(json!({
            "member": member,
            "member_result": res,
            "reason_code": reason,
            "detail": detail,
        }));
    }
    if members.is_empty() {
        return None;
    }
    let inv = obj
        .get("invocation")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some((inv, members))
}

fn parse_failed_result_message(msg: &str) -> Option<String> {
    let rest = msg.split_once("Failed with result '")?.1;
    let code = rest.split_once('\'')?.0;
    (!code.is_empty()).then(|| clean_token(code, 64, "failed"))
}

fn parse_journal_invocations(service: &str, text: &str) -> Vec<JournalInvocation> {
    let mut list: Vec<JournalInvocation> = Vec::new();
    let mut index: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !obj.is_object() {
            continue;
        }
        let cursor = obj
            .get("__CURSOR")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let ts = obj
            .get("__REALTIME_TIMESTAMP")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<u64>().ok())
            .map(|us| us / 1_000_000);
        let msg_id = obj.get("MESSAGE_ID").and_then(Value::as_str);
        let msg = obj.get("MESSAGE").and_then(Value::as_str);
        let parsed_pass = msg.and_then(|m| parse_ap_pass_members(service, m));
        let inv_id = obj
            .get("_SYSTEMD_INVOCATION_ID")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                obj.get("INVOCATION_ID")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| parsed_pass.as_ref().and_then(|(inv, _)| inv.as_deref()));
        let Some(inv_id) = inv_id else {
            continue;
        };
        let pos = match index.get(inv_id).copied() {
            Some(i) => i,
            None => {
                let i = list.len();
                index.insert(inv_id.to_owned(), i);
                list.push(JournalInvocation {
                    id: inv_id.to_owned(),
                    first_ts: ts,
                    start_ts: None,
                    pass_members: None,
                    pass_ts: None,
                    fail_result: None,
                    fail_ts: None,
                    finish_ts: None,
                    last_cursor: None,
                });
                i
            }
        };
        let entry = &mut list[pos];
        if let Some(t) = ts {
            entry.first_ts = Some(entry.first_ts.map_or(t, |cur| cur.min(t)));
        }
        if let Some(c) = cursor {
            entry.last_cursor = Some(c);
        }
        if msg_id == Some(MSG_STARTING) && entry.start_ts.is_none() {
            entry.start_ts = ts;
        }
        if let Some((_, members)) = parsed_pass {
            // Two commands of one unit write two lines: a step the later one skipped or does not
            // name keeps its earlier result.
            let mut kept = entry.pass_members.take().unwrap_or_default();
            kept.retain(|k| {
                !members
                    .iter()
                    .any(|m| m["member"] == k["member"] && m["member_result"] != "skipped")
            });
            for m in members {
                if !kept.iter().any(|k| k["member"] == m["member"]) {
                    kept.push(m);
                }
            }
            entry.pass_members = Some(kept);
            entry.pass_ts = ts.or(entry.pass_ts);
        }
        let unit_res = obj
            .get("UNIT_RESULT")
            .and_then(Value::as_str)
            .or_else(|| obj.get("RESULT").and_then(Value::as_str))
            .filter(|s| !s.is_empty() && *s != "success")
            .map(|s| clean_token(s, 64, "failed"));
        let msg_res = msg.and_then(parse_failed_result_message);
        if let Some(res) = unit_res.or(msg_res) {
            if entry.fail_result.is_none() {
                entry.fail_result = Some(res);
                entry.fail_ts = ts;
            }
        } else if msg_id == Some(MSG_UNIT_FAILED_RESULT) || msg_id == Some(MSG_FAILED_TO_START) {
            if entry.fail_result.is_none() {
                entry.fail_result = Some("failed".to_owned());
                entry.fail_ts = ts;
            }
        } else if (msg_id == Some(MSG_STARTED) || msg_id == Some(MSG_STOPPED))
            && entry.finish_ts.is_none()
        {
            entry.finish_ts = ts;
        }
    }
    list
}

fn update_pass_active(
    service: &str,
    inv_id: &str,
    ended_at: &str,
    members: &[Value],
    is_unit_only: bool,
    end_codes: &[&str],
    active: &mut serde_json::Map<String, Value>,
) {
    let mut effective_end_codes: Vec<&str> = end_codes.to_vec();
    if service == "ap-deliver.service" {
        for m in members {
            if m.get("member").and_then(Value::as_str) == Some("deliver")
                && normalize_member_result(m.get("member_result").and_then(Value::as_str))
                    == "failed"
                && let Some(rc) = m
                    .get("reason_code")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                && !effective_end_codes.contains(&rc)
            {
                effective_end_codes.push(rc);
            }
        }
    }
    for m in members {
        let Some(name) = m.get("member").and_then(Value::as_str) else {
            continue;
        };
        let res = normalize_member_result(m.get("member_result").and_then(Value::as_str));
        let raw_reason = m.get("reason_code").and_then(Value::as_str).unwrap_or("");
        let reason = clean_token(raw_reason, 128, "failed");
        let detail = m.get("detail").and_then(Value::as_str).unwrap_or("");
        let prefix = if name == "unit" {
            "pass unit ".to_owned()
        } else {
            format!("pass {name} ")
        };
        if pass_member_always_covered(service, name) {
            if res == "ok" && name == "spoke:pc" {
                active.retain(|k, _| !k.starts_with(&prefix));
            }
            continue;
        }
        let intermittent_spoke =
            service == "ap-deliver.service" && matches!(name, "spoke:pc_stage" | "spoke:cloud");
        match res {
            "ok" => {
                active.retain(|k, _| !k.starts_with(&prefix));
            }
            "skipped" | "expected_offline" => {
                // Legitimate skipped/expected_offline never opens a finding and never closes an open one.
            }
            "failed" => {
                if pass_member_covered_by_end(service, name, &reason, &effective_end_codes) {
                    active.retain(|k, _| !k.starts_with(&prefix));
                    continue;
                }
                if intermittent_spoke && is_unreachable_reason(&reason) {
                    // Intermittent spoke offline: preserve prior open findings without falsely closing them.
                    continue;
                }
                active.retain(|k, _| !k.starts_with(&prefix));
                let sig = if name == "unit" {
                    format!("pass unit {service} {reason}")
                } else {
                    format!("pass {name} {reason}")
                };
                let extra = if detail.is_empty() {
                    String::new()
                } else {
                    format!(", {detail}")
                };
                let evidence = super::cut(
                    &format!(
                        "{service} invocation {inv_id} at {ended_at}: {name} failed ({reason}){extra}"
                    ),
                    super::EVIDENCE,
                );
                active.insert(sig, json!(evidence));
            }
            _ => {}
        }
    }
    if !is_unit_only {
        active.retain(|k, _| !k.starts_with("pass unit "));
    }
    let (mut has_ok, mut has_failed, mut has_busy) = (false, false, false);
    let mut keep_prefixes: Vec<String> = Vec::new();
    for m in members {
        let Some(name) = m.get("member").and_then(Value::as_str) else {
            continue;
        };
        let res = normalize_member_result(m.get("member_result").and_then(Value::as_str));
        let reason = clean_token(
            m.get("reason_code").and_then(Value::as_str).unwrap_or(""),
            128,
            "failed",
        );
        let spoke_unreachable = service == "ap-deliver.service"
            && name.starts_with("spoke:")
            && res == "failed"
            && is_unreachable_reason(&reason);
        has_ok |= res == "ok";
        has_failed |= res == "failed" && !spoke_unreachable;
        has_busy |= res != "ok" && (reason == "busy" || reason.ends_with("_busy"));
        if matches!(res, "skipped" | "expected_offline") || spoke_unreachable {
            keep_prefixes.push(format!("pass {name} "));
            if service == "ap-deliver.service" && name == "etc" && res == "skipped" {
                keep_prefixes.push("pass installer:etc ".into());
                keep_prefixes.push("pass installer:etc-check ".into());
            }
        }
    }
    if !is_unit_only && has_ok && !has_failed && !has_busy {
        // A clean non-busy AP_PASS pass is the source of truth: clear remembered failures of this
        // service except members skipped/expected_offline, spokes unreachable in this pass, and for
        // delivery: absent intermittent spokes (`spoke:pc_stage`, `spoke:cloud`) and absent
        // install-only members (`units`, `roles`, `schema`, and non-`etc` `installer:*`).
        active.retain(|k, _| {
            keep_prefixes.iter().any(|p| k.starts_with(p))
                || (service == "ap-deliver.service"
                    && (k.starts_with("pass spoke:pc_stage ")
                        || k.starts_with("pass spoke:cloud ")
                        || k.starts_with("pass units ")
                        || k.starts_with("pass roles ")
                        || k.starts_with("pass schema ")
                        || (k.starts_with("pass installer:")
                            && !k.starts_with("pass installer:etc ")
                            && !k.starts_with("pass installer:etc-check "))))
        });
    }
}

fn push_seen(seen: &mut Vec<String>, inv_id: &str) {
    if !seen.iter().any(|x| x == inv_id) {
        seen.push(inv_id.to_owned());
        if seen.len() > PASS_SEEN_MAX {
            let excess = seen.len() - PASS_SEEN_MAX;
            seen.drain(..excess);
        }
    }
}

fn mark_pass_unknown(r: &mut Read) {
    if !r.unknown.iter().any(|u| u == "pass") {
        r.unknown.push("pass".into());
    }
}

fn emit_pass_active(service: &str, active: &serde_json::Map<String, Value>, r: &mut Read) -> bool {
    let mut emitted = false;
    for (sig, ev) in active {
        emitted = true;
        let evidence = ev.as_str().unwrap_or_default().to_owned();
        if let Some(existing) = r.signals.iter_mut().find(|s| s.signature == *sig) {
            if !evidence.is_empty() && !existing.evidence.contains(&evidence) {
                existing.evidence = if existing.evidence.is_empty() {
                    super::cut(&evidence, super::EVIDENCE)
                } else {
                    super::cut(
                        &format!("{}; {evidence}", existing.evidence),
                        super::EVIDENCE,
                    )
                };
            }
            continue;
        }
        let what = format!("{service} pass member failure");
        r.signals
            .push(Signal::new(sig.clone(), Severity::Act, &what, evidence));
    }
    emitted
}

fn write_pass_state(
    state: &mut Value,
    state_prefix: &str,
    cursor: Option<String>,
    seen: Vec<String>,
    active: serde_json::Map<String, Value>,
) {
    if let Some(c) = cursor {
        state[format!("{state_prefix}pass_cursor")] = json!(c);
    }
    if !seen.is_empty() {
        state[format!("{state_prefix}pass_seen")] = json!(seen);
    }
    if !active.is_empty() {
        state[format!("{state_prefix}pass_active")] = Value::Object(active);
    }
}

struct PassIngest {
    observed: bool,
    signaled: bool,
}

/// Ingest journald invocations for `service` by cursor into `record_service_pass` and emit
/// `pass <member> <reason_code>` / `pass unit <service> <result>` signals under the owning detector.
#[allow(
    clippy::too_many_arguments,
    reason = "shared ingestion helper for delivery and records detectors"
)]
fn ingest_pass(
    s: &mut impl System,
    now: u64,
    prior: Option<&Value>,
    service: &str,
    short: &str,
    state_prefix: &str,
    interval_secs: u64,
    end_codes: &[&str],
    r: &mut Read,
    state: &mut Value,
    pass_failed: &mut Vec<Value>,
) -> PassIngest {
    let cursor_key = format!("{state_prefix}pass_cursor");
    let seen_key = format!("{state_prefix}pass_seen");
    let active_key = format!("{state_prefix}pass_active");
    let mut cursor = prior
        .and_then(|p| p.get(&cursor_key))
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty())
        .map(str::to_owned);
    let mut seen: Vec<String> = prior
        .and_then(|p| p.get(&seen_key))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut active: serde_json::Map<String, Value> = prior
        .and_then(|p| p.get(&active_key))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let since_arg;
    let out = match cursor.as_deref() {
        Some(c) => output(
            s,
            "journalctl",
            &[
                "-u",
                service,
                "--all",
                "--no-pager",
                "-o",
                "json",
                "-n",
                PASS_JOURNAL_LIMIT,
                "--output-fields",
                PASS_OUTPUT_FIELDS,
                "--after-cursor",
                c,
            ],
        ),
        None => {
            let bootstrap_secs = PASS_BOOTSTRAP_SECS.max(interval_secs.saturating_add(3_600));
            since_arg = format!("@{}", now.saturating_sub(bootstrap_secs));
            output(
                s,
                "journalctl",
                &[
                    "-u",
                    service,
                    "--all",
                    "--no-pager",
                    "-o",
                    "json",
                    "-n",
                    PASS_JOURNAL_LIMIT,
                    "--output-fields",
                    PASS_OUTPUT_FIELDS,
                    "--since",
                    &since_arg,
                ],
            )
        }
    };
    let Ok(journal) = out else {
        mark_pass_unknown(r);
        let signaled = emit_pass_active(service, &active, r);
        let observed = !seen.is_empty() || !active.is_empty();
        write_pass_state(state, state_prefix, cursor, seen, active);
        return PassIngest { observed, signaled };
    };
    let mut invocations = parse_journal_invocations(service, &journal);
    // The delivery unit runs its command twice (`specs/ap/deliver.md` R84): a run that has not
    // ended may still write its second line, so it is read when it has.
    if service == "ap-deliver.service" {
        invocations.pop_if(|i| i.finish_ts.is_none() && i.fail_result.is_none());
    }
    let host_ref = crate::store::subject_of("host", "local").map(|h| h.to_value());
    let actor = crate::store::Actor {
        agent: "ap-watch",
        session: "ap-watch-pass",
        role: "watch",
    };
    let mut record_failed = false;
    for inv in invocations {
        if seen.iter().any(|x| x == &inv.id) {
            if let Some(c) = inv.last_cursor {
                cursor = Some(c);
            }
            continue;
        }
        let (members, ended_secs, is_unit_only) = if let Some(members) = inv.pass_members {
            let end = inv
                .pass_ts
                .or(inv.finish_ts)
                .or(inv.first_ts)
                .unwrap_or(now);
            (members, end, false)
        } else if let Some(ref res) = inv.fail_result {
            let end = inv.fail_ts.or(inv.first_ts).unwrap_or(now);
            let members = vec![json!({
                "member": "unit",
                "member_result": "failed",
                "reason_code": res,
                "detail": "",
            })];
            (members, end, true)
        } else if let Some(end) = inv.finish_ts {
            let members = vec![json!({
                "member": "unit",
                "member_result": "ok",
                "reason_code": "ok",
                "detail": "",
            })];
            (members, end, true)
        } else {
            // Incomplete invocation (still running): do not advance cursor past it.
            break;
        };
        let started_secs = inv
            .start_ts
            .or(inv.first_ts)
            .unwrap_or(ended_secs)
            .min(ended_secs);
        let started_at = utc(started_secs);
        let ended_at = utc(ended_secs);
        let next_due_by = utc(ended_secs.saturating_add(3 * interval_secs));
        let outcome = pass_outcome_of(&members);
        let inv_token = clean_token(&inv.id, 128, "inv");
        let rid = format!("sp-{short}-{inv_token}");
        let mut params = json!({
            "service": service,
            "trigger": "systemd",
            "started_at": started_at,
            "ended_at": ended_at,
            "next_due_by": next_due_by,
            "outcome": outcome,
            "members": members,
        });
        if let Some(ref h) = host_ref {
            params["host"] = h.clone();
        }
        match crate::store::unit_action(s, None, &actor, "record_service_pass", rid.clone(), params)
        {
            Ok(_) => {
                push_seen(&mut seen, &inv.id);
                update_pass_active(
                    service,
                    &inv.id,
                    &ended_at,
                    &members,
                    is_unit_only,
                    end_codes,
                    &mut active,
                );
                if let Some(c) = inv.last_cursor {
                    cursor = Some(c);
                }
            }
            Err(f) => {
                pass_failed.push(json!({"key": rid, "code": crate::store::code(&f)}));
                record_failed = true;
                break;
            }
        }
    }
    if record_failed {
        mark_pass_unknown(r);
    }
    let observed = !seen.is_empty() || !active.is_empty();
    let signaled = emit_pass_active(service, &active, r);
    write_pass_state(state, state_prefix, cursor, seen, active);
    PassIngest { observed, signaled }
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ap/watch.md#R52
    #[test]
    fn pass_member_always_covered_covers_spoke_pc_and_clears_on_recovery() {
        assert!(pass_member_always_covered("ap-deliver.service", "spoke:pc"));
        assert!(pass_member_always_covered("ap-deliver.service", "deliver"));
        assert!(!pass_member_always_covered(
            "ap-deliver.service",
            "spoke:pc_stage"
        ));

        let mut active = serde_json::Map::new();
        active.insert("pass spoke:pc pc_unreachable".into(), json!("prior"));
        update_pass_active(
            "ap-deliver.service",
            "inv-1",
            "2026-12-20T00:00:00Z",
            &[json!({
                "member": "spoke:pc",
                "member_result": "failed",
                "reason_code": "pc_unreachable",
                "detail": ""
            })],
            false,
            &[],
            &mut active,
        );
        assert!(active.contains_key("pass spoke:pc pc_unreachable"));

        // Recovery clears any prior open finding on spoke:pc.
        update_pass_active(
            "ap-deliver.service",
            "inv-2",
            "2026-12-20T01:00:00Z",
            &[json!({
                "member": "spoke:pc",
                "member_result": "ok",
                "reason_code": "same",
                "detail": ""
            })],
            false,
            &[],
            &mut active,
        );
        assert!(!active.contains_key("pass spoke:pc pc_unreachable"));
    }
}
