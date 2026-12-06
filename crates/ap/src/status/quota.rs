//! Account quota before dispatch. AGY and Codex are read through their CLI. Claude reports the
//! newest recorded subscription-stage observation per account and window.
use crate::host::{Failure, Host, LIMIT, System, args, error, new_session_id};
use crate::{
    run::{AGY_TOKEN, stamp},
    store,
    watch::epoch,
    work,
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

const PROBE: Duration = Duration::from_secs(15);
const CLAUDE_AGE: Duration = Duration::from_secs(6 * 3600);
const CODEX_REQUESTS: &str = concat!(
    "{\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"ap_quota\",\"version\":\"1\"}}}\n",
    "{\"method\":\"initialized\",\"params\":{}}\n",
    "{\"id\":2,\"method\":\"account/rateLimits/read\"}\n",
);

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
                    if !disabled && remaining.is_none() {
                        return None;
                    }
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

/// A quota call lets AGY create its CLI defaults in an isolated home. Only its sign-in path is
/// Temporary private home for live CLI quota probes. Holds only a 0600 copy of the sign-in
/// file so CLI-created config or SQLite state never mutates a live account template.
struct ProbeHome(PathBuf);

impl Drop for ProbeHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
    pools
        .into_iter()
        .flat_map(|(pool, value)| {
            ["primary", "secondary"].into_iter().filter_map(move |key| {
                let window = &value[key];
                let remaining = 100.0 - percent(&window["usedPercent"], 1.0)?;
                Some(json!({"pool":pool, "window":key, "duration_minutes":
                    window["windowDurationMins"].as_u64(), "remaining_percent":remaining,
                    "resets_at":timestamp(&window["resetsAt"])}))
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
    copy_secret(&source, &home.0.join("auth.json"))?;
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

fn claude_observed(s: &mut impl System, now: SystemTime) -> Result<ClaudeWindows, Failure> {
    let since = stamp(now.checked_sub(CLAUDE_AGE).unwrap_or(UNIX_EPOCH));
    let runs = store::search(
        s,
        None,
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

fn report(s: &mut impl System) -> Result<Value, Failure> {
    let policy = work::policy(s)?.ok_or_else(|| error("policy_absent", "policy"))?;
    let configured = accounts(&policy);
    let path = s
        .environment()
        .into_iter()
        .find(|(key, _)| key == "PATH")
        .map_or_else(|| "/usr/bin:/bin".to_owned(), |(_, value)| value);
    let observations = configured
        .keys()
        .any(|(runtime, _)| *runtime == "claude")
        .then(|| claude_observed(s, s.wall()))
        .transpose();
    let mut rows = Vec::new();
    for (&(runtime, account), routes) in &configured {
        let (source, windows, problem) = match runtime {
            "agy" => (
                "agy_usage",
                agy(s, account, &path).as_ref().map(agy_windows),
                "live_quota_unavailable",
            ),
            "codex" => (
                "codex_app_server",
                codex(s, account, &path).ok().as_ref().map(codex_windows),
                "live_quota_unavailable",
            ),
            "claude" => {
                let name = Path::new(account).file_name();
                let unique = name.is_some()
                    && configured
                        .keys()
                        .filter(|(runtime, path)| {
                            *runtime == "claude" && Path::new(path).file_name() == name
                        })
                        .count()
                        == 1;
                let windows = name
                    .and_then(|name| name.to_str())
                    .filter(|_| unique)
                    .and_then(|name| observations.as_ref().ok()?.as_ref()?.get(name))
                    .map(|windows| windows.values().cloned().collect());
                let problem = if !unique {
                    "ambiguous_account"
                } else if observations.is_err() {
                    "store_unavailable"
                } else {
                    "no_recent_observation"
                };
                ("claude_stage_record", windows, problem)
            }
            _ => unreachable!(),
        };
        let windows = windows.unwrap_or_default();
        let status = if windows.is_empty() {
            "unavailable"
        } else if runtime == "claude" {
            "observed"
        } else {
            "live"
        };
        rows.push(
            json!({"runtime": runtime, "account": account, "routes": routes,
            "source": source, "status": status, "read_at": stamp(s.wall()), "windows": windows,
            "reason": (status == "unavailable").then_some(problem)}),
        );
    }
    Ok(json!({"accounts": rows, "allowed_models": policy["models"]["allowed"]}))
}

fn refusal(f: Failure) -> Value {
    json!({"error":{"code":f.code,"field":f.field,"detail":f.detail}})
}

pub(super) fn cli() -> ExitCode {
    let (result, code) = match report(&mut Host) {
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
    fn codex_probe_isolates_state_from_the_stage_template() {
        use std::os::unix::fs::PermissionsExt;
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
                let auth = codex_home.join("auth.json");
                let meta = fs::symlink_metadata(&auth).unwrap();
                assert!(meta.file_type().is_file());
                assert_eq!(meta.permissions().mode() & 0o777, 0o600);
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
}
