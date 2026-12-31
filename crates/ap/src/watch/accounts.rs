//! The detector `accounts` of `ap watch` (`specs/ap/watch.md` R20, R21 and R59): Claude sign-in
//! expiry from `<dir>/.credentials.json` (the one exception to reading no credential file) and the
//! end of the Claude sign-in of the PC's stage account, read there as one number (R59). Also holds
//! `recent_runs` and `RunsCache` for `watch/compliance.rs`.
use super::{Read, Reading, Severity, Signal, epoch, utc};
use crate::host::System;
use crate::store;
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::ErrorKind, path::Path};

const SIGN_IN_WINDOW: u64 = 72 * 3_600;
/// The runs one search reads (for `watch/compliance.rs`): those started within 24 hours of the pass.
const RUN_WINDOW: u64 = 86_400;

/// The PC's side of R59, run by `sh` in the stage account: it prints `end <ms>` or `end -` and nothing
/// else of the sign-in.
const PC_SIGN_IN: &str = r#"[ -r "$HOME/.profile" ] && . "$HOME/.profile" >/dev/null 2>&1
exec timeout 10 python3 -I -c 'import json, sys
try: v = json.load(open(sys.argv[1]))["claudeAiOauth"]["refreshTokenExpiresAt"]
except Exception: v = None
print("end", v if type(v) is int and v >= 0 else "-")' "${CLAUDE_CONFIG_DIR:-$HOME/.claude}/.credentials.json" 2>/dev/null"#;
const PC_SIGN_IN_MS: u64 = 15_000;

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

/// `sign-in pc` (R59). False when the PC gave no readable answer or a hold keeps it untouched, which
/// leaves the family unknown.
fn collect_pc_sign_in(
    s: &mut impl System,
    now: u64,
    policy: &Value,
    out: &mut Vec<Signal>,
) -> bool {
    let Some(ssh) = policy
        .pointer("/hosts/pc/stages/ssh")
        .and_then(Value::as_str)
        .filter(|ssh| crate::check::ssh_ok(ssh))
    else {
        return true;
    };
    if store::host_active_holds(s, None, "pc").is_ok_and(|n| n > 0) {
        return false;
    }
    let env = s.environment();
    let scratch = std::env::temp_dir();
    let answer = crate::deliver::tailscale_ssh(
        s,
        &crate::deliver::SshCall {
            env: &env,
            cwd: "/",
            ssh,
            cmd: &format!("sh -c {}", crate::check::quote(PC_SIGN_IN)),
            stdin: None,
            ms: PC_SIGN_IN_MS,
            scratch: &scratch,
        },
    );
    let Some((true, text, _)) = answer else {
        return false;
    };
    let Some(end) = text.trim_end().strip_prefix("end ") else {
        return false;
    };
    if end == "-" {
        out.push(Signal::new(
            "sign-in pc absent".into(),
            Severity::Act,
            "The Claude sign-in of the PC's stage account is absent; the user signs in there (U1)",
            "credentials_expiry_missing".into(),
        ));
        return true;
    }
    let Ok(end) = end.parse::<u64>().map(|ms| ms / 1_000) else {
        return false;
    };
    if end <= now.saturating_add(SIGN_IN_WINDOW) {
        let (severity, what) = if end <= now {
            (Severity::Urgent, "has expired")
        } else {
            (Severity::Act, "expires within 72 hours")
        };
        out.push(Signal::new(
            "sign-in pc".into(),
            severity,
            &format!(
                "The Claude sign-in of the PC's stage account {what}; the user signs in there (U1)"
            ),
            format!("expires_at {}", utc(end)),
        ));
    }
    true
}

/// The `run` rows started within 24 hours of the pass, by one search of every page (shared with
/// `watch/compliance.rs`), each with its `started_at` in seconds.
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

/// Shared cache of the pass's `run` search (used by `watch/compliance.rs`).
pub(crate) type RunsCache = Option<Result<Vec<(String, Value, u64)>, String>>;

/// `accounts` (R20, R21, R59): Claude sign-in expiry on this host and on the PC's stage account.
pub(crate) fn detect(
    s: &mut impl System,
    now: u64,
    policy: &Result<Option<Value>, String>,
) -> Reading {
    let policy = match policy {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Ok(Read {
                signals: vec![],
                unknown: ["sign-in", "sign-in pc"].map(str::to_owned).into(),
                state: None,
            });
        }
        Err(cause) => return Err(cause.clone()),
    };
    let mut r = Read::default();
    match policy.get("accounts") {
        None => {
            r.unknown.push("sign-in".into());
        }
        Some(accounts) => {
            let dirs = claude_dirs(accounts)?;
            collect_sign_in(s, now, &dirs, &mut r.signals)?;
        }
    }
    if !collect_pc_sign_in(s, now, policy, &mut r.signals) {
        r.unknown.push("sign-in pc".into());
    }
    Ok(r)
}
