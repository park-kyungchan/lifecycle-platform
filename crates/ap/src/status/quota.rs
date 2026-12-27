//! Account quota before dispatch. AGY and Codex are read through their CLI, Claude through Anthropic's usage
//! endpoint. One reading serves every caller for two minutes (`usage`); only when Claude's cannot be had does
//! the newest recorded subscription-stage observation per account and window stand in.
use super::usage;
use crate::host::{Failure, Host, LIMIT, System, args, error, fail, new_session_id};
#[cfg(test)]
use crate::routing;
use crate::{
    policy,
    run::{AGY_TOKEN, glob, parse_rfc3339, stamp},
    store,
    watch::epoch,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{
            fs::{DirBuilderExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type ClaudeWindows = BTreeMap<String, BTreeMap<String, Value>>;
type LiveProbe = (Result<Vec<Value>, &'static str>, SystemTime);

const PROBE: Duration = Duration::from_secs(15);
const UNAVAILABLE: &str = "live_quota_unavailable";
const MAX_PARALLEL_PROBES: usize = 8;
const CLAUDE_OBSERVATION_LOOKBACK: Duration = Duration::from_secs(8 * 24 * 3600);
const CLAUDE_STALE_FALLBACK_AGE: Duration = Duration::from_secs(6 * 3600);
/// The start of the `account` a PC stage records for a run: `pc-<the user of stages.ssh>`
/// (`crates/ap/src/run/pc.rs`, `Placed::account`).
const PC_ACCOUNT_PREFIX: &str = "pc-";
const CODEX_REQUESTS: &str = concat!(
    "{\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"ap_quota\",\"version\":\"1\"}}}\n",
    "{\"method\":\"initialized\",\"params\":{}}\n",
    "{\"id\":2,\"method\":\"account/rateLimits/read\"}\n",
);

/// Asks Anthropic's usage endpoint for the windows of the account whose sign-in file is the one argument. The token is
/// read in this process only: it is never printed, stored, passed on or renewed, and no redirect is followed. The exit
/// status is 2 when the sign-in is absent or has expired, 3 when the endpoint asks to wait, 1 for any other failure.
const CLAUDE_USAGE: &str = r#"import http.client, json, sys, time
try:
    with open(sys.argv[1]) as file:
        sign_in = json.load(file).get("claudeAiOauth") or {}
    token = sign_in.get("accessToken")
    if not token or sign_in.get("expiresAt", 0) / 1000 <= time.time():
        raise SystemExit(2)
    host = http.client.HTTPSConnection("api.anthropic.com", timeout=10)
    host.request("GET", "/api/oauth/usage", headers={
        "Authorization": "Bearer " + token, "anthropic-beta": "oauth-2025-04-20", "User-Agent": "ap-usage"})
    answer = host.getresponse()
    if answer.status != 200:
        raise SystemExit({401: 2, 429: 3}.get(answer.status, 1))
    windows = json.loads(answer.read(1 << 20))
    print(json.dumps({name: {"utilization": window.get("utilization"), "resets_at": window.get("resets_at")}
                      for name, window in windows.items()
                      if name.startswith(("five_hour", "seven_day")) and isinstance(window, dict)}))
except Exception:
    raise SystemExit(1)
"#;

fn timestamp(value: &Value) -> Option<String> {
    let seconds = value.as_u64().filter(|seconds| *seconds > 0)?;
    UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .map(stamp)
}

fn percent(value: &Value, scale: f64) -> Option<f64> {
    let n = value.as_f64()? * scale;
    (0.0..=100.0).contains(&n).then_some(n)
}

fn agy_windows(body: &Value) -> Vec<Value> {
    let groups = body["command"]["data"]["groups"].as_array();
    groups
        .into_iter()
        .flatten()
        .flat_map(|group| {
            let pool = group["name"].as_str();
            group["buckets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(move |bucket| {
                    let window = bucket["window"].as_str()?;
                    let disabled = bucket["disabled"] == true;
                    let remaining = percent(&bucket["remaining_fraction"], 100.0);
                    let reset = bucket["reset_time"]
                        .as_str()
                        .and_then(epoch)
                        .filter(|time| *time > 0)
                        .map(|time| stamp(UNIX_EPOCH + Duration::from_secs(time)));
                    Some(json!({"pool":pool, "window":window, "remaining_percent":
                        remaining.filter(|_| !disabled), "resets_at":reset, "disabled":disabled}))
                })
        })
        .collect()
}

/// The windows of a Claude account as the usage endpoint gives them; one without a percentage is left out.
fn claude_live_windows(body: &Value) -> Vec<Value> {
    let windows = body.as_object().into_iter().flatten();
    windows
        .filter_map(|(name, window)| {
            let remaining = percent(&window["utilization"], 1.0).map(|used| 100.0 - used)?;
            let reset = window["resets_at"].as_str().and_then(parse_rfc3339);
            Some(json!({"window":name, "remaining_percent":remaining,
                "resets_at":reset.map(|time| stamp(UNIX_EPOCH + Duration::from_secs(time)))}))
        })
        .collect()
}

fn claude(s: &mut impl System, account: &str) -> Result<Vec<Value>, &'static str> {
    let sign_in = Path::new(account).join(".credentials.json");
    if !sign_in.is_file() {
        return Err(UNAVAILABLE);
    }
    let argv = args(&["-I", "-c", CLAUDE_USAGE, &sign_in.to_string_lossy()]);
    let reply = s
        .call("python3", &argv, &Value::Null, PROBE.as_millis() as u64)
        .map_err(|_| UNAVAILABLE)?;
    match reply.exit {
        Some(0) => serde_json::from_slice(&reply.stdout)
            .map(|body| claude_live_windows(&body))
            .map_err(|_| UNAVAILABLE),
        Some(2) => Err(usage::SIGN_IN_EXPIRED),
        Some(3) => Err("rate_limited"),
        _ => Err(UNAVAILABLE),
    }
}

/// Temporary private home for live CLI quota probes. Holds only the sign-in file (a 0600 copy for AGY, a link for
/// Codex) so CLI-created config or SQLite state never mutates a live account template.
struct ProbeHome(PathBuf);

impl Drop for ProbeHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Removes from `directory` the probe homes that no probe uses any more. A CLI that still writes while its home is
/// removed, or a caller that is killed, leaves one behind, and it can hold a copy of a sign-in file.
fn remove_left_homes(directory: &Path, now: SystemTime) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_str().unwrap_or_default();
        let probe = name.starts_with("ap-agy-quota-") || name.starts_with("ap-codex-quota-");
        let changed = entry.metadata().and_then(|meta| meta.modified());
        let age = changed.map(|time| now.duration_since(time).unwrap_or_default());
        if probe && age.is_ok_and(|age| age > PROBE * 40) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn copy_secret(source: &Path, destination: &Path) -> io::Result<()> {
    let bytes = fs::read(source)?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(destination)?;
    file.write_all(&bytes)
}

fn agy(s: &mut impl System, account: &str, path: &str) -> Option<Value> {
    let source = Path::new(account).join(".gemini").join(AGY_TOKEN);
    if !source.is_file() {
        return None;
    }
    let id = new_session_id(s).ok()?;
    let root = std::env::temp_dir().join(format!("ap-agy-quota-{id}"));
    fs::DirBuilder::new().mode(0o700).create(&root).ok()?;
    let home = ProbeHome(root);
    let token = home.0.join(".gemini").join(AGY_TOKEN);
    copy_secret(&source, &token).ok()?;
    let argv = args(&[
        "-i",
        "-C",
        "/",
        &format!("PATH={path}"),
        &format!("HOME={}", home.0.display()),
        "AGY_CLI_DISABLE_AUTO_UPDATE=1",
        "agy",
        "usage",
        "--json",
    ]);
    let reply = s
        .call("env", &argv, &Value::Null, PROBE.as_millis() as u64)
        .ok()?;
    reply
        .success
        .then(|| serde_json::from_slice(&reply.stdout).ok())
        .flatten()
}

fn codex_windows(body: &Value) -> Vec<Value> {
    let mut pools: Vec<_> = body["rateLimitsByLimitId"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, pool)| (id.as_str(), pool))
        .collect();
    if pools.is_empty() {
        let pool = &body["rateLimits"];
        pools.push((pool["limitId"].as_str().unwrap_or("codex"), pool));
    }
    let has_codex_limit = pools.iter().any(|(limit_id, value)| {
        *limit_id == "codex"
            && ["primary", "secondary"]
                .into_iter()
                .any(|key| value[key].is_object())
    });
    pools
        .into_iter()
        .flat_map(|(limit_id, value)| {
            let pool = if has_codex_limit { limit_id } else { "codex" };
            ["primary", "secondary"].into_iter().filter_map(move |key| {
                let window = &value[key];
                if !window.is_object() {
                    return None;
                }
                let remaining = percent(&window["usedPercent"], 1.0).map(|used| 100.0 - used);
                Some(
                    json!({"pool":pool, "limit_id":limit_id, "window":key, "duration_minutes":
                    window["windowDurationMins"].as_u64(), "remaining_percent":remaining,
                    "resets_at":timestamp(&window["resetsAt"])}),
                )
            })
        })
        .collect()
}

fn codex_response(read: &mut UnixStream) -> io::Result<Value> {
    let deadline = Instant::now() + PROBE;
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    let mut consumed = 0;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        read.set_read_timeout(Some(remaining))?;
        let n = read.read(&mut chunk)?;
        consumed += n as u64;
        if n == 0 || consumed > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        bytes.extend_from_slice(&chunk[..n]);
        let mut start = 0;
        while let Some(end) = bytes[start..].iter().position(|b| *b == b'\n') {
            let end = start + end;
            if let Ok(row) = serde_json::from_slice::<Value>(&bytes[start..end])
                && row["id"] == 2
            {
                return row
                    .get("result")
                    .cloned()
                    .ok_or_else(|| io::ErrorKind::PermissionDenied.into());
            }
            start = end + 1;
        }
        bytes.drain(..start);
    }
}

fn codex(s: &mut impl System, account: &str, path: &str) -> io::Result<Value> {
    let source = Path::new(account).join("auth.json");
    if !source.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let id = new_session_id(s).map_err(|_| io::Error::other("probe_session_id"))?;
    let root = std::env::temp_dir().join(format!("ap-codex-quota-{id}"));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let home = ProbeHome(root);
    // A link, not a copy: when Codex renews the sign-in, the renewed one must reach the account. A renewal written to
    // a copy would be lost, and the account's own refresh token would already be spent.
    std::os::unix::fs::symlink(fs::canonicalize(&source)?, home.0.join("auth.json"))?;
    let home_str = home.0.to_string_lossy().into_owned();
    let (mut request, child_in) = UnixStream::pair()?;
    let (mut reply, child_out) = UnixStream::pair()?;
    let env = [
        ("PATH".into(), path.into()),
        ("CODEX_HOME".into(), home_str.clone()),
        ("HOME".into(), home_str),
    ];
    request.set_write_timeout(Some(PROBE))?;
    let mut child = s.launch(
        &args(&["codex", "app-server", "--listen", "stdio://"]),
        &env,
        "/",
        [
            File::from(OwnedFd::from(child_in)),
            File::from(OwnedFd::from(child_out)),
            File::options().write(true).open("/dev/null")?,
        ],
    )?;
    let result = request
        .write_all(CODEX_REQUESTS.as_bytes())
        .and_then(|()| codex_response(&mut reply));
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn claude_observed(
    s: &mut impl System,
    store: Option<&str>,
    now: SystemTime,
) -> Result<ClaudeWindows, Failure> {
    let since = stamp(
        now.checked_sub(CLAUDE_OBSERVATION_LOOKBACK)
            .unwrap_or(UNIX_EPOCH),
    );
    let runs = store::search(
        s,
        store,
        "run",
        vec![
            json!({"eq":["runtime","claude"]}),
            json!({"ge":["started_at",since]}),
        ],
    )?;
    Ok(claude_windows(runs))
}

fn claude_windows(runs: Vec<store::Found>) -> ClaudeWindows {
    let mut accounts = ClaudeWindows::new();
    for (_, row) in runs {
        let (Some(account), Some(at), Some(limit)) = (
            row["account"].as_str(),
            row["ended_at"].as_str(),
            row["limit"].as_str(),
        ) else {
            continue;
        };
        let Ok(limit) = serde_json::from_str::<Value>(limit) else {
            continue;
        };
        let single = |limit: &Value| {
            limit["window"]
                .as_str()
                .or_else(|| limit["kind"].as_str())
                .unwrap_or("unknown")
                .to_owned()
        };
        let windows = match limit
            .get("windows")
            .and_then(Value::as_object)
            .filter(|windows| !windows.is_empty())
        {
            Some(windows) => windows.clone(),
            None => [(single(&limit), limit)].into_iter().collect(),
        };
        for (window, value) in windows {
            let remaining = percent(&value["utilization"], 100.0).map(|used| 100.0 - used);
            let reset = timestamp(&value["resets_at"]);
            if remaining.is_none() && reset.is_none() {
                continue;
            }
            let prior = accounts
                .entry(account.to_owned())
                .or_default()
                .entry(window.clone())
                .or_default();
            if prior["observed_at"].as_str().is_none_or(|time| time < at) {
                *prior = json!({"window":window, "remaining_percent":remaining,
                    "resets_at":reset, "observed_at":at});
            }
        }
    }
    accounts
}

/// Whether `account`, the `account` of a Claude run, is the label a PC stage records for its runs
/// (`pc-<the user of stages.ssh>`, `crates/ap/src/run/pc.rs`) and not the basename of a policy Claude account.
fn pc_label(account: &str, basenames: &[&str]) -> bool {
    account.starts_with(PC_ACCOUNT_PREFIX) && !basenames.contains(&account)
}

/// The windows observed for the policy Claude account of basename `name` (R57): its own runs', and when `sole`
/// (the policy has exactly one Claude account directory) also those of the PC stage host's runs ([`pc_label`]),
/// the latest `observed_at` per window.
fn claude_account(
    observed: &ClaudeWindows,
    name: &str,
    sole: bool,
    basenames: &[&str],
) -> BTreeMap<String, Value> {
    let mut windows = observed.get(name).cloned().unwrap_or_default();
    let pc = observed
        .iter()
        .filter(|(label, _)| sole && pc_label(label, basenames));
    for (_, theirs) in pc {
        for (window, value) in theirs {
            let prior = windows.entry(window.clone()).or_default();
            let newer = match (prior["observed_at"].as_str(), value["observed_at"].as_str()) {
                (None, _) => true,
                (Some(old), Some(new)) => old < new,
                (Some(_), None) => false,
            };
            if newer {
                *prior = value.clone();
            }
        }
    }
    windows
}

/// Whether a window's `resets_at` is at or before `now`: such a reading is of a window that has
/// reset since, never carried (R57). A window without a reset time, or with one that does not parse, stays.
fn reset_passed(window: &Value, now: SystemTime) -> bool {
    let now = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    window["resets_at"]
        .as_str()
        .and_then(epoch)
        .is_some_and(|reset| reset <= now)
}

/// Drops from a row of R55 each window whose reset has passed at `now`; a readable row left without a
/// window becomes `unavailable` with reason `reset_passed` (and for observed Claude rows whose lookback
/// returned prior windows that have all reset since, `reset_assumed_ready: true` so pickers can probe once).
fn drop_passed_row(row: &mut Value, now: SystemTime) {
    let is_claude_observed = row["runtime"] == "claude" && row["status"] == "observed";
    let now_secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let Some(windows) = row["windows"].as_array_mut() else {
        return;
    };
    if windows.is_empty() {
        return;
    }
    windows.retain(|w| !reset_passed(w, now));
    if is_claude_observed {
        for w in windows.iter_mut() {
            if let Some(obs_secs) = w["observed_at"].as_str().and_then(epoch) {
                let age = now_secs.saturating_sub(obs_secs);
                w["observation_age_seconds"] = json!(age);
                if age > CLAUDE_STALE_FALLBACK_AGE.as_secs() {
                    w["stale_window_fallback"] = json!(true);
                }
            }
        }
    }
    if windows.is_empty() {
        row["status"] = json!("unavailable");
        row["reason"] = json!("reset_passed");
        if is_claude_observed {
            row["reset_assumed_ready"] = json!(true);
        }
    }
}

/// A snapshot of R55 with every window whose reset has passed at `now` dropped (as `ap status --quota`
/// drops it at each row's read): what `ap watch --feed-quota` writes reads it at its own read time.
pub(crate) fn drop_passed(snapshot: &Value, now: SystemTime) -> Value {
    let mut out = snapshot.clone();
    for row in out["accounts"].as_array_mut().into_iter().flatten() {
        drop_passed_row(row, now);
    }
    out
}

fn accounts(policy: &Value) -> BTreeMap<(&str, &str), Vec<&str>> {
    let mut all = BTreeMap::<_, Vec<_>>::new();
    for (route, paths) in policy["accounts"].as_object().into_iter().flatten() {
        let runtime = route.split('/').next().unwrap_or_default();
        if !matches!(runtime, "agy" | "claude" | "codex") {
            continue;
        }
        for path in paths
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let path = path.trim_end_matches('/');
            if Path::new(path).is_absolute() {
                all.entry((runtime, path)).or_default().push(route.as_str());
            }
        }
    }
    all
}

/// Unique configured absolute account paths for `runtime` in policy order.
pub(crate) fn policy_runtime_accounts(policy: &Value, runtime: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (route, paths) in policy["accounts"].as_object().into_iter().flatten() {
        let route_runtime = route.split('/').next().unwrap_or_default();
        if route_runtime != runtime {
            continue;
        }
        for path in paths
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let normalized = path.trim_end_matches('/');
            if Path::new(normalized).is_absolute() && !out.iter().any(|p| p == normalized) {
                out.push(normalized.to_owned());
            }
        }
    }
    out
}

fn report(s: &mut impl System) -> Result<Value, Failure> {
    let policy = policy::policy(s)?.ok_or_else(|| error("policy_absent", "policy"))?;
    Ok(report_with_store(s, &policy, None))
}

fn probe_live_concurrently<T, F>(
    items: &[(&str, &str)],
    max_parallel: usize,
    f: F,
) -> Vec<Option<T>>
where
    T: Send,
    F: Fn(&str, &str) -> T + Sync,
{
    let cap = max_parallel.max(1);
    let f = &f;
    let mut out = Vec::with_capacity(items.len());
    for chunk in items.chunks(cap) {
        let mut chunk_res = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|&(runtime, account)| {
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || f(runtime, account))
                        .ok()
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.and_then(|handle| handle.join().ok()))
                .collect::<Vec<_>>()
        });
        out.append(&mut chunk_res);
    }
    out
}

fn probe_live_account(s: &mut impl System, runtime: &str, account: &str, path: &str) -> LiveProbe {
    let windows = match runtime {
        "agy" => agy(s, account, path)
            .as_ref()
            .map(agy_windows)
            .ok_or(UNAVAILABLE),
        "codex" => codex(s, account, path)
            .as_ref()
            .map(codex_windows)
            .map_err(|_| UNAVAILABLE),
        _ => claude(s, account),
    };
    (
        windows.and_then(|w| {
            if w.is_empty() {
                Err(UNAVAILABLE)
            } else {
                Ok(w)
            }
        }),
        s.wall(),
    )
}

/// The answer of R55: the kept reading of each account of `policy`, after the accounts whose reading is old have been
/// read again (R60). One caller reads at a time; the others wait and take its reading.
pub(crate) fn report_with_store(s: &mut impl System, policy: &Value, store: Option<&str>) -> Value {
    let configured = accounts(policy);
    let file = s.usage_file();
    let load = || {
        let empty = || json!({"accounts": []});
        file.as_deref().map_or_else(empty, usage::load)
    };
    let due = |kept: &Value, now: SystemTime| -> Vec<(&str, &str)> {
        let old = |key: &(&str, &str)| usage::due(account_row(kept, key.0, key.1), seconds(now));
        configured.keys().copied().filter(old).collect()
    };
    let mut kept = load();
    if !due(&kept, s.wall()).is_empty() {
        let lock = file.as_deref().and_then(usage::lock);
        // The caller that held the lock before may have read what was due.
        kept = load();
        let targets = due(&kept, s.wall());
        if lock.is_some() && !targets.is_empty() {
            remove_left_homes(&std::env::temp_dir(), s.wall());
        }
        let read = read_accounts(s, &configured, &targets, &kept, store);
        let rows: Vec<Value> = configured
            .keys()
            .filter_map(|key| {
                let new = targets.iter().position(|target| target == key);
                new.map(|n| read[n].clone())
                    .or_else(|| account_row(&kept, key.0, key.1).cloned())
            })
            .collect();
        kept = json!({"accounts": rows});
        if let (Some(file), Some(_)) = (&file, &lock)
            && !targets.is_empty()
        {
            usage::save(file, &kept);
        }
    }
    let now = s.wall();
    let mut rows = Vec::new();
    for (&(runtime, account), routes) in &configured {
        let Some(mut row) = account_row(&kept, runtime, account).cloned() else {
            continue;
        };
        row["routes"] = json!(routes);
        drop_passed_row(&mut row, now);
        if let Some(row) = row.as_object_mut() {
            row.remove("tried_at");
            row.remove("failures");
        }
        for window in row["windows"].as_array_mut().into_iter().flatten() {
            if let Some(window) = window.as_object_mut() {
                window.remove("samples");
            }
        }
        rows.push(row);
    }
    json!({"accounts": rows, "allowed_models": policy["models"]["allowed"]})
}

fn seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Reads `targets`, all at once on the real host, and gives a row for each in their order. After a failed read the last
/// good reading of the hour stands, named `stale`; for a Claude account without one, the observations of past runs.
fn read_accounts(
    s: &mut impl System,
    configured: &BTreeMap<(&str, &str), Vec<&str>>,
    targets: &[(&str, &str)],
    kept: &Value,
    store: Option<&str>,
) -> Vec<Value> {
    let path = s
        .environment()
        .into_iter()
        .find(|(key, _)| key == "PATH")
        .map_or_else(|| "/usr/bin:/bin".to_owned(), |(_, value)| value);
    let probes: Vec<LiveProbe> = if s.parallel_quota_probes() && targets.len() > 1 {
        let results = probe_live_concurrently(targets, MAX_PARALLEL_PROBES, |runtime, account| {
            probe_live_account(&mut Host, runtime, account, &path)
        });
        let failed = (Err(UNAVAILABLE), s.wall());
        let results = results.into_iter();
        results
            .map(|r| r.unwrap_or_else(|| failed.clone()))
            .collect()
    } else {
        let targets = targets.iter();
        targets
            .map(|(runtime, account)| probe_live_account(s, runtime, account, &path))
            .collect()
    };
    let claude_dirs: Vec<&str> = configured
        .keys()
        .filter(|(runtime, _)| *runtime == "claude")
        .map(|(_, path)| *path)
        .collect();
    let mut observations = None;
    let mut rows = Vec::new();
    for (&(runtime, account), (windows, read)) in targets.iter().zip(probes) {
        let prior = account_row(kept, runtime, account);
        let now = seconds(read);
        let row = |source: &str, status: &str, windows: Vec<Value>, reason: Option<&str>| {
            json!({"runtime": runtime, "account": account, "source": source, "status": status,
                "read_at": stamp(read), "windows": windows, "reason": reason})
        };
        let source = match runtime {
            "agy" => "agy_usage",
            "codex" => "codex_app_server",
            _ => "anthropic_usage",
        };
        let failure = windows.as_ref().err().copied();
        let mut row = match windows {
            Ok(windows) => {
                let mut row = row(source, "live", windows, None);
                usage::pace(&mut row, prior, now);
                row
            }
            Err(reason) => match usage::stale(prior, reason, now) {
                Some(row) => row,
                None if runtime == "claude" => {
                    let observed =
                        observations.get_or_insert_with(|| claude_observed(s, store, read));
                    match claude_row(observed, &claude_dirs, account) {
                        Ok(windows) => row("claude_stage_record", "observed", windows, None),
                        Err(problem) => {
                            row("claude_stage_record", "unavailable", vec![], Some(problem))
                        }
                    }
                }
                None => row(source, "unavailable", vec![], Some(reason)),
            },
        };
        usage::tried(&mut row, prior, now, failure);
        rows.push(row);
    }
    rows
}

/// The observed windows of the policy Claude account `account`, or why it has none.
fn claude_row(
    observations: &Result<ClaudeWindows, Failure>,
    claude_dirs: &[&str],
    account: &str,
) -> Result<Vec<Value>, &'static str> {
    let basenames: Vec<&str> = claude_dirs
        .iter()
        .filter_map(|path| Path::new(path).file_name()?.to_str())
        .collect();
    let name = Path::new(account).file_name();
    let same = |path: &&&str| Path::new(path).file_name() == name;
    let unique = name.is_some() && claude_dirs.iter().filter(same).count() == 1;
    // A PC stage's runs count for the policy's Claude account only when it has one.
    let sole = claude_dirs.len() == 1;
    let observed = observations.as_ref().ok();
    let pc_runs = observed.is_some_and(|o| o.keys().any(|label| pc_label(label, &basenames)));
    name.and_then(|name| name.to_str())
        .filter(|_| unique)
        .zip(observed)
        .map(|(name, observed)| claude_account(observed, name, sole, &basenames))
        .filter(|windows| !windows.is_empty())
        .map(|windows| windows.into_values().collect())
        .ok_or(if !unique || (pc_runs && !sole) {
            "ambiguous_account"
        } else if observations.is_err() {
            "store_unavailable"
        } else {
            "no_recent_observation"
        })
}

/// One candidate entry in `quota_routing.tiers.<tier>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RouteCandidate {
    pub runtime: String,
    pub model: String,
    pub effort: String,
}

/// The optional top-level `quota_routing` member of the policy file (`specs/ap/policy.md`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct QuotaRouting {
    pub min_remaining_percent: f64,
    pub tiers: BTreeMap<String, Vec<RouteCandidate>>,
    pub capacity: BTreeMap<String, f64>,
}

/// The route chosen by the zero-token quota-aware selector.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedRoute {
    pub runtime: String,
    pub model: String,
    pub effort: String,
    pub accounts: Vec<String>,
}

fn policy_invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}

fn route_candidate(policy: &Value, v: &Value, at: &str) -> Result<RouteCandidate, Failure> {
    let o = v
        .as_object()
        .ok_or_else(|| policy_invalid(at, "is not an object"))?;
    let known = ["runtime", "model", "effort"];
    if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(policy_invalid(
            at,
            &format!("holds the member {k}, which is not read"),
        ));
    }
    let runtime = o
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|name| matches!(*name, "claude" | "agy" | "codex"))
        .ok_or_else(|| policy_invalid(&format!("{at}.runtime"), "must be claude, agy or codex"))?
        .to_owned();
    let word = |k: &str, max: usize| {
        o.get(k)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty() && crate::run::word_ok(v, max))
            .map(str::to_owned)
            .ok_or_else(|| policy_invalid(&format!("{at}.{k}"), "is not a word ap run takes"))
    };
    let (model, effort) = (word("model", 40)?, word("effort", 16)?);
    if !policy["models"]["allowed"]
        .as_array()
        .is_some_and(|allowed| allowed.iter().any(|a| a == model.as_str()))
    {
        return Err(policy_invalid(
            &format!("{at}.model"),
            "is not in models.allowed",
        ));
    }
    if policy["models"]["never"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|pattern| glob(pattern, &model))
    {
        return Err(policy_invalid(
            &format!("{at}.model"),
            "matches models.never",
        ));
    }
    if matches!(runtime.as_str(), "agy" | "codex") {
        if !matches!(effort.as_str(), "low" | "medium" | "high") {
            return Err(policy_invalid(
                &format!("{at}.effort"),
                "must be low, medium or high",
            ));
        }
        if runtime == "agy" && model.rsplit('-').next() != Some(effort.as_str()) {
            return Err(policy_invalid(
                &format!("{at}.effort"),
                "does not match agy model slug",
            ));
        }
    }
    Ok(RouteCandidate {
        runtime,
        model,
        effort,
    })
}

/// Validate and parse the optional top-level `quota_routing` member of `policy`.
pub(crate) fn config(policy: &Value) -> Result<Option<QuotaRouting>, Failure> {
    let Some(qr) = policy.get("quota_routing") else {
        return Ok(None);
    };
    let o = qr
        .as_object()
        .ok_or_else(|| policy_invalid("quota_routing", "is not an object"))?;
    let known = ["min_remaining_percent", "tiers", "capacity"];
    if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(policy_invalid(
            "quota_routing",
            &format!("holds the member {k}, which is not read"),
        ));
    }
    let min_remaining_percent = match o.get("min_remaining_percent") {
        None => 10.0,
        Some(v) => v
            .as_f64()
            .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
            .ok_or_else(|| {
                policy_invalid(
                    "quota_routing.min_remaining_percent",
                    "is not a number from 0 to 100",
                )
            })?,
    };
    let tiers_obj = o
        .get("tiers")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
        .ok_or_else(|| {
            policy_invalid(
                "quota_routing.tiers",
                "is not a non-empty object of large/medium/review_large/review_medium tiers",
            )
        })?;
    let mut tiers = BTreeMap::new();
    for (tier_name, list) in tiers_obj {
        if !matches!(
            tier_name.as_str(),
            "large" | "medium" | "review_large" | "review_medium"
        ) {
            return Err(policy_invalid(
                &format!("quota_routing.tiers.{tier_name}"),
                "must be large, medium, review_large or review_medium",
            ));
        }
        let arr = list
            .as_array()
            .filter(|a| (1..=10).contains(&a.len()))
            .ok_or_else(|| {
                policy_invalid(
                    &format!("quota_routing.tiers.{tier_name}"),
                    "is not an array of 1 to 10 entries",
                )
            })?;
        let mut entries = Vec::with_capacity(arr.len());
        for (i, item) in arr.iter().enumerate() {
            entries.push(route_candidate(
                policy,
                item,
                &format!("quota_routing.tiers.{tier_name}[{i}]"),
            )?);
        }
        tiers.insert(tier_name.clone(), entries);
    }
    let mut capacity = BTreeMap::new();
    if let Some(cap_val) = o.get("capacity") {
        let cap_obj = cap_val
            .as_object()
            .ok_or_else(|| policy_invalid("quota_routing.capacity", "is not an object"))?;
        let listed: std::collections::BTreeSet<&str> = policy["accounts"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for (k, v) in cap_obj {
            if !listed.contains(k.as_str()) {
                return Err(policy_invalid(
                    "quota_routing.capacity",
                    &format!("lists unknown account {k}"),
                ));
            }
            let c = v
                .as_f64()
                .filter(|n| n.is_finite() && *n > 0.0 && *n <= 100.0)
                .ok_or_else(|| {
                    policy_invalid(
                        "quota_routing.capacity",
                        &format!("has invalid capacity for {k}"),
                    )
                })?;
            capacity.insert(k.clone(), c);
        }
    }
    Ok(Some(QuotaRouting {
        min_remaining_percent,
        tiers,
        capacity,
    }))
}

#[cfg(test)]
fn family_tier(model: &str) -> Option<&'static str> {
    if model == "opus"
        || model == "claude-opus-5-5-high"
        || model == "gpt-6.2-sol"
        || model.starts_with("gemini-4-neon-")
        || model == "gemini-helium-high"
    {
        Some("large")
    } else if model == "sonnet"
        || model == "gpt-6.1-terra"
        || model.starts_with("gemini-4-hydrogen-")
        || model == "gemini-helium-medium"
        || model == "gemini-helium-low"
    {
        Some("medium")
    } else {
        None
    }
}

#[cfg(test)]
fn is_review_role(role: &str) -> bool {
    role == "reviewer"
}

#[cfg(test)]
pub(crate) fn tier_for<'a>(
    cfg: &'a QuotaRouting,
    role: &str,
    runtime: &str,
    model: &str,
) -> Option<&'a [RouteCandidate]> {
    if is_review_role(role) {
        for name in ["review_large", "review_medium"] {
            if let Some(list) = cfg.tiers.get(name)
                && list
                    .iter()
                    .any(|c| c.runtime == runtime && c.model == model)
            {
                return Some(list.as_slice());
            }
        }
        if let Some(base) = family_tier(model) {
            let review_name = if base == "large" {
                "review_large"
            } else {
                "review_medium"
            };
            if let Some(list) = cfg.tiers.get(review_name) {
                return Some(list.as_slice());
            }
        }
    }
    for name in ["large", "medium"] {
        if let Some(list) = cfg.tiers.get(name)
            && list
                .iter()
                .any(|c| c.runtime == runtime && c.model == model)
        {
            return Some(list.as_slice());
        }
    }
    family_tier(model).and_then(|name| cfg.tiers.get(name).map(Vec::as_slice))
}

fn route_accounts(policy: &Value, runtime: &str, model: &str, role: &str) -> Vec<String> {
    let keys = [
        format!("{runtime}/{role}"),
        format!("{runtime}/{model}"),
        runtime.to_owned(),
    ];
    let all = &policy["accounts"];
    let Some(key) = keys.iter().find(|k| all.get(k.as_str()).is_some()) else {
        return Vec::new();
    };
    all[key.as_str()]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// One routed quota window of an account.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RoutedWindow {
    pub pool: Option<String>,
    pub limit_id: Option<String>,
    pub window: String,
    pub remaining_percent: Option<f64>,
    pub resets_at: Option<String>,
    /// The window's length in minutes when the probe states it (Codex); `None` otherwise.
    pub duration_minutes: Option<u64>,
}

/// Minimum remaining percentage across an account's routed windows, its reset time, and the windows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AccountSummary {
    pub min_pct: f64,
    pub resets_at: Option<String>,
    pub windows: Vec<RoutedWindow>,
}

/// The AGY pool a route of `model` spends (`specs/ap/policy.md` R22), named as `agy usage --json` gives it:
/// `Claude and GPT models` for a model beginning `claude-` or `gpt-`, `Gemini Models` for any other.
fn agy_pool(model: &str) -> &'static str {
    if model.starts_with("claude-") || model.starts_with("gpt-") {
        "Claude and GPT models"
    } else {
        "Gemini Models"
    }
}

/// Whether `w` is a window a route of `runtime` and `model` reads: AGY's pool of the model ([`agy_pool`]), Codex's
/// pool `codex`, Claude's `five_hour` and `seven_day`; `None` for another runtime.
fn routed_window(runtime: &str, model: &str, w: &Value) -> Option<bool> {
    match runtime {
        "agy" => Some(w["pool"].as_str() == Some(agy_pool(model))),
        "codex" => Some(w["pool"].as_str() == Some("codex")),
        "claude" => Some(matches!(
            w["window"].as_str(),
            Some("five_hour" | "seven_day")
        )),
        _ => None,
    }
}

/// The row of `(runtime, account)` in a snapshot of R55.
fn account_row<'a>(snapshot: &'a Value, runtime: &str, account: &str) -> Option<&'a Value> {
    let needle = account.trim_end_matches('/');
    snapshot["accounts"].as_array()?.iter().find(|r| {
        r["runtime"].as_str() == Some(runtime)
            && r["account"].as_str().map(|a| a.trim_end_matches('/')) == Some(needle)
    })
}

/// An account's reading for [`others_short`], read from the snapshot's windows themselves: the minimum raw
/// `remaining_percent` over the windows a route of `model` reads that count (not disabled, a number from 0 to 100);
/// `None`, unmeasured, when no window counts. Unlike [`account_remaining`], a null, disabled or negative window is not
/// read as 0.
fn measured(snapshot: &Value, runtime: &str, model: &str, account: &str) -> Option<f64> {
    let row = account_row(snapshot, runtime, account)?;
    row["windows"]
        .as_array()?
        .iter()
        .filter(|w| routed_window(runtime, model, w) == Some(true) && w["disabled"] != true)
        .filter_map(|w| w["remaining_percent"].as_f64())
        .filter(|p| (0.0..=100.0).contains(p))
        .reduce(f64::min)
}

/// Candidates applicable to the `reviewer` role across tiers: `review_large` else `large`,
/// `review_medium` else `medium` (mirroring [`tier_for`] for role `"reviewer"`).
fn reviewer_tiers(cfg: &QuotaRouting) -> Vec<&RouteCandidate> {
    let mut out = Vec::new();
    for (review, base) in [("review_large", "large"), ("review_medium", "medium")] {
        if let Some(list) = cfg.tiers.get(review).or_else(|| cfg.tiers.get(base)) {
            out.extend(list.iter());
        }
    }
    out
}

/// Whether `(runtime, model, account)` is measured (at least one non-disabled numeric routed window
/// in `0.0..=100.0`) AND its routed minimum remaining percentage is at least `cfg.min_remaining_percent`.
fn route_measured_healthy(
    cfg: &QuotaRouting,
    snapshot: &Value,
    runtime: &str,
    model: &str,
    account: &str,
) -> bool {
    measured(snapshot, runtime, model, account).is_some()
        && route_remaining(snapshot, runtime, model, account)
            .is_some_and(|r| r >= cfg.min_remaining_percent)
}

/// Resolve eligible configured `(runtime, account)` pairs for standalone `ap review start` of `model`
/// strictly from reviewer-applicable tiers (`reviewer_tiers(cfg)`: `review_large` else `large`,
/// `review_medium` else `medium`), mapping each matching runtime to accounts via R6's
/// `<runtime>/reviewer`, `<runtime>/<model>`, `<runtime>` precedence. A model absent from
/// `reviewer_tiers(cfg)` returns empty pairs so standalone review fails closed.
pub(crate) fn review_model_accounts(
    policy: &Value,
    cfg: &QuotaRouting,
    model: &str,
) -> Vec<(String, String)> {
    let mut runtimes: Vec<String> = Vec::new();
    for c in reviewer_tiers(cfg) {
        if c.model == model
            && matches!(c.runtime.as_str(), "claude" | "agy" | "codex")
            && !runtimes.iter().any(|r| r == &c.runtime)
        {
            runtimes.push(c.runtime.clone());
        }
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for rt in runtimes {
        for acct in route_accounts(policy, &rt, model, "reviewer") {
            let norm = acct.trim_end_matches('/');
            if !pairs
                .iter()
                .any(|(r, a)| r == &rt && a.trim_end_matches('/') == norm)
            {
                pairs.push((rt.clone(), acct));
            }
        }
    }
    pairs
}

/// Whether every other family is short (`specs/ap/policy.md` R22), scoped to the reviewer-applicable
/// tiers (`review_large` else `large`, `review_medium` else `medium`, matching [`tier_for`] for role
/// `"reviewer"`): true exactly when the policy has a valid `quota_routing`, at least one candidate in
/// those tiers has a model whose family (`crate::review::family_of`) is not `family`, and every such
/// candidate is short: the accounts `route_accounts(policy, runtime, model, "reviewer")` gives it are
/// not empty and every one is measured ([`measured`], on the pool of the candidate's model) below
/// `min_remaining_percent`. A candidate without accounts, an unmeasured account, an invalid or absent
/// `quota_routing`, or no candidate of another family makes it false: it fails closed.
#[allow(
    dead_code,
    reason = "pure R22 helper scoped to reviewer tiers; cross_family never lifts avoids via others_short"
)]
pub(crate) fn others_short(policy: &Value, snapshot: &Value, family: &str) -> bool {
    let Ok(Some(cfg)) = config(policy) else {
        return false;
    };
    others_short_in_candidates(policy, &cfg, snapshot, reviewer_tiers(&cfg), family)
}

/// [`others_short`] scoped to the single role-applicable tier returned by [`tier_for`].
#[cfg(test)]
fn others_short_for(
    policy: &Value,
    snapshot: &Value,
    role: &str,
    runtime: &str,
    model: &str,
    family: &str,
) -> bool {
    let Ok(Some(cfg)) = config(policy) else {
        return false;
    };
    let Some(list) = tier_for(&cfg, role, runtime, model) else {
        return false;
    };
    others_short_in_candidates(policy, &cfg, snapshot, list.iter(), family)
}

fn others_short_in_candidates<'a>(
    policy: &Value,
    cfg: &QuotaRouting,
    snapshot: &Value,
    candidates: impl IntoIterator<Item = &'a RouteCandidate>,
    family: &str,
) -> bool {
    let mut others = candidates
        .into_iter()
        .filter(|c| crate::review::family_of(&c.model) != Some(family))
        .peekable();
    if others.peek().is_none() {
        return false;
    }
    others.all(|c| {
        let accounts = route_accounts(policy, &c.runtime, &c.model, "reviewer");
        !accounts.is_empty()
            && accounts.iter().all(|a| {
                measured(snapshot, &c.runtime, &c.model, a)
                    .is_some_and(|r| r < cfg.min_remaining_percent)
            })
    })
}

/// Minimum remaining percentage, winning reset time, and routed windows for `(runtime, account)`; an AGY account
/// reads its pool `Gemini Models`. Ties on percentage break deterministically by earliest `resets_at` (present before
/// absent), then window name.
pub(crate) fn account_summary(
    snapshot: &Value,
    runtime: &str,
    account: &str,
) -> Option<AccountSummary> {
    // A model of no pool's prefix: AGY's `Gemini Models`, as `ap status --quota` reads it.
    routed_summary(snapshot, runtime, "", account)
}

/// [`account_summary`] on the windows a route of `model` reads ([`routed_window`]).
fn routed_summary(
    snapshot: &Value,
    runtime: &str,
    model: &str,
    account: &str,
) -> Option<AccountSummary> {
    let row = account_row(snapshot, runtime, account)?;
    let windows = row["windows"].as_array()?;
    let mut routed = Vec::new();
    let mut best: Option<(f64, Option<String>, Option<String>, String)> = None;
    for w in windows {
        if !routed_window(runtime, model, w)? {
            continue;
        }
        let pool = w["pool"].as_str().map(str::to_owned);
        let limit_id = w["limit_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let window = w["window"].as_str().unwrap_or("-").to_owned();
        let raw_pct = if w["disabled"] == true {
            None
        } else {
            w["remaining_percent"].as_f64()
        };
        let resets_at = w["resets_at"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        routed.push(RoutedWindow {
            pool,
            limit_id: limit_id.clone(),
            window: window.clone(),
            remaining_percent: raw_pct,
            resets_at: resets_at.clone(),
            duration_minutes: w["duration_minutes"].as_u64(),
        });
        let candidate_pct = match runtime {
            "agy" | "codex" => Some(if w["disabled"] == true {
                0.0
            } else {
                w["remaining_percent"].as_f64().unwrap_or(0.0)
            }),
            "claude" => raw_pct,
            _ => None,
        };
        let Some(pct) = candidate_pct else {
            continue;
        };
        let beats = match &best {
            None => true,
            Some((best_pct, best_reset, best_limit, best_window)) => {
                match pct.total_cmp(best_pct) {
                    std::cmp::Ordering::Less => true,
                    std::cmp::Ordering::Greater => false,
                    std::cmp::Ordering::Equal => {
                        (
                            resets_at.is_none(),
                            resets_at.as_deref(),
                            limit_id.as_deref(),
                            window.as_str(),
                        ) < (
                            best_reset.is_none(),
                            best_reset.as_deref(),
                            best_limit.as_deref(),
                            best_window.as_str(),
                        )
                    }
                }
            }
        };
        if beats {
            best = Some((pct, resets_at, limit_id, window));
        }
    }
    best.map(|(min_pct, resets_at, _, _)| AccountSummary {
        min_pct,
        resets_at,
        windows: routed,
    })
}

/// [`account_summary`]'s minimum, as `ap status --quota` reads it (a route reads [`route_remaining`]).
#[cfg(test)]
fn account_remaining(snapshot: &Value, runtime: &str, account: &str) -> Option<f64> {
    account_summary(snapshot, runtime, account).map(|summary| summary.min_pct)
}

/// [`account_remaining`] for a route of `runtime` and `model`: an AGY account on the pool of its model.
fn route_remaining(snapshot: &Value, runtime: &str, model: &str, account: &str) -> Option<f64> {
    routed_summary(snapshot, runtime, model, account).map(|summary| summary.min_pct)
}

#[cfg(test)]
fn effort_rank(effort: &str) -> u8 {
    match effort {
        "low" => 1,
        "medium" => 2,
        "high" => 3,
        _ => 4,
    }
}

#[cfg(test)]
fn account_capacity(cfg: &QuotaRouting, account: &str) -> f64 {
    cfg.capacity.get(account).copied().unwrap_or(1.0)
}

/// Whether the row of `(runtime, account)` is a reading made now. A stale one or an observation of a past run can only
/// say that an account had room (`specs/ap/status.md` R60).
fn read_live(snapshot: &Value, runtime: &str, account: &str) -> bool {
    let status = account_row(snapshot, runtime, account).and_then(|row| row["status"].as_str());
    !matches!(status, Some("stale" | "observed"))
}

/// Sorts accounts with room: those with a live reading first, then by the room they have.
#[cfg(test)]
fn most_room_first(snapshot: &Value, runtime: &str, accounts: &mut [(String, f64)]) {
    accounts.sort_by(|a, b| {
        let live = |account: &str| read_live(snapshot, runtime, account);
        live(&b.0)
            .cmp(&live(&a.0))
            .then_with(|| b.1.total_cmp(&a.1))
    });
}

/// Whether a cross-family look of `model` may run on `(runtime, account)`: the account is measured with room, and by a
/// live reading unless no account of the model has a live reading with room (`specs/ap/policy.md` R22).
pub(crate) fn review_account_ready(
    policy: &Value,
    cfg: &QuotaRouting,
    snapshot: &Value,
    runtime: &str,
    model: &str,
    account: &str,
) -> bool {
    let room = |rt: &str, a: &str| route_measured_healthy(cfg, snapshot, rt, model, a);
    let others = review_model_accounts(policy, cfg, model);
    room(runtime, account)
        && (read_live(snapshot, runtime, account)
            || !others
                .iter()
                .any(|(rt, a)| read_live(snapshot, rt, a) && room(rt, a)))
}

#[cfg(test)]
fn order_route_accounts(
    cfg: &QuotaRouting,
    snapshot: &Value,
    runtime: &str,
    model: &str,
    accounts: &[String],
) -> Vec<String> {
    let mut ok = Vec::new();
    let mut unmeasured = Vec::new();
    let mut short = Vec::new();
    for account in accounts {
        match route_remaining(snapshot, runtime, model, account) {
            Some(remaining) if remaining >= cfg.min_remaining_percent => {
                ok.push((account.clone(), remaining * account_capacity(cfg, account)));
            }
            None => unmeasured.push(account.clone()),
            Some(_) => short.push(account.clone()),
        }
    }
    most_room_first(snapshot, runtime, &mut ok);
    ok.into_iter()
        .map(|(account, _)| account)
        .chain(unmeasured)
        .chain(short)
        .collect()
}

/// The route of [`route_with_room`]: on live readings alone when they give one, else on every reading. Without any, a
/// strict cross-family look fails closed (`cross_family_unavailable`) and any other keeps the requested route.
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "route selection inputs: policy, config, snapshot, role, request, allowed models, strictness, bar filter"
)]
fn select_route_inner(
    policy: &Value,
    cfg: &QuotaRouting,
    snapshot: &Value,
    role: &str,
    requested: &SelectedRoute,
    allowed_models: Option<&[Value]>,
    strict_cross_family: bool,
    barred: impl Fn(&RouteCandidate) -> bool,
) -> Result<SelectedRoute, Failure> {
    for live_only in [true, false] {
        let route = route_with_room(
            policy,
            cfg,
            snapshot,
            role,
            requested,
            allowed_models,
            strict_cross_family,
            live_only,
            &barred,
        )?;
        if let Some(route) = route {
            return Ok(route);
        }
    }
    if strict_cross_family {
        return Err(fail(
            "cross_family_unavailable",
            "verifier",
            json!({
                "reason": "no_healthy_cross_family_candidate",
                "requested_runtime": requested.runtime,
                "requested_model": requested.model,
            }),
        ));
    }
    let mut route = requested.clone();
    if matches!(requested.runtime.as_str(), "agy" | "codex") {
        route.accounts = order_route_accounts(
            cfg,
            snapshot,
            &requested.runtime,
            &requested.model,
            &requested.accounts,
        );
    }
    Ok(route)
}

/// Keep the requested route while it has quota; only when it is short, pick the eligible candidate and
/// account with the most quota (`specs/ap/policy.md` R22). When `strict_cross_family` is true (a
/// reviewer/verifier lookup under `routing.cross_family == true`), unmeasured accounts do NOT bypass
/// `short` and returned `accounts` exclude all unmeasured and short accounts. With `live_only`, a
/// reading that is not live gives no room to a strict look or to a candidate. `None` when nothing has room.
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "route selection inputs: policy, config, snapshot, role, request, allowed models, strictness, live readings only, bar filter"
)]
fn route_with_room(
    policy: &Value,
    cfg: &QuotaRouting,
    snapshot: &Value,
    role: &str,
    requested: &SelectedRoute,
    allowed_models: Option<&[Value]>,
    strict_cross_family: bool,
    live_only: bool,
    barred: impl Fn(&RouteCandidate) -> bool,
) -> Result<Option<SelectedRoute>, Failure> {
    let counts = |runtime: &str, account: &str| !live_only || read_live(snapshot, runtime, account);
    if !matches!(requested.runtime.as_str(), "claude" | "agy" | "codex") {
        if strict_cross_family {
            return Err(fail(
                "cross_family_unavailable",
                "verifier",
                json!({
                    "reason": "unsupported_runtime",
                    "runtime": requested.runtime,
                }),
            ));
        }
        return Ok(Some(requested.clone()));
    }
    let Some(candidates) = tier_for(cfg, role, &requested.runtime, &requested.model) else {
        if strict_cross_family {
            return Err(fail(
                "cross_family_unavailable",
                "verifier",
                json!({
                    "reason": "tier_unavailable",
                    "runtime": requested.runtime,
                    "model": requested.model,
                }),
            ));
        }
        return Ok(Some(requested.clone()));
    };
    let own = RouteCandidate {
        runtime: requested.runtime.clone(),
        model: requested.model.clone(),
        effort: requested.effort.clone(),
    };
    let eligible = allowed_models
        .is_none_or(|models| models.iter().any(|m| m == requested.model.as_str()))
        && !barred(&own);
    if eligible {
        let measured_list: Vec<(String, Option<f64>)> = requested
            .accounts
            .iter()
            .map(|a| {
                let pct = if strict_cross_family {
                    (counts(&requested.runtime, a)
                        && route_measured_healthy(
                            cfg,
                            snapshot,
                            &requested.runtime,
                            &requested.model,
                            a,
                        ))
                    .then(|| route_remaining(snapshot, &requested.runtime, &requested.model, a))
                    .flatten()
                } else {
                    route_remaining(snapshot, &requested.runtime, &requested.model, a)
                };
                (a.clone(), pct)
            })
            .collect();
        let short = if strict_cross_family {
            measured_list.is_empty()
                || measured_list
                    .iter()
                    .all(|(_, r)| r.is_none_or(|r| r < cfg.min_remaining_percent))
        } else {
            !measured_list.is_empty()
                && measured_list
                    .iter()
                    .all(|(_, r)| r.is_some_and(|r| r < cfg.min_remaining_percent))
        };
        if !short {
            // Enough quota: the requested route, its measured accounts with enough first (most capacity first).
            let mut ok: Vec<(String, f64)> = measured_list
                .iter()
                .filter_map(|(a, r)| {
                    r.filter(|r| *r >= cfg.min_remaining_percent)
                        .map(|r| (a.clone(), r * account_capacity(cfg, a)))
                })
                .collect();
            most_room_first(snapshot, &requested.runtime, &mut ok);
            let mut accounts: Vec<String> = ok.into_iter().map(|(a, _)| a).collect();
            if !strict_cross_family {
                // Then the unmeasured accounts, the short ones last.
                for (a, _) in measured_list.iter().filter(|(_, r)| r.is_none()) {
                    accounts.push(a.clone());
                }
                for (a, _) in &measured_list {
                    if !accounts.contains(a) {
                        accounts.push(a.clone());
                    }
                }
            }
            return Ok(Some(SelectedRoute {
                accounts,
                ..requested.clone()
            }));
        }
    }
    let mut best: Option<(f64, &RouteCandidate, String, Vec<String>)> = None;
    for candidate in candidates.iter().filter(|candidate| {
        allowed_models.is_none_or(|models| models.iter().any(|m| m == candidate.model.as_str()))
            && !barred(candidate)
    }) {
        let paths = route_accounts(policy, &candidate.runtime, &candidate.model, role);
        for account in &paths {
            if !counts(&candidate.runtime, account) {
                continue;
            }
            if strict_cross_family
                && !route_measured_healthy(
                    cfg,
                    snapshot,
                    &candidate.runtime,
                    &candidate.model,
                    account,
                )
            {
                continue;
            }
            let Some(remaining) =
                route_remaining(snapshot, &candidate.runtime, &candidate.model, account)
            else {
                continue;
            };
            if remaining < cfg.min_remaining_percent {
                continue;
            }
            let score = remaining * account_capacity(cfg, account);
            if best
                .as_ref()
                .is_none_or(|(best_score, ..)| score > *best_score)
            {
                best = Some((score, candidate, account.clone(), paths.clone()));
            }
        }
    }
    let Some((_, candidate, best_account, all_paths)) = best else {
        return Ok(None);
    };
    let requested_effort = requested.effort.as_str();
    let effort = match candidate.runtime.as_str() {
        "agy" => candidate.effort.clone(),
        "codex" => {
            if matches!(requested_effort, "low" | "medium" | "high")
                && effort_rank(requested_effort) < effort_rank(&candidate.effort)
            {
                requested_effort.to_owned()
            } else {
                candidate.effort.clone()
            }
        }
        _ => {
            if effort_rank(requested_effort) < effort_rank(&candidate.effort) {
                requested_effort.to_owned()
            } else {
                candidate.effort.clone()
            }
        }
    };
    let accounts = if candidate.runtime == "claude" {
        if strict_cross_family {
            let mut ok: Vec<(String, f64)> = all_paths
                .into_iter()
                .filter(|p| {
                    counts(&candidate.runtime, p)
                        && route_measured_healthy(
                            cfg,
                            snapshot,
                            &candidate.runtime,
                            &candidate.model,
                            p,
                        )
                })
                .filter_map(|p| {
                    route_remaining(snapshot, &candidate.runtime, &candidate.model, &p)
                        .map(|r| (p.clone(), r * account_capacity(cfg, &p)))
                })
                .collect();
            most_room_first(snapshot, &candidate.runtime, &mut ok);
            let mut ordered: Vec<String> = ok.into_iter().map(|(a, _)| a).collect();
            if !ordered.contains(&best_account) {
                ordered.insert(0, best_account);
            }
            ordered
        } else {
            let mut ordered = vec![best_account.clone()];
            for p in all_paths {
                if p != best_account {
                    ordered.push(p);
                }
            }
            ordered
        }
    } else {
        vec![best_account]
    };
    Ok(Some(SelectedRoute {
        runtime: candidate.runtime.clone(),
        model: candidate.model.clone(),
        effort,
        accounts,
    }))
}

#[cfg(test)]
fn select_route(
    policy: &Value,
    cfg: &QuotaRouting,
    snapshot: &Value,
    role: &str,
    requested: &SelectedRoute,
    allowed_models: Option<&[Value]>,
    barred: impl Fn(&RouteCandidate) -> bool,
) -> SelectedRoute {
    select_route_inner(
        policy,
        cfg,
        snapshot,
        role,
        requested,
        allowed_models,
        false,
        barred,
    )
    .unwrap_or_else(|_| requested.clone())
}

/// Validate quota routing before reading live bars or probing quota. `implementer_kind` is set only
/// for a unit's implementer. Its active bars come from the same findings as the dispatch pass.
/// `avoid` are the runtimes of the work a look judges (a unit's implementers and fixers as they ran, a page's
/// writers): no candidate of those runtimes is selected, so a look stays cross-family (`specs/ap/policy.md` R22).
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "a route's inputs: the host, the policy, the store, the role, the request and three filters"
)]
fn select_live_route(
    s: &mut impl System,
    policy: &Value,
    store: Option<&str>,
    role: &str,
    requested: &SelectedRoute,
    implementer_kind: Option<&str>,
    allowed_models: Option<&[Value]>,
    avoid: &[String],
) -> Result<SelectedRoute, Failure> {
    let avoid = Avoid {
        runtimes: avoid,
        family: None,
    };
    select_judged_route(
        s,
        policy,
        store,
        role,
        requested,
        implementer_kind,
        implementer_kind == Some("schema"),
        allowed_models,
        &avoid,
    )
    .map(|live| live.route)
}

/// What a look avoids: the runtimes of the work it judges, and that work's model family `F` as the caller knows it
/// (`None` for a writer or an implementer, whose `avoid` is empty).
#[cfg(test)]
pub(crate) struct Avoid<'a> {
    pub runtimes: &'a [String],
    pub family: Option<&'a str>,
}

/// Whether every configured `agy` author route in `policy` and `cfg` (`quota_routing.tiers.{large,medium}`,
/// `routing.map.*.{small,large}.implementer`, and `writer{,.small,.large}`) belongs to the `google` model family.
/// When true and every avoided runtime is `agy`, no earlier `agy` author/fixer/writer stage could have run a
/// non-`google` family.
#[cfg(test)]
pub(crate) fn agy_authors_pure_google(policy: &Value, cfg: &QuotaRouting) -> bool {
    for tier_name in ["large", "medium"] {
        if let Some(entries) = cfg.tiers.get(tier_name)
            && entries
                .iter()
                .any(|c| c.runtime == "agy" && crate::review::family_of(&c.model) != Some("google"))
        {
            return false;
        }
    }
    if let Some(map_obj) = policy.pointer("/routing/map").and_then(Value::as_object) {
        for row in map_obj.values() {
            for size in ["small", "large"] {
                if let Some(imp) = row
                    .get(size)
                    .and_then(|s| s.get("implementer"))
                    .and_then(Value::as_array)
                    && imp.first().and_then(Value::as_str) == Some("agy")
                    && imp
                        .get(1)
                        .and_then(Value::as_str)
                        .and_then(crate::review::family_of)
                        != Some("google")
                {
                    return false;
                }
            }
        }
    }
    if let Some(w) = policy.get("writer").and_then(Value::as_object) {
        let top_rt = w.get("runtime").and_then(Value::as_str).unwrap_or("claude");
        if top_rt == "agy"
            && w.get("model")
                .and_then(Value::as_str)
                .and_then(crate::review::family_of)
                != Some("google")
        {
            return false;
        }
        for sub in ["small", "large"] {
            if let Some(sw) = w.get(sub).and_then(Value::as_object) {
                let rt = sw.get("runtime").and_then(Value::as_str).unwrap_or(top_rt);
                if rt == "agy"
                    && sw
                        .get("model")
                        .and_then(Value::as_str)
                        .and_then(crate::review::family_of)
                        != Some("google")
                {
                    return false;
                }
            }
        }
    }
    true
}

/// Shared predicate for multi-family `agy` cross-family verifier admission (`specs/ap/policy.md` R22): true ONLY
/// when `pure_agy_google` holds, `avoid.runtimes` is non-empty and consists solely of `"agy"`, `avoid.family` is
/// `Some("google")`, `candidate_runtime == "agy"`, and `candidate_model` has a known non-`"google"` family.
#[cfg(test)]
pub(crate) fn allows_multi_family_agy(
    pure_agy_google: bool,
    avoid: &Avoid<'_>,
    candidate_runtime: &str,
    candidate_model: &str,
) -> bool {
    pure_agy_google
        && candidate_runtime == "agy"
        && !avoid.runtimes.is_empty()
        && avoid.runtimes.iter().all(|r| r == "agy")
        && avoid.family == Some("google")
        && crate::review::family_of(candidate_model).is_some_and(|cand_fam| cand_fam != "google")
}

/// Whether a look refuses `route` (`specs/ap/policy.md` R22): any `agy` candidate whose model family is not `"google"`
/// (such as `agy/claude-opus-5-5-high`) is admitted ONLY when [`allows_multi_family_agy`] holds (pure-`google` `agy`
/// author configuration and history), blocking `[claude, codex]` -> `agy/claude-*` as well as `[claude, agy]` and
/// `[agy, claude]`; every other candidate fails closed on `avoid.runtimes` or matching `avoid.family`.
#[cfg(test)]
fn avoids(
    avoid: &Avoid<'_>,
    admitted: bool,
    pure_agy_google: bool,
    route: &RouteCandidate,
) -> bool {
    if admitted || (avoid.runtimes.is_empty() && avoid.family.is_none()) {
        return false;
    }
    if route.runtime == "agy" && crate::review::family_of(&route.model) != Some("google") {
        return !allows_multi_family_agy(pure_agy_google, avoid, &route.runtime, &route.model);
    }
    avoid.runtimes.contains(&route.runtime)
        || avoid
            .family
            .is_some_and(|f| crate::review::family_of(&route.model) == Some(f))
}

/// A selected route, and for a look on the family it judges whether that look was admitted.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LiveRoute {
    pub route: SelectedRoute,
    /// `None` when the route's family is not `Avoid::family` (or that is `None`); else `Some(admitted)`, admitted
    /// when every other family is short ([`others_short`]) on the snapshot the selection read.
    pub same_family: Option<bool>,
    /// What to say when the first account was chosen on a reading that is not live: whose, from when and why.
    pub not_live: Option<String>,
}

/// The sentence for a route whose first account has room only by a reading that is not live (R22).
#[cfg(test)]
fn not_live(snapshot: &Value, route: &SelectedRoute) -> Option<String> {
    let account = route.accounts.first()?;
    let row = account_row(snapshot, &route.runtime, account)?;
    let status = row["status"]
        .as_str()
        .filter(|_| !read_live(snapshot, &route.runtime, account))?;
    // An observation is as old as the run that made it, not as the search that found it.
    let windows = row["windows"].as_array().into_iter().flatten();
    let observed = windows.filter_map(|w| w["observed_at"].as_str()).min();
    let read = observed
        .or(row["read_at"].as_str())
        .unwrap_or("an unknown time");
    let why = row["reason"].as_str().unwrap_or("no live reading");
    Some(format!(
        "{} {} on {account}: no live account has room; its reading of {read} is {status} ({why})",
        route.runtime, route.model
    ))
}

/// Select a live route for a look that knows the family of the work it judges (`specs/ap/policy.md` R22): the
/// filter ([`avoids`]) refuses the static route and every candidate of `avoid.runtimes` or of the family
/// `avoid.family`, and under `routing.cross_family == true` NEVER lifts avoids via `others_short` and fails
/// closed (`cross_family_unavailable`) when `quota_routing` is absent, `tier_for` is `None`, or no eligible
/// measured cross-family candidate meets `min_remaining_percent`.
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "a route's inputs: the host, the policy, the store, the role, the request and three filters"
)]
pub(crate) fn select_judged_route(
    s: &mut impl System,
    policy: &Value,
    store: Option<&str>,
    role: &str,
    requested: &SelectedRoute,
    implementer_kind: Option<&str>,
    qualify_schema: bool,
    allowed_models: Option<&[Value]>,
    avoid: &Avoid<'_>,
) -> Result<LiveRoute, Failure> {
    select_judged_route_with_snapshot(
        s,
        policy,
        store,
        role,
        requested,
        implementer_kind,
        qualify_schema,
        allowed_models,
        avoid,
        None,
    )
}

/// [`select_judged_route`] reusing an already-probed `existing_snapshot` when supplied.
#[cfg(test)]
#[allow(
    clippy::too_many_arguments,
    reason = "a route's inputs: the host, the policy, the store, the role, the request, three filters, and optional snapshot"
)]
pub(crate) fn select_judged_route_with_snapshot(
    s: &mut impl System,
    policy: &Value,
    store: Option<&str>,
    role: &str,
    requested: &SelectedRoute,
    implementer_kind: Option<&str>,
    qualify_schema: bool,
    allowed_models: Option<&[Value]>,
    avoid: &Avoid<'_>,
    existing_snapshot: Option<&Value>,
) -> Result<LiveRoute, Failure> {
    let judged = |route: &SelectedRoute| {
        avoid
            .family
            .filter(|f| crate::review::family_of(&route.model) == Some(*f))
    };
    let cross = routing::cross_family(policy);
    if cross
        && !is_review_role(role)
        && requested.runtime == "agy"
        && crate::review::family_of(&requested.model) != Some("google")
    {
        return Err(fail(
            "verifier_same_family",
            "verifier",
            json!({"implementer": "agy"}),
        ));
    }
    let strict_cross_family =
        cross && is_review_role(role) && (avoid.family.is_some() || !avoid.runtimes.is_empty());
    let qualified = if qualify_schema {
        crate::policy::ontology(policy)?.filter(|q| !q.is_empty())
    } else {
        None
    };
    let Some(cfg) = config(policy)? else {
        if strict_cross_family {
            return Err(fail(
                "cross_family_unavailable",
                "verifier",
                json!({
                    "reason": "quota_routing_absent",
                    "avoid_family": avoid.family,
                    "avoid_runtimes": avoid.runtimes,
                }),
            ));
        }
        return Ok(LiveRoute {
            route: requested.clone(),
            same_family: judged(requested).map(|_| false),
            not_live: None,
        });
    };
    if !matches!(requested.runtime.as_str(), "claude" | "agy" | "codex")
        || tier_for(&cfg, role, &requested.runtime, &requested.model).is_none()
    {
        if strict_cross_family {
            return Err(fail(
                "cross_family_unavailable",
                "verifier",
                json!({
                    "reason": "tier_unavailable",
                    "runtime": requested.runtime,
                    "model": requested.model,
                }),
            ));
        }
        return Ok(LiveRoute {
            route: requested.clone(),
            same_family: judged(requested).map(|_| false),
            not_live: None,
        });
    }
    let bars = if let Some(kind) = implementer_kind
        && policy.get("routing").is_some()
    {
        Some((kind, routing::live_bars(s, store)?))
    } else {
        None
    };
    let owned_snapshot;
    let snapshot = match existing_snapshot {
        Some(snap) => snap,
        None => {
            owned_snapshot = report_with_store(s, policy, store);
            &owned_snapshot
        }
    };
    // Never lift avoids via others_short (fail-closed cross-family, specs/ap/policy.md R22).
    let admitted = false;
    let pure_agy_google = agy_authors_pure_google(policy, &cfg);
    let route = select_route_inner(
        policy,
        &cfg,
        snapshot,
        role,
        requested,
        allowed_models,
        strict_cross_family,
        |candidate| {
            avoids(avoid, admitted, pure_agy_google, candidate)
                || (cross
                    && !is_review_role(role)
                    && candidate.runtime == "agy"
                    && crate::review::family_of(&candidate.model) != Some("google"))
                || (strict_cross_family && crate::review::family_of(&candidate.model).is_none())
                || bars.as_ref().is_some_and(|(kind, keys)| {
                    keys.contains(&routing::bar_key(
                        &candidate.runtime,
                        &candidate.model,
                        kind,
                    ))
                })
                || qualified.as_ref().is_some_and(|q| {
                    !q.iter()
                        .any(|(c, m)| c == &candidate.runtime && m == &candidate.model)
                })
        },
    )?;
    let same_family = judged(&route).map(|_| false);
    let not_live = not_live(snapshot, &route);
    if let Some(said) = &not_live {
        let _ = writeln!(io::stderr(), "ap: route {said}");
    }
    Ok(LiveRoute {
        route,
        same_family,
        not_live,
    })
}

fn refusal(f: Failure) -> Value {
    json!({"error":{"code":f.code,"field":f.field,"detail":f.detail}})
}

pub(super) fn cli(text: bool) -> ExitCode {
    let (result, code) = match report(&mut Host) {
        Ok(value) if text => {
            let text = usage::text(&value, seconds(SystemTime::now()));
            (write!(io::stdout().lock(), "{text}"), 0)
        }
        Ok(value) => (writeln!(io::stdout().lock(), "{value}"), 0),
        Err(f) => {
            let value = refusal(f);
            (writeln!(io::stderr().lock(), "{value}"), 2)
        }
    };
    ExitCode::from(if result.is_ok() { code } else { 4 })
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ap/status.md#R55
    #[test]
    fn quota_lists_each_account_once_with_its_routes() {
        let policy = json!({"accounts": {
            "agy": ["/ag-a", "/ag-b"],
            "agy/implementer": ["/ag-a/"],
            "codex/gpt-test": ["/codex"],
            "claude/sonnet": ["/claude"],
            "claude/haiku": ["/claude"],
        }});
        let configured = accounts(&policy);
        assert_eq!(configured.len(), 4);
        assert_eq!(configured[&("agy", "/ag-a")], ["agy", "agy/implementer"]);
        assert_eq!(
            configured[&("claude", "/claude")],
            ["claude/haiku", "claude/sonnet"]
        );
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn live_quota_normalizes_windows_and_drops_unrelated_provider_data() {
        let agy = json!({"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[
            {"window":"weekly","remaining_fraction":0.75,"reset_time":"2027-01-01T00:00:00Z"},
            {"window":"5h","remaining_fraction":1,"disabled":true},
        ]}]}}});
        let codex = json!({"accountId":"internal-account-identifier","rateLimitsByLimitId":{"codex":{
            "primary":{"reset_at":"unused","usedPercent":17,"windowDurationMins":300,"resetsAt":1796564198},
            "secondary":{"usedPercent":15,"windowDurationMins":10080,"resetsAt":null},
        }}});
        let agy = agy_windows(&agy);
        assert_eq!(agy[0]["remaining_percent"], 75.0);
        assert_eq!(agy[0]["resets_at"], "2027-01-01T00:00:00Z");
        assert!(agy[1]["remaining_percent"].is_null());
        let codex = codex_windows(&codex);
        assert_eq!(codex[0]["remaining_percent"], 83.0);
        assert_eq!(codex[0]["duration_minutes"], 300);
        assert_eq!(codex[0]["resets_at"], "2026-12-06T13:36:38Z");
        assert!(codex[1]["resets_at"].is_null());
        assert!(codex.iter().all(|value| value.get("accountId").is_none()));
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn codex_reads_only_the_quota_reply_and_rejects_rpc_errors() {
        let (mut write, mut read) = UnixStream::pair().unwrap();
        write
            .write_all(b"{\"id\":1,\"result\":{}}\n{\"method\":\"unrelated\"}\n{\"id\":2,\"result\":{\"rateLimits\":{}}}\n")
            .unwrap();
        assert_eq!(codex_response(&mut read).unwrap(), json!({"rateLimits":{}}));
        write
            .write_all(b"{\"id\":2,\"error\":{\"message\":\"arbitrary response\"}}\n")
            .unwrap();
        assert_eq!(
            codex_response(&mut read).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    // spec: specs/ap/status.md#R57
    #[test]
    fn claude_keeps_the_newest_observation_for_each_window() {
        let run = |at: &str, windows: Value| {
            (
                at.to_owned(),
                json!({
                    "account": ".claude",
                    "ended_at": at,
                    "limit": json!({"windows": windows}).to_string(),
                }),
            )
        };
        let observed = claude_windows(vec![
            run(
                "2026-12-06T09:00:00Z",
                json!({"five_hour":{"utilization":0.9}}),
            ),
            run(
                "2026-12-06T08:00:00Z",
                json!({
                    "five_hour":{"utilization":0.5},
                    "seven_day":{"utilization":0.98,"resets_at":1796742000},
                }),
            ),
        ]);
        let windows = &observed[".claude"];
        assert_eq!(windows["five_hour"]["remaining_percent"], 10.0);
        assert_eq!(windows["five_hour"]["observed_at"], "2026-12-06T09:00:00Z");
        assert_eq!(windows["seven_day"]["resets_at"], "2026-12-08T15:00:00Z");
        assert_eq!(windows["seven_day"]["observed_at"], "2026-12-06T08:00:00Z");
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn agy_probe_keeps_generated_config_out_of_the_stage_template() {
        use std::os::unix::fs::PermissionsExt;
        struct Probe {
            template: PathBuf,
            home: Option<PathBuf>,
        }
        impl System for Probe {
            fn call(
                &mut self,
                program: &str,
                argv: &[String],
                _: &Value,
                _: u64,
            ) -> crate::host::Answer {
                assert_eq!(program, "env");
                let home = PathBuf::from(
                    argv.iter()
                        .find_map(|arg| arg.strip_prefix("HOME="))
                        .unwrap(),
                );
                assert_ne!(home, self.template);
                let token = home.join(".gemini").join(AGY_TOKEN);
                let meta = fs::symlink_metadata(&token).unwrap();
                assert!(meta.file_type().is_file());
                assert_eq!(meta.permissions().mode() & 0o777, 0o600);
                assert_eq!(fs::read_to_string(&token).unwrap(), "synthetic");
                fs::create_dir(home.join(".gemini/config")).unwrap();
                self.home = Some(home);
                Ok(crate::host::Reply {
                    success: true,
                    exit: Some(0),
                    bytes: vec![],
                    stdout: b"{}".to_vec(),
                })
            }
        }
        let mut probe = Probe {
            template: PathBuf::new(),
            home: None,
        };
        let root = std::env::temp_dir().join(format!(
            "ap-agy-template-test-{}",
            new_session_id(&probe).unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let template = ProbeHome(root);
        let token = template.0.join(".gemini").join(AGY_TOKEN);
        fs::create_dir_all(token.parent().unwrap()).unwrap();
        fs::write(&token, "synthetic").unwrap();
        probe.template = template.0.clone();
        assert_eq!(
            agy(&mut probe, template.0.to_str().unwrap(), "/usr/bin"),
            Some(json!({}))
        );
        assert!(!template.0.join(".gemini/config").exists());
        assert!(!probe.home.unwrap().exists());
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn a_home_that_an_ended_probe_left_behind_is_removed() {
        let dir = std::env::temp_dir().join(format!(
            "ap-left-homes-test-{}",
            new_session_id(&Host).unwrap()
        ));
        let dir = ProbeHome(dir);
        for name in ["ap-agy-quota-1", "ap-codex-quota-2", "another-3"] {
            fs::create_dir_all(dir.0.join(name)).unwrap();
            fs::write(dir.0.join(name).join("sign-in"), "synthetic").unwrap();
        }
        let left = || {
            let entries = fs::read_dir(&dir.0).unwrap();
            entries.map(|e| e.unwrap().file_name()).collect::<Vec<_>>()
        };
        // A home of a probe that may still run stays.
        remove_left_homes(&dir.0, SystemTime::now());
        assert_eq!(left().len(), 3);
        remove_left_homes(&dir.0, SystemTime::now() + Duration::from_secs(3_600));
        assert_eq!(left(), ["another-3"]);
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn codex_probe_isolates_state_from_the_stage_template() {
        struct Probe {
            template: PathBuf,
            home: Option<PathBuf>,
            stdin: Option<File>,
        }
        impl System for Probe {
            fn call(&mut self, _: &str, _: &[String], _: &Value, _: u64) -> crate::host::Answer {
                unreachable!()
            }
            fn launch(
                &mut self,
                argv: &[String],
                env: &[(String, String)],
                _: &str,
                files: [File; 3],
            ) -> io::Result<std::process::Child> {
                let [stdin, mut stdout, _] = files;
                assert_eq!(
                    argv,
                    &args(&["codex", "app-server", "--listen", "stdio://"])
                );
                let codex_home = PathBuf::from(
                    env.iter()
                        .find_map(|(k, v)| (k == "CODEX_HOME").then_some(v.as_str()))
                        .unwrap(),
                );
                let home = PathBuf::from(
                    env.iter()
                        .find_map(|(k, v)| (k == "HOME").then_some(v.as_str()))
                        .unwrap(),
                );
                assert_eq!(codex_home, home);
                assert_ne!(codex_home, self.template);
                // A renewed sign-in must reach the account, so the file is a link to the account's own.
                let auth = codex_home.join("auth.json");
                assert_eq!(
                    fs::read_link(&auth).unwrap(),
                    fs::canonicalize(self.template.join("auth.json")).unwrap()
                );
                assert_eq!(
                    fs::read_to_string(&auth).unwrap(),
                    "{\"auth_mode\":\"chatgpt\"}"
                );
                fs::write(codex_home.join("state_5.sqlite"), b"sqlite").unwrap();
                stdout
                    .write_all(b"{\"id\":2,\"result\":{\"rateLimits\":{}}}\n")
                    .unwrap();
                self.stdin = Some(stdin);
                self.home = Some(codex_home);
                std::process::Command::new("true").spawn()
            }
        }
        let mut probe = Probe {
            template: PathBuf::new(),
            home: None,
            stdin: None,
        };
        let root = std::env::temp_dir().join(format!(
            "ap-codex-template-test-{}",
            new_session_id(&probe).unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let template = ProbeHome(root);
        probe.template = template.0.clone();
        assert_eq!(
            codex(&mut probe, template.0.to_str().unwrap(), "/usr/bin")
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        fs::write(template.0.join("auth.json"), "{\"auth_mode\":\"chatgpt\"}").unwrap();
        assert_eq!(
            codex(&mut probe, template.0.to_str().unwrap(), "/usr/bin").unwrap(),
            json!({"rateLimits": {}})
        );
        assert!(!template.0.join("state_5.sqlite").exists());
        assert!(!probe.home.unwrap().exists());
    }

    // spec: specs/ap/status.md#R57
    #[test]
    fn claude_windows_of_the_usage_endpoint_are_what_is_left_with_their_reset() {
        let body = json!({
            "five_hour": {"utilization": 81.0, "resets_at": "2026-12-22T04:30:00.123+00:00"},
            "seven_day": {"utilization": 10.0, "resets_at": null},
            "seven_day_opus": {"utilization": null, "resets_at": null},
        });
        assert_eq!(
            claude_live_windows(&body),
            [
                json!({"window": "five_hour", "remaining_percent": 19.0, "resets_at": "2026-12-22T04:30:00Z"}),
                json!({"window": "seven_day", "remaining_percent": 90.0, "resets_at": null}),
            ]
        );
    }

    // spec: specs/ap/status.md#R57
    #[test]
    fn an_expired_claude_sign_in_makes_no_request_and_is_never_shown() {
        let dir = std::env::temp_dir().join(format!(
            "ap-claude-usage-test-{}",
            new_session_id(&Host).unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        let dir = ProbeHome(dir);
        let sign_in = dir.0.join(".credentials.json");
        for body in [
            r#"{"claudeAiOauth":{"accessToken":"synthetic-token","expiresAt":1000}}"#,
            "{}",
        ] {
            fs::write(&sign_in, body).unwrap();
            assert_eq!(
                claude(&mut Host, dir.0.to_str().unwrap()),
                Err(usage::SIGN_IN_EXPIRED)
            );
        }
        fs::write(&sign_in, "synthetic-token, not JSON").unwrap();
        let out = std::process::Command::new("python3")
            .args(["-I", "-c", CLAUDE_USAGE])
            .arg(&sign_in)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    }

    /// A host with a usage file, one Claude account that has a sign-in, and a usage endpoint that answers `answer`.
    struct Shared {
        dir: ProbeHome,
        now: u64,
        answer: Result<f64, i32>,
        reads: usize,
        searches: usize,
    }

    impl System for Shared {
        fn call(&mut self, program: &str, _: &[String], _: &Value, _: u64) -> crate::host::Answer {
            let (exit, body) = if program == "python3" {
                self.reads += 1;
                match self.answer {
                    Ok(used) => (
                        0,
                        json!({"five_hour": {"utilization": used, "resets_at": stamp(at(NOW + 7_200))}}),
                    ),
                    Err(exit) => (exit, Value::Null),
                }
            } else {
                assert_eq!(program, "ont");
                self.searches += 1;
                let run = claude_run(
                    "account",
                    NOW - 600,
                    json!({"seven_day": {"utilization": 0.5, "resets_at": NOW + 90_000}}),
                );
                let fields: serde_json::Map<String, Value> = run
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                    .collect();
                let objects = json!([{"id": {"native_key": "run"}, "head": {"fields": fields}}]);
                let basis = json!({"qualified": true});
                let result = json!({"basis": basis, "objects": objects});
                (0, json!({"status": "ok", "result": result}))
            };
            Ok(crate::host::Reply {
                success: exit == 0,
                exit: Some(exit),
                bytes: body.to_string().into_bytes(),
                stdout: body.to_string().into_bytes(),
            })
        }
        fn wall(&self) -> SystemTime {
            at(self.now)
        }
        fn usage_file(&self) -> Option<PathBuf> {
            Some(self.dir.0.join("usage.json"))
        }
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn one_reading_serves_every_caller_and_a_failed_read_leaves_it_named_stale() {
        let dir =
            std::env::temp_dir().join(format!("ap-usage-test-{}", new_session_id(&Host).unwrap()));
        let account = dir.join("account");
        fs::create_dir_all(&account).unwrap();
        fs::write(account.join(".credentials.json"), "synthetic").unwrap();
        let policy = json!({"accounts": {"claude": [account]}});
        let mut host = Shared {
            dir: ProbeHome(dir),
            now: NOW,
            answer: Ok(81.0),
            reads: 0,
            searches: 0,
        };
        let row = |host: &mut Shared| report_with_store(host, &policy, None)["accounts"][0].clone();

        let first = row(&mut host);
        assert_eq!(first["status"], "live", "{first}");
        assert_eq!(first["source"], "anthropic_usage");
        assert_eq!(first["windows"][0]["remaining_percent"], 19.0);
        assert!(first["windows"][0].get("samples").is_none(), "{first}");
        // Within two minutes every caller gets that reading, with the time it was made, and nothing is read.
        host.now = NOW + 119;
        host.answer = Ok(90.0);
        assert_eq!(row(&mut host), first);
        assert_eq!(host.reads, 1);
        // A minute later it is old and read again.
        host.now = NOW + 180;
        let second = row(&mut host);
        assert_eq!(second["windows"][0]["remaining_percent"], 10.0);
        assert_eq!(second["read_at"], stamp(at(NOW + 180)));

        // The endpoint asks to wait: the last good reading stands, never as live, and the next call does not ask again.
        host.now = NOW + 400;
        host.answer = Err(3);
        for _ in 0..2 {
            let stale = row(&mut host);
            assert_eq!(stale["status"], "stale", "{stale}");
            assert_eq!(stale["reason"], "rate_limited");
            assert_eq!(stale["read_at"], second["read_at"]);
            assert_eq!(stale["windows"], second["windows"]);
        }
        assert_eq!((host.reads, host.searches), (3, 0));

        // After an hour only the runs of the past are left, searched once per half hour.
        host.answer = Err(2);
        for minute in [70, 73, 76] {
            host.now = NOW + minute * 60;
            let observed = row(&mut host);
            assert_eq!(observed["status"], "observed", "{observed}");
            assert_eq!(observed["windows"][0]["remaining_percent"], 50.0);
        }
        assert_eq!((host.reads, host.searches), (6, 1));

        // The sign-in was renewed: live again. A damaged file costs one read and no more.
        host.answer = Ok(5.0);
        host.now += 180;
        assert_eq!(row(&mut host)["status"], "live");
        fs::write(host.usage_file().unwrap(), "{").unwrap();
        assert_eq!(row(&mut host)["status"], "live");
        assert_eq!(row(&mut host)["status"], "live");
        assert_eq!((host.reads, host.searches), (8, 1));
    }

    // spec: specs/ap/status.md#R60
    #[test]
    fn no_call_gives_a_stale_reading_that_is_an_hour_old() {
        let dir = std::env::temp_dir().join(format!(
            "ap-usage-hour-test-{}",
            new_session_id(&Host).unwrap()
        ));
        let account = dir.join("account");
        fs::create_dir_all(&account).unwrap();
        fs::write(account.join(".credentials.json"), "synthetic").unwrap();
        let policy = json!({"accounts": {"claude": [account]}});
        let mut host = Shared {
            dir: ProbeHome(dir),
            now: NOW,
            answer: Ok(10.0),
            reads: 0,
            searches: 0,
        };
        report_with_store(&mut host, &policy, None);
        host.answer = Err(1);
        // A caller every 30 seconds for two hours, so that a failure lands just before the hour.
        let mut stale = 0;
        for step in 1..240 {
            host.now = NOW + step * 30;
            let row = report_with_store(&mut host, &policy, None)["accounts"][0].clone();
            if row["status"] == "stale" {
                stale += 1;
                assert!(step * 30 < 3_600, "served after {} s: {row}", step * 30);
            }
        }
        assert_eq!(stale, 116);
        assert!(host.reads < 12, "{} reads", host.reads);
    }

    /// [`pooled_snapshot`] with the reading of each of `stale` made an hour's part ago.
    fn stale_snapshot(mut snapshot: Value, stale: &[&str]) -> Value {
        for row in snapshot["accounts"].as_array_mut().unwrap() {
            let old = stale.iter().any(|account| row["account"] == *account);
            row["status"] = json!(if old { "stale" } else { "live" });
            row["reason"] = json!(old.then_some("rate_limited"));
            row["read_at"] = json!("2026-12-11T14:10:00Z");
        }
        snapshot
    }

    fn routed(
        policy: &Value,
        snapshot: &Value,
        role: &str,
        requested: (&str, &str, &[&str]),
        avoid: &Avoid<'_>,
    ) -> Result<LiveRoute, Failure> {
        let requested = SelectedRoute {
            runtime: requested.0.into(),
            model: requested.1.into(),
            effort: "high".into(),
            accounts: requested.2.iter().map(|a| (*a).to_owned()).collect(),
        };
        select_judged_route_with_snapshot(
            &mut NoProbe,
            policy,
            None,
            role,
            &requested,
            None,
            false,
            None,
            avoid,
            Some(snapshot),
        )
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn a_strict_cross_family_look_takes_a_stale_account_only_when_no_live_one_has_room() {
        let mut policy = sample_quota_policy();
        policy["routing"] = json!({"cross_family": true});
        let runtimes = ["agy".to_owned()];
        let google = Avoid {
            runtimes: &runtimes,
            family: Some("google"),
        };
        let look = |snapshot: &Value| {
            routed(
                &policy,
                snapshot,
                "reviewer",
                ("claude", "opus", &["/claude-a"]),
                &google,
            )
        };
        // Claude reads 95 but stale, Codex 20 and live: the live one is taken although it has less.
        let codex = look(&stale_snapshot(
            pooled_snapshot(90.0, 90.0, 20.0, 95.0),
            &["/claude-a"],
        ));
        let codex = codex.unwrap();
        assert_eq!(codex.route.accounts, ["/codex-a"]);
        assert_eq!(codex.not_live, None);
        // The live one has no room: the stale one is all there is.
        let claude = look(&stale_snapshot(
            pooled_snapshot(90.0, 90.0, 5.0, 95.0),
            &["/claude-a"],
        ));
        let claude = claude.unwrap();
        assert_eq!(claude.route.accounts, ["/claude-a"]);
        assert_eq!(
            claude.not_live.unwrap(),
            "claude opus on /claude-a: no live account has room; its reading of 2026-12-11T14:10:00Z is stale (rate_limited)"
        );
        // A stale reading without room is no room.
        let none = look(&stale_snapshot(
            pooled_snapshot(90.0, 90.0, 5.0, 5.0),
            &["/claude-a"],
        ));
        assert_eq!(none.unwrap_err().code, "cross_family_unavailable");
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn a_review_on_a_named_account_needs_a_live_reading_while_another_account_of_the_model_has_one()
    {
        let mut policy = sample_quota_policy();
        policy["accounts"]["claude"] = json!(["/claude-a", "/claude-b"]);
        let cfg = config(&policy).unwrap().unwrap();
        let ready = |stale: &[&str], other: f64, account: &str| {
            let mut snapshot = pooled_snapshot(90.0, 90.0, 90.0, 95.0);
            let mut b = snapshot["accounts"][3].clone();
            b["account"] = json!("/claude-b");
            b["windows"][0]["remaining_percent"] = json!(other);
            snapshot["accounts"].as_array_mut().unwrap().push(b);
            let snapshot = stale_snapshot(snapshot, stale);
            review_account_ready(&policy, &cfg, &snapshot, "claude", "opus", account)
        };
        assert!(!ready(&["/claude-a"], 50.0, "/claude-a"));
        assert!(ready(&["/claude-a"], 50.0, "/claude-b"));
        // The other account has no room, or its reading is stale too.
        assert!(ready(&["/claude-a"], 5.0, "/claude-a"));
        assert!(ready(&["/claude-a", "/claude-b"], 50.0, "/claude-a"));
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn an_author_route_puts_live_accounts_with_room_before_stale_ones() {
        let policy = sample_quota_policy();
        let free = Avoid {
            runtimes: &[],
            family: None,
        };
        let model = "gemini-4-neon-high";
        let route = |snapshot: &Value| {
            routed(
                &policy,
                snapshot,
                "implementer",
                ("agy", model, &["/agy-a", "/agy-b"]),
                &free,
            )
            .unwrap()
            .route
        };
        let mut snapshot = stale_snapshot(pooled_snapshot(90.0, 90.0, 50.0, 50.0), &["/agy-a"]);
        snapshot["accounts"][1]["windows"][0]["remaining_percent"] = json!(30.0);
        // /agy-a reads 80 but stale, /agy-b 30 and live.
        assert_eq!(route(&snapshot).accounts, ["/agy-b", "/agy-a"]);
        // The live account is spent: the stale one first, and the route is kept.
        snapshot["accounts"][1]["windows"][0]["remaining_percent"] = json!(1.0);
        assert_eq!(route(&snapshot).accounts, ["/agy-a", "/agy-b"]);
        // Both accounts of the route are spent: a live candidate with less room goes before a stale one with more.
        let spent = |stale: &[&str]| stale_snapshot(pooled_snapshot(1.0, 90.0, 95.0, 20.0), stale);
        assert_eq!(route(&spent(&["/codex-a"])).accounts, ["/claude-a"]);
        assert_eq!(
            route(&spent(&["/codex-a", "/claude-a"])).accounts,
            ["/codex-a"]
        );
    }

    // spec: specs/ap/status.md#R57
    #[test]
    fn claude_falls_back_to_single_window_when_windows_object_is_empty() {
        let observed = claude_windows(vec![(
            "2026-12-06T09:30:00Z".to_owned(),
            json!({
                "account": ".claude",
                "ended_at": "2026-12-06T09:30:00Z",
                "limit": json!({
                    "status": "rejected",
                    "kind": "five_hour",
                    "resets_at": 1796742000,
                    "windows": {}
                })
                .to_string(),
            }),
        )]);
        let windows = &observed[".claude"];
        assert_eq!(windows["five_hour"]["resets_at"], "2026-12-08T15:00:00Z");
        assert_eq!(windows["five_hour"]["observed_at"], "2026-12-06T09:30:00Z");
    }

    /// A store of Claude runs for [`report_with_store`], read at a fixed wall clock.
    struct Runs {
        runs: Vec<Value>,
        now: SystemTime,
    }

    impl System for Runs {
        fn call(
            &mut self,
            program: &str,
            _: &[String],
            input: &Value,
            _: u64,
        ) -> crate::host::Answer {
            assert_eq!(program, "ont");
            assert_eq!(input["object_type"], "run");
            let objects: Vec<Value> = self
                .runs
                .iter()
                .enumerate()
                .map(|(n, run)| {
                    let fields: serde_json::Map<String, Value> = run
                        .as_object()
                        .unwrap()
                        .iter()
                        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                        .collect();
                    json!({"id": {"native_key": format!("run-{n}")}, "head": {"fields": fields}})
                })
                .collect();
            let answer = json!({"status": "ok", "result": {
                "basis": {"qualified": true}, "objects": objects}});
            Ok(crate::host::Reply {
                success: true,
                exit: Some(0),
                bytes: answer.to_string().into_bytes(),
                stdout: vec![],
            })
        }
        fn wall(&self) -> SystemTime {
            self.now
        }
    }

    /// One Claude run of `account` ended at `ended` (seconds) with `windows` of `{utilization, resets_at}`.
    fn claude_run(account: &str, ended: u64, windows: Value) -> Value {
        json!({"runtime": "claude", "account": account,
            "started_at": stamp(UNIX_EPOCH + Duration::from_secs(ended - 60)),
            "ended_at": stamp(UNIX_EPOCH + Duration::from_secs(ended)),
            "limit": json!({"windows": windows}).to_string()})
    }

    const NOW: u64 = 1_797_000_000; // 2026-12-11T13:20:00Z

    // spec: specs/ap/status.md#R57
    #[test]
    fn a_pc_stage_claude_run_is_observed_for_the_claude_account() {
        let policy = json!({"accounts": {"claude/opus": ["/invented/.claude"], "claude/sonnet": ["/invented/.claude/"]}});
        let mut host = Runs {
            runs: vec![
                // The account's own run, older: its seven_day reading gives way to the PC's newer one.
                claude_run(
                    ".claude",
                    NOW - 7_200,
                    json!({
                    "seven_day": {"utilization": 0.72, "resets_at": NOW + 300_000},
                    "five_hour": {"utilization": 0.10, "resets_at": NOW + 3_600}}),
                ),
                claude_run(
                    "pc-stages",
                    NOW - 600,
                    json!({
                    "seven_day": {"utilization": 0.83, "resets_at": NOW + 300_000}}),
                ),
            ],
            now: UNIX_EPOCH + Duration::from_secs(NOW),
        };
        let report = report_with_store(&mut host, &policy, Some("/test/store"));
        let row = &report["accounts"][0];
        assert_eq!(row["status"], "observed", "{row}");
        assert!(row["reason"].is_null());
        let windows = row["windows"].as_array().unwrap();
        let seven = windows.iter().find(|w| w["window"] == "seven_day").unwrap();
        assert_eq!(seven["remaining_percent"].as_f64().unwrap().round(), 17.0);
        assert_eq!(
            seven["observed_at"],
            stamp(UNIX_EPOCH + Duration::from_secs(NOW - 600))
        );
        let five = windows.iter().find(|w| w["window"] == "five_hour").unwrap();
        assert_eq!(
            five["observed_at"],
            stamp(UNIX_EPOCH + Duration::from_secs(NOW - 7_200))
        );

        // Only the PC's runs since: the account still reads observed, `observed_at` the run's `ended_at`.
        host.runs.remove(0);
        let report = report_with_store(&mut host, &policy, Some("/test/store"));
        let row = &report["accounts"][0];
        assert_eq!(row["status"], "observed", "{row}");
        assert_eq!(row["windows"].as_array().unwrap().len(), 1);
        assert_eq!(
            row["windows"][0]["observed_at"],
            stamp(UNIX_EPOCH + Duration::from_secs(NOW - 600))
        );

        // With two Claude account directories the PC's runs match neither.
        let two = json!({"accounts": {"claude/opus": ["/invented/.claude"], "claude/sonnet": ["/invented/.claude-b"]}});
        let report = report_with_store(&mut host, &two, Some("/test/store"));
        for row in report["accounts"].as_array().unwrap() {
            assert_eq!(row["status"], "unavailable", "{row}");
            assert_eq!(row["reason"], "ambiguous_account", "{row}");
        }

        // A policy account whose basename begins `pc-` keeps its own runs only.
        let named = json!({"accounts": {"claude": ["/invented/pc-stages"]}});
        let report = report_with_store(&mut host, &named, Some("/test/store"));
        assert_eq!(report["accounts"][0]["status"], "observed");
    }

    // spec: specs/ap/status.md#R57
    #[test]
    fn a_window_whose_reset_has_passed_is_dropped() {
        let policy = json!({"accounts": {"claude": ["/invented/.claude"]}});
        let mut host = Runs {
            runs: vec![claude_run(
                ".claude",
                NOW - 600,
                json!({
                "seven_day": {"utilization": 0.83, "resets_at": NOW - 1},
                "seven_day_sonnet": {"utilization": 0.20, "resets_at": NOW},
                "five_hour": {"utilization": 0.10, "resets_at": NOW + 3_600}}),
            )],
            now: UNIX_EPOCH + Duration::from_secs(NOW),
        };
        let report = report_with_store(&mut host, &policy, Some("/test/store"));
        let row = &report["accounts"][0];
        assert_eq!(row["status"], "observed", "{row}");
        let names: Vec<_> = row["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["window"].clone())
            .collect();
        // A reset before or at the read time is dropped, never carried.
        assert_eq!(names, [json!("five_hour")]);

        // Every window reset since: the account is unavailable, `reset_passed`.
        host.now = UNIX_EPOCH + Duration::from_secs(NOW + 3_600);
        let report = report_with_store(&mut host, &policy, Some("/test/store"));
        let row = &report["accounts"][0];
        assert_eq!(row["status"], "unavailable", "{row}");
        assert_eq!(row["reason"], "reset_passed");
        assert_eq!(row["windows"], json!([]));

        // Every runtime's row: a live window without a reset stays, a passed one goes.
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/a", "status": "live", "reason": null, "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 10.0, "resets_at": stamp(UNIX_EPOCH + Duration::from_secs(NOW))},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 50.0, "resets_at": null}]},
            {"runtime": "codex", "account": "/c", "status": "live", "reason": null, "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 1.0, "resets_at": "2026-12-01T00:00:00Z"}]}
        ]});
        let dropped = drop_passed(&snapshot, UNIX_EPOCH + Duration::from_secs(NOW));
        assert_eq!(dropped["accounts"][0]["status"], "live");
        assert_eq!(
            dropped["accounts"][0]["windows"].as_array().unwrap().len(),
            1
        );
        assert_eq!(account_remaining(&dropped, "agy", "/a"), Some(50.0));
        assert_eq!(dropped["accounts"][1]["status"], "unavailable");
        assert_eq!(dropped["accounts"][1]["reason"], "reset_passed");
        assert_eq!(account_remaining(&dropped, "codex", "/c"), None);
    }

    // spec: specs/ap/status.md#R57
    #[test]
    fn claude_lookback_preserves_unexpired_seven_day_past_six_hours() {
        let policy = json!({"accounts": {"claude": ["/invented/.claude"]}});
        // SCN-03: 10h-old observation with seven_day still valid (9% remaining, resets +72h) and expired five_hour (-4h).
        let ten_h_ago = NOW - 10 * 3600;
        let mut host = Runs {
            runs: vec![claude_run(
                ".claude",
                ten_h_ago,
                json!({
                    "seven_day": {"utilization": 0.91, "resets_at": NOW + 72 * 3600},
                    "five_hour": {"utilization": 0.40, "resets_at": NOW - 4 * 3600}
                }),
            )],
            now: UNIX_EPOCH + Duration::from_secs(NOW),
        };
        let report = report_with_store(&mut host, &policy, Some("/test/store"));
        let row = &report["accounts"][0];
        assert_eq!(row["status"], "observed", "{row}");
        assert!(row["reason"].is_null());
        let windows = row["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1, "{row}");
        assert_eq!(windows[0]["window"], "seven_day");
        assert_eq!(
            windows[0]["remaining_percent"].as_f64().unwrap().round(),
            9.0
        );
        assert_eq!(windows[0]["observation_age_seconds"], 10 * 3600);
        assert_eq!(windows[0]["stale_window_fallback"], true);

        // Once even seven_day passes reset, emit reset_assumed_ready: true so pickers can probe once.
        host.now = UNIX_EPOCH + Duration::from_secs(NOW + 73 * 3600);
        let report = report_with_store(&mut host, &policy, Some("/test/store"));
        let row = &report["accounts"][0];
        assert_eq!(row["status"], "unavailable", "{row}");
        assert_eq!(row["reason"], "reset_passed");
        assert_eq!(row["reset_assumed_ready"], true);
    }

    // spec: specs/ap/status.md#R22
    #[test]
    fn quota_refusal_json_includes_detail() {
        let f = Failure {
            code: "policy_invalid",
            field: "policy".into(),
            detail: json!("bad accounts"),
        };
        assert_eq!(
            refusal(f),
            json!({"error":{"code":"policy_invalid","field":"policy","detail":"bad accounts"}})
        );
    }

    fn sample_quota_policy() -> Value {
        json!({
            "models": {
                "allowed": [
                    "gemini-4-neon-high",
                    "gemini-4-hydrogen-high",
                    "gpt-6.2-sol",
                    "gpt-6.1-terra",
                    "opus",
                    "sonnet"
                ],
                "never": []
            },
            "accounts": {
                "agy": ["/agy-a", "/agy-b"],
                "codex": ["/codex-a"],
                "claude": ["/claude-a"]
            },
            "quota_routing": {
                "min_remaining_percent": 10,
                "tiers": {
                    "large": [
                        {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
                        {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"},
                        {"runtime": "claude", "model": "opus", "effort": "high"}
                    ],
                    "medium": [
                        {"runtime": "agy", "model": "gemini-4-hydrogen-high", "effort": "high"},
                        {"runtime": "codex", "model": "gpt-6.1-terra", "effort": "high"},
                        {"runtime": "claude", "model": "sonnet", "effort": "high"}
                    ]
                }
            }
        })
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn quota_routing_policy_validation_accepts_valid_and_rejects_bad_shapes() {
        let valid = sample_quota_policy();
        let parsed = config(&valid).expect("valid quota_routing").expect("some");
        assert_eq!(parsed.min_remaining_percent, 10.0);
        assert_eq!(parsed.tiers["large"].len(), 3);
        assert_eq!(parsed.tiers["medium"].len(), 3);

        // Invalid threshold > 100
        let mut bad_pct = valid.clone();
        bad_pct["quota_routing"]["min_remaining_percent"] = json!(150);
        let err = config(&bad_pct).unwrap_err();
        assert_eq!(err.code, "policy_invalid");
        assert!(err.detail.as_str().unwrap().starts_with("quota_routing"));

        // Unknown key
        let mut bad_key = valid.clone();
        bad_key["quota_routing"]["extra"] = json!(true);
        let err = config(&bad_key).unwrap_err();
        assert_eq!(err.code, "policy_invalid");
        assert!(err.detail.as_str().unwrap().starts_with("quota_routing"));

        // Disallowed model
        let mut bad_model = valid.clone();
        bad_model["quota_routing"]["tiers"]["large"][0]["model"] = json!("unknown-model");
        let err = config(&bad_model).unwrap_err();
        assert_eq!(err.code, "policy_invalid");
        assert!(err.detail.as_str().unwrap().starts_with("quota_routing"));

        // Invalid effort (xhigh on codex)
        let mut bad_effort = valid.clone();
        bad_effort["quota_routing"]["tiers"]["large"][1]["effort"] = json!("xhigh");
        let err = config(&bad_effort).unwrap_err();
        assert_eq!(err.code, "policy_invalid");
        assert!(err.detail.as_str().unwrap().starts_with("quota_routing"));
    }

    #[test]
    fn tier_for_medium_helium_reaches_claude_fallback_in_medium_tier() {
        let pol: Value = serde_json::from_slice(include_bytes!(
            "../../../../host/etc/agent-platform/policy.json"
        ))
        .expect("shipped policy parses");
        let cfg = config(&pol).expect("quota_routing valid").expect("some");
        let med =
            tier_for(&cfg, "implementer", "agy", "gemini-helium-medium").expect("medium tier");
        assert!(
            med.iter()
                .any(|c| c.runtime == "claude" && c.model == "opus" && c.effort == "medium"),
            "medium tier lacks claude opus medium fallback: {med:?}"
        );
        assert!(
            !med.iter().any(|c| c.model.starts_with("gpt-")),
            "medium tier must not list gpt-* models: {med:?}"
        );
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn quota_routing_split_review_tiers_validation_and_rejection() {
        let mut pol = sample_quota_policy();
        pol["quota_routing"]["tiers"]["review_large"] = json!([
            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"},
            {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"}
        ]);
        pol["quota_routing"]["tiers"]["review_medium"] = json!([
            {"runtime": "codex", "model": "gpt-6.1-terra", "effort": "medium"},
            {"runtime": "agy", "model": "gemini-4-hydrogen-high", "effort": "high"}
        ]);
        let parsed = config(&pol)
            .expect("split review tiers valid")
            .expect("some");
        assert_eq!(parsed.tiers["review_large"].len(), 2);
        assert_eq!(parsed.tiers["review_medium"].len(), 2);

        // Unknown tier key is strictly rejected.
        for bad_name in ["small", "review", "review_small", "reviewer_large"] {
            let mut bad = sample_quota_policy();
            bad["quota_routing"]["tiers"][bad_name] = json!([
                {"runtime": "claude", "model": "opus", "effort": "high"}
            ]);
            let err = config(&bad).unwrap_err();
            assert_eq!(
                (err.code, err.field.as_str()),
                ("policy_invalid", "policy"),
                "for tier {bad_name}"
            );
            assert_eq!(
                err.detail.as_str().unwrap(),
                format!(
                    "quota_routing.tiers.{bad_name} must be large, medium, review_large or review_medium"
                ),
                "for tier {bad_name}"
            );
        }

        // Empty array and disallowed model in review_large are rejected.
        let mut empty_review = pol.clone();
        empty_review["quota_routing"]["tiers"]["review_large"] = json!([]);
        let err = config(&empty_review).unwrap_err();
        assert_eq!(err.code, "policy_invalid");
        assert!(
            err.detail
                .as_str()
                .unwrap()
                .starts_with("quota_routing.tiers.review_large")
        );

        let mut bad_model = pol.clone();
        bad_model["quota_routing"]["tiers"]["review_medium"][0]["model"] = json!("unknown-model");
        let err = config(&bad_model).unwrap_err();
        assert_eq!(err.code, "policy_invalid");
        assert!(
            err.detail
                .as_str()
                .unwrap()
                .starts_with("quota_routing.tiers.review_medium[0].model")
        );

        // Invalid effort (xhigh) in review_large is rejected.
        let mut bad_effort = pol;
        bad_effort["quota_routing"]["tiers"]["review_large"][0]["effort"] = json!("xhigh");
        let err = config(&bad_effort).unwrap_err();
        assert_eq!(err.code, "policy_invalid");
        assert!(
            err.detail
                .as_str()
                .unwrap()
                .starts_with("quota_routing.tiers.review_large[0].effort")
        );
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn tier_for_distinguishes_review_and_non_review_when_split_tiers_present() {
        let mut pol = sample_quota_policy();
        pol["quota_routing"]["tiers"]["review_large"] = json!([
            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"},
            {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"}
        ]);
        pol["quota_routing"]["tiers"]["review_medium"] = json!([
            {"runtime": "codex", "model": "gpt-6.1-terra", "effort": "medium"},
            {"runtime": "agy", "model": "gemini-4-hydrogen-high", "effort": "high"}
        ]);
        let cfg = config(&pol).expect("valid").expect("some");

        // Reviewer requesting claude/opus (in large, not review_large) uses family fallback to review_large.
        let rev_large = tier_for(&cfg, "reviewer", "claude", "opus").expect("reviewer large tier");
        assert_eq!(rev_large.len(), 2);
        assert_eq!(rev_large[0].runtime, "codex");
        assert_eq!(rev_large[0].model, "gpt-6.2-sol");

        // Reviewer requesting claude/sonnet uses family fallback to review_medium.
        let rev_med = tier_for(&cfg, "reviewer", "claude", "sonnet").expect("reviewer medium tier");
        assert_eq!(rev_med.len(), 2);
        assert_eq!(rev_med[0].runtime, "codex");
        assert_eq!(rev_med[0].model, "gpt-6.1-terra");

        // Non-reviewer (implementer/writer) requesting claude/opus uses base large tier.
        let impl_large =
            tier_for(&cfg, "implementer", "claude", "opus").expect("implementer large tier");
        assert_eq!(impl_large.len(), 3);
        assert_eq!(impl_large[0].runtime, "agy");
        let writer_large = tier_for(&cfg, "writer", "claude", "opus").expect("writer large tier");
        assert_eq!(writer_large.len(), 3);

        // Legacy policy without review_* tiers falls back to large/medium for reviewer too.
        let legacy_cfg = config(&sample_quota_policy())
            .expect("valid")
            .expect("some");
        let legacy_rev =
            tier_for(&legacy_cfg, "reviewer", "claude", "opus").expect("legacy reviewer tier");
        assert_eq!(legacy_rev.len(), 3);
        assert_eq!(legacy_rev[0].runtime, "agy");

        // Partial split (only review_large): reviewer large uses review_large, reviewer medium falls back to medium.
        let mut partial = sample_quota_policy();
        partial["quota_routing"]["tiers"]["review_large"] = json!([
            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"}
        ]);
        let partial_cfg = config(&partial).expect("valid").expect("some");
        assert_eq!(
            tier_for(&partial_cfg, "reviewer", "claude", "opus")
                .expect("review_large")
                .len(),
            1
        );
        assert_eq!(
            tier_for(&partial_cfg, "reviewer", "claude", "sonnet")
                .expect("fallback medium")
                .len(),
            3
        );
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn select_route_uses_review_tiers_only_for_reviewer_role() {
        let mut pol = sample_quota_policy();
        pol["quota_routing"]["tiers"]["review_large"] = json!([
            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"}
        ]);
        let cfg = config(&pol).expect("valid").expect("some");
        let snap = json!({"accounts": [
            {"runtime": "claude", "account": "/claude-a", "windows": [
                {"window": "five_hour", "remaining_percent": 0.0}
            ]},
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 90.0, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 50.0}
            ]}
        ]});
        let req = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-a".into()],
        };
        // Reviewer picks from review_large (codex at 50%), not large (agy at 90%).
        let rev = select_route(&pol, &cfg, &snap, "reviewer", &req, None, |_| false);
        assert_eq!(rev.runtime, "codex");
        assert_eq!(rev.model, "gpt-6.2-sol");

        // Implementer picks from large (agy at 90%), not review_large.
        let imp = select_route(&pol, &cfg, &snap, "implementer", &req, None, |_| false);
        assert_eq!(imp.runtime, "agy");
        assert_eq!(imp.model, "gemini-4-neon-high");
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn quota_routing_capacity_rejects_bad_shapes_and_unknown_accounts() {
        let valid = sample_quota_policy();
        let bad_cases = [
            json!([]),
            json!(5),
            json!("five"),
            json!({"/unknown": 1}),
            json!({"/agy-a/": 5}),
            json!({"/agy-a": 0}),
            json!({"/agy-a": -1}),
            json!({"/agy-a": 100.1}),
            json!({"/agy-a": "5"}),
            json!({"/agy-a": true}),
        ];
        for bad in bad_cases {
            let mut p = valid.clone();
            p["quota_routing"]["capacity"] = bad.clone();
            let err = config(&p).unwrap_err();
            assert_eq!(
                (err.code, err.field.as_str()),
                ("policy_invalid", "policy"),
                "for {bad}"
            );
            assert!(
                err.detail
                    .as_str()
                    .unwrap()
                    .starts_with("quota_routing.capacity"),
                "unexpected detail '{}' for {bad}",
                err.detail
            );
        }
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn select_route_ranks_by_remaining_percent_times_capacity() {
        let mut policy = sample_quota_policy();
        policy["models"]["allowed"]
            .as_array_mut()
            .unwrap()
            .push(json!("claude-opus-5-5-high"));
        policy["quota_routing"]["tiers"]["large"] = json!([
            {"runtime": "agy", "model": "claude-opus-5-5-high", "effort": "high"},
            {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"}
        ]);

        // Without capacity, b (66.2%) comes before a (41.4%).
        let cfg_no_cap = config(&policy).unwrap().unwrap();
        let snap_0730 = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": 41.4, "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 0.0, "disabled": false}
            ]},
            {"runtime": "agy", "account": "/agy-b", "windows": [
                {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": 66.2, "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 92.7, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 33.0}
            ]},
            {"runtime": "claude", "account": "/claude-a", "windows": [
                {"window": "five_hour", "remaining_percent": 0.0}
            ]}
        ]});
        let kept_agy_claude = SelectedRoute {
            runtime: "agy".into(),
            model: "claude-opus-5-5-high".into(),
            effort: "high".into(),
            accounts: vec!["/agy-a".into(), "/agy-b".into()],
        };
        let r_no_cap = select_route(
            &policy,
            &cfg_no_cap,
            &snap_0730,
            "implementer",
            &kept_agy_claude,
            None,
            |_| false,
        );
        assert_eq!(r_no_cap.accounts, vec!["/agy-b", "/agy-a"]);

        // With capacity: a=5, b=1, codex-a=0.8.
        policy["quota_routing"]["capacity"] = json!({
            "/agy-a": 5,
            "/agy-b": 1,
            "/codex-a": 0.8
        });
        let cfg = config(&policy).unwrap().unwrap();

        // 1. Kept agy claude- lists a (41.4*5 = 207) before b (66.2*1 = 66.2).
        let r_kept = select_route(
            &policy,
            &cfg,
            &snap_0730,
            "implementer",
            &kept_agy_claude,
            None,
            |_| false,
        );
        assert_eq!(r_kept.accounts, vec!["/agy-a", "/agy-b"]);

        // 2. Short static route (opus barred) with only gemini (b 92.7*1) vs codex (33*0.8) picks agy b Gemini.
        let short_opus = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-a".into()],
        };
        let r_gemini_over_codex = select_route(
            &policy,
            &cfg,
            &snap_0730,
            "implementer",
            &short_opus,
            None,
            |c| c.model == "claude-opus-5-5-high",
        );
        assert_eq!(r_gemini_over_codex.runtime, "agy");
        assert_eq!(r_gemini_over_codex.model, "gemini-4-neon-high");
        assert_eq!(r_gemini_over_codex.accounts, vec!["/agy-b"]);

        // 3. Look 1 fallback: short static route with both agy claude- on a (41.4*5) and agy gemini on b (92.7*1)
        // picks a, while raw percent would pick b.
        let r_look1 = select_route(
            &policy,
            &cfg,
            &snap_0730,
            "implementer",
            &short_opus,
            None,
            |_| false,
        );
        assert_eq!(r_look1.runtime, "agy");
        assert_eq!(r_look1.model, "claude-opus-5-5-high");
        assert_eq!(r_look1.accounts, vec!["/agy-a"]);

        // 4. Under-floor account is skipped whatever its capacity.
        let snap_under_floor = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": 5.0, "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 0.0, "disabled": false}
            ]},
            {"runtime": "agy", "account": "/agy-b", "windows": [
                {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": 20.0, "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 0.0, "disabled": false}
            ]},
            {"runtime": "claude", "account": "/claude-a", "windows": [
                {"window": "five_hour", "remaining_percent": 0.0}
            ]}
        ]});
        let r_floor = select_route(
            &policy,
            &cfg,
            &snap_under_floor,
            "implementer",
            &short_opus,
            None,
            |c| c.runtime != "agy",
        );
        assert_eq!(r_floor.accounts, vec!["/agy-b"]);
    }

    // spec: specs/ap/policy.md#R5
    // spec: specs/ap/policy.md#R22
    #[test]
    fn quota_routing_rejects_never_listed_models_even_when_allowed() {
        for pattern in ["gpt-6.2-sol", "gpt-*-sol"] {
            let mut policy = sample_quota_policy();
            policy["models"]["never"] = json!([pattern]);
            let err = config(&policy).unwrap_err();
            assert_eq!((err.code, err.field.as_str()), ("policy_invalid", "policy"));
            assert_eq!(
                err.detail,
                "quota_routing.tiers.large[1].model matches models.never"
            );
        }
    }

    struct QuotaStore {
        reads: usize,
        available: bool,
    }

    impl System for QuotaStore {
        fn call(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            _: u64,
        ) -> crate::host::Answer {
            self.reads += 1;
            assert_eq!(program, "ont");
            assert_eq!(args, ["search", "--store", "/test/store"]);
            assert_eq!(input["object_type"], "run");
            assert_eq!(
                input["where"]["all"][0],
                json!({"eq": ["runtime", "claude"]})
            );
            if !self.available {
                return Err(error("process_failed", "ont"));
            }
            let answer = json!({"status": "ok", "result": {
                "basis": {"qualified": true}, "objects": [{
                    "id": {"native_key": "run-1"}, "head": {"fields": {
                        "account": {"kind": "value", "value": "claude-observed"},
                        "ended_at": {"kind": "value", "value": stamp(self.wall())},
                        "limit": {"kind": "value", "value": "{\"window\":\"five_hour\",\"utilization\":0.2}"}
                    }}
                }]
            }});
            Ok(crate::host::Reply {
                success: true,
                exit: Some(0),
                bytes: answer.to_string().into_bytes(),
                stdout: vec![],
            })
        }
    }

    /// A snapshot of R55 with one routed window for each `(runtime, account, window)`.
    fn short_snapshot(rows: &[(&str, &str, Value)]) -> Value {
        let accounts: Vec<Value> = rows
            .iter()
            .map(|(runtime, account, window)| {
                json!({"runtime": runtime, "account": account, "windows": [window]})
            })
            .collect();
        json!({ "accounts": accounts })
    }
    fn agy_window(pct: Value) -> Value {
        json!({"pool": "Gemini Models", "window": "5h", "remaining_percent": pct, "disabled": false})
    }
    fn codex_window(pct: Value) -> Value {
        json!({"pool": "codex", "window": "primary", "remaining_percent": pct})
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn others_short_holds_only_when_every_other_family_is_measured_short() {
        // The sample's minimum is 10; its other families for Anthropic are AGY (/agy-a, /agy-b) and Codex (/codex-a).
        let policy = sample_quota_policy();
        let all = |a: Value, b: Value, c: Value| {
            short_snapshot(&[
                ("agy", "/agy-a", agy_window(a)),
                ("agy", "/agy-b", agy_window(b)),
                ("codex", "/codex-a", codex_window(c)),
            ])
        };
        assert!(others_short(
            &policy,
            &all(json!(5.0), json!(3.0), json!(0.0)),
            "anthropic"
        ));
        // One account at the minimum is not short.
        assert!(!others_short(
            &policy,
            &all(json!(5.0), json!(10.0), json!(0.0)),
            "anthropic"
        ));
        // One account unmeasured: no row, or its only window null, disabled or negative.
        let no_codex = short_snapshot(&[
            ("agy", "/agy-a", agy_window(json!(5.0))),
            ("agy", "/agy-b", agy_window(json!(3.0))),
        ]);
        assert!(!others_short(&policy, &no_codex, "anthropic"));
        assert!(!others_short(
            &policy,
            &all(json!(5.0), json!(3.0), Value::Null),
            "anthropic"
        ));
        assert!(!others_short(
            &policy,
            &all(json!(5.0), json!(3.0), json!(-1.0)),
            "anthropic"
        ));
        let mut disabled = all(json!(5.0), json!(3.0), json!(0.0));
        disabled["accounts"][0]["windows"][0]["disabled"] = json!(true);
        assert!(!others_short(&policy, &disabled, "anthropic"));
        // A disabled or null window beside a measured one does not count: the account reads its measured window.
        let mut beside = all(json!(5.0), json!(3.0), json!(0.0));
        beside["accounts"][2]["windows"]
            .as_array_mut()
            .unwrap()
            .push(json!({"pool": "codex", "window": "secondary", "remaining_percent": null}));
        assert!(others_short(&policy, &beside, "anthropic"));
        // Without quota_routing, or with an invalid one: false.
        let mut absent = policy.clone();
        absent.as_object_mut().unwrap().remove("quota_routing");
        assert!(!others_short(
            &absent,
            &all(json!(5.0), json!(3.0), json!(0.0)),
            "anthropic"
        ));
        let mut invalid = policy.clone();
        invalid["quota_routing"]["min_remaining_percent"] = json!(200);
        assert!(!others_short(
            &invalid,
            &all(json!(5.0), json!(3.0), json!(0.0)),
            "anthropic"
        ));
        // No candidate of another family: false.
        let mut own = policy.clone();
        own["quota_routing"]["tiers"] =
            json!({"large": [{"runtime": "claude", "model": "opus", "effort": "high"}]});
        assert!(!others_short(
            &own,
            &all(json!(5.0), json!(3.0), json!(0.0)),
            "anthropic"
        ));
        // A candidate without accounts is not short.
        let mut unmapped = policy.clone();
        unmapped["accounts"] = json!({"agy": ["/agy-a", "/agy-b"], "claude": ["/claude-a"]});
        assert!(!others_short(
            &unmapped,
            &all(json!(5.0), json!(3.0), json!(0.0)),
            "anthropic"
        ));
    }

    /// The host's policy with multi-family review routing restored for tests of the routing
    /// mechanism, so these tests hold regardless of whether the host admits only Opus 5.6 reviews.
    fn multi_family_test_policy() -> Value {
        let mut policy: Value = serde_json::from_slice(include_bytes!(
            "../../../../host/etc/agent-platform/policy.json"
        ))
        .unwrap();
        policy["routing"]["cross_family"] = json!(true);
        let allowed = policy["models"]["allowed"].as_array_mut().unwrap();
        for model in ["gemini-4-neon-high", "claude-opus-5-5-high"] {
            if !allowed.iter().any(|m| m.as_str() == Some(model)) {
                allowed.push(json!(model));
            }
        }
        let agy_accounts = json!(["/root/.agy-accounts/a", "/root/.agy-accounts/b"]);
        for key in ["agy/gemini-4-neon-high", "agy/claude-opus-5-5-high"] {
            policy["accounts"][key] = agy_accounts.clone();
        }
        policy["quota_routing"]["tiers"]["review_large"] = json!([
            {"runtime": "claude", "model": "opus", "effort": "high"},
            {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
            {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"}
        ]);
        policy["quota_routing"]["tiers"]["review_medium"] = json!([
            {"runtime": "claude", "model": "opus", "effort": "medium"},
            {"runtime": "agy", "model": "gemini-helium-medium", "effort": "medium"},
            {"runtime": "claude", "model": "sonnet", "effort": "medium"}
        ]);
        policy
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn the_hosts_policy_has_only_opus_reviewers_and_no_cross_family() {
        let policy: Value = serde_json::from_slice(include_bytes!(
            "../../../../host/etc/agent-platform/policy.json"
        ))
        .unwrap();
        assert_eq!(policy["routing"]["cross_family"], json!(false));
        assert!(!routing::cross_family(&policy));
        assert_eq!(policy["reviews"]["runtime"], json!("claude"));
        assert_eq!(policy["reviews"]["model"], json!("opus"));
        assert_eq!(policy["reviews"]["models"], json!(["opus"]));
        for tier in ["review_large", "review_medium"] {
            let entries = policy["quota_routing"]["tiers"][tier]
                .as_array()
                .expect("review tier array");
            assert!(!entries.is_empty(), "{tier} must not be empty");
            for entry in entries {
                assert_eq!(entry["runtime"], json!("claude"), "{tier}: {entry}");
                assert_eq!(entry["model"], json!("opus"), "{tier}: {entry}");
            }
        }
        for (kind, sizes) in policy["routing"]["map"].as_object().unwrap() {
            for (size, row) in sizes.as_object().unwrap() {
                assert_eq!(
                    row["verifier"],
                    json!(["claude", "opus"]),
                    "routing.map.{kind}.{size}.verifier"
                );
            }
        }
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn the_hosts_policy_is_claude_only_so_no_look_leaves_anthropic() {
        let policy = multi_family_test_policy();
        let snapshot = |agy: f64| {
            short_snapshot(&[
                ("agy", "/root/.agy-accounts/a", agy_window(json!(agy))),
                (
                    "claude",
                    "/root/.claude",
                    json!({"window": "five_hour", "remaining_percent": 60.0}),
                ),
                ("codex", "/root/.codex-template", codex_window(json!(0.0))),
                ("agy", "/root/.agy-accounts/b", agy_window(json!(agy))),
            ])
        };
        // Multi-pool tiers (claude, agy, codex): others_short reflects non-anthropic pools directly.
        assert!(others_short(&policy, &snapshot(1.2), "anthropic"));
        assert!(!others_short(&policy, &snapshot(16.0), "anthropic"));
        // Claude at 60 is not short: the non-Google pool has room.
        assert!(!others_short(&policy, &snapshot(1.2), "google"));
        // Every tier spans at least two runtimes.
        let cfg = config(&policy).unwrap().unwrap();
        for list in cfg.tiers.values() {
            let runtimes: std::collections::BTreeSet<&str> =
                list.iter().map(|c| c.runtime.as_str()).collect();
            assert!(runtimes.len() >= 2, "{list:?}");
        }
        // A short claude opus route shifts to another pool when AGY/Codex have room, and stays when they are spent.
        let low_claude = |agy: f64, codex: f64| {
            short_snapshot(&[
                ("agy", "/root/.agy-accounts/a", agy_window(json!(agy))),
                (
                    "claude",
                    "/root/.claude",
                    json!({"window": "five_hour", "remaining_percent": 1.0}),
                ),
                ("codex", "/root/.codex-template", codex_window(json!(codex))),
            ])
        };
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/root/.claude".into()],
        };
        let swapped = select_route(
            &policy,
            &cfg,
            &low_claude(99.0, 99.0),
            "implementer",
            &requested,
            None,
            |_| false,
        );
        assert_ne!(swapped.runtime, "claude", "{swapped:?}");
        for snap in [snapshot(1.2), low_claude(0.0, 0.0)] {
            let r = select_route(
                &policy,
                &cfg,
                &snap,
                "implementer",
                &requested,
                None,
                |_| false,
            );
            assert_eq!(r, requested, "{r:?}");
        }
    }

    /// A host whose store answers the Claude quota read with `(account, utilization)` observations, and that
    /// counts its calls.
    struct Observed {
        reads: usize,
        runs: Vec<(&'static str, f64)>,
    }
    impl System for Observed {
        fn call(
            &mut self,
            program: &str,
            args: &[String],
            input: &Value,
            _: u64,
        ) -> crate::host::Answer {
            self.reads += 1;
            assert_eq!(program, "ont");
            assert_eq!(args, ["search", "--store", "/test/store"]);
            assert_eq!(input["object_type"], "run");
            let objects: Vec<Value> = self
                .runs
                .iter()
                .enumerate()
                .map(|(i, (account, used))| {
                    let limit = json!({"window": "five_hour", "utilization": used}).to_string();
                    json!({"id": {"native_key": format!("run-{i}")}, "head": {"fields": {
                        "account": {"kind": "value", "value": account},
                        "ended_at": {"kind": "value", "value": stamp(self.wall())},
                        "limit": {"kind": "value", "value": limit}}}})
                })
                .collect();
            let answer = json!({"status": "ok", "result": {"basis": {"qualified": true}, "objects": objects}});
            Ok(crate::host::Reply {
                success: true,
                exit: Some(0),
                bytes: answer.to_string().into_bytes(),
                stdout: vec![],
            })
        }
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn a_judged_look_never_lifts_its_avoid_list_via_others_short() {
        // Two Claude-run candidates: opus (Anthropic, account claude-own) and gpt-6.2-sol (OpenAI, account
        // claude-other); a look judging Anthropic work, on the static gpt-6.2-sol route, avoids Claude.
        let mut policy = sample_quota_policy();
        policy["models"]["allowed"] = json!(["opus", "gpt-6.2-sol"]);
        policy["accounts"] =
            json!({"claude/opus": ["/claude-own"], "claude/gpt-6.2-sol": ["/claude-other"]});
        policy["routing"] = json!({"cross_family": true});
        policy["quota_routing"] = json!({"min_remaining_percent": 15, "tiers": {"large": [
            {"runtime": "claude", "model": "gpt-6.2-sol", "effort": "high"},
            {"runtime": "claude", "model": "opus", "effort": "high"}]}});
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "gpt-6.2-sol".into(),
            effort: "high".into(),
            accounts: vec!["/claude-other".into()],
        };
        let runtimes = ["claude".to_owned()];
        let judged = Avoid {
            runtimes: &runtimes,
            family: Some("anthropic"),
        };
        let store = Some("/test/store");
        // Even when the other family is at 5% and own family is at 80%, cross_family never lifts avoids
        // and fails closed with cross_family_unavailable.
        let mut host = Observed {
            reads: 0,
            runs: vec![("claude-other", 0.95), ("claude-own", 0.2)],
        };
        let err = select_judged_route(
            &mut host, &policy, store, "reviewer", &requested, None, false, None, &judged,
        )
        .unwrap_err();
        assert_eq!(err.code, "cross_family_unavailable");
        assert_eq!(host.reads, 1);
        // Without cross_family=true, avoids is still never lifted via others_short; non-strict keeps static.
        let mut non_strict = policy.clone();
        non_strict["routing"] = json!({"cross_family": false});
        let mut host = Observed {
            reads: 0,
            runs: vec![("claude-other", 0.95), ("claude-own", 0.2)],
        };
        let live = select_judged_route(
            &mut host,
            &non_strict,
            store,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &judged,
        )
        .unwrap();
        assert_eq!(live.route, requested);
        assert_eq!(live.same_family, None);
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn cross_family_strict_selection_regressions() {
        let host_policy = multi_family_test_policy();
        let cfg = config(&host_policy).unwrap().unwrap();
        assert!(routing::cross_family(&host_policy));

        // (1) Synthetic policy with codex: agy implementer + claude 1% (< min_remaining_percent) + codex 45% -> selects codex.
        let mut codex_policy = host_policy.clone();
        codex_policy["models"]["allowed"]
            .as_array_mut()
            .unwrap()
            .push(json!("gpt-6.2-sol"));
        codex_policy["accounts"]["codex"] = json!(["/root/.codex-template"]);
        codex_policy["quota_routing"]["tiers"]["review_large"]
            .as_array_mut()
            .unwrap()
            .insert(
                1,
                json!({"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"}),
            );
        let snap1 = short_snapshot(&[
            ("agy", "/root/.agy-accounts/a", agy_window(json!(95.0))),
            ("agy", "/root/.agy-accounts/b", agy_window(json!(95.0))),
            (
                "claude",
                "/root/.claude",
                json!({"window": "five_hour", "remaining_percent": 1.0}),
            ),
            ("codex", "/root/.codex-template", codex_window(json!(45.0))),
        ]);
        let req_opus = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/root/.claude".into()],
        };
        let avoid_agy_runtimes = ["agy".to_owned()];
        let avoid_agy = Avoid {
            runtimes: &avoid_agy_runtimes,
            family: Some("google"),
        };
        let picked = select_judged_route_with_snapshot(
            &mut NoProbe,
            &codex_policy,
            None,
            "reviewer",
            &req_opus,
            None,
            false,
            None,
            &avoid_agy,
            Some(&snap1),
        )
        .unwrap();
        assert_eq!(
            (
                picked.route.runtime.as_str(),
                picked.route.model.as_str(),
                picked.route.accounts.as_slice()
            ),
            (
                "codex",
                "gpt-6.2-sol",
                &["/root/.codex-template".to_owned()][..]
            )
        );
        assert_eq!(picked.same_family, None);

        // (2) mixed 80%/5%/None next_accounts -> only 80% account returned (both static kept & replacement).
        let mut multi_policy = host_policy.clone();
        multi_policy["accounts"]["claude/reviewer"] =
            json!(["/c-short", "/c-unmeasured", "/c-healthy"]);
        let snap2 = short_snapshot(&[
            (
                "claude",
                "/c-healthy",
                json!({"window": "five_hour", "remaining_percent": 80.0}),
            ),
            (
                "claude",
                "/c-short",
                json!({"window": "five_hour", "remaining_percent": 1.0}),
            ),
            ("codex", "/root/.codex-template", codex_window(json!(1.0))),
        ]);
        let req_multi = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec![
                "/c-short".into(),
                "/c-unmeasured".into(),
                "/c-healthy".into(),
            ],
        };
        let kept = select_judged_route_with_snapshot(
            &mut NoProbe,
            &multi_policy,
            None,
            "reviewer",
            &req_multi,
            None,
            false,
            None,
            &avoid_agy,
            Some(&snap2),
        )
        .unwrap();
        assert_eq!(kept.route.accounts, vec!["/c-healthy"]);
        // Also when switching from short codex to multi-account claude candidate:
        let req_codex = SelectedRoute {
            runtime: "codex".into(),
            model: "gpt-6.2-sol".into(),
            effort: "high".into(),
            accounts: vec!["/root/.codex-template".into()],
        };
        let switched = select_judged_route_with_snapshot(
            &mut NoProbe,
            &multi_policy,
            None,
            "reviewer",
            &req_codex,
            None,
            false,
            None,
            &avoid_agy,
            Some(&snap2),
        )
        .unwrap();
        assert_eq!(switched.route.runtime, "claude");
        assert_eq!(switched.route.accounts, vec!["/c-healthy"]);

        // (3) requested already cross-family (claude/opus) with claude 1% and codex 0% -> Err(cross_family_unavailable).
        let snap3 = short_snapshot(&[
            ("agy", "/root/.agy-accounts/a", agy_window(json!(95.0))),
            ("agy", "/root/.agy-accounts/b", agy_window(json!(95.0))),
            (
                "claude",
                "/root/.claude",
                json!({"window": "five_hour", "remaining_percent": 1.0}),
            ),
            ("codex", "/root/.codex-template", codex_window(json!(0.0))),
        ]);
        let err3 = select_judged_route_with_snapshot(
            &mut NoProbe,
            &host_policy,
            None,
            "reviewer",
            &req_opus,
            None,
            false,
            None,
            &avoid_agy,
            Some(&snap3),
        )
        .unwrap_err();
        assert_eq!(err3.code, "cross_family_unavailable");

        // (4) unmeasured reviewer account (None) -> Err(cross_family_unavailable) (does not bypass short).
        let snap4 = short_snapshot(&[
            ("agy", "/root/.agy-accounts/a", agy_window(json!(95.0))),
            ("agy", "/root/.agy-accounts/b", agy_window(json!(95.0))),
        ]);
        let err4 = select_judged_route_with_snapshot(
            &mut NoProbe,
            &host_policy,
            None,
            "reviewer",
            &req_opus,
            None,
            false,
            None,
            &avoid_agy,
            Some(&snap4),
        )
        .unwrap_err();
        assert_eq!(err4.code, "cross_family_unavailable");

        // (5a) missing quota_routing -> fail closed with cross_family_unavailable (no probe).
        let mut no_qr = host_policy.clone();
        no_qr.as_object_mut().unwrap().remove("quota_routing");
        let err5a = select_judged_route(
            &mut NoProbe,
            &no_qr,
            None,
            "reviewer",
            &req_opus,
            None,
            false,
            None,
            &avoid_agy,
        )
        .unwrap_err();
        assert_eq!(err5a.code, "cross_family_unavailable");

        // (5b) tier_for == None -> fail closed with cross_family_unavailable (no probe).
        let req_unknown_tier = SelectedRoute {
            runtime: "claude".into(),
            model: "haiku".into(),
            effort: "high".into(),
            accounts: vec!["/root/.claude".into()],
        };
        assert!(tier_for(&cfg, "reviewer", "claude", "haiku").is_none());
        let err5b = select_judged_route(
            &mut NoProbe,
            &host_policy,
            None,
            "reviewer",
            &req_unknown_tier,
            None,
            false,
            None,
            &avoid_agy,
        )
        .unwrap_err();
        assert_eq!(err5b.code, "cross_family_unavailable");

        // others_short scopes to reviewer-applicable tiers (review_large/review_medium), ignoring
        // implementer-only candidates in large/medium when review tiers exist.
        let mut scoped_policy = sample_quota_policy();
        scoped_policy["quota_routing"]["tiers"]["review_large"] = json!([
            {"runtime": "claude", "model": "opus", "effort": "high"},
            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "high"}
        ]);
        scoped_policy["quota_routing"]["tiers"]["review_medium"] = json!([
            {"runtime": "claude", "model": "opus", "effort": "medium"},
            {"runtime": "codex", "model": "gpt-6.2-sol", "effort": "medium"}
        ]);
        // AGY is healthy (90%) in implementer `large`/`medium`, while codex is short (5%) in review tiers.
        let scoped_snap = short_snapshot(&[
            ("agy", "/agy-a", agy_window(json!(90.0))),
            ("agy", "/agy-b", agy_window(json!(90.0))),
            ("codex", "/codex-a", codex_window(json!(5.0))),
        ]);
        assert!(others_short(&scoped_policy, &scoped_snap, "anthropic"));
        assert!(others_short_for(
            &scoped_policy,
            &scoped_snap,
            "reviewer",
            "claude",
            "opus",
            "anthropic"
        ));
        assert!(!others_short_for(
            &scoped_policy,
            &scoped_snap,
            "implementer",
            "claude",
            "opus",
            "anthropic"
        ));
    }

    /// A host on which any call fails the test: no probe may run.
    struct NoProbe;
    impl System for NoProbe {
        fn call(&mut self, program: &str, _: &[String], _: &Value, _: u64) -> crate::host::Answer {
            panic!("{program} called: no quota probe was expected");
        }
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn a_judged_look_without_quota_routing_is_not_admitted_and_takes_no_snapshot() {
        let mut policy = sample_quota_policy();
        policy.as_object_mut().unwrap().remove("quota_routing");
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-a".into()],
        };
        let runtimes = ["claude".to_owned()];
        let judged = |family| Avoid {
            runtimes: &runtimes,
            family,
        };
        let live = select_judged_route(
            &mut NoProbe,
            &policy,
            None,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &judged(Some("anthropic")),
        )
        .unwrap();
        assert_eq!(
            (live.route, live.same_family),
            (requested.clone(), Some(false))
        );
        let live = select_judged_route(
            &mut NoProbe,
            &policy,
            None,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &judged(Some("openai")),
        )
        .unwrap();
        assert_eq!(live.same_family, None);
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn a_look_never_routes_to_the_runtime_it_judges() {
        let mut policy = sample_quota_policy();
        policy["accounts"] = json!({"claude": ["/claude-static", "/claude-observed"]});
        let mut host = QuotaStore {
            reads: 0,
            available: true,
        };
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-static".into(), "/claude-observed".into()],
        };
        let store = Some("/test/store");
        // Free to choose, the observed Claude account comes first.
        let free = select_live_route(
            &mut host,
            &policy,
            store,
            "reviewer",
            &requested,
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(free.accounts, ["/claude-observed", "/claude-static"]);
        // Judging Claude's work, no Claude candidate is selected: with no other above the minimum, the static
        // route stays (and routing refuses a same-family pair, `specs/ap/routing.md` R5).
        // A short account goes after an unmeasured one: /claude-static has no measurement.
        let mut short_policy = policy.clone();
        short_policy["quota_routing"]["min_remaining_percent"] = json!(90);
        let kept = select_live_route(
            &mut host,
            &short_policy,
            store,
            "reviewer",
            &SelectedRoute {
                accounts: vec!["/claude-observed".into(), "/claude-static".into()],
                ..requested.clone()
            },
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(kept.accounts, ["/claude-static", "/claude-observed"]);
        let avoided = select_live_route(
            &mut host,
            &policy,
            store,
            "reviewer",
            &requested,
            None,
            None,
            &["claude".to_owned()],
        )
        .unwrap();
        assert_eq!(avoided, requested);
    }

    /// The sample policy with an AGY candidate of a `claude-` model in its large tier.
    fn agy_claude_policy() -> Value {
        let mut policy = sample_quota_policy();
        policy["models"]["allowed"]
            .as_array_mut()
            .unwrap()
            .push(json!("claude-sonnet-5-5-low"));
        policy["quota_routing"]["tiers"]["large"]
            .as_array_mut()
            .unwrap()
            .push(json!({"runtime": "agy", "model": "claude-sonnet-5-5-low", "effort": "low"}));
        policy
    }

    /// A snapshot whose two AGY accounts read `gemini` on their pool `Gemini Models` (a weekly and a 5h window) and
    /// `claude` on their pool `Claude and GPT models`, Codex `codex` and Claude `opus`.
    fn pooled_snapshot(gemini: f64, claude: f64, codex: f64, opus: f64) -> Value {
        let agy = |account: &str| {
            json!({"runtime": "agy", "account": account, "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": gemini, "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 80.0, "disabled": false},
                {"pool": "Claude and GPT models", "window": "weekly", "remaining_percent": claude, "disabled": false},
                {"pool": "Claude and GPT models", "window": "5h", "remaining_percent": 99.0, "disabled": false}]})
        };
        json!({"accounts": [
            agy("/agy-a"),
            agy("/agy-b"),
            {"runtime": "codex", "account": "/codex-a", "windows": [codex_window(json!(codex))]},
            {"runtime": "claude", "account": "/claude-a", "windows": [{"window": "five_hour", "remaining_percent": opus}]}
        ]})
    }

    // spec: specs/ap/policy.md#R22
    // spec: specs/ap/status.md#R56
    #[test]
    fn an_agy_route_reads_the_pool_of_its_model() {
        let policy = agy_claude_policy();
        let cfg = config(&policy).unwrap().unwrap();
        // Gemini Models at 3.5 per cent of its week, Claude and GPT models at 93.
        let snapshot = pooled_snapshot(3.5, 93.0, 0.0, 5.0);
        // `ap status --quota` and the account summary still read Gemini Models.
        let summary = account_summary(&snapshot, "agy", "/agy-a").unwrap();
        assert_eq!(summary.min_pct, 3.5);
        assert!(
            summary
                .windows
                .iter()
                .all(|w| w.pool.as_deref() == Some("Gemini Models"))
        );
        assert_eq!(summary.windows.len(), 2);
        // A route reads the pool of its model; a model of no pool's prefix reads Gemini Models.
        for (model, pct) in [
            ("claude-sonnet-5-5-low", 93.0),
            ("gpt-6.1-terra", 93.0),
            ("gemini-4-neon-high", 3.5),
            ("other-model", 3.5),
        ] {
            assert_eq!(
                route_remaining(&snapshot, "agy", model, "/agy-a"),
                Some(pct)
            );
            assert_eq!(measured(&snapshot, "agy", model, "/agy-a"), Some(pct));
        }
        // Codex and Claude read as before, whatever the model.
        assert_eq!(
            route_remaining(&snapshot, "codex", "gpt-6.2-sol", "/codex-a"),
            account_remaining(&snapshot, "codex", "/codex-a")
        );
        assert_eq!(
            route_remaining(&snapshot, "claude", "opus", "/claude-a"),
            account_remaining(&snapshot, "claude", "/claude-a")
        );
        // A short Gemini route moves to the AGY claude- candidate, its pool having quota.
        let gemini = SelectedRoute {
            runtime: "agy".into(),
            model: "gemini-4-neon-high".into(),
            effort: "high".into(),
            accounts: vec!["/agy-a".into(), "/agy-b".into()],
        };
        let moved = select_route(
            &policy,
            &cfg,
            &snapshot,
            "implementer",
            &gemini,
            None,
            |_| false,
        );
        assert_eq!(
            (
                moved.runtime.as_str(),
                moved.model.as_str(),
                moved.effort.as_str()
            ),
            ("agy", "claude-sonnet-5-5-low", "low")
        );
        assert_eq!(moved.accounts.len(), 1);
        // The static claude- route on AGY is kept by its own pool, not passed over by the Gemini pool's.
        let claude = SelectedRoute {
            runtime: "agy".into(),
            model: "claude-sonnet-5-5-low".into(),
            effort: "low".into(),
            accounts: vec!["/agy-a".into(), "/agy-b".into()],
        };
        let kept = select_route(
            &policy,
            &cfg,
            &snapshot,
            "implementer",
            &claude,
            None,
            |_| false,
        );
        assert_eq!(kept, claude);
        // Its own pool short, it is passed over for the Gemini route, whose pool has quota.
        let spent = pooled_snapshot(80.0, 4.0, 0.0, 5.0);
        let replaced = select_route(&policy, &cfg, &spent, "implementer", &claude, None, |_| {
            false
        });
        assert_eq!(
            (replaced.runtime.as_str(), replaced.model.as_str()),
            ("agy", "gemini-4-neon-high")
        );
        // others_short measures the AGY claude- candidate on its own pool.
        assert!(!others_short(&policy, &snapshot, "google"));
        assert!(others_short(
            &policy,
            &pooled_snapshot(3.5, 4.0, 0.0, 5.0),
            "google"
        ));
        assert!(others_short(&policy, &snapshot, "anthropic"));
        assert!(!others_short(&policy, &spent, "anthropic"));
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn a_look_avoids_the_judged_family_on_any_runtime() {
        // An implementer on AGY with a claude- model: the verifier's static Claude opus route is barred by its family,
        // and the look moves to Codex (50) rather than to Claude (99) or the AGY claude- candidate (93).
        let policy = agy_claude_policy();
        let cfg = config(&policy).unwrap().unwrap();
        let snapshot = pooled_snapshot(3.5, 93.0, 50.0, 99.0);
        let runtimes = ["agy".to_owned()];
        let judged = Avoid {
            runtimes: &runtimes,
            family: Some("anthropic"),
        };
        let opus = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-a".into()],
        };
        let look =
            |policy: &Value, snapshot: &Value, avoid: &Avoid<'_>, requested: &SelectedRoute| {
                let cfg = config(policy).unwrap().unwrap();
                let pure = agy_authors_pure_google(policy, &cfg);
                let admitted = avoid
                    .family
                    .is_some_and(|f| others_short(policy, snapshot, f));
                select_route(policy, &cfg, snapshot, "reviewer", requested, None, |c| {
                    avoids(avoid, admitted, pure, c)
                })
            };
        let moved = look(&policy, &snapshot, &judged, &opus);
        assert_eq!(
            (moved.runtime.as_str(), moved.model.as_str()),
            ("codex", "gpt-6.2-sol")
        );
        // The work can use a static AGY claude- route outside the tiers. Its family still bars
        // the verifier's static opus route when every AGY candidate is Gemini.
        assert!(look(&sample_quota_policy(), &snapshot, &judged, &opus) == moved);
        // With no runtime avoided, the family alone bars the Claude and the AGY claude- routes.
        let family_only = Avoid {
            runtimes: &[],
            family: Some("anthropic"),
        };
        let gemini = SelectedRoute {
            runtime: "agy".into(),
            model: "gemini-4-neon-high".into(),
            effort: "high".into(),
            accounts: vec!["/agy-a".into(), "/agy-b".into()],
        };
        let other = look(&policy, &snapshot, &family_only, &gemini);
        assert_eq!(
            (other.runtime.as_str(), other.model.as_str()),
            ("codex", "gpt-6.2-sol")
        );
        // Codex short too, every other family is short: under fail-closed cross_family, avoids are NOT lifted.
        let short = pooled_snapshot(3.5, 93.0, 5.0, 99.0);
        let mut cross_policy = policy.clone();
        cross_policy["routing"] = json!({"cross_family": true});
        let err = select_judged_route_with_snapshot(
            &mut NoProbe,
            &cross_policy,
            None,
            "reviewer",
            &opus,
            None,
            false,
            None,
            &judged,
            Some(&short),
        )
        .unwrap_err();
        assert_eq!(err.code, "cross_family_unavailable");
        // Not admitted (Codex without accounts is not short) and no other family at the minimum: non-strict
        // keeps static route while strict fails closed.
        let mut unmeasured = policy.clone();
        unmeasured["accounts"] = json!({"agy": ["/agy-a", "/agy-b"], "claude": ["/claude-a"]});
        assert!(!others_short(&unmeasured, &short, "anthropic"));
        let kept = select_route(&unmeasured, &cfg, &short, "reviewer", &opus, None, |c| {
            avoids(
                &judged,
                false,
                agy_authors_pure_google(&unmeasured, &cfg),
                c,
            )
        });
        assert_eq!(kept, opus);
        // Writers and implementers pass no avoided runtimes or family.
        let writer = Avoid {
            runtimes: &[],
            family: None,
        };
        assert_eq!(look(&policy, &snapshot, &writer, &opus), opus);
        // Live, on a runtime the look does not avoid: a Claude-run look judging Anthropic work, its static OpenAI
        // route short, does not move to Claude opus while another family is not short (Codex without accounts).
        let mut live = sample_quota_policy();
        live["models"]["allowed"] = json!(["opus", "gpt-6.2-sol", "gpt-6.1-terra"]);
        live["accounts"] =
            json!({"claude/opus": ["/claude-own"], "claude/gpt-6.2-sol": ["/claude-other"]});
        live["quota_routing"] = json!({"min_remaining_percent": 15, "tiers": {"large": [
            {"runtime": "claude", "model": "gpt-6.2-sol", "effort": "high"},
            {"runtime": "claude", "model": "opus", "effort": "high"},
            {"runtime": "codex", "model": "gpt-6.1-terra", "effort": "high"}]}});
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "gpt-6.2-sol".into(),
            effort: "high".into(),
            accounts: vec!["/claude-other".into()],
        };
        let mut host = Observed {
            reads: 0,
            runs: vec![("claude-other", 0.95), ("claude-own", 0.2)],
        };
        let routed = select_judged_route(
            &mut host,
            &live,
            Some("/test/store"),
            "reviewer",
            &requested,
            None,
            false,
            None,
            &judged,
        )
        .unwrap();
        assert_eq!(routed.route, requested);
        assert_eq!(routed.same_family, None);
        assert_eq!(host.reads, 1);
    }

    // spec: specs/ap/routing.md#R16
    #[test]
    fn schema_qualification_filters_short_reviewer_and_implementer_candidates() {
        let policy = json!({
            "models": {"allowed": ["opus", "sonnet"], "never": []},
            "accounts": {
                "claude/opus": ["/claude-opus"],
                "claude/sonnet": ["/claude-sonnet"]
            },
            "ontology": {
                "qualified": [["claude", "opus"]],
                "suite": "oec-design-briefs",
                "bar_bps": 8000,
                "evidence": [
                    {"pair": ["claude", "opus"], "eval_run": "act-ev-1", "score_bps": 8500}
                ]
            },
            "quota_routing": {
                "min_remaining_percent": 20,
                "tiers": {
                    "large": [
                        {"runtime": "claude", "model": "opus", "effort": "high"},
                        {"runtime": "claude", "model": "sonnet", "effort": "high"}
                    ]
                }
            }
        });
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-opus".into()],
        };
        let avoid = Avoid {
            runtimes: &[],
            family: None,
        };
        let mut host = Observed {
            reads: 0,
            runs: vec![("claude-opus", 0.95), ("claude-sonnet", 0.1)],
        };
        // Short qualified verifier stays on opus when qualify_schema=true.
        let reviewer = select_judged_route(
            &mut host,
            &policy,
            Some("/test/store"),
            "reviewer",
            &requested,
            None,
            true,
            None,
            &avoid,
        )
        .unwrap()
        .route;
        assert_eq!(reviewer.model, "opus");
        // Short qualified implementer also stays on opus when qualify_schema=true.
        let implementer = select_judged_route(
            &mut host,
            &policy,
            Some("/test/store"),
            "implementer",
            &requested,
            Some("schema"),
            true,
            None,
            &avoid,
        )
        .unwrap()
        .route;
        assert_eq!(implementer.model, "opus");
        // Other kinds (qualify_schema=false) move to sonnet with more quota.
        let other = select_judged_route(
            &mut host,
            &policy,
            Some("/test/store"),
            "reviewer",
            &requested,
            None,
            false,
            None,
            &avoid,
        )
        .unwrap()
        .route;
        assert_eq!(other.model, "sonnet");
        // Without quota_routing, an invalid ontology still fails closed when qualify_schema=true.
        let mut bad = policy.clone();
        bad.as_object_mut().unwrap().remove("quota_routing");
        bad["ontology"]["bar_bps"] = json!(7999);
        let err = select_judged_route(
            &mut NoProbe,
            &bad,
            None,
            "reviewer",
            &requested,
            None,
            true,
            None,
            &avoid,
        )
        .unwrap_err();
        assert_eq!(err.code, "policy_invalid");
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn live_quota_validates_before_probing_and_reads_the_explicit_store() {
        let mut policy = sample_quota_policy();
        policy["accounts"] = json!({"claude": ["/claude-static", "/claude-observed"]});
        let mut host = QuotaStore {
            reads: 0,
            available: true,
        };
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-static".into(), "/claude-observed".into()],
        };
        let store = Some("/test/store");
        let mut invalid = policy.clone();
        invalid["quota_routing"]["min_remaining_percent"] = json!(101);
        let err = select_live_route(
            &mut host,
            &invalid,
            store,
            "writer",
            &requested,
            None,
            None,
            &[],
        )
        .unwrap_err();
        assert_eq!((err.code, err.field.as_str()), ("policy_invalid", "policy"));
        assert_eq!(host.reads, 0);

        let selected = select_live_route(
            &mut host,
            &policy,
            store,
            "writer",
            &requested,
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(selected.accounts, ["/claude-observed", "/claude-static"]);
        assert_eq!(host.reads, 1);

        host.available = false;
        host.reads = 0;
        let selected = select_live_route(
            &mut host,
            &policy,
            store,
            "writer",
            &requested,
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(selected, requested);
        assert_eq!(host.reads, 1);

        policy.as_object_mut().unwrap().remove("quota_routing");
        let selected = select_live_route(
            &mut host,
            &policy,
            store,
            "writer",
            &requested,
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(selected, requested);
        assert_eq!(host.reads, 1);
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn quota_route_selector_picks_highest_remaining_account_and_runtime() {
        let policy = sample_quota_policy();
        let cfg = config(&policy).unwrap().unwrap();
        let requested = SelectedRoute {
            runtime: "agy".into(),
            model: "gemini-4-neon-high".into(),
            effort: "high".into(),
            accounts: vec!["/agy-a".into()],
        };

        // 0. The static route keeps its turn while it has quota: agy-a (15%) is at or above the minimum (10%).
        let snap0 = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 15.0, "disabled": false}]},
            {"runtime": "agy", "account": "/agy-b", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 80.0, "disabled": false}]},
            {"runtime": "codex", "account": "/codex-a", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 50.0}]}
        ]});
        let r0 = select_route(
            &policy,
            &cfg,
            &snap0,
            "implementer",
            &requested,
            None,
            |_| false,
        );
        assert_eq!(r0, requested);

        // 1. Short static agy-a (5%): picks agy-b (80%), the most quota.
        let snap1 = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 5.0, "disabled": false}]},
            {"runtime": "agy", "account": "/agy-b", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 80.0, "disabled": false}]},
            {"runtime": "codex", "account": "/codex-a", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 50.0}]}
        ]});
        let r1 = select_route(
            &policy,
            &cfg,
            &snap1,
            "implementer",
            &requested,
            None,
            |_| false,
        );
        assert_eq!(r1.runtime, "agy");
        assert_eq!(r1.model, "gemini-4-neon-high");
        assert_eq!(r1.accounts, vec!["/agy-b"]);

        // 2. Switches large from exhausted AGY (0% / 5%) to codex gpt-6.2-sol (75%)
        let snap2 = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 0.0, "disabled": false}]},
            {"runtime": "agy", "account": "/agy-b", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 5.0, "disabled": false}]},
            {"runtime": "codex", "account": "/codex-a", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 75.0}]}
        ]});
        let r2 = select_route(
            &policy,
            &cfg,
            &snap2,
            "implementer",
            &requested,
            None,
            |_| false,
        );
        assert_eq!(r2.runtime, "codex");
        assert_eq!(r2.model, "gpt-6.2-sol");
        assert_eq!(r2.effort, "high");
        assert_eq!(r2.accounts, vec!["/codex-a"]);

        // 3. Switches a short medium writer (gemini-4-hydrogen-high at 4%) to gpt-6.1-terra (90%)
        let snap3 = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 4.0, "disabled": false}]},
            {"runtime": "codex", "account": "/codex-a", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 90.0}]}
        ]});
        let medium = SelectedRoute {
            model: "gemini-4-hydrogen-high".into(),
            effort: "medium".into(),
            ..requested.clone()
        };
        let r3 = select_route(&policy, &cfg, &snap3, "writer", &medium, None, |_| false);
        assert_eq!(r3.runtime, "codex");
        assert_eq!(r3.model, "gpt-6.1-terra");
        assert_eq!(r3.effort, "medium");
        assert_eq!(r3.accounts, vec!["/codex-a"]);

        let empty = json!({"accounts": []});
        assert_eq!(
            select_route(
                &policy,
                &cfg,
                &empty,
                "implementer",
                &requested,
                None,
                |_| false
            ),
            requested
        );
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn the_host_policy_moves_a_short_agy_gemini_route_to_claude_not_agy_claude() {
        let policy: Value = serde_json::from_slice(include_bytes!(
            "../../../../host/etc/agent-platform/policy.json"
        ))
        .unwrap();
        let cfg = config(&policy).unwrap().unwrap();
        let pool = |name: &str, pct: f64| json!({"pool": name, "window": "5h", "remaining_percent": pct, "disabled": false});
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/root/.agy-accounts/a", "windows": [pool("Gemini Models", 1.0), pool("Claude and GPT models", 93.0)]},
            {"runtime": "claude", "account": "/root/.claude", "windows": [{"window": "five_hour", "remaining_percent": 41.0}]},
            {"runtime": "codex", "account": "/root/.codex-template", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 0.0}]}
        ]});
        let requested = SelectedRoute {
            runtime: "agy".into(),
            model: "gemini-4-hydrogen-low".into(),
            effort: "low".into(),
            accounts: vec!["/root/.agy-accounts/a".into()],
        };
        let r = select_route(
            &policy,
            &cfg,
            &snapshot,
            "implementer",
            &requested,
            None,
            |_| false,
        );
        // Sonnet is removed; the fallback candidate in medium tier is claude/opus (effort medium).
        assert_eq!((r.runtime.as_str(), r.model.as_str()), ("claude", "opus"));
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn repository_policy_moves_a_short_agy_route_to_claude() {
        let policy: Value = serde_json::from_slice(include_bytes!(
            "../../../../host/etc/agent-platform/policy.json"
        ))
        .unwrap();
        let cfg = config(&policy).unwrap().unwrap();
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/root/.agy-accounts/a", "windows": [{"pool": "Gemini Models", "window": "5h", "remaining_percent": 1.2, "disabled": false}]},
            {"runtime": "claude", "account": "/root/.claude", "windows": [{"window": "five_hour", "remaining_percent": 60.0}]},
            {"runtime": "codex", "account": "/root/.codex-template", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 0.0}]}
        ]});
        let route = |model: &str| SelectedRoute {
            runtime: "agy".into(),
            model: model.into(),
            effort: "high".into(),
            accounts: vec!["/root/.agy-accounts/a".into()],
        };
        for role in ["implementer", "writer"] {
            let r = select_route(
                &policy,
                &cfg,
                &snapshot,
                role,
                &route("gemini-4-neon-high"),
                None,
                |_| false,
            );
            assert_eq!((r.runtime.as_str(), r.model.as_str()), ("claude", "opus"));
            assert_eq!(r.accounts, vec!["/root/.claude"]);
        }
        let r = select_route(
            &policy,
            &cfg,
            &snapshot,
            "implementer",
            &route("gemini-4-hydrogen-high"),
            None,
            |_| false,
        );
        assert_eq!((r.runtime.as_str(), r.model.as_str()), ("claude", "opus"));
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn quota_route_selector_does_not_replace_an_unsupported_runtime() {
        let policy = sample_quota_policy();
        let cfg = config(&policy).unwrap().unwrap();
        let requested = SelectedRoute {
            runtime: "unsupported".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/static".into()],
        };
        let snapshot = json!({"accounts": [
            {"runtime": "claude", "account": "/claude-a", "windows": [
                {"window": "five_hour", "remaining_percent": 90.0}
            ]}
        ]});
        assert_eq!(
            select_route(
                &policy,
                &cfg,
                &snapshot,
                "reviewer",
                &requested,
                None,
                |_| false
            ),
            requested
        );
    }

    // spec: specs/ap/status.md#R56
    // spec: specs/ap/policy.md#R22
    #[test]
    fn agy_weekly_below_min_skips_route_even_when_5h_is_healthy() {
        let mut policy = sample_quota_policy();
        policy["quota_routing"]["min_remaining_percent"] = json!(12);
        let cfg = config(&policy).unwrap().unwrap();
        let requested = SelectedRoute {
            runtime: "agy".into(),
            model: "gemini-4-neon-high".into(),
            effort: "high".into(),
            accounts: vec!["/agy-a".into()],
        };
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 99.0, "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 0.62, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 50.0},
                {"pool": "codex", "window": "secondary", "remaining_percent": 50.0}
            ]}
        ]});
        let remaining = account_remaining(&snapshot, "agy", "/agy-a").unwrap();
        assert_eq!(remaining.floor(), 0.0);
        assert_eq!(remaining, 0.62);
        let selected = select_route(
            &policy,
            &cfg,
            &snapshot,
            "implementer",
            &requested,
            None,
            |_| false,
        );
        assert_eq!(selected.runtime, "codex");
        assert_eq!(selected.model, "gpt-6.2-sol");
        assert_eq!(selected.accounts, vec!["/codex-a"]);
    }

    // spec: specs/ap/status.md#R56
    // spec: specs/ap/policy.md#R22
    #[test]
    fn codex_secondary_window_bounds_account_remaining() {
        let mut policy = sample_quota_policy();
        policy["quota_routing"]["min_remaining_percent"] = json!(12);
        let cfg = config(&policy).unwrap().unwrap();
        let requested = SelectedRoute {
            runtime: "codex".into(),
            model: "gpt-6.2-sol".into(),
            effort: "high".into(),
            accounts: vec!["/codex-a".into()],
        };
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 40.0, "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 40.0, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 100.0},
                {"pool": "codex", "window": "secondary", "remaining_percent": 2.0}
            ]}
        ]});
        assert_eq!(account_remaining(&snapshot, "codex", "/codex-a"), Some(2.0));
        let selected = select_route(
            &policy,
            &cfg,
            &snapshot,
            "implementer",
            &requested,
            None,
            |_| false,
        );
        assert_eq!(selected.runtime, "agy");
        assert_eq!(selected.accounts, vec!["/agy-a"]);
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn disabled_or_null_weekly_window_counts_as_zero() {
        let disabled_snap = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 99.0, "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": null, "disabled": true}
            ]}
        ]});
        assert_eq!(
            account_remaining(&disabled_snap, "agy", "/agy-a"),
            Some(0.0)
        );

        let null_pct_snap = json!({"accounts": [
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 99.0},
                {"pool": "codex", "window": "secondary", "remaining_percent": null}
            ]}
        ]});
        assert_eq!(
            account_remaining(&null_pct_snap, "codex", "/codex-a"),
            Some(0.0)
        );
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn healthy_windows_take_minimum_across_pool() {
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 99.0, "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 72.0, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 99.0},
                {"pool": "codex", "window": "secondary", "remaining_percent": 72.0}
            ]}
        ]});
        assert_eq!(account_remaining(&snapshot, "agy", "/agy-a"), Some(72.0));
        assert_eq!(
            account_remaining(&snapshot, "codex", "/codex-a"),
            Some(72.0)
        );
    }

    // spec: specs/ap/status.md#R56
    // spec: specs/ap/watch.md#R39
    #[test]
    fn account_summary_breaks_ties_deterministically_and_returns_routed_windows() {
        // Equal min_pct breaks by earliest resets_at (Some before None), then window name.
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Claude Models", "window": "5h", "remaining_percent": 0.0, "resets_at": "2026-12-08T19:00:00Z", "disabled": false},
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 50.0, "resets_at": "2026-12-12T00:00:00Z", "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 50.0, "resets_at": "2026-12-08T23:00:00Z", "disabled": false}
            ]},
            {"runtime": "agy", "account": "/agy-b", "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 50.0, "resets_at": "2026-12-12T00:00:00Z", "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 50.0, "resets_at": "2026-12-12T00:00:00Z", "disabled": false}
            ]},
            {"runtime": "agy", "account": "/agy-c", "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 50.0, "resets_at": null, "disabled": false},
                {"pool": "Gemini Models", "window": "5h", "remaining_percent": 50.0, "resets_at": "2026-12-09T00:00:00Z", "disabled": false}
            ]},
            {"runtime": "claude", "account": "/claude-a", "windows": [
                {"window": "seven_day_sonnet", "remaining_percent": 40.0, "resets_at": "2026-12-10T00:00:00Z"},
                {"window": "five_hour", "remaining_percent": null, "resets_at": "2026-12-08T20:00:00Z"}
            ]}
        ]});

        let a = account_summary(&snapshot, "agy", "/agy-a").unwrap();
        assert_eq!(a.min_pct, 50.0);
        assert_eq!(a.resets_at.as_deref(), Some("2026-12-08T23:00:00Z"));
        assert_eq!(a.windows.len(), 2);
        assert_eq!(account_remaining(&snapshot, "agy", "/agy-a"), Some(50.0));

        // Same min_pct and same resets_at -> window name "5h" < "weekly".
        let b = account_summary(&snapshot, "agy", "/agy-b").unwrap();
        assert_eq!(b.resets_at.as_deref(), Some("2026-12-12T00:00:00Z"));
        assert_eq!(b.windows.len(), 2);

        // Some(resets_at) beats None on tie.
        let c = account_summary(&snapshot, "agy", "/agy-c").unwrap();
        assert_eq!(c.resets_at.as_deref(), Some("2026-12-09T00:00:00Z"));

        // Claude with only seven_day_sonnet + null five_hour has no usable routed window.
        assert_eq!(account_summary(&snapshot, "claude", "/claude-a"), None);
        assert_eq!(account_remaining(&snapshot, "claude", "/claude-a"), None);
    }

    // spec: specs/ap/status.md#R56
    // spec: specs/ap/policy.md#R22
    #[test]
    fn probe_keeps_missing_or_out_of_range_windows_as_null_and_account_remaining_counts_zero() {
        let agy_body = json!({"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[
            {"window":"5h","remaining_fraction":0.99,"reset_time":"2026-12-08T20:00:00Z"},
            {"window":"weekly","remaining_fraction":1.7,"reset_time":"2026-12-12T00:00:00Z"},
            {"window":"monthly"}
        ]}]}}});
        let agy_w = agy_windows(&agy_body);
        assert_eq!(agy_w.len(), 3);
        assert_eq!(agy_w[0]["remaining_percent"], 99.0);
        assert!(agy_w[1]["remaining_percent"].is_null());
        assert!(agy_w[2]["remaining_percent"].is_null());

        let codex_body = json!({"rateLimitsByLimitId":{"codex":{
            "primary":{"usedPercent":1,"windowDurationMins":300,"resetsAt":1796564198},
            "secondary":{"usedPercent":null,"windowDurationMins":10080,"resetsAt":1796650598}
        }}});
        let codex_w = codex_windows(&codex_body);
        assert_eq!(codex_w.len(), 2);
        assert_eq!(codex_w[0]["remaining_percent"], 99.0);
        assert!(codex_w[1]["remaining_percent"].is_null());

        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": agy_w},
            {"runtime": "codex", "account": "/codex-a", "windows": codex_w},
            {"runtime": "claude", "account": "/claude-a", "windows": [
                {"window": "five_hour", "remaining_percent": 60.0}
            ]}
        ]});
        assert_eq!(account_remaining(&snapshot, "agy", "/agy-a"), Some(0.0));
        assert_eq!(account_remaining(&snapshot, "codex", "/codex-a"), Some(0.0));

        // Dispatch skips both null-window accounts and picks claude (60% >= 10%).
        let policy = sample_quota_policy();
        let cfg = config(&policy).unwrap().unwrap();
        let requested = SelectedRoute {
            runtime: "agy".into(),
            model: "gemini-4-neon-high".into(),
            effort: "high".into(),
            accounts: vec!["/agy-a".into()],
        };
        let selected = select_route(
            &policy,
            &cfg,
            &snapshot,
            "implementer",
            &requested,
            None,
            |_| false,
        );
        assert_eq!(selected.runtime, "claude");
        assert_eq!(selected.accounts, vec!["/claude-a"]);
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn codex_probe_maps_non_codex_limit_id_to_codex_pool_for_routing() {
        let fallback_body = json!({"rateLimits":{
            "limitId":"codex_custom",
            "primary":{"usedPercent":20,"windowDurationMins":300,"resetsAt":1796564198},
            "secondary":{"usedPercent":30,"windowDurationMins":10080,"resetsAt":1796650598}
        }});
        let fallback_w = codex_windows(&fallback_body);
        assert_eq!(fallback_w.len(), 2);
        assert_eq!(fallback_w[0]["pool"], "codex");
        assert_eq!(fallback_w[0]["limit_id"], "codex_custom");
        assert_eq!(fallback_w[1]["pool"], "codex");
        assert_eq!(fallback_w[1]["limit_id"], "codex_custom");

        let by_id_body = json!({"rateLimitsByLimitId":{
            "codex_spark":{
                "primary":{"usedPercent":10,"windowDurationMins":300},
                "secondary":{"usedPercent":25,"windowDurationMins":10080}
            }
        }});
        let by_id_w = codex_windows(&by_id_body);
        assert_eq!(by_id_w[0]["pool"], "codex");
        assert_eq!(by_id_w[0]["limit_id"], "codex_spark");

        let snapshot = json!({"accounts": [
            {"runtime": "codex", "account": "/codex-a", "windows": fallback_w},
            {"runtime": "codex", "account": "/codex-b", "windows": by_id_w}
        ]});
        assert_eq!(
            account_remaining(&snapshot, "codex", "/codex-a"),
            Some(70.0)
        );
        assert_eq!(
            account_remaining(&snapshot, "codex", "/codex-b"),
            Some(75.0)
        );

        // Empty rateLimits produces no windows (status stays unavailable).
        assert!(codex_windows(&json!({"rateLimits": {}})).is_empty());
    }

    // spec: specs/ap/status.md#R56
    #[test]
    fn codex_probe_keeps_other_limit_ids_out_of_codex_pool_when_codex_limit_present() {
        let body = json!({"rateLimitsByLimitId": {
            "codex": {
                "primary": {"usedPercent": 10, "windowDurationMins": 300, "resetsAt": 1796564198}
            },
            "codex_other": {
                "primary": {"usedPercent": 100, "windowDurationMins": 300, "resetsAt": 1796564198}
            }
        }});
        let windows = codex_windows(&body);
        assert_eq!(windows.len(), 2);
        let codex_w = windows.iter().find(|w| w["limit_id"] == "codex").unwrap();
        let other_w = windows
            .iter()
            .find(|w| w["limit_id"] == "codex_other")
            .unwrap();
        assert_eq!(codex_w["pool"], "codex");
        assert_eq!(other_w["pool"], "codex_other");

        let snapshot = json!({"accounts": [
            {"runtime": "codex", "account": "/codex-a", "windows": windows}
        ]});
        assert_eq!(
            account_remaining(&snapshot, "codex", "/codex-a"),
            Some(90.0)
        );
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn select_route_orders_accounts_of_a_static_fallback_route() {
        let mut policy = sample_quota_policy();
        policy["quota_routing"]["min_remaining_percent"] = json!(15);
        let cfg = config(&policy).unwrap().unwrap();
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 0.0, "disabled": false}
            ]},
            {"runtime": "agy", "account": "/agy-b", "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 66.0, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 14.0}
            ]}
        ]});
        let requested = SelectedRoute {
            runtime: "agy".into(),
            model: "gemini-4-neon-high".into(),
            effort: "high".into(),
            accounts: vec!["/agy-a".into(), "/agy-b".into()],
        };
        let selected = select_route(
            &policy,
            &cfg,
            &snapshot,
            "reviewer",
            &requested,
            None,
            |c| c.runtime == "agy",
        );
        assert_eq!(
            selected,
            SelectedRoute {
                accounts: vec!["/agy-b".into(), "/agy-a".into()],
                ..requested.clone()
            }
        );

        let empty = json!({"accounts": []});
        let unmeasured_req = SelectedRoute {
            accounts: vec!["/agy-b".into(), "/agy-a".into()],
            ..requested
        };
        assert_eq!(
            select_route(
                &policy,
                &cfg,
                &empty,
                "reviewer",
                &unmeasured_req,
                None,
                |c| c.runtime == "agy",
            ),
            unmeasured_req
        );
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn order_route_accounts_keeps_duplicates_and_applies_only_to_agy_and_codex_fallback() {
        let mut policy = sample_quota_policy();
        policy["quota_routing"]["min_remaining_percent"] = json!(15);
        policy["quota_routing"]["capacity"] = json!({"/agy-a": 1, "/agy-b": 2});
        let cfg = config(&policy).unwrap().unwrap();
        let snapshot = json!({"accounts": [
            {"runtime": "agy", "account": "/agy-a", "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 10.0, "disabled": false}
            ]},
            {"runtime": "agy", "account": "/agy-b", "windows": [
                {"pool": "Gemini Models", "window": "weekly", "remaining_percent": 20.0, "disabled": false}
            ]},
            {"runtime": "codex", "account": "/codex-a", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 5.0}
            ]},
            {"runtime": "codex", "account": "/codex-b", "windows": [
                {"pool": "codex", "window": "primary", "remaining_percent": 25.0}
            ]},
            {"runtime": "claude", "account": "/claude-a", "windows": [
                {"window": "five_hour", "remaining_percent": 5.0}
            ]},
            {"runtime": "claude", "account": "/claude-b", "windows": [
                {"window": "five_hour", "remaining_percent": 50.0}
            ]}
        ]});
        let ordered = order_route_accounts(
            &cfg,
            &snapshot,
            "agy",
            "gemini-4-neon-high",
            &[
                "/agy-a".into(),
                "/agy-u1".into(),
                "/agy-b".into(),
                "/agy-a".into(),
                "/agy-u2".into(),
                "/agy-b".into(),
            ],
        );
        assert_eq!(
            ordered,
            vec!["/agy-b", "/agy-b", "/agy-u1", "/agy-u2", "/agy-a", "/agy-a"]
        );

        let codex_req = SelectedRoute {
            runtime: "codex".into(),
            model: "gpt-6.2-sol".into(),
            effort: "high".into(),
            accounts: vec!["/codex-a".into(), "/codex-u".into(), "/codex-b".into()],
        };
        let codex_fb = select_route(
            &policy,
            &cfg,
            &snapshot,
            "reviewer",
            &codex_req,
            None,
            |_| true,
        );
        assert_eq!(codex_fb.accounts, vec!["/codex-b", "/codex-u", "/codex-a"]);

        let claude_req = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/claude-a".into(), "/claude-b".into()],
        };
        let claude_fb = select_route(
            &policy,
            &cfg,
            &snapshot,
            "reviewer",
            &claude_req,
            None,
            |_| true,
        );
        assert_eq!(claude_fb, claude_req);
    }

    #[test]
    fn parallel_live_probes_preserve_order_and_run_concurrently() {
        let targets = [("agy", "/a"), ("agy", "/b"), ("codex", "/c")];
        let latch = (std::sync::Mutex::new(0usize), std::sync::Condvar::new());
        let out = probe_live_concurrently(&targets, MAX_PARALLEL_PROBES, |rt, acct| {
            // Bounded latch (5s watchdog) instead of unbounded Barrier so a failure cannot hang CI.
            let (lock, cvar) = &latch;
            let mut arrived = lock.lock().unwrap();
            *arrived += 1;
            if *arrived == 3 {
                cvar.notify_all();
            } else {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while *arrived < 3 {
                    let rem = deadline.saturating_duration_since(std::time::Instant::now());
                    assert!(
                        !rem.is_zero(),
                        "timed out waiting for parallel live probe threads ({}/3 arrived)",
                        *arrived
                    );
                    let (guard, timeout) = cvar.wait_timeout(arrived, rem).unwrap();
                    arrived = guard;
                    assert!(
                        !timeout.timed_out() || *arrived == 3,
                        "timed out waiting for parallel live probe threads ({}/3 arrived)",
                        *arrived
                    );
                }
            }
            (rt.to_owned(), acct.to_owned())
        });
        assert_eq!(
            out,
            vec![
                Some(("agy".to_owned(), "/a".to_owned())),
                Some(("agy".to_owned(), "/b".to_owned())),
                Some(("codex".to_owned(), "/c".to_owned())),
            ]
        );

        // Chunk boundary (max_parallel=2 across 5 items) and panic degradation to None.
        let five = [
            ("agy", "/1"),
            ("agy", "/2"),
            ("agy", "/3"),
            ("codex", "/4"),
            ("codex", "/5"),
        ];
        let chunked = probe_live_concurrently(&five, 2, |_, acct| {
            assert_ne!(acct, "/3", "boom");
            acct.to_owned()
        });
        assert_eq!(
            chunked,
            vec![
                Some("/1".to_owned()),
                Some("/2".to_owned()),
                None,
                Some("/4".to_owned()),
                Some("/5".to_owned()),
            ]
        );
    }

    // spec: specs/ap/policy.md#R22
    #[test]
    fn multi_family_agy_claude_opus_verifies_google_implementer_and_blocks_anthropic() {
        let mut policy = multi_family_test_policy();
        let agy_claude_opus =
            json!({"runtime": "agy", "model": "claude-opus-5-5-high", "effort": "high"});
        for tier in ["review_large", "review_medium"] {
            let entries = policy["quota_routing"]["tiers"][tier]
                .as_array_mut()
                .unwrap();
            assert_eq!(entries[0]["model"], "opus");
            entries.insert(1, agy_claude_opus.clone());
        }
        let requested = SelectedRoute {
            runtime: "claude".into(),
            model: "opus".into(),
            effort: "high".into(),
            accounts: vec!["/root/.claude".into()],
        };
        let pool = |name: &str, pct: f64| json!({"pool": name, "window": "weekly", "remaining_percent": pct, "disabled": false});
        let snapshot = json!({"accounts": [
            {"runtime": "claude", "account": "/root/.claude", "windows": [{"window": "seven_day", "remaining_percent": 1.0}]},
            {"runtime": "codex", "account": "/root/.codex-template", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 1.4}]},
            {"runtime": "agy", "account": "/root/.agy-accounts/a", "windows": [pool("Gemini Models", 77.0), pool("Claude and GPT models", 1.0)]},
            {"runtime": "agy", "account": "/root/.agy-accounts/b", "windows": [pool("Gemini Models", 98.0), pool("Claude and GPT models", 100.0)]}
        ]});

        // 1. Google implementer (`agy/gemini-*`) with claude=1.0% and codex=1.4% (< 2%) selects `agy/claude-opus-5-5-high` (`anthropic`) on healthy Account B (`100%`), single account for bare `agy` runtime.
        let cfg = config(&policy).unwrap().unwrap();
        assert_eq!(cfg.min_remaining_percent, 2.0);
        assert!(agy_authors_pure_google(&policy, &cfg));
        let snapshot_both_agy_healthy = json!({"accounts": [
            {"runtime": "claude", "account": "/root/.claude", "windows": [{"window": "seven_day", "remaining_percent": 1.0}]},
            {"runtime": "codex", "account": "/root/.codex-template", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 1.4}]},
            {"runtime": "agy", "account": "/root/.agy-accounts/a", "windows": [pool("Gemini Models", 77.0), pool("Claude and GPT models", 8.5)]},
            {"runtime": "agy", "account": "/root/.agy-accounts/b", "windows": [pool("Gemini Models", 98.0), pool("Claude and GPT models", 100.0)]}
        ]});
        let avoid_google = Avoid {
            runtimes: &["agy".to_owned()],
            family: Some("google"),
        };
        for (snap, expected_acct) in [
            (&snapshot, "/root/.agy-accounts/b"),
            (&snapshot_both_agy_healthy, "/root/.agy-accounts/a"),
        ] {
            let live = select_judged_route_with_snapshot(
                &mut NoProbe,
                &policy,
                None,
                "reviewer",
                &requested,
                None,
                false,
                None,
                &avoid_google,
                Some(snap),
            )
            .unwrap();
            assert_eq!(live.same_family, None);
            assert_eq!(live.route.runtime, "agy");
            assert_eq!(live.route.model, "claude-opus-5-5-high");
            assert_eq!(live.route.effort, "high");
            assert_eq!(live.route.accounts, vec![expected_acct]);
        }

        // 2. Anthropic implementer (`claude/opus`) refuses `agy/claude-opus-5-5-high` (`anthropic == anthropic`); with codex=1.4% and agy Gemini short (0.5% < 2%), fails closed `cross_family_unavailable`.
        let snapshot_gemini_short = json!({"accounts": [
            {"runtime": "claude", "account": "/root/.claude", "windows": [{"window": "seven_day", "remaining_percent": 1.0}]},
            {"runtime": "codex", "account": "/root/.codex-template", "windows": [{"pool": "codex", "window": "primary", "remaining_percent": 1.4}]},
            {"runtime": "agy", "account": "/root/.agy-accounts/a", "windows": [pool("Gemini Models", 0.5), pool("Claude and GPT models", 100.0)]},
            {"runtime": "agy", "account": "/root/.agy-accounts/b", "windows": [pool("Gemini Models", 0.5), pool("Claude and GPT models", 100.0)]}
        ]});
        let avoid_anthropic = Avoid {
            runtimes: &["claude".to_owned()],
            family: Some("anthropic"),
        };
        let err = select_judged_route_with_snapshot(
            &mut NoProbe,
            &policy,
            None,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &avoid_anthropic,
            Some(&snapshot_gemini_short),
        )
        .unwrap_err();
        assert_eq!(err.code, "cross_family_unavailable");

        // 3. Mixed multi-stage author histories (`[claude, agy]` or `[agy, claude]`) fail closed in BOTH directions!
        // 3a. `implementer=claude/opus` + `fixer=agy/gemini-*` -> `avoid = {runtimes: [claude, agy], family: google}`:
        // `agy/claude-opus-5-5-high` MUST be refused (since `claude` touched the unit), failing closed when codex is short.
        let avoid_mixed_claude_then_agy = Avoid {
            runtimes: &["claude".to_owned(), "agy".to_owned()],
            family: Some("google"),
        };
        let err = select_judged_route_with_snapshot(
            &mut NoProbe,
            &policy,
            None,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &avoid_mixed_claude_then_agy,
            Some(&snapshot),
        )
        .unwrap_err();
        assert_eq!(err.code, "cross_family_unavailable");

        // 3b. `implementer=agy/gemini-*` + `fixer=claude/opus` -> `avoid = {runtimes: [agy, claude], family: anthropic}`:
        // `agy/gemini-4-neon-high` MUST be refused (since `agy` touched the unit), failing closed when codex is short.
        let avoid_mixed_agy_then_claude = Avoid {
            runtimes: &["agy".to_owned(), "claude".to_owned()],
            family: Some("anthropic"),
        };
        let err = select_judged_route_with_snapshot(
            &mut NoProbe,
            &policy,
            None,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &avoid_mixed_agy_then_claude,
            Some(&snapshot),
        )
        .unwrap_err();
        assert_eq!(err.code, "cross_family_unavailable");

        // 3c. `implementer=claude/opus` (`anthropic`) + `fixer=codex/gpt-6.2-sol` (`openai`) ->
        // `avoid = {runtimes: [claude, codex], family: openai}` with Gemini short: `agy/claude-opus-5-5-high`
        // (`anthropic`) MUST be refused even though `"agy"` is not in `avoid.runtimes` and `"anthropic" != "openai"`.
        let avoid_mixed_claude_then_codex = Avoid {
            runtimes: &["claude".to_owned(), "codex".to_owned()],
            family: Some("openai"),
        };
        let err = select_judged_route_with_snapshot(
            &mut NoProbe,
            &policy,
            None,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &avoid_mixed_claude_then_codex,
            Some(&snapshot_gemini_short),
        )
        .unwrap_err();
        assert_eq!(err.code, "cross_family_unavailable");

        // 3d. If a policy places a non-google `agy` model in an author tier (`large`), `agy_authors_pure_google` turns false and `agy/claude-opus-5-5-high` is refused fail-closed.
        let mut impure_policy = policy.clone();
        impure_policy["quota_routing"]["tiers"]["large"]
            .as_array_mut()
            .unwrap()
            .push(json!({"runtime": "agy", "model": "claude-opus-5-5-high", "effort": "high"}));
        let impure_cfg = config(&impure_policy).unwrap().unwrap();
        assert!(!agy_authors_pure_google(&impure_policy, &impure_cfg));
        let err = select_judged_route_with_snapshot(
            &mut NoProbe,
            &impure_policy,
            None,
            "reviewer",
            &requested,
            None,
            false,
            None,
            &avoid_google,
            Some(&snapshot),
        )
        .unwrap_err();
        assert_eq!(err.code, "cross_family_unavailable");

        // 4. Non-review author selection (`implementer`, `fixer`, `writer`) under `cross_family: true` refuses a static non-google `agy` route even outside `large`/`medium`.
        let static_non_google_agy = SelectedRoute {
            runtime: "agy".into(),
            model: "claude-opus-5-5-high".into(),
            effort: "high".into(),
            accounts: vec!["/root/.agy-accounts/b".into()],
        };
        let err = select_live_route(
            &mut NoProbe,
            &policy,
            None,
            "implementer",
            &static_non_google_agy,
            None,
            None,
            &[],
        )
        .unwrap_err();
        assert_eq!(err.code, "verifier_same_family");

        // 5. Unknown family or None `avoid.family` still blocks `avoid.runtimes` fail-closed.
        assert!(avoids(
            &Avoid {
                runtimes: &["agy".to_owned()],
                family: None
            },
            false,
            true,
            &RouteCandidate {
                runtime: "agy".into(),
                model: "claude-opus-5-5-high".into(),
                effort: "high".into(),
            }
        ));
        assert!(avoids(
            &avoid_google,
            false,
            true,
            &RouteCandidate {
                runtime: "agy".into(),
                model: "invented-unknown-high".into(),
                effort: "high".into(),
            }
        ));
    }
}
