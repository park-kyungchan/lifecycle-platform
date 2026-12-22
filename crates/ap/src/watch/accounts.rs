//! The detector `accounts` of `ap watch` (`specs/ap/watch.md` R20 to R22 and R51): Claude sign-in
//! expiry from `<dir>/.credentials.json` (the one exception to reading no credential file), recent
//! `run` usage limits from the store, and the stage sign-ins no run used for 30 days, from the
//! store's `run` objects and the policy's account directories only (no file of a sign-in is read),
//! and the weekly windows the quota feed read as low (R40).
use super::{Read, Reading, Severity, Signal, epoch, quota_feed, utc};
use crate::host::System;
use crate::store;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::ErrorKind,
    path::Path,
};

const SIGN_IN_WINDOW: u64 = 72 * 3_600;
const LIMIT_WINDOW: u64 = 6 * 3_600;
const LIMIT_FLOOR: f64 = 0.9;
/// The runs one search reads (R51): those started within 90 days of the pass.
const RUN_WINDOW: u64 = 90 * 86_400;
/// A sign-in whose newest run started more than this before the pass is `unused` (R51).
const UNUSED_AFTER: u64 = 30 * 86_400;
/// The runtimes whose policy keys name stage sign-ins (R51): the part of a key before its first `/`.
const RUNTIMES: [&str; 3] = ["claude", "agy", "codex"];

enum Expiry {
    NotJson,
    Missing,
    Ms(u64),
}

fn bare(path: &str) -> String {
    if path.len() > 1 {
        path.trim_end_matches('/').to_owned()
    } else {
        path.to_owned()
    }
}

fn claude_dirs(accounts: &Value) -> Result<BTreeSet<String>, String> {
    let map = accounts
        .as_object()
        .ok_or_else(|| "policy accounts is not an object".to_owned())?;
    let mut dirs = BTreeSet::new();
    for (key, value) in map {
        if !key.starts_with("claude") {
            continue;
        }
        let list = value
            .as_array()
            .ok_or_else(|| "policy accounts entry is not an array".to_owned())?;
        for entry in list {
            let dir = entry
                .as_str()
                .filter(|p| Path::new(p).is_absolute() && !p.contains('\0'))
                .ok_or_else(|| "policy accounts directory is invalid".to_owned())?;
            dirs.insert(bare(dir));
        }
    }
    Ok(dirs)
}

fn read_expiry(s: &impl System, path: &str) -> Result<Option<Expiry>, String> {
    let bytes = match s.read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("credentials_unreadable".to_owned()),
    };
    let parsed = match serde_json::from_slice::<Value>(&bytes) {
        Err(_) => Expiry::NotJson,
        Ok(v) => match v
            .get("claudeAiOauth")
            .and_then(|o| o.get("refreshTokenExpiresAt"))
            .and_then(Value::as_u64)
        {
            Some(ms) => Expiry::Ms(ms),
            None => Expiry::Missing,
        },
    };
    drop(bytes);
    Ok(Some(parsed))
}

fn collect_sign_in(
    s: &impl System,
    now: u64,
    dirs: &BTreeSet<String>,
    out: &mut Vec<Signal>,
) -> Result<(), String> {
    for dir in dirs {
        let path = if dir == "/" {
            "/.credentials.json".to_owned()
        } else {
            format!("{dir}/.credentials.json")
        };
        match read_expiry(s, &path)? {
            None => out.push(Signal::new(
                format!("sign-in {dir} absent"),
                Severity::Act,
                "Claude sign-in credentials are absent",
                "credentials_absent".into(),
            )),
            Some(Expiry::NotJson) => out.push(Signal::new(
                format!("sign-in {dir} absent"),
                Severity::Act,
                "Claude sign-in credentials could not be parsed",
                "credentials_not_json".into(),
            )),
            Some(Expiry::Missing) => out.push(Signal::new(
                format!("sign-in {dir} absent"),
                Severity::Act,
                "Claude sign-in credentials lack refreshTokenExpiresAt",
                "credentials_expiry_missing".into(),
            )),
            Some(Expiry::Ms(ms)) => {
                let end = ms / 1_000;
                if end <= now {
                    out.push(Signal::new(
                        format!("sign-in {dir}"),
                        Severity::Urgent,
                        "Claude sign-in has expired",
                        format!("expires_at {}", utc(end)),
                    ));
                } else if end <= now.saturating_add(SIGN_IN_WINDOW) {
                    out.push(Signal::new(
                        format!("sign-in {dir}"),
                        Severity::Act,
                        "Claude sign-in expires within 72 hours",
                        format!("expires_at {}", utc(end)),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn record_window(
    windows: &mut BTreeMap<String, (u64, String, f64)>,
    name: &str,
    started: u64,
    key: &str,
    utilization: f64,
) {
    let replace = match windows.get(name) {
        None => true,
        Some((prev_at, prev_key, _)) => (started, key) > (*prev_at, prev_key.as_str()),
    };
    if replace {
        windows.insert(name.to_owned(), (started, key.to_owned(), utilization));
    }
}

/// The `run` rows started within 90 days of the pass, by one search of every page (R51), each with
/// its `started_at` in seconds.
pub(crate) fn recent_runs(
    s: &mut impl System,
    now: u64,
) -> Result<Vec<(String, Value, u64)>, String> {
    let cutoff = now.saturating_sub(RUN_WINDOW);
    let since = utc(cutoff);
    let runs = store::search_bulk(s, None, "run", vec![json!({"ge": ["started_at", since]})])
        .map_err(|f| format!("ont search run failed: {}", store::code(&f)))?;
    Ok(runs
        .into_iter()
        .filter_map(|(key, fields)| {
            let started = fields["started_at"]
                .as_str()
                .and_then(epoch)
                .filter(|t| *t >= cutoff)?;
            Some((key, fields, started))
        })
        .collect())
}

/// The sign-ins the policy names (R51 (a)): `(runtime, account)` for each directory under a key whose
/// part before the first `/` is a runtime of `RUNTIMES`, the account the directory's last component.
/// An entry that is not an absolute path names no sign-in here (R21 judges the `claude` ones).
fn policy_sign_ins(accounts: &Value) -> BTreeSet<(String, String)> {
    let mut out = BTreeSet::new();
    let Some(map) = accounts.as_object() else {
        return out;
    };
    for (key, value) in map {
        let runtime = key.split('/').next().unwrap_or_default();
        if !RUNTIMES.contains(&runtime) {
            continue;
        }
        let dirs = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        for dir in dirs.filter(|p| Path::new(p).is_absolute() && !p.contains('\0')) {
            let name = Path::new(&bare(dir))
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_owned);
            if let Some(name) = name.filter(|n| !n.is_empty()) {
                out.insert((runtime.to_owned(), name));
            }
        }
    }
    out
}

/// The account a run names, as the last component of its `account` (a run object holds the
/// component; a path gives its last one).
fn run_account(fields: &Value) -> Option<String> {
    let text = fields["account"].as_str().filter(|a| !a.is_empty())?;
    let path = bare(text);
    let name = Path::new(&path).file_name()?.to_str()?;
    (!name.is_empty()).then(|| name.to_owned())
}

fn newer(slot: &mut Option<(u64, String)>, started: u64, key: &str) {
    if slot
        .as_ref()
        .is_none_or(|(at, k)| (started, key) > (*at, k.as_str()))
    {
        *slot = Some((started, key.to_owned()));
    }
}

/// `unused` (R51): each sign-in of the policy (`named`) and of the recent runs whose newest run
/// started more than 30 days before the pass, or (of the policy) with no run in 90 days. False when
/// the store holds no run of the last 90 days, which leaves the family unknown.
fn collect_unused(
    now: u64,
    named: &BTreeSet<(String, String)>,
    runs: &[(String, Value, u64)],
    out: &mut Vec<Signal>,
) -> bool {
    if runs.is_empty() {
        return false;
    }
    let mut newest: BTreeMap<(String, String), Option<(u64, String)>> =
        named.iter().map(|p| (p.clone(), None)).collect();
    // A run without a runtime counts for every sign-in of its account: it never makes one unused.
    let mut any_runtime: BTreeMap<String, Option<(u64, String)>> = BTreeMap::new();
    for (key, fields, started) in runs {
        let Some(account) = run_account(fields) else {
            continue;
        };
        match fields["runtime"].as_str().filter(|r| !r.is_empty()) {
            Some(runtime) => newer(
                newest.entry((runtime.to_owned(), account)).or_default(),
                *started,
                key,
            ),
            None => newer(any_runtime.entry(account).or_default(), *started, key),
        }
    }
    for ((runtime, account), own) in newest {
        let mut last = own;
        if let Some(Some((at, key))) = any_runtime.get(&account) {
            newer(&mut last, *at, key);
        }
        let evidence = match last {
            None => "no run in 90 days".to_owned(),
            Some((at, _)) if now.saturating_sub(at) <= UNUSED_AFTER => continue,
            Some((at, key)) => format!("started_at {}, run {key}", utc(at)),
        };
        out.push(Signal::new(
            format!("unused {runtime} {account}"),
            Severity::Info,
            &format!("no run used the {runtime} sign-in {account} for 30 days"),
            evidence,
        ));
    }
    true
}

fn collect_limits(now: u64, runs: &[(String, Value, u64)], out: &mut Vec<Signal>) {
    let cutoff = now.saturating_sub(LIMIT_WINDOW);
    let mut by_account: BTreeMap<String, BTreeMap<String, (u64, String, f64)>> = BTreeMap::new();
    for (key, fields, started) in runs {
        let (key, started) = (key.as_str(), *started);
        if started < cutoff {
            continue;
        }
        let Some(account) = fields["account"].as_str().filter(|a| !a.is_empty()) else {
            continue;
        };
        let Some(limit_text) = fields["limit"].as_str() else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(limit_text) else {
            continue;
        };
        if let Some(windows) = obj.get("windows").and_then(Value::as_object) {
            let entry = by_account.entry(account.to_owned()).or_default();
            for (wname, wval) in windows {
                if let Some(u) = wval
                    .get("utilization")
                    .and_then(Value::as_f64)
                    .filter(|u| u.is_finite())
                {
                    record_window(entry, wname, started, key, u);
                }
            }
        } else if let Some(u) = obj
            .get("utilization")
            .and_then(Value::as_f64)
            .filter(|u| u.is_finite())
        {
            let wname = obj
                .get("window")
                .and_then(Value::as_str)
                .filter(|w| !w.is_empty())
                .unwrap_or("window");
            let entry = by_account.entry(account.to_owned()).or_default();
            record_window(entry, wname, started, key, u);
        }
    }
    for (account, windows) in by_account {
        let high = windows
            .into_iter()
            .filter(|(_, (_, _, u))| *u >= LIMIT_FLOOR)
            .max_by(|(wa, (_, _, ua)), (wb, (_, _, ub))| ua.total_cmp(ub).then_with(|| wb.cmp(wa)));
        if let Some((wname, (_, run_key, u))) = high {
            out.push(Signal::new(
                format!("limit {account}"),
                Severity::Info,
                &format!("account {account} usage limit {wname} reached {u}"),
                format!("window {wname}, utilization {u}, run {run_key}"),
            ));
        }
    }
}

/// `accounts` (R20 to R22, R51): Claude sign-in expiry, recent `run` usage limits and sign-ins unused
/// for 30 days, the last two from one search of `run`, and the weekly quota the feed read as low (R40).
pub(crate) type RunsCache = Option<Result<Vec<(String, Value, u64)>, String>>;

pub(crate) fn detect(
    s: &mut impl System,
    dir: &Path,
    now: u64,
    policy: &Result<Option<Value>, String>,
    runs_cache: &mut RunsCache,
) -> Reading {
    let policy = match policy {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Ok(Read {
                signals: vec![],
                unknown: ["sign-in", "limit", "unused", "quota low"]
                    .map(str::to_owned)
                    .into(),
                state: None,
            });
        }
        Err(cause) => return Err(cause.clone()),
    };
    let mut r = Read::default();
    let named = match policy.get("accounts") {
        None => {
            r.unknown.push("sign-in".into());
            r.unknown.push("unused".into());
            BTreeSet::new()
        }
        Some(accounts) => {
            let dirs = claude_dirs(accounts)?;
            collect_sign_in(s, now, &dirs, &mut r.signals)?;
            policy_sign_ins(accounts)
        }
    };
    let runs = match runs_cache {
        Some(Ok(r)) => r.clone(),
        Some(Err(e)) => return Err(e.clone()),
        None => {
            let res = recent_runs(s, now);
            let out = res.clone();
            *runs_cache = Some(res);
            out?
        }
    };
    collect_limits(now, &runs, &mut r.signals);
    match quota_feed::low_signals(s, dir, now) {
        Some(low) => r.signals.extend(low),
        None => r.unknown.push("quota low".into()),
    }
    if !collect_unused(now, &named, &runs, &mut r.signals)
        && !r.unknown.iter().any(|u| u == "unused")
    {
        r.unknown.push("unused".into());
    }
    Ok(r)
}
