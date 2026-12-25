//! The detector `checks` of `ap watch` (`specs/ap/watch.md` R20, R23 to R25, R37): GitHub main
//! workflow conclusions, open Dependabot alerts, settings drift from `github/apply --check`, and
//! stage-token expiry via `gh api --include /rate_limit`.
use super::{Read, Reading, Severity, Signal, epoch, utc};
use crate::host::{Failure, Reply, System};
use crate::store;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

pub const GITHUB_APPLY: &str = "/root/workspace/platforms/lifecycle-platform/github/apply";
pub const GITHUB_REPOSITORIES: &str =
    "/root/workspace/platforms/lifecycle-platform/github/repositories.json";
const GH_MS: u64 = 30_000;
const READ_SETTINGS_MS: u64 = 300_000;
const SETTINGS_MAX_AGE: u64 = 2 * 3_600;
const TOKEN_EXPIRY_WINDOW: u64 = 14 * 86_400;
const PAT_PREFIX: &str = "github_pat_";

fn github_apply(s: &impl System) -> String {
    s.platforms_root()
        .join("lifecycle-platform/github/apply")
        .to_string_lossy()
        .into_owned()
}

fn github_repositories(s: &impl System) -> String {
    s.platforms_root()
        .join("lifecycle-platform/github/repositories.json")
        .to_string_lossy()
        .into_owned()
}

fn failure_cause(f: &Failure) -> &str {
    f.detail["cause"].as_str().unwrap_or(f.code)
}

fn exit_label(r: &Reply) -> String {
    match r.exit {
        Some(code) => format!("exit {code}"),
        None => "non-zero exit".to_owned(),
    }
}

/// Runs `github/apply --check` through `System::call` with its 300 s bound (R1, R25).
pub(crate) fn run_settings_check(s: &mut impl System) -> Result<Reply, Failure> {
    let apply_path = github_apply(s);
    let repos_path = github_repositories(s);
    let args = [
        "-I".to_owned(),
        "-B".to_owned(),
        apply_path,
        "--check".to_owned(),
        "--file".to_owned(),
        repos_path,
    ];
    s.call("python3", &args, &Value::Null, READ_SETTINGS_MS)
}

fn vuln_alert_repos(s: &impl System) -> Result<BTreeSet<String>, String> {
    let repos_path = github_repositories(s);
    let bytes = s
        .read(&repos_path)
        .map_err(|_| format!("{repos_path} cannot be read"))?;
    let v: Value =
        serde_json::from_slice(&bytes).map_err(|_| format!("{repos_path} is not JSON"))?;
    let list = v["repositories"]
        .as_array()
        .ok_or_else(|| format!("{repos_path} lacks repositories"))?;
    let mut enabled = BTreeSet::new();
    for entry in list {
        let name = entry["repository"]
            .as_str()
            .ok_or_else(|| format!("{repos_path} has an entry without repository"))?;
        if entry["vulnerability_alerts"] == true {
            enabled.insert(name.to_owned());
        }
    }
    Ok(enabled)
}

fn collect_main_red(
    s: &mut impl System,
    policy: &Value,
    repo: &str,
    out: &mut Vec<Signal>,
) -> Result<(), String> {
    let words = [
        "run",
        "list",
        "-R",
        repo,
        "--branch",
        "main",
        "--limit",
        "20",
        "--json",
        "workflowName,status,conclusion,headSha,createdAt",
    ];
    let args: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let r =
        crate::gate::call_gh(s, policy, Some(repo), &args, &Value::Null, GH_MS).map_err(|f| {
            format!(
                "gh {} could not run ({})",
                words.join(" "),
                failure_cause(&f)
            )
        })?;
    if !r.success {
        return Err(format!("gh run list {repo} failed ({})", exit_label(&r)));
    }
    let runs: Value =
        serde_json::from_slice(&r.stdout).map_err(|_| format!("gh run list {repo}: not JSON"))?;
    let runs = runs
        .as_array()
        .ok_or_else(|| format!("gh run list {repo}: not an array"))?;
    let mut newest: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for run in runs {
        if !run.is_object() {
            return Err(format!("gh run list {repo}: entry is not an object"));
        }
        let workflow = run["workflowName"]
            .as_str()
            .filter(|w| !w.is_empty())
            .ok_or_else(|| format!("gh run list {repo}: missing workflowName"))?;
        let status = run["status"]
            .as_str()
            .ok_or_else(|| format!("gh run list {repo}: missing status"))?;
        let created_at = run["createdAt"]
            .as_str()
            .ok_or_else(|| format!("gh run list {repo}: missing createdAt"))?;
        let head_sha = run["headSha"]
            .as_str()
            .ok_or_else(|| format!("gh run list {repo}: missing headSha"))?;
        if status != "completed" {
            continue;
        }
        let conclusion = match &run["conclusion"] {
            Value::Null => "-",
            Value::String(c) if c.is_empty() => "-",
            Value::String(c) => c.as_str(),
            _ => return Err(format!("gh run list {repo}: invalid conclusion")),
        };
        let replace = newest
            .get(workflow)
            .is_none_or(|(prev, _, _)| created_at > prev.as_str());
        if replace {
            newest.insert(
                workflow.to_owned(),
                (
                    created_at.to_owned(),
                    conclusion.to_owned(),
                    head_sha.to_owned(),
                ),
            );
        }
    }
    for (workflow, (_, conclusion, head_sha)) in newest {
        if conclusion != "success" && conclusion != "skipped" {
            let head12: String = head_sha.chars().take(12).collect();
            out.push(Signal::new(
                format!("main red {repo} {workflow}"),
                Severity::Act,
                &format!("workflow {workflow} on {repo} main concluded {conclusion}"),
                format!("workflow {workflow}, conclusion {conclusion}, head {head12}"),
            ));
        }
    }
    Ok(())
}

fn is_dependabot_off(reply: &Reply) -> bool {
    const DISABLED_MSG: &str = "Dependabot alerts are disabled for this repository.";
    if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&reply.bytes) {
        let is_403 = obj.get("status").is_some_and(|v| v == "403" || v == 403);
        let msg = obj.get("message").and_then(Value::as_str);
        return is_403 && msg == Some(DISABLED_MSG);
    }
    let text = String::from_utf8_lossy(&reply.bytes);
    text.contains("(HTTP 403)") && text.contains(DISABLED_MSG)
}

fn severity_rank(s: &str) -> u8 {
    match s {
        "critical" => 4,
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

/// Calls `gh` for Dependabot alerts (`specs/ap/watch.md` R24): NEVER uses `stage_tokens`; uses
/// optional `units.github.watch_tokens[repo]` (strict `github_pat_`, failing closed if unreadable
/// or malformed), else explicit `GH_CONFIG_DIR` (`/root/.config/gh` via `call_env`, independent
/// of `$HOME`).
fn call_gh_dependabot(
    s: &mut impl System,
    policy: &Value,
    repo: &str,
    endpoint: &str,
) -> Result<Reply, String> {
    let args = vec!["api".to_owned(), endpoint.to_owned()];
    if let Some(tokens_val) = policy
        .pointer("/units/github/watch_tokens")
        .filter(|v| !v.is_null())
    {
        let tokens_obj = tokens_val
            .as_object()
            .ok_or_else(|| "policy units.github.watch_tokens is not an object".to_owned())?;
        if let Some((_, path_val)) = crate::policy::member_of(tokens_obj, repo) {
            let path = path_val
                .as_str()
                .filter(|p| !p.is_empty())
                .ok_or_else(|| format!("watch token for {repo} is unusable (token_unreadable)"))?;
            let token = read_stage_token(s, path)
                .map_err(|status| format!("watch token for {repo} is unusable ({status})"))?;
            let reply = s
                .call_env("gh", &args, &Value::Null, GH_MS, &[("GH_TOKEN", &token)])
                .map_err(|f| format!("gh api {endpoint} could not run ({})", failure_cause(&f)));
            drop(token);
            return reply;
        }
    }
    crate::gate::call_gh_host_login(s, &args, &Value::Null, GH_MS)
        .map_err(|f| format!("gh api {endpoint} could not run ({})", failure_cause(&f)))
}

fn collect_dependabot(
    s: &mut impl System,
    policy: &Value,
    repo: &str,
    out: &mut Vec<Signal>,
) -> Result<(), String> {
    let endpoint = format!("repos/{repo}/dependabot/alerts?state=open&per_page=100");
    let r = call_gh_dependabot(s, policy, repo, &endpoint)?;
    if !r.success {
        if is_dependabot_off(&r) {
            return Ok(());
        }
        return Err(format!(
            "gh api dependabot {repo} failed ({})",
            exit_label(&r)
        ));
    }
    let alerts: Value = serde_json::from_slice(&r.stdout)
        .map_err(|_| format!("gh api dependabot {repo}: not JSON"))?;
    let alerts = alerts
        .as_array()
        .ok_or_else(|| format!("gh api dependabot {repo}: not an array"))?;
    if alerts.is_empty() {
        return Ok(());
    }
    let mut highest = "unknown";
    let mut best_rank = 0;
    for alert in alerts {
        if !alert.is_object() {
            return Err(format!(
                "gh api dependabot {repo}: alert entry is not an object"
            ));
        }
        let sev = alert["security_vulnerability"]["severity"]
            .as_str()
            .or_else(|| alert["security_advisory"]["severity"].as_str())
            .or_else(|| alert["severity"].as_str())
            .unwrap_or("unknown");
        let rank = severity_rank(sev);
        if rank > best_rank {
            best_rank = rank;
            highest = sev;
        }
    }
    let count = alerts.len();
    out.push(Signal::new(
        format!("dependabot {repo}"),
        Severity::Act,
        &format!("{repo} has {count} open dependabot alerts (highest {highest})"),
        format!("open alerts: {count}, highest severity: {highest}"),
    ));
    Ok(())
}

struct FailedSettingsRead {
    cause: String,
    read_at: String,
    last_good_read_at: String,
}

struct SettingsFile {
    answer: Value,
    failed_read: Option<FailedSettingsRead>,
    last_good_repos: BTreeMap<String, (u64, Value)>,
}

fn read_settings(s: &impl System, dir: &Path, now: u64) -> Result<SettingsFile, String> {
    let path = dir.join("settings.json");
    let path_str = path.to_string_lossy();
    let bytes = match s.read(&path_str) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err("settings.json absent".to_owned()),
        Err(e) => return Err(format!("settings.json cannot be read: {e}")),
    };
    let Some(obj) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
    else {
        return Err("settings.json malformed".to_owned());
    };
    let Some(read_at_str) = obj.get("read_at").and_then(Value::as_str) else {
        return Err("settings.json malformed".to_owned());
    };
    let Some(read_at) = epoch(read_at_str) else {
        return Err("settings.json malformed".to_owned());
    };
    let Some(exit_val) = obj.get("exit") else {
        return Err("settings.json malformed".to_owned());
    };
    if !exit_val.is_null() && !(exit_val.is_i64() || exit_val.is_u64()) {
        return Err("settings.json malformed".to_owned());
    }
    let Some(cause_val) = obj.get("cause") else {
        return Err("settings.json malformed".to_owned());
    };
    let cause = match cause_val {
        Value::Null => None,
        Value::String(c) if !c.is_empty() => Some(c.as_str()),
        _ => return Err("settings.json malformed".to_owned()),
    };
    let Some(answer) = obj.get("answer") else {
        return Err("settings.json malformed".to_owned());
    };
    if cause.is_none() && !answer.is_object() {
        return Err("settings.json malformed".to_owned());
    }
    let last_good = match obj.get("last_good") {
        None | Some(Value::Null) => None,
        Some(Value::Object(lg)) => {
            let Some(lg_read_at_str) = lg.get("read_at").and_then(Value::as_str) else {
                return Err("settings.json malformed".to_owned());
            };
            let Some(lg_read_at) = epoch(lg_read_at_str) else {
                return Err("settings.json malformed".to_owned());
            };
            let Some(lg_answer) = lg.get("answer").filter(|v| v.is_object()) else {
                return Err("settings.json malformed".to_owned());
            };
            Some((lg_read_at, lg_read_at_str, lg_answer))
        }
        Some(_) => return Err("settings.json malformed".to_owned()),
    };
    let last_good_repos = match obj.get("last_good_repos") {
        None | Some(Value::Null) => {
            let mut map = BTreeMap::new();
            if let Some((lg_read_at, _, lg_answer)) = last_good
                && let Some(repos) = lg_answer["repositories"].as_array()
            {
                for entry in repos {
                    if let Some(repo) = entry["repository"].as_str()
                        && entry["result"].as_str().is_some_and(|r| r != "failed")
                    {
                        map.insert(repo.to_owned(), (lg_read_at, entry.clone()));
                    }
                }
            }
            map
        }
        Some(Value::Object(raw)) => {
            let mut map = BTreeMap::new();
            for (repo, val) in raw {
                let Some(m) = val.as_object() else {
                    return Err("settings.json malformed".to_owned());
                };
                let Some(ts) = m.get("read_at").and_then(Value::as_str).and_then(epoch) else {
                    return Err("settings.json malformed".to_owned());
                };
                let Some(entry) = m.get("entry").filter(|e| e.is_object()) else {
                    return Err("settings.json malformed".to_owned());
                };
                map.insert(repo.clone(), (ts, entry.clone()));
            }
            map
        }
        Some(_) => return Err("settings.json malformed".to_owned()),
    };
    let age = now.saturating_sub(read_at);
    if age > SETTINGS_MAX_AGE {
        return Err(format!("settings.json stale {} min", age / 60));
    }
    if let Some(c) = cause {
        // A legacy `settings.json` written before per-repository handling kept `cause: "failed"`
        // alongside the parsed JSON answer; read it repository by repository as well.
        if c == "failed" && answer.is_object() {
            return Ok(SettingsFile {
                answer: answer.clone(),
                failed_read: None,
                last_good_repos,
            });
        }
        if let Some((lg_read_at, lg_read_at_str, lg_answer)) = last_good
            && now.saturating_sub(lg_read_at) <= SETTINGS_MAX_AGE
        {
            return Ok(SettingsFile {
                answer: lg_answer.clone(),
                failed_read: Some(FailedSettingsRead {
                    cause: c.to_owned(),
                    read_at: read_at_str.to_owned(),
                    last_good_read_at: lg_read_at_str.to_owned(),
                }),
                last_good_repos,
            });
        }
        return Err(format!("settings read {c}"));
    }
    Ok(SettingsFile {
        answer: answer.clone(),
        failed_read: None,
        last_good_repos,
    })
}

fn collect_settings(
    v: &Value,
    now: u64,
    last_good_repos: &BTreeMap<String, (u64, Value)>,
    out: &mut Vec<Signal>,
    unknown: &mut Vec<String>,
) -> Result<(), String> {
    let repos = v["repositories"]
        .as_array()
        .filter(|_| v["mode"] == "check")
        .ok_or_else(|| "github/apply answer lacks mode=check or repositories".to_owned())?;
    for entry in repos {
        let repo = entry["repository"]
            .as_str()
            .ok_or_else(|| "github/apply entry lacks repository".to_owned())?;
        let result = entry["result"]
            .as_str()
            .ok_or_else(|| format!("github/apply entry for {repo} lacks result"))?;
        let _ = entry["differences"]
            .as_array()
            .ok_or_else(|| format!("github/apply entry for {repo} lacks differences"))?;
        let effective = if result == "failed" {
            if let Some((lg_read_at, lg_entry)) = last_good_repos.get(repo)
                && now.saturating_sub(*lg_read_at) <= SETTINGS_MAX_AGE
                && lg_entry["result"].as_str().is_some_and(|r| r != "failed")
            {
                lg_entry
            } else {
                let code = entry["code"].as_str().unwrap_or("-");
                out.push(Signal::new(
                    format!("settings {repo} unreadable"),
                    Severity::Act,
                    &format!("{repo} could not be read by github/apply"),
                    format!("repository {repo}, result failed, code {code}"),
                ));
                let fam = format!("settings {repo}");
                if !unknown.iter().any(|u| u == &fam) {
                    unknown.push(fam);
                }
                continue;
            }
        } else {
            entry
        };
        let eff_result = effective["result"]
            .as_str()
            .ok_or_else(|| format!("github/apply entry for {repo} lacks result"))?;
        let diffs = effective["differences"]
            .as_array()
            .ok_or_else(|| format!("github/apply entry for {repo} lacks differences"))?;
        match eff_result {
            "same" | "differs" | "refused" => {
                if eff_result == "refused" {
                    let code = effective["code"].as_str().unwrap_or("-");
                    out.push(Signal::new(
                        format!("settings {repo} classic protection"),
                        Severity::Act,
                        &format!("{repo} has classic branch protection"),
                        format!("repository {repo}, result refused, code {code}"),
                    ));
                }
                for diff in diffs {
                    let setting = diff["setting"]
                        .as_str()
                        .ok_or_else(|| format!("github/apply diff for {repo} lacks setting"))?;
                    let present = diff
                        .get("present")
                        .ok_or_else(|| format!("github/apply diff for {repo} lacks present"))?;
                    let wanted = diff
                        .get("wanted")
                        .ok_or_else(|| format!("github/apply diff for {repo} lacks wanted"))?;
                    let severity = if wanted.is_null() {
                        Severity::Info
                    } else {
                        Severity::Act
                    };
                    let what = if wanted.is_null() {
                        format!("{repo} has unlisted {setting}")
                    } else {
                        format!("{repo} differs on {setting}")
                    };
                    out.push(Signal::new(
                        format!("settings {repo} {setting}"),
                        severity,
                        &what,
                        format!("setting {setting}: present {present}, wanted {wanted}"),
                    ));
                }
            }
            other => return Err(format!("github/apply unknown result {other} for {repo}")),
        }
    }
    Ok(())
}

/// Parse a `github-authentication-token-expiration` header value into UTC epoch seconds.
/// Accepts RFC 3339 (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) and GitHub's UTC header form
/// (`YYYY-MM-DD HH:MM:SS UTC` or `YYYY-MM-DD HH:MM:SS ±HHMM`/`±HH:MM`).
pub fn parse_token_expiry(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let b = s.as_bytes();
    if b.len() < 20 || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    let iso_base = format!("{}T{}Z", &s[..10], &s[11..19]);
    let base_secs = i64::try_from(epoch(&iso_base)?).ok()?;
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let offset_secs: i64 = if matches!(rest, "Z" | "z" | " UTC") {
        0
    } else {
        let tz = rest.strip_prefix(' ').unwrap_or(rest);
        let tb = tz.as_bytes();
        let sign: i64 = match tb.first()? {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let (hh_str, mm_str) = match tb.len() {
            6 if tb[3] == b':' => (&tz[1..3], &tz[4..6]),
            5 => (&tz[1..3], &tz[3..5]),
            _ => return None,
        };
        if !hh_str.bytes().all(|c| c.is_ascii_digit())
            || !mm_str.bytes().all(|c| c.is_ascii_digit())
        {
            return None;
        }
        let hh: i64 = hh_str.parse().ok()?;
        let mm: i64 = mm_str.parse().ok()?;
        if hh > 23 || mm > 59 {
            return None;
        }
        sign * (hh * 3_600 + mm * 60)
    };
    u64::try_from(base_secs.checked_sub(offset_secs)?).ok()
}

/// Parse the HTTP status code and optional `github-authentication-token-expiration` header
/// from the response header block of `gh api --include`.
fn parse_http_response(stdout: &[u8]) -> Option<(u16, Option<String>)> {
    let text = std::str::from_utf8(stdout).ok()?;
    let mut rest = text;
    loop {
        let (head, tail) = if let Some((h, t)) = rest.split_once("\r\n\r\n") {
            (h, Some(t))
        } else if let Some((h, t)) = rest.split_once("\n\n") {
            (h, Some(t))
        } else {
            (rest, None)
        };
        let mut lines = head.lines().map(|l| l.trim_end_matches('\r'));
        let status_line = lines.next()?;
        let after_http = status_line.strip_prefix("HTTP/")?;
        let (_, after_ver) = after_http.split_once(' ')?;
        let code_str = after_ver.split_whitespace().next()?;
        if code_str.len() != 3 || !code_str.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let status: u16 = code_str.parse().ok()?;
        // Skip interim 1xx or redirect blocks if another HTTP response header immediately follows.
        if let Some(next) = tail
            && next.starts_with("HTTP/")
            && ((100..200).contains(&status) || (300..400).contains(&status))
        {
            rest = next;
            continue;
        }
        let mut expiry = None;
        for line in lines {
            if let Some((name, val)) = line.split_once(':')
                && name
                    .trim()
                    .eq_ignore_ascii_case("github-authentication-token-expiration")
            {
                expiry = Some(val.trim().to_owned());
            }
        }
        return Some((status, expiry));
    }
}

fn is_http_401(reply: &Reply) -> bool {
    if let Some((401, _)) = parse_http_response(&reply.stdout) {
        return true;
    }
    if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&reply.bytes)
        && obj.get("status").is_some_and(|v| v == "401" || v == 401)
    {
        return true;
    }
    let text = String::from_utf8_lossy(&reply.bytes);
    text.contains("(HTTP 401)")
        || text.starts_with("HTTP/2.0 401")
        || text.starts_with("HTTP/2 401")
        || text.starts_with("HTTP/1.1 401")
}

/// Read a stage token file in memory only, trimmed of one trailing newline.
/// Never returns token bytes in any error value.
fn read_stage_token(s: &impl System, path: &str) -> Result<String, &'static str> {
    let bytes = s.read(path).map_err(|_| "token_unreadable")?;
    let trimmed = match bytes.strip_suffix(b"\n") {
        Some(t) => t.strip_suffix(b"\r").unwrap_or(t),
        None => &bytes[..],
    };
    let rest = trimmed.strip_prefix(PAT_PREFIX.as_bytes());
    let valid = rest.is_some_and(|r| {
        (1..=255).contains(&r.len()) && r.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
    });
    if valid {
        String::from_utf8(trimmed.to_vec()).map_err(|_| "token_invalid_form")
    } else {
        Err("token_invalid_form")
    }
}

fn collect_token_expiry(
    s: &mut impl System,
    now: u64,
    policy: &Value,
    out: &mut Vec<Signal>,
) -> Result<(), String> {
    let Some(tokens_val) = policy
        .get("units")
        .and_then(|u| u.get("github"))
        .and_then(|g| g.get("stage_tokens"))
        .filter(|v| !v.is_null())
    else {
        return Ok(());
    };
    let tokens_obj = tokens_val
        .as_object()
        .ok_or_else(|| "policy units.github.stage_tokens is not an object".to_owned())?;
    let mut entries: BTreeMap<&str, &str> = BTreeMap::new();
    for (repo, path_val) in tokens_obj {
        let path = path_val
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| format!("policy units.github.stage_tokens.{repo} is not a path"))?;
        entries.insert(repo.as_str(), path);
    }
    let args: Vec<String> = ["api", "--include", "/rate_limit"]
        .iter()
        .map(|w| (*w).to_owned())
        .collect();
    for (repo, path) in entries {
        let token = match read_stage_token(s, path) {
            Ok(t) => t,
            Err(status) => {
                out.push(Signal::new(
                    format!("token expiry {repo}"),
                    Severity::Act,
                    &format!("stage token file for {repo} is unusable ({status})"),
                    format!("repository {repo}, status {status}"),
                ));
                continue;
            }
        };
        let reply = s
            .call_env("gh", &args, &Value::Null, GH_MS, &[("GH_TOKEN", &token)])
            .map_err(|f| {
                format!(
                    "gh api /rate_limit for {repo} could not run ({})",
                    failure_cause(&f)
                )
            });
        drop(token);
        let reply = reply?;
        if !reply.success {
            if is_http_401(&reply) {
                out.push(Signal::new(
                    format!("token expiry {repo}"),
                    Severity::Act,
                    &format!("stage token for {repo} was rejected (HTTP 401)"),
                    format!("repository {repo}, status unauthorized"),
                ));
                continue;
            }
            return Err(format!(
                "gh api /rate_limit for {repo} failed ({})",
                exit_label(&reply)
            ));
        }
        let Some((status, header)) = parse_http_response(&reply.stdout) else {
            return Err(format!(
                "gh api /rate_limit for {repo}: unreadable HTTP response"
            ));
        };
        if !(200..300).contains(&status) {
            return Err(format!(
                "gh api /rate_limit for {repo}: unexpected HTTP status {status}"
            ));
        }
        let Some(raw_expiry) = header else {
            out.push(Signal::new(
                format!("token expiry {repo}"),
                Severity::Act,
                &format!("stage token expiry header absent for {repo}"),
                format!("repository {repo}, status header_absent"),
            ));
            continue;
        };
        let Some(expires_at) = parse_token_expiry(&raw_expiry) else {
            out.push(Signal::new(
                format!("token expiry {repo}"),
                Severity::Act,
                &format!("stage token expiry header unparsable for {repo}"),
                format!("repository {repo}, status header_unparsable"),
            ));
            continue;
        };
        if expires_at <= now {
            let exp_utc = utc(expires_at);
            out.push(Signal::new(
                format!("token expiry {repo}"),
                Severity::Act,
                &format!("stage token for {repo} expired at {exp_utc}"),
                format!("repository {repo}, status expired, expires_at {exp_utc}"),
            ));
        } else if expires_at.saturating_sub(now) <= TOKEN_EXPIRY_WINDOW {
            let exp_utc = utc(expires_at);
            out.push(Signal::new(
                format!("token expiry {repo}"),
                Severity::Act,
                &format!("stage token for {repo} expires at {exp_utc} (within 14 days)"),
                format!("repository {repo}, status expiring, expires_at {exp_utc}"),
            ));
        }
    }
    Ok(())
}

/// `trunk missing <repository>` (R49): one `ont search` of `trunk` (every page), compared by
/// `repository` with each key of the policy's `repositories`. Reads only; declares nothing.
fn collect_trunk_missing<'a>(
    s: &mut impl System,
    policy_keys: impl Iterator<Item = &'a String>,
    out: &mut Vec<Signal>,
) -> Result<(), String> {
    let trunks = store::search_bulk(s, None, "trunk", vec![])
        .map_err(|f| format!("ont search trunk failed: {}", store::code(&f)))?;
    let declared: BTreeSet<&str> = trunks
        .iter()
        .filter_map(|(_, fields)| fields["repository"].as_str())
        .collect();
    for key in policy_keys {
        if !declared.contains(key.as_str()) {
            out.push(Signal::new(
                format!("trunk missing {key}"),
                Severity::Act,
                &format!("{key} is in the policy's repositories and has no trunk object"),
                format!("repository {key}, policy_key {key}"),
            ));
        }
    }
    Ok(())
}

/// `checks` (R20, R23 to R25, R37, R49): GitHub main workflow runs, open Dependabot alerts,
/// settings, stage-token expiry and the trunks of the policy's repositories.
pub(crate) fn detect(
    s: &mut impl System,
    dir: &Path,
    now: u64,
    policy: &Result<Option<Value>, String>,
) -> Reading {
    let policy = match policy {
        Ok(Some(p)) => p,
        Ok(None) => {
            return Ok(Read {
                signals: vec![],
                unknown: vec![
                    "main red".into(),
                    "dependabot".into(),
                    "settings".into(),
                    "token expiry".into(),
                    "trunk missing".into(),
                ],
                state: None,
            });
        }
        Err(cause) => return Err(cause.clone()),
    };
    let mut r = Read::default();
    if let Some(repos_val) = policy.get("repositories") {
        let repos_map = repos_val
            .as_object()
            .ok_or_else(|| "policy repositories is not an object".to_owned())?;
        let repos: BTreeSet<String> = repos_map.keys().cloned().collect();
        let vuln_enabled = vuln_alert_repos(s)?;
        for repo in &repos {
            collect_main_red(s, policy, repo, &mut r.signals)?;
            if vuln_enabled.contains(repo) {
                collect_dependabot(s, policy, repo, &mut r.signals)?;
            }
        }
        let settings = read_settings(s, dir, now)?;
        if let Some(failed) = settings.failed_read {
            r.signals.push(Signal::new(
                format!("settings read {}", failed.cause),
                Severity::Act,
                &format!(
                    "settings read failed ({}); using last good answer from {}",
                    failed.cause, failed.last_good_read_at
                ),
                format!(
                    "read_at {}, cause {}, last_good {}",
                    failed.read_at, failed.cause, failed.last_good_read_at
                ),
            ));
        }
        collect_settings(
            &settings.answer,
            now,
            &settings.last_good_repos,
            &mut r.signals,
            &mut r.unknown,
        )?;
        collect_trunk_missing(s, repos_map.keys(), &mut r.signals)?;
    } else {
        r.unknown.extend([
            "main red".into(),
            "dependabot".into(),
            "settings".into(),
            "trunk missing".into(),
        ]);
    }
    collect_token_expiry(s, now, policy, &mut r.signals)?;
    Ok(r)
}
