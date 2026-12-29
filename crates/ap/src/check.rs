//! `ap check`: a repository's check for a worktree, on the local PC when the host's policy names it
//! and the PC answers and is not busy, else on this host (`specs/ap/check.md`). The PC's side is the
//! fixed script `check/pc.sh`; what reaches the PC is that script, its arguments and one payload of
//! the worktree's state.
use crate::host::{Answer as Reply, Failure, Host, System, digest, fail, new_session_id};
use crate::run::stamp;
use crate::{door, policy, review};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitCode, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The PC's side, run as `bash -c` (R6 to R12).
const PC_SCRIPT: &str = include_str!("check/pc.sh");
/// The PC's CPUs, its one-minute load, and the `MemAvailable` of its Linux in kB; on the second
/// line the first line of the account's `ont --version` (R19), run once in the login environment
/// (the PC user's `~/.profile`, read in a subshell of its own as the PC's script reads it), outside
/// any sandbox, bounded, its input empty and its errors discarded; and the HEAD of the worktree's
/// repository there, if any (R4): the file read as text, no git run on what a command might have
/// left.
const PROBE: &str = r#"e=$(if [ -r "$HOME/.profile" ]; then . "$HOME/.profile" >/dev/null 2>&1 </dev/null; fi; cb=${CARGO_HOME:-$HOME/.cargo}/bin; [ -d "$cb" ] && case ":${PATH:-}:" in ":$cb:"*) ;; *) PATH="$cb${PATH:+:$PATH}"; export PATH ;; esac; timeout 10 ont --version </dev/null 2>/dev/null) || e=; printf '%s %s %s\n%s\n' "$(nproc)" "$(cut -d ' ' -f 1 /proc/loadavg)" "$(sed -n 's/^MemAvailable: *\([0-9][0-9]*\) kB$/\1/p' /proc/meminfo 2>/dev/null)" "${e%%$'\n'*}"; [ -L "$1/HEAD" ] || head -c 80 -- "$1/HEAD" 2>/dev/null; exit 0"#;
/// The only variables of this process that a `tailscale` child gets (R7): not `LANG` or `LC_*`, which
/// the ssh client's default `SendEnv` would send to the PC, nor an agent socket.
pub(crate) const TAILSCALE_ENV: [&str; 4] = ["PATH", "HOME", "USER", "LOGNAME"];
const DEFAULT_TIMEOUT: u64 = 2_580;
const MAX_TIMEOUT: u64 = 14_400;
/// How long a call that waits for the PC pauses between two looks at it (R4).
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// How long after the deadline this host waits for the PC's own end before it cuts the connection.
const GRACE: Duration = Duration::from_secs(30);
const DEFAULT_LOCK: &str = "/var/lib/agent-platform/build.lock";
const DEFAULT_LOG: &str = "/var/lib/agent-platform/checks.jsonl";
/// Monthly VM-hour state file for `hosts.cloud` (R4).
const DEFAULT_CLOUD_USAGE_FILE: &str = "/var/lib/agent-platform/cloud-usage.json";
/// Windows free physical memory reading written by `scripts/ap-pc-memory` (R4).
const DEFAULT_PC_WINDOWS_MEMORY_FILE: &str = "/var/lib/agent-platform/pc-memory/windows.json";
/// Bounds of `hosts.pc.windows.min_free_mb` (R16).
const MIN_WINDOWS_FREE_MB: u64 = 256;
const MAX_WINDOWS_FREE_MB: u64 = 16_384;
/// Freshness window of `windows.json` (R4): at most 300 s old and not more than 60 s in the future.
const WINDOWS_MAX_AGE_SECS: f64 = 300.0;
const WINDOWS_MAX_FUTURE_SECS: f64 = 60.0;
/// `hosts.pc.min_available_mb` and `hosts.cloud.min_available_mb` when omitted (R16).
const DEFAULT_MIN_AVAILABLE_MB: u64 = 2_048;
/// `hosts.pc.review_min_available_mb` when omitted (`specs/ap/check.md` R16, `specs/ap/run.md` R77).
const DEFAULT_REVIEW_MIN_AVAILABLE_MB: u64 = 1_000;
const MAX_MIN_AVAILABLE_MB: u64 = 1_048_576;
/// `hosts.pc.max_slots`, `hosts.pc.cargo_jobs`, and `hosts.pc.slot_wait_seconds` defaults and bounds (R16).
const DEFAULT_PC_MAX_SLOTS: u64 = 3;
const MIN_PC_MAX_SLOTS: u64 = 1;
const MAX_PC_MAX_SLOTS: u64 = 32;
const DEFAULT_PC_CARGO_JOBS: u64 = 6;
const MIN_PC_CARGO_JOBS: u64 = 1;
const MAX_PC_CARGO_JOBS: u64 = 64;
const DEFAULT_PC_SLOT_WAIT_SECONDS: u64 = 180;
const MAX_PC_SLOT_WAIT_SECONDS: u64 = 3_600;
/// `hosts.cloud.wait_seconds` bounds and default (R16).
const DEFAULT_CLOUD_WAIT_SECONDS: u64 = 240;
const MIN_CLOUD_WAIT_SECONDS: u64 = 30;
const MAX_CLOUD_WAIT_SECONDS: u64 = 600;
/// `hosts.cloud.monthly_hours` bounds and default (R16).
const DEFAULT_CLOUD_MONTHLY_HOURS: u64 = 100;
const MIN_CLOUD_MONTHLY_HOURS: u64 = 1;
const MAX_CLOUD_MONTHLY_HOURS: u64 = 744;
/// Post-wake setup reserve (probe 30 s + push probe 15 s + push 60 s + re-probe 30 s + 15 s
/// local store overhead) so at least `CLOUD_RUN_RESERVE_SECONDS` remains for the run or local
/// fallback (R4).
const CLOUD_POST_WAKE_RESERVE_SECONDS: u64 = 150;
/// Minimum seconds left after wake and post-wake setup required to wake `hosts.cloud` (R4).
const CLOUD_RUN_RESERVE_SECONDS: u64 = 600;
/// Longest possible single cloud VM run (3 h GCE hard stop + 10 min idle stop), used to cap an
/// unobserved gap when closing a previously recorded `open_start` (R4).
const CLOUD_MAX_RUN_SECONDS: u64 = 3 * 3_600 + 10 * 60;
/// The GCP credit pools `scripts/ap-batch-vertex` draws, whose floors are read before a wake of
/// `hosts.cloud` (R35, `specs/ap/batch-runners.md` R13).
const GCP_POOLS: [&str; 2] = ["gcp-gdp-monthly", "gcp-free-trial"];
/// The runner's rate of a pool's KRW (`scripts/ap-batch-vertex`, `specs/ap/batch-runners.md` R7).
const KRW_PER_USD: u128 = 1_500;
/// The `ont` binary path on the cloud checks host (same as the PC).
pub(crate) const DEFAULT_CLOUD_ONT: &str = "/home/apcheck/.cargo/bin/ont";
/// The settings every `git` of a call gets before its command word: no hook and no file-system
/// monitor of the worktree runs.
const GIT_SETTINGS: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];

/// Where the output of a call goes and who is told of the programs it starts: `ap check`'s own
/// streams, or the client of a stage's door (`specs/ap/door.md` R4).
pub(crate) trait Io: Send + Sync {
    fn out(&self, bytes: &[u8]);
    fn err(&self, bytes: &[u8]);
    /// A program of the call was started in a process group of its own.
    fn started(&self, _pid: u32) {}
    /// That program has been waited for.
    fn finished(&self, _pid: u32) {}
}
/// `ap check`'s own standard output and standard error.
struct Own;
impl Io for Own {
    fn out(&self, bytes: &[u8]) {
        // Flushed at once: a relayed chunk that ends in the middle of a line is not held back.
        let mut out = std::io::stdout();
        let _ = out.write_all(bytes);
        let _ = out.flush();
    }
    fn err(&self, bytes: &[u8]) {
        let _ = std::io::stderr().write_all(bytes);
    }
}
/// What the programs of one call get: this process's own environment (`ap check`), or the list
/// the door read of its port, with each program in a process group of its own (`specs/ap/door.md`
/// R1, R7).
#[derive(Clone)]
pub(crate) struct Ctx {
    vars: Option<Arc<Vec<(String, String)>>>,
    io: Arc<dyn Io>,
    /// The variables every `git` of the call gets beside its environment, each replacing one of
    /// that name: the door's own Git directory of an author stage (`specs/ap/door.md` R4). Empty
    /// for `ap check` and for every other call of the door.
    git: Vec<(String, String)>,
}
impl Ctx {
    pub(crate) fn own() -> Self {
        Ctx {
            vars: None,
            io: Arc::new(Own),
            git: vec![],
        }
    }
    /// The door's context: exactly these variables, the output to `io`.
    pub(crate) fn of(vars: Arc<Vec<(String, String)>>, io: Arc<dyn Io>) -> Self {
        Ctx {
            vars: Some(vars),
            io,
            git: vec![],
        }
    }
    /// This context, whose `git` programs also get `vars`, each replacing a variable of that name,
    /// and neither `GIT_OBJECT_DIRECTORY` nor `GIT_COMMON_DIR` (`specs/ap/door.md` R4). `tar`,
    /// `tailscale` and the engine's probe get none of them.
    pub(crate) fn with_git(mut self, vars: Vec<(String, String)>) -> Self {
        self.git = vars;
        self
    }
    /// `git` with the call's environment, the variables of `with_git` and the words of R4.
    fn git_command(&self) -> Command {
        let mut c = self.command("git");
        if !self.git.is_empty() {
            c.env_remove("GIT_OBJECT_DIRECTORY")
                .env_remove("GIT_COMMON_DIR")
                .envs(self.git.iter().map(|(k, v)| (k, v)));
        }
        c.args(GIT_SETTINGS);
        c
    }
    /// A variable as it is set, empty or not.
    fn raw(&self, name: &str) -> Option<OsString> {
        match &self.vars {
            None => std::env::var_os(name),
            Some(vars) => vars
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| OsString::from(v)),
        }
    }
    /// A variable when it is set and not empty.
    fn var(&self, name: &str) -> Option<String> {
        self.raw(name)
            .and_then(|v| v.into_string().ok())
            .filter(|v| !v.is_empty())
    }
    /// A program with the call's environment: this process's own, or exactly the door's list in a
    /// process group of its own.
    pub(crate) fn command(&self, program: &str) -> Command {
        let mut c = Command::new(program);
        if let Some(vars) = &self.vars {
            c.env_clear()
                .envs(vars.iter().map(|(k, v)| (k, v)))
                .process_group(0);
        }
        c
    }
    fn say(&self, text: &str) {
        self.io.err(format!("{text}\n").as_bytes());
    }
    /// Kills the process group of a program the call started.
    fn kill_group(&self, pid: u32) {
        let kill = match self.vars {
            None => "kill",
            Some(_) => "/bin/kill",
        };
        let mut c = Command::new(kill);
        if self.vars.is_some() {
            c.env_clear();
        }
        let _ = c
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    /// The directory of the call's staging files: `TMPDIR` of its environment, else `/tmp`.
    pub(crate) fn temp_dir(&self) -> PathBuf {
        match &self.vars {
            None => std::env::temp_dir(),
            Some(_) => self
                .var("TMPDIR")
                .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from),
        }
    }
    /// A started program: told to the call's `Io`.
    pub(crate) fn spawn(&self, c: &mut Command) -> std::io::Result<Child> {
        let child = c.spawn()?;
        self.io.started(child.id());
        Ok(child)
    }
    /// The output of a short program, waited for.
    fn output(&self, c: &mut Command) -> Option<std::process::Output> {
        let child = self.spawn(c.stdout(Stdio::piped())).ok()?;
        let pid = child.id();
        let out = child.wait_with_output();
        self.io.finished(pid);
        out.ok()
    }
}

/// Default staleness SLO in hours for intermittent/on-demand spokes (R16).
pub const DEFAULT_STALENESS_SLO_HOURS: u64 = 72;
const MIN_STALENESS_SLO_HOURS: u64 = 1;
const MAX_STALENESS_SLO_HOURS: u64 = 8_760;

/// Declarative spoke availability class for `hosts.pc` and `hosts.cloud` (R16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvailabilityClass {
    AlwaysOn,
    Intermittent,
    OnDemand,
}

impl AvailabilityClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysOn => "always_on",
            Self::Intermittent => "intermittent",
            Self::OnDemand => "on_demand",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "always_on" => Some(Self::AlwaysOn),
            "intermittent" => Some(Self::Intermittent),
            "on_demand" => Some(Self::OnDemand),
            _ => None,
        }
    }
}

/// The policy's member `hosts.pc` (R16).
#[derive(Debug, Clone, PartialEq)]
pub struct Pc {
    pub ssh: String,
    pub work: String,
    pub busy_load: f64,
    pub min_available_mb: u64,
    pub review_min_available_mb: u64,
    pub max_slots: u64,
    pub cargo_jobs: u64,
    pub slot_wait_seconds: u64,
    /// The most stages in flight beside which an author is still placed, plus one (`specs/ap/run.md` R91).
    pub max_authors: Option<u64>,
    /// The stage account of `hosts.pc.stages` (R16): where a look of `ap run` runs; `ap check`
    /// reads it and ignores it.
    pub stages: Option<Stages>,
    /// The Windows free memory reader configuration (`hosts.pc.windows`, R16).
    pub windows: Option<Windows>,
}
/// The Windows memory target file path and floor (`hosts.pc.windows`, R16).
#[derive(Debug, Clone, PartialEq)]
pub struct Windows {
    pub target: String,
    pub min_free_mb: u64,
}
/// The stage account of the PC: its login for `tailscale ssh` and its work directory.
#[derive(Debug, Clone, PartialEq)]
pub struct Stages {
    pub ssh: String,
    pub work: String,
}
/// GCE instance coordinates for `hosts.cloud.start` (R16).
#[derive(Debug, Clone, PartialEq)]
pub struct CloudStart {
    pub project: String,
    pub zone: String,
    pub instance: String,
}
/// The policy's optional member `hosts.cloud` (R16).
#[derive(Debug, Clone, PartialEq)]
pub struct Cloud {
    pub ssh: String,
    pub work: String,
    pub busy_load: f64,
    pub min_available_mb: u64,
    pub start: CloudStart,
    pub wait_seconds: u64,
    pub monthly_hours: u64,
}
/// The policy's `hosts` object (R16): `pc` and optional `cloud`.
#[derive(Debug, Clone, PartialEq)]
pub struct Hosts {
    pub pc: Pc,
    pub cloud: Option<Cloud>,
}
impl Pc {
    fn host(&self) -> &str {
        self.ssh.split_once('@').map_or("", |(_, h)| h)
    }
}
impl Cloud {
    fn host(&self) -> &str {
        self.ssh.split_once('@').map_or("", |(_, h)| h)
    }
    fn as_pc(&self) -> Pc {
        Pc {
            ssh: self.ssh.clone(),
            work: self.work.clone(),
            busy_load: self.busy_load,
            min_available_mb: self.min_available_mb,
            review_min_available_mb: DEFAULT_REVIEW_MIN_AVAILABLE_MB,
            max_slots: DEFAULT_PC_MAX_SLOTS,
            cargo_jobs: DEFAULT_PC_CARGO_JOBS,
            slot_wait_seconds: DEFAULT_PC_SLOT_WAIT_SECONDS,
            max_authors: None,
            stages: None,
            windows: None,
        }
    }
}

fn invalid(member: &str, why: &str) -> Failure {
    fail("policy_invalid", "policy", json!(format!("{member} {why}")))
}
pub(crate) fn ssh_ok(s: &str) -> bool {
    let Some((user, host)) = s.split_once('@') else {
        return false;
    };
    let user_ok = (1..=32).contains(&user.len())
        && user.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && user
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_.-".contains(&c));
    let host_ok = (1..=253).contains(&host.len())
        && host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-".contains(&c));
    user_ok && host_ok
}
fn work_ok(s: &str) -> bool {
    s.len() <= 1024
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
        && s.strip_prefix('/')
            .is_some_and(|r| r.split('/').all(|c| !c.is_empty() && c != "." && c != ".."))
}
/// A validated plain token for GCE project, zone, or instance names (R16): 1..=63 ASCII
/// lowercase letters, digits and `-`, starting with a lowercase letter or digit.
fn token_ok(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && matches!(s.as_bytes()[0], b'a'..=b'z' | b'0'..=b'9')
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
}

fn parse_availability(
    m: &serde_json::Map<String, Value>,
    prefix: &str,
    default_class: AvailabilityClass,
) -> Result<(AvailabilityClass, u64), Failure> {
    let availability_class = match m.get("availability_class") {
        None => default_class,
        Some(v) => v
            .as_str()
            .and_then(AvailabilityClass::parse)
            .ok_or_else(|| {
                invalid(
                    &format!("{prefix}.availability_class"),
                    "is not always_on, intermittent or on_demand",
                )
            })?,
    };
    let staleness_slo_hours = match m.get("staleness_slo_hours") {
        None => DEFAULT_STALENESS_SLO_HOURS,
        Some(v) => v
            .as_u64()
            .filter(|n| (MIN_STALENESS_SLO_HOURS..=MAX_STALENESS_SLO_HOURS).contains(n))
            .ok_or_else(|| {
                invalid(
                    &format!("{prefix}.staleness_slo_hours"),
                    "is not a whole number from 1 to 8760",
                )
            })?,
    };
    Ok((availability_class, staleness_slo_hours))
}

/// Reads `(availability_class, staleness_slo_hours)` for `hosts.<host>` (`"pc"` or `"cloud"`),
/// falling back to `intermittent` / 72h for `"pc"` and `on_demand` / 72h for `"cloud"` when absent.
pub fn host_availability(policy: &Value, host: &str) -> Result<(AvailabilityClass, u64), Failure> {
    let default_class = match host {
        "cloud" => AvailabilityClass::OnDemand,
        _ => AvailabilityClass::Intermittent,
    };
    let Some(m) = policy
        .get("hosts")
        .and_then(|h| h.get(host))
        .and_then(Value::as_object)
    else {
        return Ok((default_class, DEFAULT_STALENESS_SLO_HOURS));
    };
    parse_availability(m, &format!("hosts.{host}"), default_class)
}

/// The reader of the policy's `hosts` (R16): None without the member, else `pc` and optional `cloud`.
pub fn all_hosts(policy: &Value) -> Result<Option<Hosts>, Failure> {
    let Some(hosts) = policy.get("hosts") else {
        return Ok(None);
    };
    let obj = hosts
        .as_object()
        .filter(|h| h.contains_key("pc") && h.keys().all(|k| ["pc", "cloud"].contains(&k.as_str())))
        .ok_or_else(|| invalid("hosts", "is not an object with pc and optionally cloud"))?;
    let pc = &obj["pc"];
    let m = pc
        .as_object()
        .filter(|m| {
            ["ssh", "work", "busy_load"]
                .iter()
                .all(|k| m.contains_key(*k))
                && m.keys().all(|k| {
                    [
                        "ssh",
                        "work",
                        "busy_load",
                        "min_available_mb",
                        "review_min_available_mb",
                        "stages",
                        "windows",
                        "max_slots",
                        "cargo_jobs",
                        "max_authors",
                        "slot_wait_seconds",
                        "availability_class",
                        "staleness_slo_hours",
                    ]
                    .contains(&k.as_str())
                })
        })
        .ok_or_else(|| {
            invalid(
                "hosts.pc",
                "is not an object with exactly ssh, work and busy_load, and at most min_available_mb, review_min_available_mb, stages, windows, max_slots, cargo_jobs, max_authors, slot_wait_seconds, availability_class and staleness_slo_hours besides",
            )
        })?;
    let ssh = (m["ssh"].as_str())
        .filter(|s| ssh_ok(s))
        .ok_or_else(|| invalid("hosts.pc.ssh", "is not user@host"))?;
    let work = (m["work"].as_str()).filter(|s| work_ok(s)).ok_or_else(|| {
        invalid(
            "hosts.pc.work",
            "is not an absolute path of letters, digits and ._-/",
        )
    })?;
    let busy_load = (m["busy_load"].as_f64())
        .filter(|b| (0.1..=1.0).contains(b))
        .ok_or_else(|| invalid("hosts.pc.busy_load", "is not a number from 0.1 to 1.0"))?;
    let min_available_mb = match m.get("min_available_mb") {
        None => DEFAULT_MIN_AVAILABLE_MB,
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= MAX_MIN_AVAILABLE_MB)
            .ok_or_else(|| {
                invalid(
                    "hosts.pc.min_available_mb",
                    "is not a whole number from 0 to 1048576",
                )
            })?,
    };
    let review_min_available_mb = match m.get("review_min_available_mb") {
        None => DEFAULT_REVIEW_MIN_AVAILABLE_MB,
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= MAX_MIN_AVAILABLE_MB)
            .ok_or_else(|| {
                invalid(
                    "hosts.pc.review_min_available_mb",
                    "is not a whole number from 0 to 1048576",
                )
            })?,
    };
    let max_slots = match m.get("max_slots") {
        None => DEFAULT_PC_MAX_SLOTS,
        Some(v) => v
            .as_u64()
            .filter(|n| (MIN_PC_MAX_SLOTS..=MAX_PC_MAX_SLOTS).contains(n))
            .ok_or_else(|| invalid("hosts.pc.max_slots", "is not a whole number from 1 to 32"))?,
    };
    let cargo_jobs = match m.get("cargo_jobs") {
        None => DEFAULT_PC_CARGO_JOBS,
        Some(v) => v
            .as_u64()
            .filter(|n| (MIN_PC_CARGO_JOBS..=MAX_PC_CARGO_JOBS).contains(n))
            .ok_or_else(|| invalid("hosts.pc.cargo_jobs", "is not a whole number from 1 to 64"))?,
    };
    let max_authors = (m.get("max_authors"))
        .map(|v| {
            v.as_u64().filter(|n| (1..=32).contains(n)).ok_or_else(|| {
                invalid("hosts.pc.max_authors", "is not a whole number from 1 to 32")
            })
        })
        .transpose()?;
    let slot_wait_seconds = match m.get("slot_wait_seconds") {
        None => DEFAULT_PC_SLOT_WAIT_SECONDS,
        Some(v) => v
            .as_u64()
            .filter(|n| *n <= MAX_PC_SLOT_WAIT_SECONDS)
            .ok_or_else(|| {
                invalid(
                    "hosts.pc.slot_wait_seconds",
                    "is not a whole number from 0 to 3600",
                )
            })?,
    };
    let stages = match m.get("stages") {
        None => None,
        Some(v) => {
            let s = v
                .as_object()
                .filter(|s| s.len() == 2 && s.contains_key("ssh") && s.contains_key("work"))
                .ok_or_else(|| {
                    invalid(
                        "hosts.pc.stages",
                        "is not an object with exactly ssh and work",
                    )
                })?;
            let ssh = (s["ssh"].as_str())
                .filter(|s| ssh_ok(s))
                .ok_or_else(|| invalid("hosts.pc.stages.ssh", "is not user@host"))?;
            let work = (s["work"].as_str()).filter(|s| work_ok(s)).ok_or_else(|| {
                invalid(
                    "hosts.pc.stages.work",
                    "is not an absolute path of letters, digits and ._-/",
                )
            })?;
            Some(Stages {
                ssh: ssh.to_owned(),
                work: work.to_owned(),
            })
        }
    };
    let windows = match m.get("windows") {
        None => None,
        Some(v) => {
            let w = v
                .as_object()
                .filter(|w| {
                    w.len() == 2 && w.contains_key("target") && w.contains_key("min_free_mb")
                })
                .ok_or_else(|| {
                    invalid(
                        "hosts.pc.windows",
                        "is not an object with exactly target and min_free_mb",
                    )
                })?;
            let target = w["target"].as_str().filter(|s| work_ok(s)).ok_or_else(|| {
                invalid(
                    "hosts.pc.windows.target",
                    "is not an absolute path of letters, digits and ._-/",
                )
            })?;
            let min_free_mb = w["min_free_mb"]
                .as_u64()
                .filter(|n| (MIN_WINDOWS_FREE_MB..=MAX_WINDOWS_FREE_MB).contains(n))
                .ok_or_else(|| {
                    invalid(
                        "hosts.pc.windows.min_free_mb",
                        "is not a whole number from 256 to 16384",
                    )
                })?;
            Some(Windows {
                target: target.to_owned(),
                min_free_mb,
            })
        }
    };
    let _ = parse_availability(m, "hosts.pc", AvailabilityClass::Intermittent)?;
    let pc = Pc {
        ssh: ssh.to_owned(),
        work: work.to_owned(),
        busy_load,
        min_available_mb,
        review_min_available_mb,
        max_authors,
        max_slots,
        cargo_jobs,
        slot_wait_seconds,
        stages,
        windows,
    };
    let cloud = match obj.get("cloud") {
        None => None,
        Some(v) => {
            let cm = v
                .as_object()
                .filter(|m| {
                    ["ssh", "work", "busy_load", "start"]
                        .iter()
                        .all(|k| m.contains_key(*k))
                        && m.keys().all(|k| {
                            [
                                "ssh",
                                "work",
                                "busy_load",
                                "min_available_mb",
                                "start",
                                "wait_seconds",
                                "monthly_hours",
                                "availability_class",
                                "staleness_slo_hours",
                            ]
                            .contains(&k.as_str())
                        })
                })
                .ok_or_else(|| {
                    invalid(
                        "hosts.cloud",
                        "is not an object with ssh, work, busy_load and start, and at most min_available_mb, wait_seconds, monthly_hours, availability_class and staleness_slo_hours besides",
                    )
                })?;
            let ssh = (cm["ssh"].as_str())
                .filter(|s| crate::deliver::valid_pc_ssh(s))
                .ok_or_else(|| invalid("hosts.cloud.ssh", "is not apcheck@host"))?;
            let work = (cm["work"].as_str())
                .filter(|s| work_ok(s))
                .ok_or_else(|| {
                    invalid(
                        "hosts.cloud.work",
                        "is not an absolute path of letters, digits and ._-/",
                    )
                })?;
            let busy_load = (cm["busy_load"].as_f64())
                .filter(|b| (0.1..=1.0).contains(b))
                .ok_or_else(|| {
                    invalid("hosts.cloud.busy_load", "is not a number from 0.1 to 1.0")
                })?;
            let min_available_mb = match cm.get("min_available_mb") {
                None => DEFAULT_MIN_AVAILABLE_MB,
                Some(v) => v
                    .as_u64()
                    .filter(|n| *n <= MAX_MIN_AVAILABLE_MB)
                    .ok_or_else(|| {
                        invalid(
                            "hosts.cloud.min_available_mb",
                            "is not a whole number from 0 to 1048576",
                        )
                    })?,
            };
            let st = cm["start"]
                .as_object()
                .filter(|s| {
                    s.len() == 3
                        && s.contains_key("project")
                        && s.contains_key("zone")
                        && s.contains_key("instance")
                })
                .ok_or_else(|| {
                    invalid(
                        "hosts.cloud.start",
                        "is not an object with exactly project, zone and instance",
                    )
                })?;
            let project = (st["project"].as_str())
                .filter(|s| token_ok(s))
                .ok_or_else(|| invalid("hosts.cloud.start.project", "is not a plain token"))?;
            let zone = (st["zone"].as_str())
                .filter(|s| token_ok(s))
                .ok_or_else(|| invalid("hosts.cloud.start.zone", "is not a plain token"))?;
            let instance = (st["instance"].as_str())
                .filter(|s| token_ok(s))
                .ok_or_else(|| invalid("hosts.cloud.start.instance", "is not a plain token"))?;
            let wait_seconds = match cm.get("wait_seconds") {
                None => DEFAULT_CLOUD_WAIT_SECONDS,
                Some(v) => v
                    .as_u64()
                    .filter(|n| (MIN_CLOUD_WAIT_SECONDS..=MAX_CLOUD_WAIT_SECONDS).contains(n))
                    .ok_or_else(|| {
                        invalid(
                            "hosts.cloud.wait_seconds",
                            "is not a whole number from 30 to 600",
                        )
                    })?,
            };
            let monthly_hours = match cm.get("monthly_hours") {
                None => DEFAULT_CLOUD_MONTHLY_HOURS,
                Some(v) => v
                    .as_u64()
                    .filter(|n| (MIN_CLOUD_MONTHLY_HOURS..=MAX_CLOUD_MONTHLY_HOURS).contains(n))
                    .ok_or_else(|| {
                        invalid(
                            "hosts.cloud.monthly_hours",
                            "is not a whole number from 1 to 744",
                        )
                    })?,
            };
            let _ = parse_availability(cm, "hosts.cloud", AvailabilityClass::OnDemand)?;
            Some(Cloud {
                ssh: ssh.to_owned(),
                work: work.to_owned(),
                busy_load,
                min_available_mb,
                start: CloudStart {
                    project: project.to_owned(),
                    zone: zone.to_owned(),
                    instance: instance.to_owned(),
                },
                wait_seconds,
                monthly_hours,
            })
        }
    };
    Ok(Some(Hosts { pc, cloud }))
}

/// The reader of the policy's `hosts` (R16): validates both `pc` and optional `cloud`, returning `pc`.
pub fn hosts(policy: &Value) -> Result<Option<Pc>, Failure> {
    all_hosts(policy).map(|h| h.map(|h| h.pc))
}

/// One call's arguments (R1).
#[derive(Debug, PartialEq)]
pub struct Call {
    pub dir: String,
    pub timeout: u64,
    pub command: Vec<String>,
    /// The text of `--reason`: a verifier's doubt for a whole check (R1, R20).
    pub reason: Option<String>,
    /// Fail immediately with exit 75 (`EX_TEMPFAIL`, `reason: "lock_busy"`) if `build.lock` is busy.
    pub no_wait: bool,
    /// `--here`: run on this host at once, without asking a worker (R1).
    pub here: bool,
    /// `--cloud-only` or `AP_CHECK_CLOUD_ONLY=1`: skip the PC and ask `hosts.cloud` alone (R52).
    pub cloud_only: bool,
}
/// Scope label stored in `checks.jsonl` and read by `--verify-ready`.
pub(crate) fn command_scope(command: &[String]) -> &'static str {
    if matches!(
        command
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
        ["./check"] | ["./check", "all"] | ["./check", "test"]
    ) {
        return "full";
    }
    if command.first().map(String::as_str) == Some("./check")
        && matches!(
            command.get(1).map(String::as_str),
            Some("all" | "test" | "python" | "lint" | "content" | "rust" | "engine")
        )
        && !command.iter().any(|w| {
            matches!(
                w.as_str(),
                "--test" | "-k" | "-p" | "--filter" | "--shard" | "--part"
            )
        })
    {
        return "resolved";
    }
    "filtered"
}
/// The form of a reason (R1, `specs/ap/door.md` R2): 1 to 500 bytes of UTF-8, no NUL, no line feed.
pub(crate) fn reason_ok(text: &str) -> bool {
    (1..=500).contains(&text.len()) && !text.bytes().any(|b| b == 0 || b == b'\n')
}
/// Whether a command is a whole check (`specs/ap/door.md` R3): the first word `./check` with no
/// second word, or with the second word `all` or `test`.
pub(crate) fn whole(command: &[String]) -> bool {
    command.first().is_some_and(|w| w == "./check")
        && command.get(1).is_none_or(|w| w == "all" || w == "test")
}
/// Whether a call the door left to its stage for this reason is kept off this host (R47): the PC or the
/// cloud host did not take it, or the policy names `hosts.pc` (`pc`) and no worker was asked (`no_door`,
/// `door_refused`, a refusal's code), or Git could not list its paths (`skip_paths_unread`, R50).
/// `no_pc_in_policy` and `skip_rows_here` run it here.
fn kept_off(reason: &str, pc: bool) -> bool {
    ["pc_", "cloud_", "budget_floor", "floor_invalid"]
        .iter()
        .any(|p| reason.starts_with(p))
        || reason == "skip_paths_unread"
        || (pc && !matches!(reason, "no_pc_in_policy" | "skip_rows_here"))
}
/// The line of a call that no host ran (R44, R47).
fn say_not_run(reason: &str, under_door: bool) {
    let tail = if under_door {
        "no check host took it: say in your answer that this check did not run"
    } else {
        "push for hosted CI or pass --here"
    };
    say(&format!("check: not run ({reason}); {tail}"));
}
fn invalid_input(field: &str) -> Failure {
    fail("invalid_input", field, Value::Null)
}
/// Parses `AP_CHECK_CLOUD_ONLY` (R52): unset or empty is false, `"1"` is true, any other value is
/// refused `invalid_input` on field `cloud_only`.
pub(crate) fn cloud_only_env(raw: Option<&OsStr>) -> Result<bool, Failure> {
    match raw {
        None => Ok(false),
        Some(v) if v.is_empty() => Ok(false),
        Some(v) if v == OsStr::new("1") => Ok(true),
        Some(_) => Err(invalid_input("cloud_only")),
    }
}
/// `[--cloud-only] <dir> [--timeout <seconds>] [--reason <text>] [--no-wait] [--here] [--cloud-only] [-- <command> [<arg>...]]` (R1, R52).
pub fn arguments(argv: &[OsString]) -> Result<Call, Failure> {
    let usage = || {
        fail(
            "usage",
            "args",
            json!(
                "ap check [--cloud-only] <dir> [--timeout <seconds>] [--reason <text>] [--no-wait] [--here] [-- <command> [<arg>...]]"
            ),
        )
    };
    let env_cloud_only = cloud_only_env(std::env::var_os("AP_CHECK_CLOUD_ONLY").as_deref())?;
    let mut rest = argv;
    let mut cloud_only_flag = false;
    if rest.first().is_some_and(|a| a == "--cloud-only") {
        cloud_only_flag = true;
        rest = &rest[1..];
    }
    let (first, mut rest) = rest.split_first().ok_or_else(usage)?;
    if first.as_bytes().starts_with(b"-") {
        return Err(usage());
    }
    let dir = first.to_str().ok_or_else(|| invalid_input("dir"))?;
    let mut timeout: Option<u64> = None;
    let mut reason = None;
    let (mut no_wait, mut here) = (false, false);
    while let Some(opt) = rest.first() {
        if opt == "--timeout" {
            if timeout.is_some() {
                return Err(usage());
            }
            let [_, value, more @ ..] = rest else {
                return Err(usage());
            };
            let parsed = (value.to_str())
                .filter(|v| (1..=5).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|v| v.parse().ok())
                .filter(|t| (1..=MAX_TIMEOUT).contains(t))
                .ok_or_else(|| invalid_input("timeout"))?;
            timeout = Some(parsed);
            rest = more;
        } else if opt == "--reason" {
            // At most once: a second `--reason` is refused by its field, with or without a value.
            if reason.is_some() {
                return Err(invalid_input("reason"));
            }
            let [_, value, more @ ..] = rest else {
                return Err(usage());
            };
            let text = (value.to_str())
                .filter(|v| reason_ok(v))
                .ok_or_else(|| invalid_input("reason"))?;
            reason = Some(text.to_owned());
            rest = more;
        } else if opt == "--no-wait" {
            no_wait = true;
            rest = &rest[1..];
        } else if opt == "--here" {
            // A stage asks its door (R20): the option is no way round it.
            if std::env::var_os("AP_DOOR").is_some_and(|v| !v.is_empty()) {
                return Err(invalid_input("here"));
            }
            here = true;
            rest = &rest[1..];
        } else if opt == "--cloud-only" {
            if cloud_only_flag {
                return Err(usage());
            }
            cloud_only_flag = true;
            rest = &rest[1..];
        } else {
            break;
        }
    }
    let cloud_only = cloud_only_flag || env_cloud_only;
    if cloud_only && here {
        return Err(invalid_input("cloud_only"));
    }
    let command = match rest {
        [] => vec!["./check".to_owned()],
        [dash, words @ ..] if dash == "--" && !words.is_empty() => words
            .iter()
            .map(|w| w.to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .filter(|w| !w[0].is_empty())
            .ok_or_else(|| invalid_input("command"))?,
        _ => return Err(usage()),
    };
    let mut timeout = timeout.unwrap_or(DEFAULT_TIMEOUT);
    // A stage's own cap, lock wait included (R10): `AP_CHECK_MAX_SECONDS`, a whole number of seconds
    // from 1; unset, empty or any other text changes nothing.
    if let Some(cap) = std::env::var("AP_CHECK_MAX_SECONDS")
        .ok()
        .filter(|v| (1..=5).contains(&v.len()) && v.bytes().all(|c| c.is_ascii_digit()))
        .filter(|v| !v.starts_with('0'))
        .and_then(|v| v.parse::<u64>().ok())
    {
        timeout = timeout.min(cap);
    }
    Ok(Call {
        dir: dir.to_owned(),
        timeout,
        command,
        reason,
        no_wait,
        here,
        cloud_only,
    })
}

/// The worktree as Git reads it (R2).
#[derive(Debug)]
pub struct Tree {
    pub dir: String,
    pub head: String,
    pub repository: String,
    pub dirty: bool,
    pub worktree_tree: Option<String>,
}

/// Pre-sync worktree provenance: `dirty` is true iff `git status --porcelain` is non-empty.
/// When dirty, computes `worktree_tree` via a temporary `GIT_INDEX_FILE` (`read-tree HEAD`,
/// `add -A`, `write-tree`) without altering the repository's real index.
pub(crate) fn capture_provenance(ctx: &Ctx, dir: &str) -> (bool, Option<String>) {
    let Some(status) = git(
        ctx,
        dir,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=all",
        ],
    ) else {
        return (true, None);
    };
    if status.is_empty() {
        return (false, None);
    }
    let Some(stage) = own_temp_dir() else {
        return (true, None);
    };
    let idx = stage.0.join("index");
    let run_idx = |args: &[&str]| {
        ctx.output(
            ctx.git_command()
                .arg("-C")
                .arg(dir)
                .env("GIT_INDEX_FILE", &idx)
                .args(args)
                .stdin(Stdio::null())
                .stderr(Stdio::null()),
        )
        .filter(|o| o.status.success())
        .map(|o| o.stdout)
    };
    let tree = run_idx(&["read-tree", "HEAD"])
        .and_then(|_| run_idx(&["add", "-A"]))
        .and_then(|_| run_idx(&["write-tree"]))
        .and_then(line)
        .filter(|h| is_hex(h));
    (true, tree)
}
pub(crate) fn git(ctx: &Ctx, dir: &str, words: &[&str]) -> Option<Vec<u8>> {
    let out = ctx.output(
        ctx.git_command()
            .arg("-C")
            .arg(dir)
            .args(words)
            .stdin(Stdio::null())
            .stderr(Stdio::null()),
    )?;
    out.status.success().then_some(out.stdout)
}
pub(crate) fn line(bytes: Vec<u8>) -> Option<String> {
    let s = String::from_utf8(bytes).ok()?;
    Some(s.strip_suffix('\n').unwrap_or(&s).to_owned())
}
pub(crate) fn is_hex(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|c| c.is_ascii_hexdigit())
}
/// A revision of the engine as `ap deliver` reads one: 40 lowercase hexadecimal digits.
fn hex40(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}
/// `owner/name` of a GitHub remote URL (`https://`, `ssh://` or `git@github.com:`), None otherwise.
pub fn github(url: &str) -> Option<String> {
    let path =
        if let Some(r) = (url.strip_prefix("https://")).or_else(|| url.strip_prefix("ssh://")) {
            let (authority, path) = r.split_once('/')?;
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            if !host.eq_ignore_ascii_case("github.com") {
                return None;
            }
            path
        } else {
            url.strip_prefix("git@github.com:")?
        };
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, name) = path.split_once('/')?;
    let ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    (ok(owner) && ok(name)).then(|| format!("{owner}/{name}"))
}
pub(crate) fn worktree(ctx: &Ctx, dir: &str) -> Result<Tree, Failure> {
    let not = || fail("not_a_worktree", "dir", Value::Null);
    let real = fs::canonicalize(dir).map_err(|_| not())?;
    if !real.is_dir() {
        return Err(not());
    }
    let real = real.to_str().ok_or_else(not)?.to_owned();
    let top = git(ctx, &real, &["rev-parse", "--show-toplevel"])
        .and_then(line)
        .ok_or_else(not)?;
    if top != real {
        return Err(not());
    }
    let head = git(
        ctx,
        &real,
        &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
    )
    .and_then(line)
    .filter(|h| is_hex(h))
    .ok_or_else(not)?;
    let repository = git(ctx, &real, &["remote", "get-url", "origin"])
        .and_then(line)
        .and_then(|u| github(&u))
        .ok_or_else(|| fail("origin_not_github", "origin", Value::Null))?;
    let (dirty, worktree_tree) = capture_provenance(ctx, &real);
    Ok(Tree {
        dir: real,
        head,
        repository,
        dirty,
        worktree_tree,
    })
}

/// Whether the process runs inside a stage view (`specs/ap/check.md` R38, `specs/ap/door.md` R15):
/// `ONT_ROLE` is `implementer`, `fixer` or `verifier`.
fn stage_view() -> bool {
    matches!(
        std::env::var_os("ONT_ROLE")
            .as_deref()
            .and_then(|v| v.to_str()),
        Some("implementer" | "fixer" | "verifier")
    )
}
/// Returns whether `--cloud-only` appears among `argv`'s options before `--` (R52), skipping
/// option values of `--timeout` and `--reason`.
fn cloud_only_flag_in(argv: &[OsString]) -> bool {
    let mut it = argv.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            break;
        }
        if a == "--timeout" || a == "--reason" {
            let _ = it.next();
            continue;
        }
        if a == "--cloud-only" {
            return true;
        }
    }
    false
}
fn check_cloud_configured(configured: Option<&Hosts>) -> Result<(), Failure> {
    if configured.and_then(|h| h.cloud.as_ref()).is_none() {
        return Err(fail(
            "invalid_input",
            "cloud_only",
            json!("no cloud host configured"),
        ));
    }
    Ok(())
}
/// Checks that the policy file at `policy` configures `hosts.cloud` (R52).
pub(crate) fn require_cloud_host(policy: Option<PathBuf>) -> Result<(), Failure> {
    let configured = match policy::policy(&PolicyAt(policy))? {
        Some(v) => all_hosts(&v)?,
        None => None,
    };
    check_cloud_configured(configured.as_ref())
}
/// Every refusal comes before any effect (R1 to R3, R39): the arguments, a stage view's whole
/// suite, the worktree, the policy.
pub fn prepare(s: &impl System, argv: &[OsString]) -> Result<(Call, Tree, Option<Hosts>), Failure> {
    let call = arguments(argv)?;
    if stage_view() && door::whole_suite(&call.command) {
        return Err(fail("whole_suite_refused", "command", Value::Null));
    }
    let tree = worktree(&Ctx::own(), &call.dir)?;
    let configured = match policy::policy(s)? {
        Some(v) => all_hosts(&v)?,
        None => None,
    };
    if call.cloud_only && std::env::var_os("AP_DOOR").is_none_or(|v| v.is_empty()) {
        check_cloud_configured(configured.as_ref())?;
    }
    Ok((call, tree, configured))
}
/// The policy file at a path the door read of its port, as a port that knows only that path.
struct PolicyAt(Option<PathBuf>);
impl System for PolicyAt {
    fn call(&mut self, program: &str, _: &[String], _: &Value, _: u64) -> Reply {
        Err(fail("process_failed", program, Value::Null))
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.0.clone()
    }
}

fn variable(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}
fn say(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}
/// A word for the PC's shell: single-quoted.
pub fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}
pub(crate) fn code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}
/// Returns further process groups (never 0, `own`, or `root`) holding a living descendant in
/// `tree` whose leader is in `tree` or absent from `present` (confirmed dead or zombie). A leader
/// listed in `present` outside `tree`—including one whose `stat` could not be read for any reason
/// other than `NotFound` or failed to parse—is spared.
fn groups_to_kill(
    tree: &BTreeSet<u32>,
    present: &BTreeSet<u32>,
    procs: &[(u32, u32, u32)],
    own: u32,
    root: u32,
) -> BTreeSet<u32> {
    procs
        .iter()
        .filter(|&&(pid, _, g)| {
            tree.contains(&pid)
                && (tree.contains(&g) || !present.contains(&g))
                && g > 0
                && g != own
                && g != root
        })
        .map(|&(_, _, g)| g)
        .collect()
}
/// Kills `root`'s process group and any further group (never 0 or this process's own) containing
/// a living descendant found through `/proc/<pid>/stat` whose leader is in `tree` or confirmed
/// dead/zombie (absent from `/proc`, `NotFound` reading `stat`, or state `Z`). A leader listed in
/// `/proc` whose `stat` fails to read for any other reason, or fails to parse, counts as present
/// and its group is spared. Reads again until no new living descendant appears, at most 8 times;
/// if `/proc` cannot be read, kills only `root`'s group.
fn kill_tree(ctx: &Ctx, root: u32) {
    let own = rustix::process::getpgrp().as_raw_nonzero().get() as u32;
    if root == 0 || root == own {
        return;
    }
    let (mut tree, mut killed_root) = (BTreeSet::from([root]), false);
    for _ in 0..8 {
        let Ok(entries) = fs::read_dir("/proc") else {
            if !killed_root {
                ctx.kill_group(root);
            }
            break;
        };
        let mut present = BTreeSet::new();
        let mut procs: Vec<(u32, u32, u32)> = Vec::new();
        for e in entries.flatten() {
            let Ok(s) = e.file_name().into_string() else {
                continue;
            };
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = s.parse::<u32>() else {
                continue;
            };
            match fs::read(format!("/proc/{pid}/stat")) {
                Ok(stat_bytes) => {
                    let stat = String::from_utf8_lossy(&stat_bytes);
                    let parsed = stat.rsplit_once(')').and_then(|(_, rest)| {
                        let mut f = rest.split_whitespace();
                        let (st, ppid, pgrp) = (f.next()?, f.next()?, f.next()?);
                        if st == "Z" {
                            Some(None)
                        } else {
                            Some(Some((ppid.parse().ok()?, pgrp.parse().ok()?)))
                        }
                    });
                    match parsed {
                        Some(None) => {}
                        Some(Some((ppid, pgrp))) => {
                            present.insert(pid);
                            procs.push((pid, ppid, pgrp));
                        }
                        None => {
                            present.insert(pid);
                        }
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    present.insert(pid);
                }
            }
        }
        let mut found_new = false;
        while procs.iter().fold(false, |a, &(p, pp, _)| {
            a | (tree.contains(&pp) && tree.insert(p))
        }) {
            found_new = true;
        }
        if killed_root && !found_new {
            break;
        }
        let groups = groups_to_kill(&tree, &present, &procs, own, root);
        ctx.kill_group(root);
        killed_root = true;
        for pgid in groups {
            ctx.kill_group(pgid);
        }
    }
}
#[cfg(test)]
mod kill_tree_tests {
    use super::*;
    #[test]
    fn groups_to_kill_spares_unreadable_and_outside_leaders() {
        let own = 10;
        let root = 20;
        let tree = BTreeSet::from([root, 21, 22, 23, 24, 25]);
        // 30: present but not in procs (unreadable stat) -> spared
        // 40: present and in procs outside tree -> spared
        // 50: absent from present (confirmed dead/zombie) -> killed
        // 22: in tree -> killed
        let present = BTreeSet::from([own, root, 21, 22, 23, 24, 25, 30, 40]);
        let procs = vec![
            (21, root, 30),
            (22, root, 22),
            (23, root, 40),
            (24, root, 50),
            (25, root, own),
            (40, 1, 40),
        ];
        assert_eq!(
            groups_to_kill(&tree, &present, &procs, own, root),
            BTreeSet::from([22, 50])
        );
        // g == 0 and g == root are never returned.
        let special = vec![(21, root, 0), (22, root, root)];
        assert!(groups_to_kill(&tree, &present, &special, own, root).is_empty());
    }
}
/// Waits for `child` until `deadline`; at it, kills the child's process group and returns None.
fn wait_until(ctx: &Ctx, child: &mut Child, deadline: Instant) -> Option<ExitStatus> {
    wait_unless(ctx, child, deadline, &|| false)
}
/// `wait_until`, that also ends the child when `stop`, asked once a second, holds.
fn wait_unless(
    ctx: &Ctx,
    child: &mut Child,
    deadline: Instant,
    stop: &dyn Fn() -> bool,
) -> Option<ExitStatus> {
    let mut asked = Instant::now();
    let mut goes_on = || {
        let now = Instant::now();
        let due = now.duration_since(asked) >= Duration::from_secs(1);
        if due {
            asked = now;
        }
        now < deadline && !(due && stop())
    };
    let ended = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if goes_on() => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                kill_tree(ctx, child.id());
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    ctx.io.finished(child.id());
    ended
}

/// What the probe of R4 read on the PC: its CPUs, its one-minute load (as the PC wrote it), the
/// `MemAvailable` of its Linux, and (populated in `place_pc` from `windows.json` when configured)
/// Windows' free physical memory, both in MB rounded down.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub cpus: u64,
    pub load: String,
    pub wsl_mb: u64,
    pub windows_mb: Option<u64>,
    pub windows_unknown: Option<&'static str>,
}
impl Probe {
    /// The PC's Linux available memory (`MemAvailable` in MB rounded down).
    pub fn available_mb(&self) -> u64 {
        self.wsl_mb
    }
    fn load_value(&self) -> f64 {
        self.load.parse().unwrap_or(f64::MAX)
    }
}
/// A fresh reading from `windows.json` (`scripts/ap-pc-memory`, R4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct WindowsMemory {
    pub(crate) at_secs: f64,
    pub(crate) free_mb: u64,
}
/// Outcome of reading `windows.json` (`scripts/ap-pc-memory`, R4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum WindowsMemoryRead {
    Fresh(WindowsMemory),
    Unknown(&'static str),
}
/// The warning line printed once when `hosts.pc.windows` is configured, the PC answered the
/// probe, and Windows free memory is unknown (R4).
pub(crate) fn windows_unknown_line(why: &str) -> String {
    format!("check: the free memory of Windows is unknown ({why}); its floor was not applied")
}
/// Reads and validates the Windows free memory file when fresh (`at` at most 300 s old and not
/// more than 60 s in the future). Returns `Unknown("absent" | "stale" | "null")` otherwise.
pub(crate) fn read_windows_memory_status(
    env: &[(String, String)],
    wall: SystemTime,
) -> WindowsMemoryRead {
    let path = env_val(env, "AP_PC_MEMORY_FILE").unwrap_or(DEFAULT_PC_WINDOWS_MEMORY_FILE);
    let Ok(meta) = fs::metadata(path) else {
        return WindowsMemoryRead::Unknown("absent");
    };
    if !meta.is_file() {
        return WindowsMemoryRead::Unknown("absent");
    }
    if meta.len() > 4096 {
        return WindowsMemoryRead::Unknown("null");
    }
    let Ok(bytes) = fs::read(path) else {
        return WindowsMemoryRead::Unknown("absent");
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return WindowsMemoryRead::Unknown("null");
    };
    let Some(obj) = v.as_object() else {
        return WindowsMemoryRead::Unknown("null");
    };
    let Some(at_secs) = obj
        .get("at")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_utc_secs)
    else {
        return WindowsMemoryRead::Unknown("null");
    };
    let Ok(now_dur) = wall.duration_since(UNIX_EPOCH) else {
        return WindowsMemoryRead::Unknown("null");
    };
    let age = now_dur.as_secs_f64() - at_secs;
    if !(-WINDOWS_MAX_FUTURE_SECS..=WINDOWS_MAX_AGE_SECS).contains(&age) {
        return WindowsMemoryRead::Unknown("stale");
    }
    let Some(free_mb) = obj.get("free_mb").and_then(Value::as_u64) else {
        return WindowsMemoryRead::Unknown("null");
    };
    WindowsMemoryRead::Fresh(WindowsMemory { at_secs, free_mb })
}
/// The probe's first line, `<cpus> <load> <MemAvailable kB>`: None when the CPUs, the load or the
/// Linux memory cannot be parsed; any optional trailing field is ignored (`windows_mb` is read
/// separately from `windows.json` in `place_pc`).
pub fn probe_line(line: &str) -> Option<Probe> {
    let mut f = line.splitn(4, ' ');
    let cpus = f.next()?.parse::<u64>().ok().filter(|c| *c >= 1)?;
    let load = f
        .next()
        .filter(|l| l.parse::<f64>().is_ok_and(f64::is_finite))?;
    let wsl_kb = f
        .next()
        .filter(|k| !k.is_empty() && k.bytes().all(|c| c.is_ascii_digit()))?
        .parse::<u64>()
        .ok()?;
    Some(Probe {
        cpus,
        load: load.to_owned(),
        wsl_mb: wsl_kb / 1024,
        windows_mb: None,
        windows_unknown: None,
    })
}
/// One reading of the PC as the store's host object holds it (`specs/ap/run.md` R76): the probe's
/// CPUs, its one-minute load times 100, the available memory in MB and the probe's time.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub cpus: u64,
    pub load_x100: i64,
    pub available_mb: u64,
    pub observed_at: String,
}
/// The reading of `probe` at `at` (`%Y-%m-%dT%H:%M:%SZ`): the load times 100, rounded.
pub fn reading_of(probe: &Probe, available_mb: u64, at: &str) -> Reading {
    Reading {
        cpus: probe.cpus,
        load_x100: (probe.load_value() * 100.0).round() as i64,
        available_mb,
        observed_at: at.to_owned(),
    }
}
/// The longest a recording of the PC's readings takes, its get and its apply together.
const READINGS_MS: u64 = 5_000;
/// Records `r` on the host object `pc` with the action `record_host_readings`, claiming `dispatch`
/// (`specs/ap/run.md` R76, `specs/ap/roles.md` R3): one get of the host, then one apply that passes
/// the declaration the get read, or, for a host the store does not hold, the node `pc.ssh`, the
/// machine `pc` and the reading's time. Both share one deadline of 5 seconds. True when the store
/// answers `applied` or `already_applied`; any other end is false, without a retry and without output.
pub fn record_host_readings(
    s: &mut impl System,
    store: Option<&str>,
    agent: &str,
    pc: &Pc,
    r: &Reading,
) -> bool {
    let deadline = s.now() + Duration::from_millis(READINGS_MS);
    let ctx = json!({ "store": store });
    let host = crate::host::id("host", "pc");
    let ms = time_left(s, deadline);
    if ms == 0 {
        return false;
    }
    let Ok(reply) = crate::host::ont_within(s, &ctx, &["get"], &json!({ "id": host }), ms) else {
        return false;
    };
    let Some((node, machine, declared_at)) = declaration(&reply, &host, pc, r) else {
        return false;
    };
    let parameters = json!({
        "host": host, "node": node, "machine": machine, "declared_at": declared_at,
        "cpus": r.cpus, "load_x100": r.load_x100, "available_mb": r.available_mb,
        "observed_at": r.observed_at,
    });
    let Ok(bytes) = serde_json::to_vec(&parameters) else {
        return false;
    };
    let request_id = format!("hr-{}", &digest(&bytes)[..32]);
    let body = json!({"action_type": "record_host_readings", "request_id": request_id,
        "agent": agent, "role": "dispatch", "parameters": parameters});
    let ms = time_left(s, deadline);
    if ms == 0 {
        return false;
    }
    let apply = ["action", "apply", "--client", "ap"];
    let Ok(reply) = crate::host::ont_within(s, &ctx, &apply, &body, ms) else {
        return false;
    };
    let Ok(v) = serde_json::from_slice::<Value>(&reply.bytes) else {
        return false;
    };
    reply.success
        && v["status"] == "ok"
        && matches!(
            v["result"]["outcome"].as_str(),
            Some("applied" | "already_applied")
        )
}
/// The milliseconds from now to `deadline`, 0 when it has passed.
fn time_left(s: &impl System, deadline: Instant) -> u64 {
    u64::try_from(deadline.saturating_duration_since(s.now()).as_millis()).unwrap_or(0)
}
/// The declaration of the host `host` that a get answered, as `store::head` reads a head: its `node`,
/// `machine` and `declared_at`; for a refusal `unavailable` that of a host not yet held. None for any
/// other answer.
fn declaration(
    reply: &crate::host::Reply,
    host: &Value,
    pc: &Pc,
    r: &Reading,
) -> Option<(String, String, String)> {
    let v: Value = serde_json::from_slice(&reply.bytes).ok()?;
    if v["status"] == "refused" && v["code"] == "unavailable" {
        return Some((pc.ssh.clone(), "pc".to_owned(), r.observed_at.clone()));
    }
    if !reply.success || v["status"] != "ok" {
        return None;
    }
    let [o] = v["result"]["objects"].as_array()?.as_slice() else {
        return None;
    };
    let head = o["head"].as_str().filter(|_| o["id"] == *host)?;
    let observation = o["observations"]
        .as_array()?
        .iter()
        .find(|ob| ob["revision"] == head)?;
    let field = |name: &str| {
        let f = &observation["fields"][name];
        (f["kind"] == "value")
            .then(|| f["value"].as_str().map(str::to_owned))
            .flatten()
    };
    Some((field("node")?, field("machine")?, field("declared_at")?))
}
/// The revision the first line of `ont --version` names (R19): the third word of a line of exactly
/// three words, the first `ont` and the third 40 hexadecimal digits; None for any other line.
pub fn engine_line(line: &str) -> Option<String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    (words.len() == 3 && words[0] == "ont" && hex40(words[2])).then(|| words[2].to_owned())
}
/// Whether the call runs here for its engine (R19): the worktree names an engine (R25) and the PC's
/// `ont` names no revision equal to it; a name that is not 40 hexadecimal digits equals none.
pub fn engine_differs(pin: Option<&str>, engine: Option<&str>) -> bool {
    pin.is_some_and(|p| !(hex40(p) && engine == Some(p)))
}
/// The engine a worktree names (R19, R25), read on this host without running anything of the worktree:
/// the Git tree id of `engine/` at `HEAD`, exactly when the working tree holds `engine/` as a directory
/// (not a link), `git status --porcelain -- engine` succeeds and prints nothing, `git rev-parse
/// HEAD:engine` reads 40 lowercase hexadecimal digits, and an engine installed on this host names that
/// id (`installed_names`). Every other worktree names no engine and is placed as R4 says. No other file
/// of the worktree is read for its engine.
pub(crate) fn worktree_engine(ctx: &Ctx, dir: &str) -> Option<String> {
    let root = Path::new(dir);
    if !fs::symlink_metadata(root.join("engine")).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let clean =
        git(ctx, dir, &["status", "--porcelain", "--", "engine"]).is_some_and(|o| o.is_empty());
    if !clean {
        return None;
    }
    let id = git(ctx, dir, &["rev-parse", "HEAD:engine"])
        .and_then(line)
        .filter(|id| hex40(id))?;
    installed_names(ctx, dir, &id).then_some(id)
}
/// Whether an engine installed on this host names the tree id `id` (R25), as `crates/ap/build.rs` takes
/// one without `ONT_BIN`, which is not read: the candidates are `ont-<id>` in the first directory of
/// `PATH` that holds it, `/usr/local/bin/ont-<id>`, `ont` in the first directory of `PATH` that holds
/// it and `/usr/local/bin/ont`, each an executable file (links followed), each once. A candidate whose
/// canonical path lies in the worktree `dir` is not run. Each other one runs in order as `timeout 10
/// <path> --version`, its standard input empty and its standard error discarded; the first whose
/// output, without its final line feeds, is `ont <version> <id>` names it.
fn installed_names(ctx: &Ctx, dir: &str, id: &str) -> bool {
    let executable = |p: &Path| {
        fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    let path = ctx.raw("PATH").unwrap_or_default();
    let on_path = |name: &str| {
        std::env::split_paths(&path)
            .filter(|d| !d.as_os_str().is_empty())
            .map(|d| d.join(name))
            .find(|p| executable(p))
    };
    let pinned = format!("ont-{id}");
    let listed = [
        on_path(&pinned),
        Some(Path::new("/usr/local/bin").join(&pinned)),
        on_path("ont"),
        Some(PathBuf::from("/usr/local/bin/ont")),
    ];
    let mut candidates: Vec<PathBuf> = vec![];
    for p in listed.into_iter().flatten().filter(|p| executable(p)) {
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    }
    let Ok(tree) = fs::canonicalize(dir) else {
        return false;
    };
    candidates
        .iter()
        .filter(|p| !fs::canonicalize(p).is_ok_and(|c| c.starts_with(&tree)))
        .any(|p| {
            let mut c = ctx.command("timeout");
            c.arg("10").arg(p).arg("--version");
            answer(ctx, c, Duration::from_secs(12))
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .is_some_and(|text| version_names(id, text.trim_end_matches('\n')))
        })
}
/// Whether a printed version line names the engine of the tree id `id` (R25), the reading of
/// `crates/ap/build.rs`: exactly three words split on one space, `ont`, a version that is not empty,
/// and `id`.
fn version_names(id: &str, printed: &str) -> bool {
    let words: Vec<&str> = printed.split(' ').collect();
    words.len() == 3 && words[0] == "ont" && !words[1].is_empty() && words[2] == id
}
/// What the probe answered (R4, R19): its readings, the revision the account's `ont` names, and the
/// HEAD of the worktree's repository on the PC.
#[derive(Debug, PartialEq)]
pub struct Answer {
    pub probe: Probe,
    pub engine: Option<String>,
    pub head: Option<String>,
}
/// The probe's text: None where its first line cannot be read (no answer, R4); an engine line that
/// names no revision is an answer without an engine.
pub fn probe_answer(text: &str) -> Option<Answer> {
    let mut lines = text.lines();
    let probe = probe_line(lines.next().unwrap_or(""))?;
    let engine = lines.next().and_then(engine_line);
    let head = lines.next().map(str::to_owned).filter(|h| is_hex(h));
    Some(Answer {
        probe,
        engine,
        head,
    })
}
/// Where the call runs (R4), with what the probe read where it answered.
#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    Pc {
        probe: Probe,
        head: Option<String>,
    },
    Cloud {
        probe: Probe,
        /// The PC's probe readings when the PC answered before fallback to `cloud` (R15).
        pc_probe: Option<Probe>,
        head: Option<String>,
        reason: &'static str,
    },
    Here(&'static str, Option<Probe>),
}
/// Parameters for `place_hosts`: worktree key, optional engine pin, repository, store selector,
/// overall deadline, and scratch directory for `tailscale` temp files.
pub struct Placement<'a> {
    pub key: &'a str,
    pub pin: Option<&'a str>,
    pub repository: &'a str,
    pub store_req: &'a Value,
    pub deadline: Instant,
    pub scratch: &'a Path,
}
/// Adapts `Ctx` to `System` so placement, GCE start, and gated engine push share the exact
/// `System`-based implementation used in tests and by `ap deliver`, while preserving the door's
/// environment isolation and process-group tracking (`specs/ap/door.md` R1, R7).
struct CtxSystem<'a> {
    ctx: &'a Ctx,
}
impl System for CtxSystem<'_> {
    fn call(&mut self, program: &str, argv: &[String], input: &Value, ms: u64) -> Reply {
        let out_limit = if Path::new(program).file_name() == Some(OsStr::new("ont")) {
            crate::host::ANSWER_LIMIT
        } else {
            crate::host::LIMIT
        };
        self.call_limit(program, argv, input, ms, out_limit)
    }
    fn call_limit(
        &mut self,
        program: &str,
        argv: &[String],
        input: &Value,
        ms: u64,
        limit: u64,
    ) -> Reply {
        let mut c = self.ctx.command(program);
        c.args(argv)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let body = (!input.is_null()).then(|| {
            let mut b = input.to_string().into_bytes();
            b.push(b'\n');
            b
        });
        c.stdin(if body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = self
            .ctx
            .spawn(&mut c)
            .map_err(|_| fail("process_failed", program, Value::Null))?;
        if let (Some(bytes), Some(mut stdin)) = (body, child.stdin.take()) {
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
        }
        let read_pipe = |pipe: Box<dyn Read + Send>, cap: u64| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let mut buf = vec![];
                let _ = pipe.take(cap).read_to_end(&mut buf);
                let _ = tx.send(buf);
            });
            rx
        };
        let out_rx = child.stdout.take().map(|p| read_pipe(Box::new(p), limit));
        let err_rx = child
            .stderr
            .take()
            .map(|p| read_pipe(Box::new(p), crate::host::LIMIT));
        let deadline = Instant::now() + Duration::from_millis(ms);
        let status = wait_until(self.ctx, &mut child, deadline)
            .ok_or_else(|| fail("process_timed_out", program, Value::Null))?;
        let stdout = out_rx
            .and_then(|rx| rx.recv_timeout(Duration::from_secs(2)).ok())
            .unwrap_or_default();
        let stderr = err_rx
            .and_then(|rx| rx.recv_timeout(Duration::from_secs(2)).ok())
            .unwrap_or_default();
        let bytes = if stdout.is_empty() {
            stderr
        } else {
            stdout.clone()
        };
        Ok(crate::host::Reply {
            success: status.success(),
            exit: status.code(),
            bytes,
            stdout,
        })
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [File; 3],
    ) -> std::io::Result<Child> {
        let (program, rest) = argv.split_first().ok_or(std::io::ErrorKind::InvalidInput)?;
        let [stdin, stdout, stderr] = files;
        let mut c = Command::new(program);
        c.args(rest)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .process_group(0);
        self.ctx.spawn(&mut c)
    }
    fn launched_finished(&self, pid: u32) {
        self.ctx.io.finished(pid);
    }
    fn environment(&self) -> Vec<(String, String)> {
        match &self.ctx.vars {
            Some(vars) => (**vars).clone(),
            None => Host.environment(),
        }
    }
}
/// `tailscale` with `words`, in an environment of `TAILSCALE_ENV` alone.
fn tailscale(ctx: &Ctx, words: &[&str]) -> Command {
    let mut c = ctx.command("tailscale");
    c.args(words).env_clear();
    for k in TAILSCALE_ENV {
        if let Some(v) = ctx.raw(k) {
            c.env(k, v);
        }
    }
    c
}
/// The standard output of a short call that succeeded within `limit`; None otherwise.
fn answer(ctx: &Ctx, mut c: Command, limit: Duration) -> Option<Vec<u8>> {
    let mut child = ctx
        .spawn(
            c.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0),
        )
        .ok()?;
    let out = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = vec![];
        let _ = out.take(1 << 20).read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    let status = wait_until(ctx, &mut child, Instant::now() + limit)?;
    let bytes = rx.recv_timeout(Duration::from_secs(2)).ok()?;
    status.success().then_some(bytes)
}
fn ping_sys(
    s: &mut impl System,
    env: &[(String, String)],
    host: &str,
    ms: u64,
    scratch: &Path,
) -> bool {
    let cwd = scratch.to_str().unwrap_or("/");
    crate::deliver::tailscale_run(
        s,
        env,
        cwd,
        &[
            "ping",
            "--c",
            "1",
            "--timeout",
            "10s",
            "--until-direct=false",
            host,
        ],
        None,
        ms,
        scratch,
    )
    .is_some_and(|(ok, _, _)| ok)
}
fn probe_sys(
    s: &mut impl System,
    env: &[(String, String)],
    pc: &Pc,
    key: &str,
    ms: u64,
    scratch: &Path,
) -> Option<Answer> {
    let repo = format!("{}/repos/{key}", pc.work);
    let probe = format!("bash -c {} ap-check-probe {}", quote(PROBE), quote(&repo));
    let cwd = scratch.to_str().unwrap_or("/");
    let (ok, out, _) = crate::deliver::tailscale_ssh(
        s,
        &crate::deliver::SshCall {
            env,
            cwd,
            ssh: &pc.ssh,
            cmd: &probe,
            stdin: None,
            ms,
            scratch,
        },
    )?;
    ok.then(|| probe_answer(&out)).flatten()
}
/// Placement over `hosts.pc` and optional `hosts.cloud` (R4, R19), using `System` so tests can
/// drive every start, wait, probe, budget cap, and gated engine-push branch without
/// network or `gcloud`.
pub fn place_hosts(s: &mut impl System, hosts: &Hosts, p: &Placement<'_>) -> Place {
    place_hosts_noted(s, hosts, p, &mut |_| {})
}

/// Same as `place_hosts`, also emitting one-line diagnostic notes (e.g. cloud engine sync refusal
/// reasons) through `note` so callers can surface them on standard error.
///
/// A PC that answers and cannot take the call yet (`pc_engine_differs` while a delivery runs,
/// `pc_memory_low`) is looked at again until `hosts.pc.slot_wait_seconds`, or half of what is left
/// of the timeout, has passed; then the cloud host is asked, and only then is it this host (R4).
pub fn place_hosts_noted(
    s: &mut impl System,
    hosts: &Hosts,
    p: &Placement<'_>,
    note: &mut dyn FnMut(&str),
) -> Place {
    place_hosts_detailed(s, hosts, p, note).0
}

/// Same as `place_hosts_noted`, also returning the cloud host's own refusal reason when the PC
/// was asked first and the cloud second (R52).
fn place_hosts_detailed(
    s: &mut impl System,
    hosts: &Hosts,
    p: &Placement<'_>,
    note: &mut dyn FnMut(&str),
) -> (Place, Option<&'static str>) {
    let begun = s.now();
    let bound = Duration::from_secs(hosts.pc.slot_wait_seconds)
        .min(p.deadline.saturating_duration_since(begun) / 2);
    let mut said = false;
    let mut win_unknown_said = false;
    loop {
        let (place, may_change) = place_pc(s, hosts, p, note);
        if !win_unknown_said
            && let Some(why) = match &place {
                Place::Pc { probe, .. } | Place::Here(_, Some(probe)) => probe.windows_unknown,
                Place::Cloud { .. } | Place::Here(_, None) => None,
            }
        {
            note(&windows_unknown_line(why));
            win_unknown_said = true;
        }
        let Place::Here(reason, probe) = place else {
            return (place, None);
        };
        let left = (begun + bound).saturating_duration_since(s.now());
        if may_change && !left.is_zero() {
            if !said {
                let secs = bound.as_secs();
                note(&format!(
                    "check: waiting up to {secs}s for the pc ({reason})"
                ));
                said = true;
            }
            s.pause(LOOK_AGAIN.min(left));
            continue;
        }
        return place_after_pc_detailed(s, hosts, p, (reason, probe), note);
    }
}

/// Placement on `hosts.cloud` alone (`--cloud-only` or `AP_CHECK_CLOUD_ONLY=1`, R52): skips the
/// PC's hold check, ping, probe and wait, and keeps the cloud host's own reason.
fn place_cloud_only_noted(
    s: &mut impl System,
    cloud: &Cloud,
    p: &Placement<'_>,
    note: &mut dyn FnMut(&str),
) -> Place {
    let env = s.environment();
    place_cloud(s, &env, cloud, p, "cloud_only", note).0
}

/// The cloud host for a call the PC did not take, for the reason and with the readings given (R4).
/// When the cloud host does not take it either, a PC that answered stays the reason of the row, with its
/// readings, and the cloud host's own reason is said (and returned as the second tuple element for
/// `cloud_reason`, R52).
fn place_after_pc_detailed(
    s: &mut impl System,
    hosts: &Hosts,
    p: &Placement<'_>,
    (pc_reason, probe): (&'static str, Option<Probe>),
    note: &mut dyn FnMut(&str),
) -> (Place, Option<&'static str>) {
    let Some(cloud) = &hosts.cloud else {
        return (Place::Here(pc_reason, probe), None);
    };
    let pc_windows_unknown = probe.as_ref().and_then(|pr| pr.windows_unknown);
    let env = s.environment();
    match place_cloud(s, &env, cloud, p, pc_reason, note) {
        (Place::Here(why, _), explicit) if pc_reason != "pc_unreachable" => {
            let cloud_reason = explicit.or_else(|| (why != pc_reason).then_some(why));
            if explicit.is_none() && cloud_reason.is_some() {
                note(&format!("check: cloud not used ({why})"));
            }
            (Place::Here(pc_reason, probe), cloud_reason)
        }
        (Place::Here(why, cloud_probe), explicit) => {
            let cloud_reason = explicit.or_else(|| (why != pc_reason).then_some(why));
            (Place::Here(why, cloud_probe), cloud_reason)
        }
        (
            Place::Cloud {
                probe: mut cloud_probe,
                pc_probe: _,
                head,
                reason,
            },
            _,
        ) => {
            cloud_probe.windows_unknown = pc_windows_unknown;
            (
                Place::Cloud {
                    probe: cloud_probe,
                    pc_probe: probe,
                    head,
                    reason,
                },
                None,
            )
        }
        (place, _) => (place, None),
    }
}

/// Why `sync_engine` left a host at another engine (R19).
enum Unsynced {
    /// Another caller holds the deliver lock: a delivery runs, and it pushes too.
    Busy,
    /// The host stopped answering, at the push or at the probe after it.
    Unreachable(&'static str),
    Refused(String),
}
/// Brings the engine of a worker to this host's (R19): under the deliver lock (not waited for), the
/// reviewed-attempt gated push of `specs/ap/deliver.md` R62, R63 and R69 once, under the timer's limits
/// (R41, no Lead `by`), then one probe, whose answer names the worktree's engine.
fn sync_engine(
    s: &mut impl System,
    env: &[(String, String)],
    p: &Placement<'_>,
    label: &str,
    remote: &Pc,
    bin: &str,
) -> Result<Answer, Unsynced> {
    let Some(deliver_lock) = crate::deliver::take_deliver_lock(env) else {
        return Err(Unsynced::Busy);
    };
    let target = crate::deliver::RemoteTarget {
        host: label.to_owned(),
        ssh: remote.ssh.clone(),
        bin: bin.to_owned(),
    };
    let pushed = crate::deliver::push_remote_engine(
        s,
        &crate::deliver::RemotePush {
            target: &target,
            label,
            store_req: p.store_req,
            env,
            scratch: p.scratch,
            by: &json!("timer:ap-check"),
            reason: &Value::Null,
            default_repo: p.repository,
            enforce_timer_limits: true,
            expected_pin: p.pin,
            close_dead_first: true,
        },
    );
    drop(deliver_lock);
    match pushed["result"].as_str() {
        Some("installed" | "same") => {}
        Some("unreachable") => return Err(Unsynced::Unreachable("push")),
        other => {
            let res = other.unwrap_or("unknown");
            return Err(Unsynced::Refused(match pushed["code"].as_str() {
                Some(c) if !c.is_empty() && c != res => format!("{res}: {c}"),
                _ => res.to_owned(),
            }));
        }
    }
    let Some(answer) = probe_sys(s, env, remote, p.key, 30_000, p.scratch) else {
        return Err(Unsynced::Unreachable("reprobe"));
    };
    if engine_differs(p.pin, answer.engine.as_deref()) {
        let expected = p.pin.unwrap_or("none");
        let got = answer.engine.as_deref().unwrap_or("none");
        return Err(Unsynced::Refused(format!(
            "reprobe_mismatch: expected {expected}, got {got}"
        )));
    }
    Ok(answer)
}

/// One look at the PC (R4, R19): where it places the call, and, when that is not the PC, whether another
/// look may answer differently.
fn place_pc(
    s: &mut impl System,
    hosts: &Hosts,
    p: &Placement<'_>,
    note: &mut dyn FnMut(&str),
) -> (Place, bool) {
    // Active holds on host `pc` block PC placement before ping and probe, so placement continues
    // to `hosts.cloud` (`sql_check_host` in `ontology/work.schema.json`). An unreadable or missing
    // store function continues cleanly.
    if crate::store::host_active_holds(s, p.store_req["store"].as_str(), "pc").is_ok_and(|n| n > 0)
    {
        return (Place::Here("pc_held", None), false);
    }
    let env = s.environment();
    let unreachable = (Place::Here("pc_unreachable", None), false);
    if !ping_sys(s, &env, hosts.pc.host(), 12_000, p.scratch) {
        return unreachable;
    }
    let Some(mut answer) = probe_sys(s, &env, &hosts.pc, p.key, 30_000, p.scratch) else {
        return unreachable;
    };
    if hosts.pc.windows.is_some() {
        match read_windows_memory_status(&env, s.wall()) {
            WindowsMemoryRead::Fresh(w) => {
                answer.probe.windows_mb = Some(w.free_mb);
                answer.probe.windows_unknown = None;
            }
            WindowsMemoryRead::Unknown(why) => {
                answer.probe.windows_mb = None;
                answer.probe.windows_unknown = Some(why);
            }
        }
    }
    // The engine before the load and the memory (R19).
    if engine_differs(p.pin, answer.engine.as_deref()) {
        // Delivery pushes to a checks account alone (`specs/ap/deliver.md` R60).
        let synced = if crate::deliver::valid_pc_ssh(&hosts.pc.ssh) {
            let bin = crate::watch::drift::DEFAULT_PC_ONT;
            sync_engine(s, &env, p, "pc", &hosts.pc, bin)
        } else {
            Err(Unsynced::Refused("not_a_checks_account".to_owned()))
        };
        let differs = Place::Here("pc_engine_differs", Some(answer.probe.clone()));
        match synced {
            Ok(renewed) => {
                answer = renewed;
                if hosts.pc.windows.is_some() {
                    match read_windows_memory_status(&env, s.wall()) {
                        WindowsMemoryRead::Fresh(w) => {
                            answer.probe.windows_mb = Some(w.free_mb);
                            answer.probe.windows_unknown = None;
                        }
                        WindowsMemoryRead::Unknown(why) => {
                            answer.probe.windows_mb = None;
                            answer.probe.windows_unknown = Some(why);
                        }
                    }
                }
            }
            Err(Unsynced::Busy) => return (differs, true),
            Err(Unsynced::Unreachable(_)) => return unreachable,
            Err(Unsynced::Refused(why)) => {
                note(&format!("check: pc engine sync refused ({why})"));
                return (differs, false);
            }
        }
    }
    let Answer { probe, head, .. } = answer;
    match placement(&hosts.pc, &probe) {
        Some(reason) => (Place::Here(reason, Some(probe)), true),
        None => (Place::Pc { probe, head }, false),
    }
}

fn env_val<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, v)| k == key && !v.is_empty())
        .map(|(_, v)| v.as_str())
}

fn cloud_usage_path(env: &[(String, String)]) -> &str {
    env_val(env, "AP_CLOUD_USAGE_FILE").unwrap_or(DEFAULT_CLOUD_USAGE_FILE)
}

fn utc_month(wall: SystemTime) -> String {
    let ts = stamp(wall);
    ts.get(..7).unwrap_or("1970-01").to_owned()
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS(.frac)?(Z|[+-]HH:MM)`) as UTC seconds
/// since the Unix epoch.
pub(crate) fn parse_rfc3339_utc_secs(raw: &str) -> Option<f64> {
    let s = raw.trim();
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let digits = |a: usize, z: usize| -> Option<i64> {
        let slice = s.get(a..z)?;
        slice
            .bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| slice.parse::<i64>().ok())?
    };
    let (y, mo, d) = (digits(0, 4)?, digits(5, 7)?, digits(8, 10)?);
    let (h, mi, sec) = (digits(11, 13)?, digits(14, 16)?, digits(17, 19)?);
    if !(1..=12).contains(&mo)
        || !(1..=days_in_month(y, mo)).contains(&d)
        || !(0..=23).contains(&h)
        || !(0..=59).contains(&mi)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let mut rest = s.get(19..)?;
    let mut frac = 0.0_f64;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let n_digits = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if n_digits == 0 {
            return None;
        }
        let mut scale = 100_000_000_u64;
        let mut nanos = 0_u64;
        for c in after_dot.bytes().take(n_digits.min(9)) {
            nanos += u64::from(c - b'0') * scale;
            scale /= 10;
        }
        frac = (nanos as f64) / 1_000_000_000.0;
        rest = &after_dot[n_digits..];
    }
    let offset_secs = match rest {
        "Z" | "z" => 0_i64,
        _ => {
            let rb = rest.as_bytes();
            if rb.len() != 6 || !matches!(rb[0], b'+' | b'-') || rb[3] != b':' {
                return None;
            }
            let rdigits = |a: usize, z: usize| -> Option<i64> {
                let slice = rest.get(a..z)?;
                slice
                    .bytes()
                    .all(|c| c.is_ascii_digit())
                    .then(|| slice.parse::<i64>().ok())?
            };
            let (oh, om) = (rdigits(1, 3)?, rdigits(4, 6)?);
            if !(0..=23).contains(&oh) || !(0..=59).contains(&om) {
                return None;
            }
            let sign = if rb[0] == b'+' { 1_i64 } else { -1_i64 };
            sign * (oh * 3600 + om * 60)
        }
    };
    let days = days_from_civil(y, mo, d);
    let base = days * 86_400 + h * 3600 + mi * 60 + sec - offset_secs;
    Some((base as f64) + frac)
}

/// `[start, end)` UTC Unix seconds for a `"YYYY-MM"` calendar month.
fn utc_month_bounds(month: &str) -> Option<(f64, f64)> {
    let b = month.as_bytes();
    if b.len() != 7 || b[4] != b'-' {
        return None;
    }
    let y: i64 = month[..4]
        .bytes()
        .all(|c| c.is_ascii_digit())
        .then(|| month[..4].parse().ok())??;
    let m: i64 = month[5..7]
        .bytes()
        .all(|c| c.is_ascii_digit())
        .then(|| month[5..7].parse().ok())??;
    if !(1..=12).contains(&m) {
        return None;
    }
    let start = days_from_civil(y, m, 1) * 86_400;
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let end = days_from_civil(ny, nm, 1) * 86_400;
    Some((start as f64, end as f64))
}

/// Seconds of `[start, end]` falling inside the UTC month `[month_start, month_end)`.
fn span_overlap_in_month(start: f64, end: f64, month_start: f64, month_end: f64) -> f64 {
    if !start.is_finite() || !end.is_finite() || end <= start {
        return 0.0;
    }
    let a = start.max(month_start);
    let b = end.min(month_end);
    if b > a { b - a } else { 0.0 }
}

/// Fields parsed from
/// `gcloud compute instances describe --format=json(status,lastStartTimestamp,lastStopTimestamp,lastSuspendedTimestamp)`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstanceDescribe {
    status: String,
    last_start: Option<String>,
    last_stop: Option<String>,
    last_suspended: Option<String>,
}

impl InstanceDescribe {
    /// Returns the later of `lastStopTimestamp` and `lastSuspendedTimestamp` so both stopped and
    /// suspended runs are metered (R4).
    fn effective_end(&self) -> Option<(&str, f64)> {
        let stop = self
            .last_stop
            .as_deref()
            .and_then(|t| parse_rfc3339_utc_secs(t).map(|sec| (t, sec)));
        let susp = self
            .last_suspended
            .as_deref()
            .and_then(|t| parse_rfc3339_utc_secs(t).map(|sec| (t, sec)));
        match (stop, susp) {
            (Some(a), Some(b)) => Some(if b.1 > a.1 { b } else { a }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }
}

fn parse_instance_describe(stdout: &str) -> Option<InstanceDescribe> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let status = v["status"].as_str()?.trim();
    if status.is_empty() {
        return None;
    }
    let field = |k: &str| {
        v[k].as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some(InstanceDescribe {
        status: status.to_owned(),
        last_start: field("lastStartTimestamp"),
        last_stop: field("lastStopTimestamp"),
        last_suspended: field("lastSuspendedTimestamp"),
    })
}

/// Per-UTC-calendar-month VM uptime persisted in `DEFAULT_CLOUD_USAGE_FILE` (R4).
///
/// Closed run spans `[lastStartTimestamp, lastStopTimestamp]` are keyed by `lastStartTimestamp`
/// so each run is counted once. While the VM is running, the open span `[lastStartTimestamp, now]`
/// is added on top, and every span is split at UTC calendar month boundaries.
#[derive(Default)]
struct CloudUsage {
    spans: BTreeMap<String, String>,
    open_start: Option<String>,
    finding_opened_months: BTreeSet<String>,
}

impl CloudUsage {
    fn insert_closed_span(&mut self, start_key: &str, stop_val: &str) {
        let (Some(start_sec), Some(stop_sec)) = (
            parse_rfc3339_utc_secs(start_key),
            parse_rfc3339_utc_secs(stop_val),
        ) else {
            return;
        };
        if stop_sec <= start_sec {
            return;
        }
        if let Some(existing) = self.spans.get(start_key)
            && parse_rfc3339_utc_secs(existing).is_some_and(|e| e >= stop_sec)
        {
            return;
        }
        self.spans.insert(start_key.to_owned(), stop_val.to_owned());
    }

    fn month_closed_seconds(&self, month: &str) -> f64 {
        let Some((ms, me)) = utc_month_bounds(month) else {
            return 0.0;
        };
        let mut sum = 0.0;
        for (start_s, stop_s) in &self.spans {
            if let (Some(a), Some(b)) = (
                parse_rfc3339_utc_secs(start_s),
                parse_rfc3339_utc_secs(stop_s),
            ) {
                sum += span_overlap_in_month(a, b, ms, me);
            }
        }
        sum
    }

    fn month_open_seconds(month: &str, open_span: Option<(f64, f64)>) -> f64 {
        let Some((ms, me)) = utc_month_bounds(month) else {
            return 0.0;
        };
        let Some((a, b)) = open_span else {
            return 0.0;
        };
        span_overlap_in_month(a, b, ms, me)
    }
}

struct CloudBudgetSnapshot {
    closed_seconds: f64,
    open_seconds: f64,
    finding_opened: bool,
}

impl CloudBudgetSnapshot {
    fn total_seconds(&self) -> f64 {
        self.closed_seconds + self.open_seconds
    }
}

fn cloud_usage_lock_path(path: &str) -> PathBuf {
    let mut os = OsString::from(path);
    os.push(".lock");
    PathBuf::from(os)
}

/// Acquires an exclusive `flock` on `<usage_path>.lock` so concurrent `ap check` callers
/// serialize read-modify-write updates of `cloud-usage.json` across atomic renames.
fn lock_cloud_usage(path: &str) -> Option<File> {
    use rustix::fs::{FlockOperation, flock};
    let target = Path::new(path);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let lock_path = cloud_usage_lock_path(path);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .ok()?;
    loop {
        match flock(&file, FlockOperation::LockExclusive) {
            Ok(()) => return Some(file),
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return None,
        }
    }
}

fn load_cloud_usage_file(path: &str) -> CloudUsage {
    let Ok(bytes) = fs::read(path) else {
        return CloudUsage::default();
    };
    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
        return CloudUsage::default();
    };
    let mut u = CloudUsage::default();
    if let Some(obj) = v["spans"].as_object() {
        for (k, val) in obj {
            if let Some(stop) = val.as_str() {
                u.insert_closed_span(k, stop);
            }
        }
    }
    u.open_start = v["open_start"]
        .as_str()
        .filter(|s| parse_rfc3339_utc_secs(s).is_some())
        .map(str::to_owned);
    if let Some(arr) = v["finding_opened_months"].as_array() {
        for item in arr {
            if let Some(m) = item.as_str()
                && utc_month_bounds(m).is_some()
            {
                u.finding_opened_months.insert(m.to_owned());
            }
        }
    }
    // Preserve prior-format `finding_opened` flag if upgrading an existing file.
    if v["finding_opened"].as_bool() == Some(true)
        && let Some(m) = v["month"].as_str()
        && utc_month_bounds(m).is_some()
    {
        u.finding_opened_months.insert(m.to_owned());
    }
    u
}

fn save_cloud_usage_file(
    path: &str,
    u: &CloudUsage,
    month: &str,
    closed_seconds: f64,
    open_seconds: f64,
) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let target = Path::new(path);
    let Some(parent) = target.parent() else {
        return;
    };
    let _ = fs::create_dir_all(parent);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".cloud-usage.{}.{seq}.tmp", std::process::id()));
    let total_seconds = closed_seconds + open_seconds;
    let body = json!({
        "month": month,
        "spans": u.spans,
        "open_start": u.open_start,
        "closed_seconds": closed_seconds,
        "open_seconds": open_seconds,
        "month_seconds": total_seconds,
        "total_hours": total_seconds / 3600.0,
        "finding_opened_months": u.finding_opened_months,
    });
    let written = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(format!("{body}\n").as_bytes()))
        .and_then(|()| fs::rename(&tmp, target));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

fn read_cloud_budget_closed(usage_path: &str, month: &str) -> CloudBudgetSnapshot {
    let _lock = lock_cloud_usage(usage_path);
    let u = load_cloud_usage_file(usage_path);
    CloudBudgetSnapshot {
        closed_seconds: u.month_closed_seconds(month),
        open_seconds: 0.0,
        finding_opened: u.finding_opened_months.contains(month),
    }
}

fn record_cloud_started(usage_path: &str, wall: SystemTime) {
    let month = utc_month(wall);
    let _lock = lock_cloud_usage(usage_path);
    let mut u = load_cloud_usage_file(usage_path);
    u.open_start = Some(stamp(wall));
    let closed_seconds = u.month_closed_seconds(&month);
    save_cloud_usage_file(usage_path, &u, &month, closed_seconds, 0.0);
}

fn bounded_cloud_close_ts(prev_sec: f64, candidate_str: &str, candidate_sec: f64) -> String {
    let cap_sec = prev_sec + CLOUD_MAX_RUN_SECONDS as f64;
    if candidate_sec <= cap_sec {
        candidate_str.to_owned()
    } else {
        stamp(UNIX_EPOCH + Duration::from_secs_f64(cap_sec.max(0.0)))
    }
}

fn record_cloud_describe(
    usage_path: &str,
    wall: SystemTime,
    desc: &InstanceDescribe,
) -> CloudBudgetSnapshot {
    let month = utc_month(wall);
    let now_secs = wall
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let _lock = lock_cloud_usage(usage_path);
    let mut u = load_cloud_usage_file(usage_path);
    let start_ts = desc
        .last_start
        .as_deref()
        .and_then(|t| parse_rfc3339_utc_secs(t).map(|sec| (t, sec)));
    let end_ts = desc.effective_end();
    let is_active = matches!(
        desc.status.as_str(),
        "RUNNING" | "PROVISIONING" | "STAGING" | "STOPPING"
    );
    // Close any previously recorded open run that ended before a newer start (bounded by the
    // longest possible single run `CLOUD_MAX_RUN_SECONDS`, so an unobserved stop + days-later
    // manual run never counts stopped days as uptime). A describe whose `lastStartTimestamp` is at
    // or before `open_start` is the same run (e.g. `open_start` saved at wall time W > real start
    // S after a failed post-start describe), so it is never closed separately here.
    if let Some(prev_open) = u.open_start.clone()
        && let Some(prev_sec) = parse_rfc3339_utc_secs(&prev_open)
    {
        if let Some((new_start_str, new_start_sec)) =
            start_ts.filter(|(s, sec)| *s != prev_open && *sec > prev_sec)
        {
            let (cand_str, cand_sec) = match end_ts {
                Some((end_str, end_sec)) if end_sec > prev_sec && end_sec <= new_start_sec => {
                    (end_str, end_sec)
                }
                _ => (new_start_str, new_start_sec),
            };
            let close_at = bounded_cloud_close_ts(prev_sec, cand_str, cand_sec);
            u.insert_closed_span(&prev_open, &close_at);
        } else if !is_active
            && start_ts.is_none()
            && let Some((end_str, end_sec)) = end_ts
            && end_sec > prev_sec
        {
            let close_at = bounded_cloud_close_ts(prev_sec, end_str, end_sec);
            u.insert_closed_span(&prev_open, &close_at);
        }
    }
    let open_span = if is_active {
        if let Some((start_str, start_sec)) = start_ts {
            u.open_start = Some(start_str.to_owned());
            if now_secs > start_sec && !u.spans.contains_key(start_str) {
                Some((start_sec, now_secs))
            } else {
                None
            }
        } else {
            let fallback = u.open_start.clone().unwrap_or_else(|| stamp(wall));
            u.open_start = Some(fallback.clone());
            parse_rfc3339_utc_secs(&fallback)
                .filter(|s| now_secs > *s && !u.spans.contains_key(&fallback))
                .map(|s| (s, now_secs))
        }
    } else {
        if let (Some((start_str, _)), Some((end_str, _))) = (start_ts, end_ts) {
            u.insert_closed_span(start_str, end_str);
        }
        u.open_start = None;
        None
    };
    let closed_seconds = u.month_closed_seconds(&month);
    let open_seconds = CloudUsage::month_open_seconds(&month, open_span);
    save_cloud_usage_file(usage_path, &u, &month, closed_seconds, open_seconds);
    CloudBudgetSnapshot {
        closed_seconds,
        open_seconds,
        finding_opened: u.finding_opened_months.contains(&month),
    }
}

fn mark_cloud_budget_finding_opened(usage_path: &str, month: &str, open_seconds: f64) {
    let _lock = lock_cloud_usage(usage_path);
    let mut u = load_cloud_usage_file(usage_path);
    u.finding_opened_months.insert(month.to_owned());
    let closed_seconds = u.month_closed_seconds(month);
    save_cloud_usage_file(usage_path, &u, month, closed_seconds, open_seconds);
}

/// Opens one `act` finding per UTC calendar month when `hosts.cloud` reaches `monthly_hours` (R4).
fn open_cloud_budget_finding(
    s: &mut impl System,
    store_req: &Value,
    month: &str,
    closed_seconds: f64,
    open_seconds: f64,
    cap_hours: u64,
) -> bool {
    let key = format!("cloud-budget-{month}");
    let session = new_session_id(s).unwrap_or_else(|_| format!("chk-{month}"));
    let actor = crate::store::Actor {
        agent: "ap-check",
        session: &session,
        role: "watch",
    };
    let used_hours = (closed_seconds + open_seconds) / 3600.0;
    let closed_hours = closed_seconds / 3600.0;
    let open_hours = open_seconds / 3600.0;
    let summary = format!(
        "cloud budget {month}: {used_hours:.2} VM-hours reached monthly cap of {cap_hours} hours; checks run on this host until next UTC month"
    );
    let evidence = format!(
        "month {month}, used {used_hours:.2} h (closed {closed_hours:.2} h + open {open_hours:.2} h), cap {cap_hours} h"
    );
    let params = json!({
        "finding": crate::host::id("finding", &key),
        "kind": "incident",
        "detector": "ap-check",
        "summary": summary,
        "evidence": evidence,
        "severity": "act",
    });
    let store = store_req["store"].as_str();
    match crate::store::unit_action(s, store, &actor, "open_finding", key, params) {
        Ok(applied) => applied.outcome == "applied" || applied.outcome == "already_applied",
        Err(f) => {
            let code = crate::store::code_of(&f);
            code == "revision_conflict" || code == "already_applied"
        }
    }
}

fn finish_cloud_budget(
    s: &mut impl System,
    store_req: &Value,
    usage_path: &str,
    month: &str,
    snap: &CloudBudgetSnapshot,
    cap_hours: u64,
) -> Place {
    if !snap.finding_opened
        && open_cloud_budget_finding(
            s,
            store_req,
            month,
            snap.closed_seconds,
            snap.open_seconds,
            cap_hours,
        )
    {
        mark_cloud_budget_finding_opened(usage_path, month, snap.open_seconds);
    }
    Place::Here("cloud_budget", None)
}

fn note_cloud_unreachable(
    note: &mut dyn FnMut(&str),
    wake_start: Instant,
    now: Instant,
    stage: &str,
) -> Place {
    let elapsed = now.saturating_duration_since(wake_start).as_secs();
    note(&format!(
        "check: cloud unreachable (stage {stage}, {elapsed}s since wake)"
    ));
    Place::Here("cloud_unreachable", None)
}

/// What R35 reads of one `credit_pool` row's fields.
#[derive(Debug, PartialEq)]
enum PoolFloor {
    /// No floor, or a value that cannot be read: the current behaviour.
    Open,
    /// `budget_floor_usd_micros` negative or not an integer (fail closed).
    Invalid,
    /// The pool's remaining value is at or under its floor, in USD micros.
    Reached(u64),
}

/// The floor of one GCP pool against its remaining value as `scripts/ap-batch-vertex` reads it (R35):
/// `remaining_units` `KRW-<n>[.<d>] of <m>[.<d>]` at 1,500 KRW to the USD, 0 once `expires_at` is at or
/// before `now` (seconds since the epoch), where an expired pool holds nothing to keep.
fn pool_floor(fields: &Value, now: f64) -> PoolFloor {
    let raw = &fields["budget_floor_usd_micros"];
    if raw.is_null() {
        return PoolFloor::Open;
    }
    let Some(floor) = raw.as_u64() else {
        return PoolFloor::Invalid;
    };
    let Some(krw) = fields["remaining_units"].as_str().and_then(krw_remaining) else {
        return PoolFloor::Open;
    };
    match &fields["expires_at"] {
        Value::Null => {}
        Value::String(t) if t.is_empty() => {}
        Value::String(t) => match parse_rfc3339_utc_secs(t) {
            Some(at) if at <= now => return PoolFloor::Open,
            Some(_) => {}
            None => return PoolFloor::Open,
        },
        _ => return PoolFloor::Open,
    }
    let remaining_micros = krw.saturating_mul(1_000_000) / KRW_PER_USD;
    if remaining_micros <= u128::from(floor) {
        PoolFloor::Reached(floor)
    } else {
        PoolFloor::Open
    }
}

/// The `<n>` of `KRW-<n>[.<d>] of <m>[.<d>]`, else None.
fn krw_remaining(units: &str) -> Option<u128> {
    let (left, total) = units.strip_prefix("KRW-")?.split_once(" of ")?;
    let whole = |text: &str| -> Option<u128> {
        let (int, frac) = text.split_once('.').unwrap_or((text, "0"));
        let digits = |d: &str| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit());
        (digits(int) && digits(frac))
            .then(|| int.parse().ok())
            .flatten()
    };
    whole(total)?;
    whole(left)
}

/// USD micros as a decimal USD amount without trailing zeros (`5000000` is `5`, `2500000` `2.5`).
fn usd_text(micros: u64) -> String {
    let (whole, frac) = (micros / 1_000_000, micros % 1_000_000);
    if frac == 0 {
        return whole.to_string();
    }
    let frac = format!("{frac:06}");
    format!("{whole}.{}", frac.trim_end_matches('0'))
}

/// One `&'static str` per distinct text, so a reason of R35 can name its pool and floor.
fn interned(text: String) -> &'static str {
    use std::sync::{Mutex, OnceLock};
    static SEEN: OnceLock<Mutex<BTreeSet<&'static str>>> = OnceLock::new();
    let mut seen = SEEN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&known) = seen.get(text.as_str()) {
        return known;
    }
    let leaked: &'static str = Box::leak(text.into_boxed_str());
    seen.insert(leaked);
    leaked
}

/// The reason that keeps a call from waking `hosts.cloud` (R35): `budget_floor <pool> <floor USD>`
/// for the first GCP pool at or under its floor, `floor_invalid <pool>` for one whose floor is not a
/// whole number of micros at or above 0; None when every pool is above its floor, has none, or its
/// row cannot be read.
fn budget_floor_hold(s: &mut impl System, store_req: &Value) -> Option<&'static str> {
    let store = store_req["store"].as_str();
    let now = s
        .wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    for pool in GCP_POOLS {
        let Ok(Some(fields)) = crate::store::get(s, store, "credit_pool", pool) else {
            continue;
        };
        match pool_floor(&fields, now) {
            PoolFloor::Open => {}
            PoolFloor::Invalid => return Some(interned(format!("floor_invalid {pool}"))),
            PoolFloor::Reached(floor) => {
                return Some(interned(format!("budget_floor {pool} {}", usd_text(floor))));
            }
        }
    }
    None
}

fn place_cloud<S: System>(
    s: &mut S,
    env: &[(String, String)],
    cloud: &Cloud,
    p: &Placement<'_>,
    pc_reason: &'static str,
    note: &mut dyn FnMut(&str),
) -> (Place, Option<&'static str>) {
    // Active holds on host `cloud` block cloud placement before any budget read or wake.
    if crate::store::host_active_holds(s, p.store_req["store"].as_str(), "cloud")
        .is_ok_and(|n| n > 0)
    {
        return (Place::Here("cloud_held", None), None);
    }
    // Blocking budget constraint before calling gcloud (`plans-and-constraints.md:115-119`, R4):
    // if already-closed VM uptime spans in the current UTC month reach the cap, stop here.
    let month = utc_month(s.wall());
    let usage_path = cloud_usage_path(env);
    let cap_seconds = (cloud.monthly_hours as f64) * 3600.0;
    let pre = read_cloud_budget_closed(usage_path, &month);
    if pre.total_seconds() >= cap_seconds {
        return (
            finish_cloud_budget(
                s,
                p.store_req,
                usage_path,
                &month,
                &pre,
                cloud.monthly_hours,
            ),
            None,
        );
    }
    let cloud_only = pc_reason == "cloud_only";
    let short_timeout_exit =
        |note: &mut dyn FnMut(&str), why: &'static str, probe: Option<Probe>| {
            if cloud_only {
                (Place::Here(why, probe), None)
            } else {
                note("check: cloud not used (short_timeout)");
                (Place::Here(pc_reason, None), Some(why))
            }
        };
    // Waking a stopped VM requires `wait_seconds + 150 + 600` s so probe, gated engine push and
    // re-probe (when store calls answer promptly) still leave >= 600 s for the run (R4). With less
    // time left, describe the instance once and use it only when it is already RUNNING.
    let min_needed = Duration::from_secs(
        cloud
            .wait_seconds
            .saturating_add(CLOUD_POST_WAKE_RESERVE_SECONDS)
            .saturating_add(CLOUD_RUN_RESERVE_SECONDS),
    );
    let remaining = p.deadline.saturating_duration_since(s.now());
    if remaining.as_millis() == 0 {
        return short_timeout_exit(note, "cloud_short_timeout", None);
    }
    let short_timeout = remaining < min_needed;
    // The floors of the GCP credit pools before any wake (R35): at or under one, the call stays here.
    if !short_timeout && let Some(reason) = budget_floor_hold(s, p.store_req) {
        return (Place::Here(reason, None), None);
    }
    let wake_start = s.now();
    let wait_end = if short_timeout {
        wake_start + Duration::from_secs(cloud.wait_seconds).min(remaining)
    } else {
        wake_start + Duration::from_secs(cloud.wait_seconds)
    };
    let rem_ms = |sys: &S, cap: u64| -> u64 {
        u64::try_from(wait_end.saturating_duration_since(sys.now()).as_millis())
            .unwrap_or(cap)
            .min(cap)
    };
    let describe = |sys: &mut S| -> Option<InstanceDescribe> {
        let ms = rem_ms(sys, 30_000);
        if ms == 0 {
            return None;
        }
        let desc_args = crate::host::args(&[
            "compute",
            "instances",
            "describe",
            &cloud.start.instance,
            "--zone",
            &cloud.start.zone,
            "--project",
            &cloud.start.project,
            "--format=json(status,lastStartTimestamp,lastStopTimestamp,lastSuspendedTimestamp)",
        ]);
        match sys.call("gcloud", &desc_args, &Value::Null, ms) {
            Ok(r) if r.success => parse_instance_describe(&String::from_utf8_lossy(&r.stdout)),
            _ => None,
        }
    };
    if rem_ms(s, 30_000) == 0 {
        return short_timeout_exit(note, "cloud_short_timeout", None);
    }
    let Some(mut desc) = describe(s) else {
        if short_timeout {
            return short_timeout_exit(note, "cloud_start_failed", None);
        }
        return (Place::Here("cloud_start_failed", None), None);
    };
    let snap = record_cloud_describe(usage_path, s.wall(), &desc);
    if snap.total_seconds() >= cap_seconds {
        let now_month = utc_month(s.wall());
        return (
            finish_cloud_budget(
                s,
                p.store_req,
                usage_path,
                &now_month,
                &snap,
                cloud.monthly_hours,
            ),
            None,
        );
    }
    if short_timeout {
        if desc.status != "RUNNING" {
            return short_timeout_exit(note, "cloud_short_timeout", None);
        }
        // Check credit pool floors before any use of the already-RUNNING instance (R4, R35).
        if let Some(reason) = budget_floor_hold(s, p.store_req) {
            return (Place::Here(reason, None), None);
        }
    }
    let already_up = |st: &str| matches!(st, "RUNNING" | "PROVISIONING" | "STAGING");
    // Do not wake a stopped/stopping VM when timer limits over all `cloud` host attempts suppress
    // an automatic push (R4, R19): waking it would only fail suppressed.
    if !already_up(&desc.status)
        && let Some(pin) = p.pin
        && let Some(limit_code) =
            crate::deliver::remote_pin_suppressed(s, p.store_req, "cloud", pin)
    {
        note(&format!(
            "check: cloud engine sync refused (pre_wake: {limit_code})"
        ));
        return (Place::Here("cloud_engine_differs", None), None);
    }
    while desc.status == "STOPPING" {
        let now = s.now();
        if now >= wait_end {
            return (Place::Here("cloud_start_failed", None), None);
        }
        let step = Duration::from_secs(2).min(wait_end.saturating_duration_since(now));
        if step.is_zero() {
            return (Place::Here("cloud_start_failed", None), None);
        }
        s.pause(step);
        let Some(next) = describe(s) else {
            return (Place::Here("cloud_start_failed", None), None);
        };
        let snap = record_cloud_describe(usage_path, s.wall(), &next);
        if snap.total_seconds() >= cap_seconds {
            let now_month = utc_month(s.wall());
            return (
                finish_cloud_budget(
                    s,
                    p.store_req,
                    usage_path,
                    &now_month,
                    &snap,
                    cloud.monthly_hours,
                ),
                None,
            );
        }
        desc = next;
    }
    if !already_up(&desc.status) {
        let verb = if desc.status == "SUSPENDED" {
            "resume"
        } else {
            "start"
        };
        let start_args = crate::host::args(&[
            "compute",
            "instances",
            verb,
            &cloud.start.instance,
            "--zone",
            &cloud.start.zone,
            "--project",
            &cloud.start.project,
            "--quiet",
        ]);
        let ms = rem_ms(s, 120_000);
        if ms == 0 {
            return (Place::Here("cloud_start_failed", None), None);
        }
        match s.call("gcloud", &start_args, &Value::Null, ms) {
            Ok(r) if r.success => {}
            _ => return (Place::Here("cloud_start_failed", None), None),
        }
        // Re-describe right after start/resume so `open_start` is recorded immediately and no VM
        // run is lost if the wait falls back and the VM later idle-stops before another describe.
        if let Some(post) = describe(s) {
            let snap = record_cloud_describe(usage_path, s.wall(), &post);
            if snap.total_seconds() >= cap_seconds {
                let now_month = utc_month(s.wall());
                return (
                    finish_cloud_budget(
                        s,
                        p.store_req,
                        usage_path,
                        &now_month,
                        &snap,
                        cloud.monthly_hours,
                    ),
                    None,
                );
            }
            if !matches!(
                post.status.as_str(),
                "RUNNING" | "PROVISIONING" | "STAGING" | "STOPPING"
            ) {
                record_cloud_started(usage_path, s.wall());
            }
        } else {
            record_cloud_started(usage_path, s.wall());
        }
    }
    loop {
        let now = s.now();
        if now >= wait_end {
            return (note_cloud_unreachable(note, wake_start, now, "ping"), None);
        }
        let rem = wait_end.saturating_duration_since(now);
        let ping_ms = u64::try_from(rem.min(Duration::from_secs(12)).as_millis())
            .unwrap_or(12_000)
            .max(1);
        if ping_sys(s, env, cloud.host(), ping_ms, p.scratch) {
            break;
        }
        if short_timeout {
            return (
                note_cloud_unreachable(note, wake_start, s.now(), "ping"),
                None,
            );
        }
        let after = s.now();
        if after >= wait_end {
            return (
                note_cloud_unreachable(note, wake_start, after, "ping"),
                None,
            );
        }
        let step = Duration::from_secs(2).min(wait_end.saturating_duration_since(after));
        if step.is_zero() {
            return (
                note_cloud_unreachable(note, wake_start, after, "ping"),
                None,
            );
        }
        s.pause(step);
    }
    let cloud_pc = cloud.as_pc();
    // Retry the SSH probe within `wait_end` as well: during cold boot, `tailscale ping` can answer
    // before `tailscale ssh` accepts logins, so a single failed probe must not abort early. The
    // first attempt always gets 30 s (covered by the 150 s post-wake reserve).
    let mut first_probe = true;
    let mut ans = loop {
        let now = s.now();
        let probe_ms = if first_probe {
            first_probe = false;
            if short_timeout {
                u64::try_from(
                    p.deadline
                        .saturating_duration_since(now)
                        .min(Duration::from_secs(30))
                        .as_millis(),
                )
                .unwrap_or(30_000)
                .max(1)
            } else {
                30_000
            }
        } else {
            if now >= wait_end {
                return (note_cloud_unreachable(note, wake_start, now, "probe"), None);
            }
            u64::try_from(
                wait_end
                    .saturating_duration_since(now)
                    .min(Duration::from_secs(30))
                    .as_millis(),
            )
            .unwrap_or(30_000)
            .max(1)
        };
        if let Some(a) = probe_sys(s, env, &cloud_pc, p.key, probe_ms, p.scratch) {
            break a;
        }
        if short_timeout {
            return (
                note_cloud_unreachable(note, wake_start, s.now(), "probe"),
                None,
            );
        }
        let after = s.now();
        if after >= wait_end {
            return (
                note_cloud_unreachable(note, wake_start, after, "probe"),
                None,
            );
        }
        let step = Duration::from_secs(2).min(wait_end.saturating_duration_since(after));
        if step.is_zero() {
            return (
                note_cloud_unreachable(note, wake_start, after, "probe"),
                None,
            );
        }
        s.pause(step);
    };
    // The engine before the load and the memory (R19). While a delivery runs, which pushes to a cloud host
    // that is up, the host is looked at again until the end of the wait.
    let mut said = false;
    while engine_differs(p.pin, ans.engine.as_deref()) {
        if short_timeout {
            return short_timeout_exit(note, "cloud_engine_differs", Some(ans.probe));
        }
        let why = match sync_engine(s, env, p, "cloud", &cloud_pc, DEFAULT_CLOUD_ONT) {
            Ok(renewed) => {
                ans = renewed;
                break;
            }
            Err(Unsynced::Unreachable(stage)) => {
                return (
                    note_cloud_unreachable(note, wake_start, s.now(), stage),
                    None,
                );
            }
            Err(Unsynced::Busy) if !short_timeout && s.now() < wait_end => {
                let left = wait_end.saturating_duration_since(s.now());
                if !said {
                    let secs = left.as_secs();
                    note(&format!(
                        "check: waiting up to {secs}s for the cloud (cloud_engine_differs)"
                    ));
                    said = true;
                }
                s.pause(LOOK_AGAIN.min(left));
                if let Some(again) = probe_sys(s, env, &cloud_pc, p.key, 30_000, p.scratch) {
                    ans = again;
                }
                continue;
            }
            Err(Unsynced::Busy) => "deliver_lock_busy".to_owned(),
            Err(Unsynced::Refused(why)) => why,
        };
        note(&format!("check: cloud engine sync refused ({why})"));
        return (Place::Here("cloud_engine_differs", Some(ans.probe)), None);
    }
    let place = if ans.probe.load_value() >= cloud.busy_load * ans.probe.cpus as f64 {
        Place::Here("cloud_busy", Some(ans.probe))
    } else if ans.probe.available_mb() < cloud.min_available_mb {
        Place::Here("cloud_memory_low", Some(ans.probe))
    } else {
        Place::Cloud {
            probe: ans.probe,
            pc_probe: None,
            head: ans.head,
            reason: pc_reason,
        }
    };
    (place, None)
}
/// None when the PC takes the call: its Linux available memory is at least `min_available_mb`,
/// and when `hosts.pc.windows` is set and a fresh Windows reading is present, that reading is at
/// least `min_free_mb`. High instantaneous load routes into the PC slot queue instead of spilling
/// here (R4, R9).
pub fn placement(pc: &Pc, probe: &Probe) -> Option<&'static str> {
    if probe.available_mb() < pc.min_available_mb {
        return Some("pc_memory_low");
    }
    if let (Some(win), Some(free)) = (&pc.windows, probe.windows_mb)
        && free < win.min_free_mb
    {
        return Some("pc_memory_low");
    }
    None
}

/// What a command run on this host left (R5, R14, R15): `ap check`'s exit status, whether the command
/// started, and the seconds it waited for this host's build lock (None where no wait was measured).
#[derive(Debug)]
pub(crate) struct Ran {
    pub exit: i32,
    pub started: bool,
    pub lock_wait: Option<f64>,
    /// The names of the failed tests of the output (R15), None where the output was not read whole.
    pub failed: Option<Vec<String>>,
    /// Optional structured reason overriding placement reason (`lock_busy`).
    pub reason_override: Option<&'static str>,
}
/// Seconds to the millisecond.
fn seconds_of(d: Duration) -> f64 {
    (d.as_millis() as f64) / 1000.0
}
/// The build lock taken in this process (R5): the lock file opened and locked exclusively in one
/// blocking request, queued in the kernel as `flock <lock>`, so that it and every other waiter (a
/// `./check`'s among them) take the lock in the order they asked; then passed on to the command, which
/// holds it with this process. The request runs on a thread of its own, which owns the file, so that
/// `deadline` bounds the wait: at the deadline None, and the thread stays queued until the process
/// ends; if it gets the lock later, its send fails and the file it drops releases the lock at once.
/// The wait from just before the request to the lock; an error when the file cannot be opened or locked.
fn take_lock(lock: &str, deadline: Instant) -> std::io::Result<Option<(File, Duration)>> {
    use rustix::fs::{FlockOperation, flock};
    use std::sync::mpsc::{RecvTimeoutError, channel};
    let file = File::open(lock)?;
    let (sender, receiver) = channel::<std::io::Result<File>>();
    let asked = Instant::now();
    std::thread::spawn(move || {
        let taken = loop {
            match flock(&file, FlockOperation::LockExclusive) {
                Ok(()) => break Ok(file),
                Err(rustix::io::Errno::INTR) => {}
                Err(e) => break Err(e.into()),
            }
        };
        // No receiver after the deadline: the file comes back in the error and is dropped, unlocked.
        let _ = sender.send(taken);
    });
    let file = match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(taken) => taken?,
        Err(RecvTimeoutError::Timeout) => return Ok(None),
        Err(RecvTimeoutError::Disconnected) => {
            return Err(std::io::Error::other(
                "the lock request ended without an answer",
            ));
        }
    };
    let waited = asked.elapsed();
    // The command inherits the descriptor, as under `flock <lock>`: the lock lasts while either holds it.
    rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty())?;
    Ok(Some((file, waited)))
}
/// The wait `./check` wrote into the file of `AP_CHECK_LOCK_WAIT_FILE` (R15): one number of seconds
/// of at least 0, kept to the millisecond; None for anything else.
fn written_wait(file: &Path) -> Option<f64> {
    let text = fs::read_to_string(file).ok()?;
    let v: f64 = text.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| (v * 1000.0).round() / 1000.0)
}
/// A directory of this call's own, mode 0700, under the temporary directory, locked while alive (R51).
fn own_temp_dir() -> Option<Stage> {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ap-check.{}.{n}", std::process::id()));
    create_locked_stage(dir).ok()
}

/// Whether the tree holds `engine/` as a directory and `ci/engine.sh` as a regular file, no link among them (R36).
fn holds_engine_script(tree: &Path) -> bool {
    let kind = |rel: &str| fs::symlink_metadata(tree.join(rel)).map(|m| m.file_type());
    kind("engine").is_ok_and(|t| t.is_dir())
        && kind("ci").is_ok_and(|t| t.is_dir())
        && kind("ci/engine.sh").is_ok_and(|t| t.is_file())
}

/// The engine step of R36: `bash ci/engine.sh` at the tree's top level, in the command's environment, its
/// standard error the call's own; the line it prints becomes the `ONT_BIN` of `command`. Err is the call's
/// exit and whether the step ran, when it does not end 0 (127 where it cannot be started, 124 at the deadline).
fn engine_of_tree(
    shape: &dyn Fn(&mut Command),
    temp: Option<&Stage>,
    (deadline, stop): (Instant, &dyn Fn() -> bool),
    command: &mut Command,
) -> Result<(), (i32, bool)> {
    let out_file = temp.map(|t| t.0.join("engine-out"));
    let out = out_file.as_ref().and_then(|f| File::create(f).ok());
    let Some(out) = out else {
        say("check: the command could not be started");
        return Err((127, false));
    };
    let mut step = Command::new("bash");
    step.arg("ci/engine.sh");
    shape(&mut step);
    let Ok(mut child) = step.stdout(out).spawn() else {
        say("check: the command could not be started");
        return Err((127, false));
    };
    let status = wait_unless(&Ctx::own(), &mut child, deadline, stop).ok_or((124, true))?;
    if !status.success() {
        return Err((code(status), true));
    }
    let text = fs::read(out_file.as_deref().unwrap_or(Path::new(""))).unwrap_or_default();
    let line = String::from_utf8_lossy(&text);
    let line = line.trim_end_matches('\n');
    if !line.is_empty() {
        command.env("ONT_BIN", line);
    }
    Ok(())
}

fn try_lock_no_wait(lock: &str) -> Result<(File, Duration), Ran> {
    let file = match File::open(lock) {
        Ok(f) => f,
        Err(_) => {
            say("check: the build lock could not be taken");
            return Err(Ran {
                exit: 127,
                started: false,
                lock_wait: None,
                failed: None,
                reason_override: None,
            });
        }
    };
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) if !delivery_wants(lock) => {
            let _ = rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty());
            Ok((file, Duration::ZERO))
        }
        Ok(()) | Err(rustix::io::Errno::WOULDBLOCK) => {
            say("check: build.lock busy (--no-wait)");
            Err(Ran {
                exit: 75,
                started: false,
                lock_wait: Some(0.0),
                failed: None,
                reason_override: Some("lock_busy"),
            })
        }
        Err(_) => {
            say("check: the build lock could not be taken");
            Err(Ran {
                exit: 127,
                started: false,
                lock_wait: None,
                failed: None,
                reason_override: None,
            })
        }
    }
}

/// Whether a delivery wants the build lock (R5): from before it asks for the lock until it ends, it holds
/// a record lock (`fcntl`) on the lock's file (`specs/ap/deliver.md` R26), which no `flock` meets.
fn delivery_wants(lock: &str) -> bool {
    use rustix::process::{Flock, FlockType, fcntl_getlk};
    File::open(lock).is_ok_and(|file| {
        fcntl_getlk(&file, &Flock::from(FlockType::WriteLock)).is_ok_and(|held| held.is_some())
    })
}
/// The `reason_override` of a run that ended for a delivery: `here` starts the command again.
const GAVE_WAY: &str = "gave_way";

/// The command in the worktree on this host (R5), bounded by the deadline (R10). With `collect` its
/// output is relayed as it comes, and the names of its failed tests are read from it (R15); a
/// stream that is a terminal is left to the command, and its names are then unread.
fn here(call: &Call, tree: &Tree, deadline: Instant, collect: bool) -> Ran {
    let not_started = |exit| Ran {
        exit,
        started: false,
        lock_wait: None,
        failed: None,
        reason_override: None,
    };
    if Instant::now() >= deadline {
        return not_started(124);
    }
    // The lowest CPU priority, for this process and the command it starts (R5).
    let _ = rustix::process::nice(19);
    let lock = variable("HOST_CARGO_LOCK", DEFAULT_LOCK);
    // A delivery goes first: the command waits while one wants the build lock, and one that comes while
    // the command holds the lock ends it, and the command starts again (R5).
    let mut said = false;
    loop {
        while !call.no_wait && delivery_wants(&lock) {
            if Instant::now() >= deadline {
                return not_started(124);
            }
            if !said {
                say("check: waiting: a delivery wants this host's build lock");
                said = true;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let ran = here_once(call, tree, &lock, deadline, collect);
        if ran.reason_override != Some(GAVE_WAY) {
            return ran;
        }
        if ran.started {
            say(
                "check: stopped: a delivery wants this host's build lock; the command starts again after it",
            );
            said = true;
        }
    }
}

/// One start of the command of `here`, under the build lock `lock`.
fn here_once(call: &Call, tree: &Tree, lock: &str, deadline: Instant, collect: bool) -> Ran {
    let not_started = |exit| Ran {
        exit,
        started: false,
        lock_wait: None,
        failed: None,
        reason_override: None,
    };
    let gave_way = |started| Ran {
        started,
        reason_override: Some(GAVE_WAY),
        ..not_started(124)
    };
    let argv = &call.command;
    // `./check` takes the lock internally unless `CHECK_LOCKED=1`; with `--no-wait`, acquire the
    // nonblocking lock here, hold it across `./check`, and pass `CHECK_LOCKED=1` (zero TOCTOU).
    let wrapped = (argv[0] != "./check" || call.no_wait) && Path::new(lock).exists();
    // A wrapped command's lock is taken in this process, bounded by the deadline, and its wait measured (R5).
    let mut held = None;
    if wrapped {
        if call.no_wait {
            match try_lock_no_wait(lock) {
                Ok(taken) => held = Some(taken),
                Err(ran) => return ran,
            }
        } else {
            match take_lock(lock, deadline) {
                Ok(Some(_)) if delivery_wants(lock) => return gave_way(false),
                Ok(Some(taken)) => held = Some(taken),
                Ok(None) => return not_started(124),
                Err(_) => {
                    say("check: the build lock could not be taken");
                    return not_started(127);
                }
            }
        }
    }
    let (program, rest) = argv.split_first().unwrap_or((&argv[0], &[]));
    let path = if program.contains('/') && !program.starts_with('/') {
        Path::new(&tree.dir).join(program)
    } else {
        PathBuf::from(program)
    };
    // The file `./check` writes its wait for the lock into, in a directory of this call's own (R15); a
    // marker of `./check`'s own is never inherited.
    let temp = own_temp_dir();
    let wait_file = temp.as_ref().map(|t| t.0.join("lock-wait"));
    // Propagate CHECK_FIXTURE_BASE from TMPDIR when unset so `./check` does not fall back to the
    // read-only build-lock directory inside a worker sandbox (`ap-check-host-fallback-readonly-in-worker`).
    let fixture_unset = std::env::var_os("CHECK_FIXTURE_BASE").is_none_or(|v| v.is_empty());
    // Expose the offline bun cache read-only when present and not already set by the caller (`p04-03`).
    let bun_unset = std::env::var_os("BUN_INSTALL_CACHE_DIR").is_none_or(|v| v.is_empty());
    // The command's environment, shared by the command and by the engine step of R36 that runs before it.
    let shape = |command: &mut Command| {
        // A wrapped command holds the lock: a `./check` inside it, or a copy of its lock block, does not take
        // it again; a command that is not wrapped holds none, whatever this process inherited (R5).
        match wrapped {
            true => command.env("CHECK_LOCKED", "1"),
            false => command.env_remove("CHECK_LOCKED"),
        };
        command.env_remove("CHECK_LOCK_ASKED_MS");
        match &wait_file {
            Some(file) => command.env("AP_CHECK_LOCK_WAIT_FILE", file),
            None => command.env_remove("AP_CHECK_LOCK_WAIT_FILE"),
        };
        if fixture_unset && let Some(tmp) = std::env::var_os("TMPDIR").filter(|v| !v.is_empty()) {
            command.env("CHECK_FIXTURE_BASE", tmp);
        }
        if bun_unset {
            let bun_cache = variable("AP_BUN_CACHE", crate::run::BUN_CACHE_DEFAULT);
            if bun_cache.starts_with('/') && Path::new(&bun_cache).is_dir() {
                command.env("BUN_INSTALL_CACHE_DIR", bun_cache);
            }
        }
        command
            .current_dir(&tree.dir)
            // The marker of the PC is `ap check`'s own, never inherited here; the cargo settings are those
            // `./check` exports under the build lock, so that every cargo command shares its artifacts (R17).
            .env_remove("AP_CHECK_HOST")
            // No program of a worktree reaches a stage's door (R20).
            .env_remove("AP_DOOR")
            .env("CARGO_INCREMENTAL", "0")
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("CARGO_PROFILE_TEST_DEBUG", "0")
            .stdin(Stdio::null())
            .process_group(0);
    };
    let own_wait = held.as_ref().map(|(_, waited)| seconds_of(*waited));
    // A command that holds the lock, by this process or by its own (`./check`), ends for a delivery (R5).
    let stopped = std::cell::Cell::new(false);
    let stop = || {
        let holds = own_wait.is_some() || wait_file.as_deref().and_then(written_wait).is_some();
        stopped.set(holds && delivery_wants(lock));
        stopped.get()
    };
    // What the command left behind may hold the descriptor: the lock itself is given up.
    let give_up = |held: Option<(File, Duration)>| {
        if let Some((file, _)) = held {
            let _ = rustix::fs::flock(&file, rustix::fs::FlockOperation::Unlock);
        }
    };
    let mut command = Command::new(path);
    shape(&mut command);
    // A cargo command of a tree that holds engine/ and ci/engine.sh runs with the engine of its tree (R36).
    if program == "cargo"
        && holds_engine_script(Path::new(&tree.dir))
        && !std::env::var_os("ONT_BIN").is_some_and(|v| !v.is_empty())
        && let Err((exit, started)) =
            engine_of_tree(&shape, temp.as_ref(), (deadline, &stop), &mut command)
    {
        if stopped.get() {
            give_up(held);
            return gave_way(true);
        }
        drop(held);
        return Ran {
            exit,
            started,
            lock_wait: own_wait.or_else(|| wait_file.as_deref().and_then(written_wait)),
            failed: None,
            reason_override: None,
        };
    }
    command.arg0(program).args(rest);
    // The names are read from the relayed streams: a stream that is a terminal stays the command's.
    // Where both streams are one file or one pipe of the caller (`>f 2>&1`, `2>&1 | tee`), the command
    // gets one pipe for both and one thread relays it, so the bytes of the two streams stay in the
    // order the command wrote them.
    let names = Arc::new(Collector::default());
    let mut merged = None;
    if collect {
        use std::io::IsTerminal;
        let (out_tty, err_tty) = (
            std::io::stdout().is_terminal(),
            std::io::stderr().is_terminal(),
        );
        if !out_tty && !err_tty && same_file(&std::io::stdout(), &std::io::stderr()) {
            merged = std::io::pipe().ok().and_then(|(r, w)| {
                command.stdout(w.try_clone().ok()?).stderr(w);
                Some(r)
            });
        } else {
            if !out_tty {
                command.stdout(Stdio::piped());
            }
            if !err_tty {
                command.stderr(Stdio::piped());
            }
        }
    }
    let child = command.spawn();
    // The command's own copies of the write end are the only ones left once it is spawned.
    drop(command);
    let Ok(mut child) = child else {
        say("check: the command could not be started");
        return Ran {
            lock_wait: own_wait,
            ..not_started(127)
        };
    };
    let ends: Vec<_> = match merged {
        Some(pipe) => {
            // One stream carries both: the other has nothing to end.
            names.end(ERR);
            vec![copy_to(pipe, false, &names)]
        }
        None => [
            child.stdout.take().map(|p| copy_to(p, false, &names)),
            child.stderr.take().map(|p| copy_to(p, true, &names)),
        ]
        .into_iter()
        .flatten()
        .collect(),
    };
    let exit = wait_unless(&Ctx::own(), &mut child, deadline, &stop).map_or(124, code);
    if stopped.get() {
        give_up(held.take());
    }
    // The copies end with the pipes; a pipe a left-over process of the command holds open is not
    // waited for beyond this bound, and its names are then unread.
    let bound = Instant::now() + READ_BOUND;
    for end in ends {
        let _ = end.recv_timeout(bound.saturating_duration_since(Instant::now()));
    }
    if stopped.get() {
        return gave_way(true);
    }
    let lock_wait = own_wait.or_else(|| wait_file.as_deref().and_then(written_wait));
    drop(held);
    drop(temp);
    Ran {
        exit,
        started: true,
        lock_wait,
        failed: collect.then(|| names.of(exit)).flatten(),
        reason_override: None,
    }
}

const STAGE_LOCK: &str = "lock";
const STAGE_LOCKED_SWEEP_AGE: Duration = Duration::from_secs(15 * 60);
const STAGE_SWEEP_AGE: Duration = Duration::from_secs(6 * 3600);
const STAGE_UNLOCKED_SWEEP_AGE: Duration = Duration::from_secs(25 * 3600);
const STAGE_SWEEP_LIMIT: usize = 50;

/// Removes the staging directory of one call's payload, holding its `lock` descriptor while alive.
pub(crate) struct Stage(pub(crate) PathBuf, Option<File>);
impl Stage {
    /// A staging directory without a `lock` file (for callers outside `ap check` whose names are not swept).
    pub(crate) fn unlocked(dir: PathBuf) -> Self {
        Stage(dir, None)
    }
}
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        drop(self.1.take());
    }
}

/// Opens `<dir>/lock` close-on-exec without following links and takes an exclusive non-blocking `flock`.
fn lock_stage(dir: &Path) -> std::io::Result<File> {
    use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mode = Mode::from_bits_truncate(0o600);
    let fd = open(dir.join(STAGE_LOCK), flags, mode)?;
    flock(&fd, FlockOperation::NonBlockingLockExclusive)?;
    Ok(File::from(fd))
}

/// Creates a mode-0700 staging directory and holds an exclusive close-on-exec `flock` on its `lock` file (R51).
pub(crate) fn create_locked_stage(dir: PathBuf) -> std::io::Result<Stage> {
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    match lock_stage(&dir) {
        Ok(lock) => Ok(Stage(dir, Some(lock))),
        Err(err) => {
            let _ = fs::remove_dir_all(&dir);
            Err(err)
        }
    }
}

fn is_lower_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
            }
        })
}

fn is_pid_seq(s: &str) -> bool {
    let Some((pid, seq)) = s.split_once('.') else {
        return false;
    };
    !pid.is_empty()
        && !seq.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageKind {
    Check,
    Run,
}

fn stage_dir_kind(name: &OsStr) -> Option<StageKind> {
    let s = name.to_str()?;
    if let Some(rest) = s.strip_prefix("ap-check.") {
        (is_lower_uuid(rest) || is_pid_seq(rest)).then_some(StageKind::Check)
    } else if let Some(rest) = s.strip_prefix("ap-stage.") {
        is_lower_uuid(rest).then_some(StageKind::Run)
    } else {
        None
    }
}

#[cfg(test)]
fn is_stage_dir_name(name: &OsStr) -> bool {
    stage_dir_kind(name).is_some()
}

/// Checks whether `<path>/lock` is absent (`Some(None)`) or can be exclusively flocked without
/// blocking (`Some(Some(file))`); returns `None` if locked, a symlink, non-regular, or unreadable.
fn try_lock_existing_stage(path: &Path) -> Option<Option<File>> {
    use rustix::fs::{FlockOperation, Mode, OFlags, flock, open, openat};
    use rustix::io::Errno;
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = open(path, dir_flags, Mode::empty()).ok()?;
    let lock_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match openat(&dir, STAGE_LOCK, lock_flags, Mode::empty()) {
        Err(Errno::NOENT) => Some(None),
        Err(_) => None,
        Ok(fd) => {
            let file = File::from(fd);
            if !file.metadata().ok()?.is_file() {
                return None;
            }
            flock(&file, FlockOperation::NonBlockingLockExclusive).ok()?;
            Some(Some(file))
        }
    }
}

/// Removes left `ap-check.<uuid>`, `ap-check.<pid>.<n>`, and `ap-stage.<uuid>` staging
/// directories owned by the effective user and not links: older than 15 minutes when `lock`
/// exists and can be flocked, else without a `lock` file older than 6 hours (25 hours for
/// `ap-stage.<uuid>`) (R51).
pub(crate) fn sweep_left_stages(ctx: &Ctx, temp: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = fs::read_dir(temp) else {
        return;
    };
    let now = SystemTime::now();
    let euid = rustix::process::geteuid().as_raw();
    let mut swept = 0usize;
    for entry in entries {
        if swept >= STAGE_SWEEP_LIMIT {
            break;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let Some(kind) = stage_dir_kind(&entry.file_name()) else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_dir() || meta.uid() != euid {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age <= STAGE_LOCKED_SWEEP_AGE {
            continue;
        }
        let Some(lock) = try_lock_existing_stage(&path) else {
            continue;
        };
        let unlocked_age = match kind {
            StageKind::Check => STAGE_SWEEP_AGE,
            StageKind::Run => STAGE_UNLOCKED_SWEEP_AGE,
        };
        if lock.is_none() && age <= unlocked_age {
            continue;
        }
        let _lock = lock;
        if fs::remove_dir_all(&path).is_ok() {
            swept += 1;
        }
    }
    if swept > 0 {
        ctx.say(&format!("check: swept {swept} left staging directories"));
    }
}
pub(crate) fn to_file(
    ctx: &Ctx,
    dir: &str,
    words: &[&str],
    file: &Path,
) -> Result<(), &'static str> {
    let out = File::create(file).map_err(|_| "stage")?;
    let mut c = ctx.git_command();
    c.arg("-C")
        .arg(dir)
        .args(words)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(Stdio::null());
    let ok = status_of(ctx, &mut c);
    if ok { Ok(()) } else { Err("git") }
}
/// Whether a short program of the call succeeded.
pub(crate) fn status_of(ctx: &Ctx, c: &mut Command) -> bool {
    let Ok(mut child) = ctx.spawn(c) else {
        return false;
    };
    let status = child.wait();
    ctx.io.finished(child.id());
    status.is_ok_and(|s| s.success())
}
fn bytes_of(path: Option<PathBuf>) -> Vec<u8> {
    path.and_then(|p| fs::read(p).ok()).unwrap_or_default()
}
/// The exclude files the worktree uses: `info/exclude` and the user's global excludes file.
fn excludes(ctx: &Ctx, dir: &str) -> (Vec<u8>, Vec<u8>) {
    let info = git(
        ctx,
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "info/exclude",
        ],
    )
    .and_then(line)
    .map(PathBuf::from);
    let global = git(
        ctx,
        dir,
        &["config", "--path", "--get", "core.excludesFile"],
    )
    .and_then(line)
    .filter(|p| !p.is_empty())
    .map(|p| Path::new(dir).join(p))
    .or_else(|| {
        let xdg = ctx.raw("XDG_CONFIG_HOME").filter(|v| !v.is_empty());
        match xdg {
            Some(x) => Some(PathBuf::from(x).join("git/ignore")),
            None => ctx
                .raw("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config/git/ignore")),
        }
    });
    (bytes_of(info), bytes_of(global))
}
/// The payload (R6, R7): the commit (a bundle of what the PC's tree lacks), the index entries, the
/// two exclude files and a tar of the files Git lists, with their working-tree bytes and modes.
pub(crate) fn payload(
    ctx: &Ctx,
    tree: &Tree,
    pc_head: Option<&str>,
    stage: &Path,
) -> Result<PathBuf, &'static str> {
    let parts = stage.join("p");
    fs::create_dir(&parts).map_err(|_| "stage")?;
    let dir = tree.dir.as_str();
    fs::write(parts.join("head"), &tree.head).map_err(|_| "stage")?;
    let known = pc_head
        .filter(|h| git(ctx, dir, &["cat-file", "-e", &format!("{h}^{{commit}}")]).is_some());
    let needed = match known {
        Some(h) => git(ctx, dir, &["merge-base", "--is-ancestor", "HEAD", h]).is_none(),
        None => true,
    };
    let mut members = vec![
        "head",
        "index-info",
        "exclude",
        "global-excludes",
        "tree.tar",
    ];
    if needed {
        let file = parts.join("head.bundle");
        let file = file.to_str().ok_or("stage")?;
        let not = known.map(|h| format!("^{h}"));
        let mut words = vec!["bundle", "create", "-q", file, "HEAD"];
        words.extend(not.as_deref());
        git(ctx, dir, &words).ok_or("bundle")?;
        members.push("head.bundle");
    }
    to_file(
        ctx,
        dir,
        &["ls-files", "-s", "-z"],
        &parts.join("index-info"),
    )?;
    let (info, global) = excludes(ctx, dir);
    fs::write(parts.join("exclude"), info).map_err(|_| "stage")?;
    fs::write(parts.join("global-excludes"), global).map_err(|_| "stage")?;
    let listed = git(
        ctx,
        dir,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )
    .ok_or("git")?;
    let mut seen = HashSet::new();
    let mut list = vec![];
    for p in listed.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        // A tracked file deleted from the working tree is absent on the PC as well.
        if seen.insert(p) && fs::symlink_metadata(Path::new(dir).join(OsStr::from_bytes(p))).is_ok()
        {
            list.extend_from_slice(p);
            list.push(0);
        }
    }
    let names = stage.join("names");
    fs::write(&names, list).map_err(|_| "stage")?;
    let tar = |words: Vec<&OsStr>| {
        let mut c = ctx.command("tar");
        c.args(words).stdin(Stdio::null()).stdout(Stdio::null());
        status_of(ctx, &mut c)
    };
    let tree_tar = parts.join("tree.tar");
    let ok = tar(vec![
        OsStr::new("--null"),
        OsStr::new("--verbatim-files-from"),
        OsStr::new("--no-recursion"),
        OsStr::new("-C"),
        OsStr::new(dir),
        OsStr::new("-cf"),
        tree_tar.as_os_str(),
        OsStr::new("-T"),
        names.as_os_str(),
    ]);
    if !ok {
        return Err("tar");
    }
    let out = stage.join("payload.tar");
    let mut words = vec![
        OsStr::new("-C"),
        parts.as_os_str(),
        OsStr::new("-cf"),
        out.as_os_str(),
    ];
    words.extend(members.iter().map(OsStr::new));
    if !tar(words) {
        return Err("tar");
    }
    let _ = fs::remove_dir_all(&parts);
    Ok(out)
}

/// The PC's standard error as it comes, less the line that carries the command's status and the
/// lowest `MemAvailable` of the PC's Linux while it ran (R11, R13): `<status> <MB>`, or `<status> -`
/// where no command ran.
pub struct Filter {
    marker: Vec<u8>,
    pending: Vec<u8>,
    pub status: Option<i32>,
    pub min_wsl_available_mb: Option<u64>,
    pub queue_timeout: bool,
}
impl Filter {
    pub fn new(nonce: &str) -> Self {
        Filter {
            marker: format!("\0ap-check {nonce} ").into_bytes(),
            pending: vec![],
            status: None,
            min_wsl_available_mb: None,
            queue_timeout: false,
        }
    }
    /// The bytes to pass on now; a tail that may begin the status line is held back.
    /// Keeps scanning to EOF so only the last matching trailer decides the result.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.pending.extend_from_slice(chunk);
        let m = self.marker.len();
        let mut emit = Vec::new();
        loop {
            if let Some(i) = self.pending.windows(m).position(|w| w == self.marker) {
                emit.extend_from_slice(&self.pending[..i]);
                let tail = &self.pending[i + m..];
                if let Some(nl) = tail.iter().position(|b| *b == b'\n') {
                    if &tail[..nl] == b"queue_timeout -" {
                        self.queue_timeout = true;
                        self.status = None;
                        self.min_wsl_available_mb = None;
                    } else {
                        let fields = std::str::from_utf8(&tail[..nl])
                            .ok()
                            .and_then(|s| s.split_once(' '))
                            .and_then(|(status, low)| {
                                let status = status
                                    .parse::<i32>()
                                    .ok()
                                    .filter(|s| (0..=255).contains(s))?;
                                let low = match low {
                                    "-" => None,
                                    mb if !mb.is_empty()
                                        && mb.bytes().all(|c| c.is_ascii_digit()) =>
                                    {
                                        Some(mb.parse::<u64>().ok()?)
                                    }
                                    _ => return None,
                                };
                                Some((status, low))
                            });
                        self.queue_timeout = false;
                        self.status = fields.map(|f| f.0);
                        self.min_wsl_available_mb = fields.and_then(|f| f.1);
                    }
                    self.pending.drain(..i + m + nl + 1);
                    continue;
                }
                self.pending.drain(..i);
                return emit;
            }
            let most = (m - 1).min(self.pending.len());
            let keep = (1..=most)
                .rev()
                .find(|k| self.pending.ends_with(&self.marker[..*k]))
                .unwrap_or(0);
            let cut = self.pending.len() - keep;
            emit.extend(self.pending.drain(..cut));
            return emit;
        }
    }
    /// At the end of the stream: what was held back, unless it was the status line.
    /// An unterminated final trailer fails closed instead of leaving an earlier one standing.
    pub fn finish(&mut self) -> Vec<u8> {
        if self.pending.starts_with(&self.marker) {
            self.status = None;
            self.min_wsl_available_mb = None;
            self.queue_timeout = false;
        }
        std::mem::take(&mut self.pending)
    }
}
/// The longest a call waits, after its command ended, for the copies of its output to reach the end
/// of their pipes (R15).
const READ_BOUND: Duration = Duration::from_secs(2);
/// The streams of the output, as the collector counts them.
const OUT: usize = 0;
const ERR: usize = 1;
/// The most names of failed tests one line holds (R15), and the most bytes of one.
const FAILED_NAMES: usize = 100;
const FAILED_NAME_BYTES: usize = 300;
/// Of a line the collector keeps its first `LINE_HEAD` bytes and its last `LINE_TAIL`: the name of a
/// test is cut at `FAILED_NAME_BYTES`, so what is between decides nothing.
const LINE_HEAD: usize = 1024;
const LINE_TAIL: usize = 16;

/// The bytes of the line being read from one stream, bounded.
#[derive(Default)]
struct LineBuf {
    head: Vec<u8>,
    /// The last bytes of the line past `head`.
    tail: Vec<u8>,
}
impl LineBuf {
    fn push(&mut self, part: &[u8]) {
        let take = LINE_HEAD.saturating_sub(self.head.len()).min(part.len());
        self.head.extend_from_slice(&part[..take]);
        self.tail.extend_from_slice(&part[take..]);
        if self.tail.len() > LINE_TAIL {
            let cut = self.tail.len() - LINE_TAIL;
            self.tail.drain(..cut);
        }
    }
    /// The line, as far as the name of a test needs it, and the buffer emptied.
    fn take(&mut self) -> Vec<u8> {
        let mut line = std::mem::take(&mut self.head);
        line.append(&mut self.tail);
        line
    }
}
/// The name of the test of a failed-test line, cut to `FAILED_NAME_BYTES` at a character boundary.
fn failed_test_name(line: &[u8]) -> Option<String> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let text = String::from_utf8_lossy(line);
    let cargo = text
        .strip_prefix("test ")
        .and_then(|l| l.strip_suffix(" ... FAILED"));
    let name = cargo
        .or_else(|| text.strip_prefix("FAIL: "))
        .or_else(|| text.strip_prefix("ERROR: "))
        .or_else(|| text.strip_prefix("FAIL "))?;
    if name.is_empty() {
        return None;
    }
    let mut end = name.len().min(FAILED_NAME_BYTES);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    Some(name[..end].to_owned())
}
#[derive(Default)]
struct NamesRead {
    lines: [LineBuf; 2],
    names: Vec<String>,
    /// Each stream was read to its end.
    ended: [bool; 2],
    /// A read or a write of a stream failed.
    broken: bool,
}
/// The names of the failed tests of the output of one command (R15), read from its streams as they
/// are relayed: a line of each stream is read when it ends, the names kept in the order the lines
/// came, each once, at most `FAILED_NAMES`. Nothing here fails the call: a stream not read to its end
/// leaves the names unread.
#[derive(Default)]
struct Collector(Mutex<NamesRead>);
impl Collector {
    fn reading(&self) -> std::sync::MutexGuard<'_, NamesRead> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn feed(&self, stream: usize, mut chunk: &[u8]) {
        let mut r = self.reading();
        while !chunk.is_empty() {
            let end = chunk.iter().position(|b| *b == b'\n');
            r.lines[stream].push(&chunk[..end.unwrap_or(chunk.len())]);
            chunk = &chunk[end.map_or(chunk.len(), |i| i + 1)..];
            if end.is_some() {
                r.line_ends(stream);
            }
        }
    }
    /// The stream ended after its last byte: an unterminated last line counts as a line.
    fn end(&self, stream: usize) {
        let mut r = self.reading();
        r.line_ends(stream);
        r.ended[stream] = true;
    }
    /// A read or a write of a stream failed.
    fn fail(&self) {
        self.reading().broken = true;
    }
    /// The names for a command that ended with `exit`: none when it exited 0, else those of the
    /// output when both streams were read to their end, else None (unknown is not none).
    fn of(&self, exit: i32) -> Option<Vec<String>> {
        if exit == 0 {
            return Some(vec![]);
        }
        let r = self.reading();
        (r.ended == [true, true] && !r.broken).then(|| r.names.clone())
    }
    /// Non-mutating snapshot of failed test names already seen, including any unterminated
    /// buffered line on a stream that has not yet ended (for `pc_ssh_dropped` / timeout cut).
    fn partial(&self) -> Vec<String> {
        let r = self.reading();
        let mut names = r.names.clone();
        for stream in [OUT, ERR] {
            if names.len() >= FAILED_NAMES || r.ended[stream] {
                continue;
            }
            let mut line = r.lines[stream].head.clone();
            line.extend_from_slice(&r.lines[stream].tail);
            if let Some(name) = failed_test_name(&line)
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
        names
    }
    /// Complete names when both streams ended cleanly, else non-empty partial names if any.
    fn of_or_partial(&self, exit: i32) -> Option<Vec<String>> {
        self.of(exit).or_else(|| {
            let p = self.partial();
            (!p.is_empty()).then_some(p)
        })
    }
}
impl NamesRead {
    fn line_ends(&mut self, stream: usize) {
        let line = self.lines[stream].take();
        if self.names.len() >= FAILED_NAMES {
            return;
        }
        if let Some(name) = failed_test_name(&line)
            && !self.names.contains(&name)
        {
            self.names.push(name);
        }
    }
}
/// Whether two streams of this process are the same file or pipe (the same device and inode).
fn same_file(a: &impl std::os::fd::AsFd, b: &impl std::os::fd::AsFd) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |f: &dyn Fn() -> std::io::Result<std::os::fd::OwnedFd>| {
        f().ok()
            .and_then(|fd| File::from(fd).metadata().ok())
            .map(|m| (m.dev(), m.ino()))
    };
    let (x, y) = (
        id(&|| a.as_fd().try_clone_to_owned()),
        id(&|| b.as_fd().try_clone_to_owned()),
    );
    x.is_some() && x == y
}
/// Copies a stream of a command run here to this process's own, chunk by chunk as it comes, and
/// reads it for the collector. The receiver gets a message when the copy ends. A write that fails
/// ends the copy and closes the pipe, as a command that wrote to a closed stream itself would find.
fn copy_to(
    mut pipe: impl Read + Send + 'static,
    to_err: bool,
    names: &Arc<Collector>,
) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    let names = names.clone();
    let stream = if to_err { ERR } else { OUT };
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => {
                    names.end(stream);
                    break;
                }
                Ok(n) => {
                    let chunk = &buf[..n];
                    let written = if to_err {
                        let mut e = std::io::stderr();
                        e.write_all(chunk).and_then(|()| e.flush())
                    } else {
                        let mut o = std::io::stdout();
                        o.write_all(chunk).and_then(|()| o.flush())
                    };
                    names.feed(stream, chunk);
                    if written.is_err() {
                        names.fail();
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    names.fail();
                    break;
                }
            }
        }
        let _ = tx.send(());
    });
    rx
}
enum Trailer {
    Exit(i32, Option<u64>),
    QueueTimeout,
}
enum PcErr {
    Lost,
    QueueTimeout,
    Dropped { exit: i32, failed: Vec<String> },
}
fn relay(io: &dyn Io, mut pipe: impl Read, nonce: &str, names: &Collector) -> Option<Trailer> {
    let mut filter = Filter::new(nonce);
    let mut buf = [0u8; 8192];
    let mut whole = true;
    loop {
        let n = match pipe.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                whole = false;
                break;
            }
        };
        let passed = filter.feed(&buf[..n]);
        io.err(&passed);
        names.feed(ERR, &passed);
    }
    let rest = filter.finish();
    io.err(&rest);
    names.feed(ERR, &rest);
    if whole {
        names.end(ERR);
    } else {
        names.fail();
    }
    if filter.queue_timeout {
        Some(Trailer::QueueTimeout)
    } else {
        filter
            .status
            .map(|s| Trailer::Exit(s, filter.min_wsl_available_mb))
    }
}
/// What a call run on the PC or cloud gives: its exit status, the lowest memory the host left, the
/// skipped lines it named, and the failed tests its output named (R15).
type OnPc = (i32, Option<u64>, Named, Option<Vec<String>>);

/// The command on the PC (R6 to R11): Ok with its exit status, the lowest `MemAvailable` of the
/// PC's Linux while it ran (None where no command ran) and what the PC's standard output named
/// skipped (R27), Err(PcErr::QueueTimeout) when the PC slot queue wait expired, or Err(PcErr::Lost)
/// when that status never came back.
fn on_pc(
    ctx: &Ctx,
    pc: &Pc,
    call: &Call,
    tree: &Tree,
    key: &str,
    pc_head: Option<&str>,
    deadline: Instant,
) -> Result<OnPc, PcErr> {
    let say = |text: &str| ctx.say(text);
    let nonce = new_session_id(&Host).map_err(|_| {
        say("check: pc: no nonce");
        PcErr::Lost
    })?;
    let temp = ctx.temp_dir();
    sweep_left_stages(ctx, &temp);
    let stage = create_locked_stage(temp.join(format!("ap-check.{nonce}"))).map_err(|_| {
        say("check: pc: no staging directory");
        PcErr::Lost
    })?;
    let payload = payload(ctx, tree, pc_head, &stage.0).map_err(|step| {
        say(&format!("check: pc: the payload failed at {step}"));
        PcErr::Lost
    })?;
    let left = deadline
        .saturating_duration_since(Instant::now())
        .as_secs()
        .max(1);
    let traceparent = ctx
        .var("TRACEPARENT")
        .and_then(|v| parse_valid_w3c_traceparent(&v));
    let mut remote = format!(
        "{} bash -c {} ap-check {} {key} {nonce} {left}",
        format_pc_env_prefix(pc, traceparent.as_deref()),
        quote(PC_SCRIPT),
        quote(&pc.work)
    );
    for w in &call.command {
        remote.push(' ');
        remote.push_str(&quote(w));
    }
    let input = File::open(&payload).map_err(|_| {
        say("check: pc: no payload");
        PcErr::Lost
    })?;
    // `ap check` relays the PC's standard output as its own, as it comes (the door relays it on): the
    // names of the failed tests are read from what is relayed (R15).
    let names = Arc::new(Collector::default());
    let mut c = tailscale(ctx, &["ssh", &pc.ssh, &remote]);
    let child = ctx.spawn(
        c.stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0),
    );
    let Ok(mut child) = child else {
        return Err(PcErr::Lost);
    };
    let (tx, rx) = mpsc::channel();
    if let Some(pipe) = child.stderr.take() {
        let nonce = nonce.clone();
        let io = ctx.io.clone();
        let names = names.clone();
        std::thread::spawn(move || {
            let _ = tx.send(relay(&*io, pipe, &nonce, &names));
        });
    }
    let relayed = child.stdout.take().map(|mut pipe| {
        let (out_tx, out_rx) = mpsc::channel();
        let io = ctx.io.clone();
        let names = names.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut skipped = SkippedLine::default();
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => {
                        names.end(OUT);
                        break;
                    }
                    Ok(n) => {
                        io.out(&buf[..n]);
                        skipped.feed(&buf[..n]);
                        names.feed(OUT, &buf[..n]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        skipped.broken = true;
                        names.fail();
                        break;
                    }
                }
            }
            let _ = out_tx.send(skipped.finish());
        });
        out_rx
    });
    let ended = wait_until(ctx, &mut child, deadline + GRACE);
    let status = rx.recv_timeout(Duration::from_secs(5)).ok().flatten();
    // A wait that times out, a channel that closes without a send, or no pipe: unread (R27).
    let named = relayed
        .and_then(|out_rx| out_rx.recv_timeout(Duration::from_secs(5)).ok())
        .unwrap_or(Named::Unread);
    drop(stage);
    match (status, ended) {
        (Some(Trailer::Exit(s, low)), _) => {
            let failed = if s == 124 {
                names.of_or_partial(s)
            } else {
                names.of(s)
            };
            Ok((s, low, named, failed))
        }
        (Some(Trailer::QueueTimeout), _) => Err(PcErr::QueueTimeout),
        // Cut at the deadline's grace: the PC's own bound ends what is left there (terminal 124, no rerun).
        (None, None) => Ok((124, None, named, names.of_or_partial(124))),
        (None, Some(exit_status)) => {
            let partial = names.partial();
            if !partial.is_empty() {
                let exit = exit_status.code().filter(|c| *c != 0).unwrap_or(255);
                Err(PcErr::Dropped {
                    exit,
                    failed: partial,
                })
            } else {
                Err(PcErr::Lost)
            }
        }
    }
}
/// Places the call (R4) and, when the PC takes it, runs it there; the run's end is None anywhere else. A
/// call that no slot of the PC came free for (R9) goes to the cloud host when that takes it; else it stays
/// the PC's, with that end.
fn place_and_run(
    ctx: &Ctx,
    hosts: &Hosts,
    p: &Placement<'_>,
    call: &Call,
    tree: &Tree,
) -> (Place, Option<&'static str>, Option<Result<OnPc, PcErr>>) {
    let mut sys = CtxSystem { ctx };
    let mut note = |line: &str| ctx.say(line);
    let (placed, cloud_reason) = if call.cloud_only {
        let p = match &hosts.cloud {
            Some(cloud) => place_cloud_only_noted(&mut sys, cloud, p, &mut note),
            None => Place::Here("cloud_unreachable", None),
        };
        (p, None)
    } else {
        place_hosts_detailed(&mut sys, hosts, p, &mut note)
    };
    let Place::Pc { probe, head } = &placed else {
        return (placed, cloud_reason, None);
    };
    ctx.say(&on_host_line("pc", probe));
    let head = head.as_deref();
    let ran = on_pc(ctx, &hosts.pc, call, tree, p.key, head, p.deadline);
    if let Err(err @ (PcErr::QueueTimeout | PcErr::Lost)) = &ran {
        let why = match err {
            PcErr::Lost => "pc_lost",
            _ => "pc_queue_timeout",
        };
        let (next, next_cloud_reason) =
            place_after_pc_detailed(&mut sys, hosts, p, (why, Some(probe.clone())), &mut note);
        if matches!(next, Place::Cloud { .. }) {
            return (next, None, None);
        }
        return (placed, next_cloud_reason, Some(ran));
    }
    (placed, cloud_reason, Some(ran))
}
/// What the PC's standard output named skipped (`specs/ap/check.md` R27): no `check: skipped ` line,
/// the ids of the last such line, or a last such line that could not be read.
#[derive(Debug, PartialEq)]
enum Named {
    None,
    Ids(Vec<String>),
    Unread,
}
/// The longest `check: skipped ` line `SkippedLine` buffers, in bytes.
const SKIPPED_MAX: usize = 64 * 1024;
const SKIPPED_HEAD: &[u8] = b"check: skipped ";
/// The reading of the last line of the PC's standard output that begins `check: skipped `, fed the
/// chunks as they come: a line split across chunks is joined, a line of other output is not kept,
/// and a line that begins so but is over `SKIPPED_MAX` reads as unread.
#[derive(Default)]
struct SkippedLine {
    line: Vec<u8>,
    /// The line being read is not a skipped line, or is one over the bound: nothing is kept of it.
    state: LineState,
    reading: Option<Named>,
    /// A read of the pipe failed.
    broken: bool,
}
#[derive(Default, PartialEq)]
enum LineState {
    #[default]
    Keeping,
    Other,
    Over,
}
impl SkippedLine {
    fn feed(&mut self, mut chunk: &[u8]) {
        while !chunk.is_empty() {
            let end = chunk.iter().position(|b| *b == b'\n');
            let part = &chunk[..end.unwrap_or(chunk.len())];
            chunk = &chunk[end.map_or(chunk.len(), |i| i + 1)..];
            self.part(part);
            if end.is_some() {
                self.end_line();
            }
        }
    }
    fn part(&mut self, part: &[u8]) {
        if self.state != LineState::Keeping {
            return;
        }
        let take = part.len().min(SKIPPED_MAX - self.line.len());
        self.line.extend_from_slice(&part[..take]);
        let n = self.line.len().min(SKIPPED_HEAD.len());
        if self.line[..n] != SKIPPED_HEAD[..n] {
            self.state = LineState::Other;
            self.line.clear();
        } else if take < part.len() {
            // Over the bound, and the line began as a skipped line does.
            self.state = LineState::Over;
            self.line.clear();
        }
    }
    fn end_line(&mut self) {
        match self.state {
            LineState::Over => self.reading = Some(Named::Unread),
            LineState::Keeping if self.line.starts_with(SKIPPED_HEAD) => {
                self.reading = Some(skipped_ids(&self.line[SKIPPED_HEAD.len()..]));
            }
            _ => {}
        }
        self.line.clear();
        self.state = LineState::Keeping;
    }
    fn finish(mut self) -> Named {
        self.end_line();
        if self.broken {
            return Named::Unread;
        }
        self.reading.unwrap_or(Named::None)
    }
}
/// The ids of a skipped line after its head: every word separated by one space of the form of an id
/// (R23), else unread.
fn skipped_ids(rest: &[u8]) -> Named {
    let words = std::str::from_utf8(rest).ok().map(|text| {
        text.split(' ')
            .map(|w| {
                let ok = !w.is_empty()
                    && w.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
                ok.then(|| w.to_owned())
            })
            .collect::<Option<Vec<String>>>()
    });
    match words.flatten() {
        Some(ids) => Named::Ids(ids),
        None => Named::Unread,
    }
}

const DEFAULT_POLICY_FILE: &str = "/etc/agent-platform/policy.json";

/// Returns `path` as a UTF-8 string when it is present, non-empty, and differs from the default policy path.
fn non_default_policy_path(path: Option<&Path>) -> Option<String> {
    path.map(|p| p.to_string_lossy().into_owned())
        .filter(|p| !p.is_empty() && p != DEFAULT_POLICY_FILE)
}

/// Serializes the PC's probe readings preserved across a cloud fallback (R15).
fn probe_json(p: &Probe) -> Value {
    json!({
        "cpus": p.cpus,
        "load": p.load_value(),
        "wsl_available_mb": p.wsl_mb,
        "windows_available_mb": p.windows_mb,
        "windows_unknown": p.windows_unknown,
        "available_mb": p.available_mb(),
    })
}

/// The record line (R15); a write that fails is said on standard error and changes no exit status.
/// A row the door appends for a call the PC ran has `door`: the stage's run record and the head
/// the stage sent, its `run` and `head_reported`.
#[allow(
    clippy::too_many_arguments,
    reason = "the record line is one value of each part of the run, named at the call"
)]
fn record(
    ctx: &Ctx,
    start: SystemTime,
    seconds: f64,
    host: &str,
    reason: Option<&str>,
    cloud_reason: Option<&str>,
    tree: &Tree,
    call: &Call,
    exit: i32,
    probe: Option<&Probe>,
    pc_probe: Option<&Probe>,
    policy_file: Option<&Path>,
    min_wsl_available_mb: Option<u64>,
    lock_wait: Option<f64>,
    failed: Option<Vec<String>>,
    door: Option<(&str, Option<&str>)>,
) {
    let mut line = json!({
        "start": stamp(start),
        "end": stamp(SystemTime::now()),
        "seconds": seconds,
        "host": host,
        "reason": reason,
        "dir": tree.dir,
        "repository": tree.repository,
        "head": tree.head,
        "dirty": tree.dirty,
        "worktree_tree": tree.worktree_tree,
        "scope": command_scope(&call.command),
        "command": call.command,
        "exit": exit,
        "pc_cpus": probe.map(|p| p.cpus),
        "pc_load": probe.map(Probe::load_value),
        "pc_wsl_available_mb": probe.map(|p| p.wsl_mb),
        "pc_windows_available_mb": probe.and_then(|p| p.windows_mb),
        "pc_windows_unknown": probe.and_then(|p| p.windows_unknown),
        "pc_available_mb": probe.map(Probe::available_mb),
        "pc_min_wsl_available_mb": min_wsl_available_mb,
        "lock_wait_seconds": lock_wait,
        "failed_tests": failed,
    });
    if host == "cloud"
        && let Some(pc) = pc_probe
    {
        line["pc_probe"] = probe_json(pc);
    }
    if let Some(pf) = non_default_policy_path(policy_file) {
        line["policy_file"] = json!(pf);
    }
    if let Some(cloud_reason) = cloud_reason {
        line["cloud_reason"] = json!(cloud_reason);
    }
    if let Some((run, head_reported)) = door {
        line["run"] = json!(run);
        line["head_reported"] = json!(head_reported);
    }
    if let Some(tp) = ctx
        .var("TRACEPARENT")
        .and_then(|v| parse_valid_w3c_traceparent(&v))
    {
        line["traceparent"] = json!(tp);
    }
    append(ctx, &line);
}
/// What the door knows of a call it closed here or refused and so left to the stage, and the
/// stage's report of it (`specs/ap/door.md` R6, R15 of this file).
pub(crate) struct Reported<'a> {
    /// The checked request's arrival: the row's end.
    pub end: SystemTime,
    pub seconds: f64,
    pub reason: &'a str,
    /// The cloud host's own reason when the PC was asked first and neither host took the call
    /// (`specs/ap/check.md` R52).
    pub cloud_reason: Option<&'a str>,
    pub dir: &'a str,
    pub head: Option<String>,
    pub repository: Option<String>,
    pub command: &'a [String],
    pub exit: Option<u8>,
    pub lock_wait: Option<f64>,
    pub run: &'a str,
    /// The head the stage sent in its report, null when it sent none.
    pub head_reported: Option<String>,
    /// What the door's probe read for the `check` request that gave the call, None where it was
    /// not probed or the probe did not answer.
    pub probe: Option<&'a Probe>,
    /// The policy file the door actually loaded (`System::policy_file`), None when using default.
    pub policy_file: Option<&'a Path>,
}
/// The row of a call the door left to the stage, appended by the door from the stage's report (R15):
/// host `local`, or `not_run` when the command did not start, what the door's probe read,
/// `reported_by` `stage`.
pub(crate) fn record_reported(ctx: &Ctx, r: &Reported) {
    let start = Duration::try_from_secs_f64(r.seconds)
        .ok()
        .and_then(|d| r.end.checked_sub(d))
        .filter(|t| *t >= SystemTime::UNIX_EPOCH)
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let mut line = json!({
        "start": stamp(start),
        "end": stamp(r.end),
        "seconds": r.seconds,
        "host": if r.exit.is_some() { "local" } else { "not_run" },
        "reason": r.reason,
        "dir": r.dir,
        "repository": r.repository,
        "head": r.head,
        "head_reported": r.head_reported,
        "command": r.command,
        "exit": r.exit,
        "pc_cpus": r.probe.map(|p| p.cpus),
        "pc_load": r.probe.map(Probe::load_value),
        "pc_wsl_available_mb": r.probe.map(|p| p.wsl_mb),
        "pc_windows_available_mb": r.probe.and_then(|p| p.windows_mb),
        "pc_windows_unknown": r.probe.and_then(|p| p.windows_unknown),
        "pc_available_mb": r.probe.map(Probe::available_mb),
        "pc_min_wsl_available_mb": null,
        "lock_wait_seconds": r.lock_wait,
        // The stage's output is the stage's: the names of its failed tests are unknown here.
        "failed_tests": null,
        "run": r.run,
        "reported_by": "stage",
    });
    if let Some(pf) = non_default_policy_path(r.policy_file) {
        line["policy_file"] = json!(pf);
    }
    if let Some(cloud_reason) = r.cloud_reason {
        line["cloud_reason"] = json!(cloud_reason);
    }
    if let Some(tp) = ctx
        .var("TRACEPARENT")
        .and_then(|v| parse_valid_w3c_traceparent(&v))
    {
        line["traceparent"] = json!(tp);
    }
    append(ctx, &line);
}
/// The head and the repository of the door's worktree, each as R2 reads it, each None where it
/// cannot be read (`specs/ap/door.md` R6).
pub(crate) fn head_and_repository(ctx: &Ctx, dir: &str) -> (Option<String>, Option<String>) {
    let head = git(ctx, dir, &["rev-parse", "-q", "--verify", "HEAD^{commit}"])
        .and_then(line)
        .filter(|h| is_hex(h));
    let repository = git(ctx, dir, &["remote", "get-url", "origin"])
        .and_then(line)
        .and_then(|u| github(&u));
    (head, repository)
}
/// Outcome of appending one JSONL record to `checks.jsonl` (Wave 15, `specs/ap/check.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// Serialized under exclusive `rustix::fs::flock` on sibling `<path>.lock`.
    Locked,
    /// Broad fail-open fallback: lockfile open or `flock` failed/timed out, wrote once unlocked.
    FallbackUnlocked,
}

/// Validates strict W3C Trace Context v00 `TRACEPARENT` (`00-<32hex>-<16hex>-<2hex>`).
/// Rejects non-`00` versions (including `ff`), uppercase hex, wrong length, all-zero trace-id
/// or parent-id, leading/trailing/embedded whitespace, quotes, and shell metacharacters.
pub fn parse_valid_w3c_traceparent(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() != 55 {
        return None;
    }
    if &bytes[0..3] != b"00-" || bytes[35] != b'-' || bytes[52] != b'-' {
        return None;
    }
    let trace_id = &bytes[3..35];
    let parent_id = &bytes[36..52];
    let flags = &bytes[53..55];
    let is_lower_hex = |s: &[u8]| {
        s.iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    };
    if !is_lower_hex(trace_id) || !is_lower_hex(parent_id) || !is_lower_hex(flags) {
        return None;
    }
    if trace_id.iter().all(|&b| b == b'0') || parent_id.iter().all(|&b| b == b'0') {
        return None;
    }
    Some(raw.to_owned())
}

/// Builds the POSIX environment prefix for the remote PC `bash -c` command (`check.rs:4332`).
/// Prepends validated 55-byte lowercase hex `TRACEPARENT` when present.
pub fn format_pc_env_prefix(pc: &Pc, traceparent: Option<&str>) -> String {
    let valid_tp = traceparent.and_then(parse_valid_w3c_traceparent);
    match valid_tp {
        Some(tp) => format!(
            "TRACEPARENT={tp} AP_MAX_SLOTS={} AP_CARGO_JOBS={} AP_SLOT_WAIT_SECONDS={} AP_MIN_AVAILABLE_MB={}",
            pc.max_slots, pc.cargo_jobs, pc.slot_wait_seconds, pc.min_available_mb
        ),
        None => format!(
            "AP_MAX_SLOTS={} AP_CARGO_JOBS={} AP_SLOT_WAIT_SECONDS={} AP_MIN_AVAILABLE_MB={}",
            pc.max_slots, pc.cargo_jobs, pc.slot_wait_seconds, pc.min_available_mb
        ),
    }
}

/// Lock wait ceiling for `append_check_record_to` before broad fail-open fallback.
const CHECKS_LOCK_WAIT: Duration = Duration::from_secs(3);
const CHECKS_LOCK_POLL: Duration = Duration::from_millis(10);

fn open_checks_lockfile(log_path: &Path, lock_path: &Path) -> Result<File, std::io::Error> {
    // Open an existing lockfile read-only first so multi-user callers can flock without EACCES.
    // Require a regular file so a blocking directory at `<path>.lock` triggers fail-open cleanly.
    match OpenOptions::new().read(true).open(lock_path) {
        Ok(f) => {
            if !f.metadata()?.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "lock path is not a regular file",
                ));
            }
            return Ok(f);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Mirror the log file's mode when creating a new empty sidecar lockfile (default 0o600).
    let mode = fs::metadata(log_path)
        .map(|m| m.permissions().mode() & 0o666)
        .unwrap_or(0o600);
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(mode)
        .open(lock_path)
}

fn acquire_checks_lock(log_path: &Path, lock_path: &Path) -> Result<File, std::io::Error> {
    let file = open_checks_lockfile(log_path, lock_path)?;
    let start = Instant::now();
    loop {
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::INTR) => {
                if start.elapsed() >= CHECKS_LOCK_WAIT {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "flock timeout after EINTR",
                    ));
                }
            }
            Err(rustix::io::Errno::WOULDBLOCK) => {
                if start.elapsed() >= CHECKS_LOCK_WAIT {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "flock timeout (3s)",
                    ));
                }
                std::thread::sleep(CHECKS_LOCK_POLL);
            }
            Err(errno) => return Err(std::io::Error::from_raw_os_error(errno.raw_os_error())),
        }
    }
}

/// Appends one serialized JSONL line atomically under exclusive `flock` on sibling `<path>.lock`.
/// Lock-ordering invariant: serializes JSON into memory first, acquires `<path>.lock`, opens `path`
/// with `O_APPEND`, writes the entire buffer with `write_all`, and drops the lock before returning.
/// Broad fail-open (`SF-R2-6`): on ANY lockfile open or `flock` error (including `EACCES`, `ENOENT`,
/// `EROFS`, `ENOLCK`, `EIO`, `EISDIR`, or 3s timeout), performs one unlocked `O_APPEND` `write_all`
/// and returns `Ok(AppendOutcome::FallbackUnlocked)`.
pub fn append_check_record_to(
    path: &Path,
    record: &Value,
) -> Result<AppendOutcome, std::io::Error> {
    let mut buf = serde_json::to_vec(record)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    buf.push(b'\n');

    let mut lock_os = path.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = PathBuf::from(lock_os);

    let (lock_guard, outcome) = match acquire_checks_lock(path, &lock_path) {
        Ok(f) => (Some(f), AppendOutcome::Locked),
        Err(_) => (None, AppendOutcome::FallbackUnlocked),
    };

    // A file made here is the caller's alone; one that exists keeps its mode and owner.
    let mut f = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(&buf)?;
    drop(f);
    drop(lock_guard);
    Ok(outcome)
}

/// One line of the checks log; a write that fails is said and changes no exit status (R15).
fn append(ctx: &Ctx, line: &Value) {
    let path = ctx
        .var("AP_CHECKS_LOG")
        .unwrap_or_else(|| DEFAULT_LOG.to_owned());
    match append_check_record_to(Path::new(&path), line) {
        Ok(AppendOutcome::Locked) => {}
        Ok(AppendOutcome::FallbackUnlocked) => {
            ctx.say(&format!(
                "check: jsonl lock fallback on {path}.lock; appended unlocked"
            ));
        }
        Err(_) => {
            ctx.say(&format!(
                "check: the record could not be appended to {path}"
            ));
        }
    }
}

/// How the door ended a call it was asked for (`specs/ap/door.md` R4): the PC ran the command and
/// this is its exit status; or the PC's whole check exited 0 and these met `vps` rows are owed, their
/// `how` lines the stage's to run here (R27); or the call is the stage's to run here, for this reason.
pub(crate) enum Ended {
    Exit(&'static str, i32),
    Owed(&'static str, Vec<Owed>),
    Here(&'static str),
}
/// What the reading of R27 found: nothing to owe (no reading, or no met `vps` row), a table not of
/// its form (the whole check runs here), paths Git cannot list (R50: it is not run), or the met rows.
enum Skips {
    No,
    Here,
    Unread,
    /// The met rows, and the ids among them whose guard holds (the changed paths meet `check`,
    /// `ci/skips.json`, `ci/skips.py` or the id's file in either table, or a changed line names
    /// `CHECK_SKIPS`).
    Owed(Vec<Owed>, Vec<String>),
}
/// The `how` line and the `file` of a row of `ci/skips.json` (R23).
#[derive(Clone)]
struct Meta {
    how: String,
    file: String,
}
/// A line that names `CHECK_SKIPS`, as a pattern of `git diff -G` and `git grep -E`: its letters
/// with nothing but bytes that do not print between them, because bash drops a NUL byte from a
/// script (`specs/ap/check.md` R50).
const NAMES_SKIPS: &str = "C[^[:print:]]*H[^[:print:]]*E[^[:print:]]*C[^[:print:]]*K[^[:print:]]*_\
                           [^[:print:]]*S[^[:print:]]*K[^[:print:]]*I[^[:print:]]*P[^[:print:]]*S";
/// Whether an untracked file (the NUL-separated paths of `git ls-files -z --others`) holds a line
/// that names `CHECK_SKIPS`, read by `git grep` of those paths only (it opens regular files alone).
/// True too when the paths cannot be given to Git or the call fails, so that the guard errs toward
/// owing.
fn untracked_names_skips(ctx: &Ctx, dir: &str, untracked: &[u8]) -> bool {
    const MAX_PATHS: usize = 4096;
    let paths: Vec<&[u8]> = (untracked.split(|b| *b == 0))
        .filter(|p| !p.is_empty())
        .collect();
    if paths.is_empty() {
        return false;
    }
    let Some(paths) = (paths.len() <= MAX_PATHS)
        .then(|| paths.iter().map(|p| std::str::from_utf8(p).ok()).collect())
        .and_then(|p: Option<Vec<&str>>| p)
    else {
        return true;
    };
    let pathspecs: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
    let found = ctx.output(
        ctx.git_command()
            .arg("-C")
            .arg(dir)
            .args([
                "--no-optional-locks",
                "grep",
                "--untracked",
                "--exclude-standard",
                "-l",
                "-E",
                "-e",
                NAMES_SKIPS,
                "--",
            ])
            .args(&pathspecs)
            .stdin(Stdio::null())
            .stderr(Stdio::null()),
    );
    // Exit 0: a match; 1: none; anything else: not read.
    found.is_none_or(|o| o.status.code() != Some(1))
}
/// The `file` of the row of `id` in a table.
fn file_of<'a>(table: &'a [(SkipRow, Meta)], id: &str) -> Option<&'a str> {
    (table.iter())
        .find(|((i, _, _), _)| i == id)
        .map(|(_, m)| m.file.as_str())
}
/// The files whose change guards every row (R27): the check and what declares and reads its skips.
const SELF_TOUCH: [&str; 3] = ["check", "ci/skips.json", "ci/skips.py"];
/// The met rows a green `./check` or `./check all` on the PC leaves owed (R27): an id stays when the
/// reading is unread, names it, or its guard holds; an entry keeps its `how` and its kept ids in
/// order, and one with none is dropped.
fn owed_after_pc(rows: Vec<Owed>, guarded: &[String], named: &Named) -> Vec<Owed> {
    rows.into_iter()
        .filter_map(|o| {
            let ids: Vec<String> = (o.ids.into_iter())
                .filter(|id| match named {
                    Named::Unread => true,
                    Named::Ids(ids) => ids.contains(id) || guarded.contains(id),
                    Named::None => guarded.contains(id),
                })
                .collect();
            (!ids.is_empty()).then_some(Owed { ids, how: o.how })
        })
        .collect()
}
/// One `how` line a green whole check on the PC leaves owed (R27): the ids of the met `vps` rows
/// whose `how` is this text, in the order of R27.
#[derive(Debug, PartialEq)]
pub(crate) struct Owed {
    pub ids: Vec<String>,
    pub how: String,
}
/// The door's call for its stage's worktree (`specs/ap/door.md` R4): R2 to R4 and R19 of this
/// file up to the placement, then the command on the PC with its row (R15), bound by `timeout`
/// from `arrival`. Nothing of the worktree runs on this host. `served` says, once the PC answered,
/// whether the request is still served: a request the door ended appends no row. The row carries
/// the stage's run record and the head the stage sent (`door`). A whole check is read
/// against the `vps` rows of `ci/skips.json` (R27): a table not of its form makes it the
/// stage's to run here, paths Git cannot list leave it not run (R50); met rows, after an exit 0 on the
/// PC, are owed, their `how` lines the stage's to run here.
/// Beside the end it returns what the probe of R4 read for this request, which the row of a call the
/// stage then runs here keeps (R15): None where the request was not probed or the probe did not answer,
/// and the cloud host's own reason when the PC was asked first and neither host took the call (R52).
pub(crate) fn for_door(
    ctx: &Ctx,
    call: &Call,
    policy: Option<PathBuf>,
    (arrival, start): (Instant, SystemTime),
    door: (&str, Option<&str>),
    served: &dyn Fn() -> bool,
    store: Option<&str>,
) -> (Ended, Option<Probe>, Option<&'static str>) {
    let tree = match worktree(ctx, &call.dir) {
        Ok(t) => t,
        Err(f) => return (Ended::Here(f.code), None, None),
    };
    let policy_file = policy.clone();
    let configured = match policy::policy(&PolicyAt(policy))
        .and_then(|v| v.map_or(Ok(None), |v| all_hosts(&v)))
    {
        Ok(Some(h)) => h,
        Ok(None) => return (Ended::Here("no_pc_in_policy"), None, None),
        Err(f) => return (Ended::Here(f.code), None, None),
    };
    // R27: `whole` first, so a command that is not a whole check starts no git for this.
    let owed = if whole(&call.command) {
        skip_reading(ctx, &tree.dir)
    } else {
        Skips::No
    };
    match owed {
        Skips::Here => return (Ended::Here("skip_rows_here"), None, None),
        Skips::Unread => return (Ended::Here("skip_paths_unread"), None, None),
        Skips::No | Skips::Owed(..) => {}
    }
    let deadline = arrival + Duration::from_secs(call.timeout);
    let key = digest(tree.dir.as_bytes())[..16].to_owned();
    let pin = worktree_engine(ctx, &tree.dir);
    let store_req = match store {
        Some(s) => json!({"store": s}),
        None => json!({}),
    };
    let scratch = ctx.temp_dir();
    let placement = Placement {
        key: &key,
        pin: pin.as_deref(),
        repository: &tree.repository,
        store_req: &store_req,
        deadline,
        scratch: &scratch,
    };
    let (placed, cloud_reason, ran) = place_and_run(ctx, &configured, &placement, call, &tree);
    match placed {
        Place::Here(reason, probe) => (Ended::Here(reason), probe, cloud_reason),
        Place::Pc { probe, .. } => {
            let mut end_cloud_reason = None;
            let ended = match ran.unwrap_or(Err(PcErr::Lost)) {
                Ok((exit, low, named, failed)) => {
                    if served() {
                        let seconds = (arrival.elapsed().as_millis() as f64) / 1000.0;
                        let (host, reason) = ("pc", (exit == 124).then_some("pc_cmd_timeout"));
                        let probe = Some(&probe);
                        record(
                            ctx,
                            start,
                            seconds,
                            host,
                            reason,
                            None,
                            &tree,
                            call,
                            exit,
                            probe,
                            None,
                            policy_file.as_deref(),
                            low,
                            None,
                            failed,
                            Some(door),
                        );
                    }
                    // A green whole check that skipped a met `vps` row owes its `how` (R27); of
                    // `./check` and `./check all`, only the rows the PC's check named skipped, left
                    // unread, or whose guard holds.
                    match owed {
                        Skips::Owed(rows, guarded) if exit == 0 => {
                            let rows = if matches!(call.command.len(), 1 | 2)
                                && call.command.get(1).is_none_or(|w| w == "all")
                            {
                                owed_after_pc(rows, &guarded, &named)
                            } else {
                                rows
                            };
                            if rows.is_empty() {
                                Ended::Exit("pc", exit)
                            } else {
                                Ended::Owed("pc", rows)
                            }
                        }
                        _ => Ended::Exit("pc", exit),
                    }
                }
                Err(PcErr::Lost) => {
                    end_cloud_reason = cloud_reason;
                    Ended::Here("pc_lost")
                }
                Err(PcErr::QueueTimeout) => {
                    end_cloud_reason = cloud_reason;
                    Ended::Here("pc_queue_timeout")
                }
                Err(PcErr::Dropped { exit, failed }) => {
                    ctx.say(&format!(
                        "check: pc: pc_ssh_dropped ({} failed tests seen)",
                        failed.len()
                    ));
                    if served() {
                        let seconds = (arrival.elapsed().as_millis() as f64) / 1000.0;
                        record(
                            ctx,
                            start,
                            seconds,
                            "pc",
                            Some("pc_ssh_dropped"),
                            None,
                            &tree,
                            call,
                            exit,
                            Some(&probe),
                            None,
                            policy_file.as_deref(),
                            None,
                            None,
                            Some(failed),
                            Some(door),
                        );
                    }
                    Ended::Exit("pc", exit)
                }
            };
            (ended, Some(probe), end_cloud_reason)
        }
        Place::Cloud {
            probe,
            pc_probe,
            head,
            reason: pc_reason,
        } => {
            let Some(cloud) = &configured.cloud else {
                return (Ended::Here("cloud_unreachable"), Some(probe), None);
            };
            let cloud_pc = cloud.as_pc();
            ctx.say(&on_host_line("cloud", &probe));
            let ended = match on_pc(ctx, &cloud_pc, call, &tree, &key, head.as_deref(), deadline) {
                Ok((exit, low, _, failed)) => {
                    if served() {
                        let seconds = (arrival.elapsed().as_millis() as f64) / 1000.0;
                        record(
                            ctx,
                            start,
                            seconds,
                            "cloud",
                            Some(pc_reason),
                            None,
                            &tree,
                            call,
                            exit,
                            Some(&probe),
                            pc_probe.as_ref(),
                            policy_file.as_deref(),
                            low,
                            None,
                            failed,
                            Some(door),
                        );
                    }
                    match owed {
                        Skips::Owed(rows, _) if exit == 0 => Ended::Owed("cloud", rows),
                        _ => Ended::Exit("cloud", exit),
                    }
                }
                Err(PcErr::Lost) => Ended::Here("cloud_lost"),
                Err(PcErr::QueueTimeout) => Ended::Here("cloud_queue_timeout"),
                Err(PcErr::Dropped { exit, failed }) => {
                    ctx.say(&format!(
                        "check: cloud: cloud_ssh_dropped ({} failed tests seen)",
                        failed.len()
                    ));
                    if served() {
                        let seconds = (arrival.elapsed().as_millis() as f64) / 1000.0;
                        record(
                            ctx,
                            start,
                            seconds,
                            "cloud",
                            Some("cloud_ssh_dropped"),
                            None,
                            &tree,
                            call,
                            exit,
                            Some(&probe),
                            pc_probe.as_ref(),
                            policy_file.as_deref(),
                            None,
                            None,
                            Some(failed),
                            Some(door),
                        );
                    }
                    Ended::Exit("cloud", exit)
                }
            };
            (ended, Some(probe), None)
        }
    }
}
/// The reading of R27 for the worktree at `dir` (the door's own resolved `cwd`): the `vps` rows of
/// `ci/skips.json` whose covers meet a path the worktree changes, the rows of the base and of the
/// worktree taken together. The base is the merge base of `refs/remotes/origin/main` and `HEAD`; the
/// paths are those of the worktree's files (through the index, which is not written) against it and
/// the untracked ones. `No` when there is no reading or no met row; `Here` when either table is not
/// of its form; `Unread` when Git cannot list the paths (R50). Nothing of the worktree runs; no link at
/// `ci` or `ci/skips.json` is followed.
fn skip_reading(ctx: &Ctx, dir: &str) -> Skips {
    let rev = |words: &[&str]| git(ctx, dir, words).and_then(line).filter(|h| is_hex(h));
    let Some(origin) = rev(&[
        "rev-parse",
        "-q",
        "--verify",
        "refs/remotes/origin/main^{commit}",
    ]) else {
        return Skips::No;
    };
    let Some(base) = rev(&["merge-base", &origin, "HEAD"]) else {
        return Skips::No;
    };
    // No attribute of the change converts or hides a file of these two readings (R50).
    let attributes = format!("--attr-source={base}");
    let changed = git(
        ctx,
        dir,
        &[
            &attributes,
            "--no-optional-locks",
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            &base,
            "--",
        ],
    );
    let untracked = git(
        ctx,
        dir,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    );
    // Git cannot say which rows are met: the check is not run (R50).
    let (Some(changed), Some(untracked)) = (changed, untracked) else {
        return Skips::Unread;
    };
    let new_file_names_skips = untracked_names_skips(ctx, dir, &untracked);
    let text = [
        String::from_utf8_lossy(&changed),
        String::from_utf8_lossy(&untracked),
    ]
    .join("\0");
    let paths: Vec<&str> = text.split('\0').filter(|p| !p.is_empty()).collect();
    if paths.is_empty() {
        return Skips::No;
    }
    // The rows at the base commit (`specs/ap/check.md` R27).
    let at_base: Option<Vec<(SkipRow, Meta)>> =
        match git(ctx, dir, &["ls-tree", "-z", &origin, "--", SKIPS]) {
            None => None,
            Some(listed) if listed.is_empty() => Some(vec![]),
            Some(listed)
                if listed.starts_with(b"100644 blob ") || listed.starts_with(b"100755 blob ") =>
            {
                git(ctx, dir, &["show", &format!("{origin}:{SKIPS}")])
                    .and_then(|b| String::from_utf8(b).ok())
                    .and_then(|text| skip_table(&text))
            }
            Some(_) => None,
        };
    let at_tree = worktree_skip_rows(Path::new(dir));
    let (Some(at_base), Some(at_tree)) = (at_base, at_tree) else {
        return Skips::Here;
    };
    let owed = met_rows(&at_base, &at_tree, &paths);
    if owed.is_empty() {
        return Skips::No;
    }
    // The trust guard: a line naming `CHECK_SKIPS` that a changed file adds or removes, or that an
    // untracked file holds (`git diff` does not see it). A call that fails guards every id.
    let naming = git(
        ctx,
        dir,
        &[
            &attributes,
            "--no-optional-locks",
            "diff",
            "--text",
            "--no-textconv",
            "--no-ext-diff",
            "--name-only",
            "-z",
            "--no-renames",
            "-G",
            NAMES_SKIPS,
            &base,
            "--",
        ],
    );
    let by_line = naming.is_none_or(|n| !n.is_empty()) || new_file_names_skips;
    let guarded = (owed.iter().flat_map(|o| &o.ids))
        .filter(|id| {
            let files = [file_of(&at_tree, id), file_of(&at_base, id)];
            by_line
                || paths
                    .iter()
                    .any(|p| SELF_TOUCH.contains(p) || files.contains(&Some(*p)))
        })
        .cloned()
        .collect();
    Skips::Owed(owed, guarded)
}
/// The table of the declared skips of `./check` in a repository (`specs/ap/check.md` R23).
pub(crate) const SKIPS: &str = "ci/skips.json";
/// One row of `ci/skips.json` as its readers take it: its id, its `runs_on` as written (`vps-root`,
/// `vps` or `ci`), and its covers (`specs/ap/check.md` R23, R27).
pub(crate) type SkipRow = (String, String, Vec<String>);
/// The rows of a text of `ci/skips.json`, or `None` when the text is not of its form: exactly
/// `{"rows": [...]}`, each row exactly `id` (lower-case letters, digits and hyphens, unique), `file`
/// (an exact path of the write-set grammar), `covers` (1 to 20 patterns of that grammar), `runs_on`
/// (`vps-root`, `vps` or `ci`) and `how` (one line, not blank) (`specs/ap/check.md` R23).
pub(crate) fn skip_rows(text: &str) -> Option<Vec<SkipRow>> {
    let table: Value = serde_json::from_str(text).ok()?;
    let table = table.as_object().filter(|m| m.len() == 1)?;
    let mut seen = BTreeSet::new();
    let mut rows = vec![];
    for row in table.get("rows")?.as_array()? {
        let r = row.as_object().filter(|r| r.len() == 5)?;
        let id = r.get("id")?.as_str()?;
        let id_ok = !id.is_empty()
            && (id.bytes()).all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !id_ok || !seen.insert(id) {
            return None;
        }
        let file = r.get("file")?.as_str()?;
        if !review::write_set_pattern(file).grammar || file.ends_with("/**") {
            return None;
        }
        let covers = r.get("covers")?.as_array()?;
        if !(1..=20).contains(&covers.len()) {
            return None;
        }
        let covers = (covers.iter())
            .map(|c| c.as_str().filter(|c| review::write_set_pattern(c).grammar))
            .map(|c| c.map(str::to_owned))
            .collect::<Option<Vec<String>>>()?;
        let runs_on = r.get("runs_on")?.as_str()?;
        if !["vps-root", "vps", "ci"].contains(&runs_on) {
            return None;
        }
        let how = r.get("how")?.as_str()?;
        if how.trim().is_empty() || how.chars().any(char::is_control) {
            return None;
        }
        rows.push((id.to_owned(), runs_on.to_owned(), covers));
    }
    Some(rows)
}
/// The rows of a text of `ci/skips.json` with their `how` lines and `file` (R23): `skip_rows` of the
/// text, each row paired with the `how` and `file` of the row of the same index of the same text; `None` when the text is
/// not of the form or any row does not match.
fn skip_table(text: &str) -> Option<Vec<(SkipRow, Meta)>> {
    let rows = skip_rows(text)?;
    let table: Value = serde_json::from_str(text).ok()?;
    let listed = table.get("rows")?.as_array()?;
    if listed.len() != rows.len() {
        return None;
    }
    rows.into_iter()
        .zip(listed)
        .map(|(row, r)| {
            let id = r.get("id").and_then(Value::as_str)?;
            let how = r.get("how").and_then(Value::as_str)?;
            // `file` from the row's own value: `SkipRow` has none.
            let file = r.get("file").and_then(Value::as_str)?;
            (id == row.0).then(|| {
                let (how, file) = (how.to_owned(), file.to_owned());
                (row, Meta { how, file })
            })
        })
        .collect()
}
/// The met rows of R27, one entry per distinct `how`: an id counts when its `runs_on` is exactly
/// `vps` in either table, with the covers of its rows in both, and is met when those covers meet a
/// path. Its `how` is the worktree's row's when that row is `vps`, else the base's. The order is the
/// worktree's ids in its order, then the ids only the base has, in its order; rows whose `how` is the
/// same text are one entry at the place of the first.
fn met_rows(base: &[(SkipRow, Meta)], tree: &[(SkipRow, Meta)], paths: &[&str]) -> Vec<Owed> {
    let ids = (tree.iter()).map(|((id, _, _), _)| id).chain(
        (base.iter())
            .map(|((id, _, _), _)| id)
            .filter(|id| !tree.iter().any(|((t, _, _), _)| t == *id)),
    );
    let mut owed: Vec<Owed> = vec![];
    for id in ids {
        let of_id =
            |table: &'_ [(SkipRow, Meta)]| (table.iter()).find(|((i, _, _), _)| i == id).cloned();
        let rows: Vec<(SkipRow, Meta)> = [of_id(tree), of_id(base)].into_iter().flatten().collect();
        if !rows.iter().any(|((_, runs_on, _), _)| runs_on == "vps") {
            continue;
        }
        let covers: Vec<String> = (rows.iter())
            .flat_map(|((_, _, c), _)| c.iter().cloned())
            .collect();
        if crate::review::outside(&covers, paths).len() >= paths.len() {
            continue;
        }
        let how = match of_id(tree) {
            Some(((_, runs_on, _), m)) if runs_on == "vps" => m.how,
            _ => match of_id(base) {
                Some((_, m)) => m.how,
                None => continue,
            },
        };
        match owed.iter_mut().find(|o| o.how == how) {
            Some(o) => o.ids.push(id.clone()),
            None => owed.push(Owed {
                ids: vec![id.clone()],
                how,
            }),
        }
    }
    owed
}
/// The rows of `<dir>/ci/skips.json` as the worktree's files hold them, with their `how` lines
/// (R27): `ci` is opened as a directory without following a link, and `skips.json` relative to it
/// without following a link and without blocking; none when either does not exist. `None` when `ci`
/// is a link or not a directory, when the file is a link, a FIFO or any other file that is not a
/// regular file, is larger than 1 MiB, or when its text is not of the form.
fn worktree_skip_rows(dir: &Path) -> Option<Vec<(SkipRow, Meta)>> {
    use rustix::fs::{Mode, OFlags};
    use rustix::io::Errno;
    const MAX: u64 = 1 << 20;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let ci = match rustix::fs::open(dir.join("ci"), flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Some(vec![]),
        Err(_) => return None,
    };
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rustix::fs::openat(&ci, "skips.json", flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Some(vec![]),
        Err(_) => return None,
    };
    let opened = File::from(fd);
    let meta = opened.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX {
        return None;
    }
    let mut bytes = vec![];
    opened.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX {
        return None;
    }
    skip_table(&String::from_utf8(bytes).ok()?)
}
pub(crate) fn verify_ready_in_log(
    log_text: &str,
    repository: &str,
    head: &str,
) -> Result<&'static str, &'static str> {
    let mut found: Option<&'static str> = None;
    for raw in log_text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if v.get("repository").and_then(Value::as_str) != Some(repository) {
            continue;
        }
        if v.get("head").and_then(Value::as_str) != Some(head) {
            continue;
        }
        if v.get("dirty").and_then(Value::as_bool) != Some(false) {
            continue;
        }
        if v.get("exit").and_then(Value::as_i64) != Some(0) {
            continue;
        }
        match v.get("head_reported") {
            None | Some(Value::Null) => {}
            Some(Value::String(hr)) if hr == head => {}
            _ => continue,
        }
        match v.get("scope").and_then(Value::as_str) {
            Some("full") => return Ok("full"),
            Some("resolved") => found = Some("resolved"),
            _ => {}
        }
    }
    found.ok_or("no_clean_passing_check")
}

fn verify_ready(argv: &[OsString]) -> ExitCode {
    let dir = match argv {
        [] => ".",
        [d] => match d.to_str() {
            Some(s) => s,
            None => {
                let _ = writeln!(
                    std::io::stdout(),
                    "{}",
                    json!({"status": "not_ready", "reason": "invalid_dir"})
                );
                return ExitCode::from(1);
            }
        },
        _ => {
            let _ = writeln!(
                std::io::stderr(),
                "{}",
                json!({"error": {"code": "usage", "field": "args", "detail": null}})
            );
            return ExitCode::from(2);
        }
    };
    let ctx = Ctx::own();
    let tree = match worktree(&ctx, dir) {
        Ok(t) => t,
        Err(_) => {
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                json!({"status": "not_ready", "reason": "not_a_worktree"})
            );
            return ExitCode::from(1);
        }
    };
    if tree.dirty {
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            json!({"status": "not_ready", "reason": "worktree_dirty", "head": tree.head})
        );
        return ExitCode::from(1);
    }
    let upstream = git(&ctx, &tree.dir, &["rev-parse", "--verify", "@{u}"])
        .and_then(line)
        .filter(|h| is_hex(h));
    if upstream.as_deref() != Some(tree.head.as_str()) {
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            json!({"status": "not_ready", "reason": "head_not_pushed", "head": tree.head, "upstream": upstream})
        );
        return ExitCode::from(1);
    }
    let log_path = ctx
        .var("AP_CHECKS_LOG")
        .unwrap_or_else(|| DEFAULT_LOG.to_owned());
    let text = match fs::read_to_string(&log_path) {
        Ok(t) => t,
        Err(_) => {
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                json!({"status": "not_ready", "reason": "checks_log_unreadable", "head": tree.head})
            );
            return ExitCode::from(1);
        }
    };
    match verify_ready_in_log(&text, &tree.repository, &tree.head) {
        Ok(scope) => {
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                json!({"status": "ready", "head": tree.head, "scope": scope})
            );
            ExitCode::SUCCESS
        }
        Err(reason) => {
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                json!({"status": "not_ready", "reason": reason, "head": tree.head})
            );
            ExitCode::from(1)
        }
    }
}

pub fn cli(argv: &[OsString]) -> ExitCode {
    if argv.first().is_some_and(|a| a == "--verify-ready") {
        return verify_ready(&argv[1..]);
    }
    let start = SystemTime::now();
    let started = Instant::now();
    let (call, tree, configured) = match prepare(&Host, argv) {
        Ok(p) => p,
        Err(e) => {
            let v = json!({"error": {"code": e.code, "field": e.field, "detail": e.detail}});
            return match crate::host::say_refusal(v) {
                Ok(()) => ExitCode::from(2),
                Err(_) => ExitCode::from(4),
            };
        }
    };
    let deadline = started + Duration::from_secs(call.timeout);
    let local = |reason: &str, collect: bool| {
        say(&format!("check: on this host ({reason})"));
        here(&call, &tree, deadline, collect)
    };
    // Inside a stage with limits the door is asked on every call, and every row is the door's (R20);
    // the output of a command run here is the stage's, and the door's row has no names.
    if let Some(at) = std::env::var_os("AP_DOOR").filter(|v| !v.is_empty()) {
        if cloud_only_flag_in(argv) {
            say("check: --cloud-only is decided by the run, not by a stage");
        }
        let local = |reason: &str| local(reason, false);
        let pc = configured.is_some();
        return under_door(Path::new(&at), &call, &tree, pc, (started, deadline), local);
    }
    let ctx = Ctx::own();
    let key = digest(tree.dir.as_bytes())[..16].to_owned();
    let local = |reason: &'static str| {
        let ran = local(reason, true);
        (
            "local",
            Some(ran.reason_override.unwrap_or(reason)),
            ran.exit,
            ran.lock_wait,
            ran.failed,
        )
    };
    let fallback = |reason: &'static str| {
        say_not_run(reason, false);
        ("not_run", Some(reason), 75, None, None)
    };
    let (probe, pc_probe, low, cloud_reason, (host, reason, exit, lock_wait, failed)) =
        match &configured {
            _ if call.here => (None, None, None, None, local("here_asked")),
            None => (None, None, None, None, local("no_pc_in_policy")),
            Some(configured) => {
                let pin = worktree_engine(&ctx, &tree.dir);
                let store_req = json!({});
                let scratch = ctx.temp_dir();
                let placement = Placement {
                    key: &key,
                    pin: pin.as_deref(),
                    repository: &tree.repository,
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                };
                let (placed, cloud_reason, ran) =
                    place_and_run(&ctx, configured, &placement, &call, &tree);
                match placed {
                    Place::Here(reason, probe) => {
                        (probe, None, None, cloud_reason, fallback(reason))
                    }
                    Place::Pc { probe, .. } => match ran.unwrap_or(Err(PcErr::Lost)) {
                        Ok((exit, low, _, failed)) => {
                            let reason = (exit == 124).then_some("pc_cmd_timeout");
                            (
                                Some(probe),
                                None,
                                low,
                                None,
                                ("pc", reason, exit, None, failed),
                            )
                        }
                        Err(PcErr::Lost) => {
                            (Some(probe), None, None, cloud_reason, fallback("pc_lost"))
                        }
                        Err(PcErr::QueueTimeout) => (
                            Some(probe),
                            None,
                            None,
                            cloud_reason,
                            fallback("pc_queue_timeout"),
                        ),
                        Err(PcErr::Dropped { exit, failed }) => {
                            ctx.say(&format!(
                                "check: pc: pc_ssh_dropped ({} failed tests seen)",
                                failed.len()
                            ));
                            (
                                Some(probe),
                                None,
                                None,
                                None,
                                ("pc", Some("pc_ssh_dropped"), exit, None, Some(failed)),
                            )
                        }
                    },
                    Place::Cloud {
                        probe,
                        pc_probe,
                        head,
                        reason: pc_reason,
                    } => {
                        if let Some(cloud) = &configured.cloud {
                            let cloud_pc = cloud.as_pc();
                            say(&on_host_line("cloud", &probe));
                            match on_pc(
                                &ctx,
                                &cloud_pc,
                                &call,
                                &tree,
                                &key,
                                head.as_deref(),
                                deadline,
                            ) {
                                Ok((exit, low, _, failed)) => (
                                    Some(probe),
                                    pc_probe,
                                    low,
                                    None,
                                    ("cloud", Some(pc_reason), exit, None, failed),
                                ),
                                Err(PcErr::Lost) => {
                                    (Some(probe), pc_probe, None, None, fallback("cloud_lost"))
                                }
                                Err(PcErr::QueueTimeout) => (
                                    Some(probe),
                                    pc_probe,
                                    None,
                                    None,
                                    fallback("cloud_queue_timeout"),
                                ),
                                Err(PcErr::Dropped { exit, failed }) => {
                                    ctx.say(&format!(
                                        "check: cloud: cloud_ssh_dropped ({} failed tests seen)",
                                        failed.len()
                                    ));
                                    (
                                        Some(probe),
                                        pc_probe,
                                        None,
                                        None,
                                        (
                                            "cloud",
                                            Some("cloud_ssh_dropped"),
                                            exit,
                                            None,
                                            Some(failed),
                                        ),
                                    )
                                }
                            }
                        } else {
                            (
                                Some(probe),
                                pc_probe,
                                None,
                                None,
                                fallback("cloud_unreachable"),
                            )
                        }
                    }
                }
            }
        };
    let seconds = (started.elapsed().as_millis() as f64) / 1000.0;
    let direct_policy = ctx.var("AP_POLICY_FILE").map(PathBuf::from);
    record(
        &ctx,
        start,
        seconds,
        host,
        reason,
        cloud_reason,
        &tree,
        &call,
        exit,
        probe.as_ref(),
        pc_probe.as_ref(),
        direct_policy.as_deref(),
        low,
        lock_wait,
        failed,
        None,
    );
    ExitCode::from(u8::try_from(exit).unwrap_or(1))
}
/// `ap check` under `AP_DOOR` (R20): one `check` request, whatever the policy says of the PC. The
/// door ran the command on the PC; or refused it (`whole_suite_refused` / `reason_required`), and
/// nothing runs; or it left the call to this process, which runs it here or, by R47 (`pc`: the policy
/// names `hosts.pc`), does not run it, and when the door gave the call an id, the stage's report of
/// it goes back in one `checked` request, from which the door appends the row. Both
/// requests carry the head R2 read before the command ran. A stage view's whole-suite command
/// runs nothing here whatever the door answers. A green whole check on the PC that left owed rows
/// runs each row's `how` here once, in order, within the call's deadline, each reported in a
/// `checked` of its own (R27).
fn under_door(
    at: &Path,
    call: &Call,
    tree: &Tree,
    pc: bool,
    (started, deadline): (Instant, Instant),
    local: impl Fn(&str) -> Ran,
) -> ExitCode {
    let mut request = json!({"door": 1, "verb": "check", "dir": tree.dir,
        "timeout": call.timeout, "command": call.command, "head": tree.head});
    if let Some(reason) = &call.reason {
        request["reason"] = json!(reason);
    }
    let ended = door::ask_call(at, &request, |stream, bytes| {
        let _ = match stream {
            door::Stream::Out => std::io::stdout().write_all(bytes),
            door::Stream::Err => std::io::stderr().write_all(bytes),
        };
    });
    let refuse = |code: &str, field: &str| {
        let v = json!({"error": {"code": code, "field": field, "detail": null}});
        match writeln!(std::io::stderr(), "{v}") {
            Ok(()) => ExitCode::from(2),
            Err(_) => ExitCode::from(4),
        }
    };
    // The client's own gate (R20, R39): not a boundary, the door is the gate whenever it answers.
    let blocked = stage_view() && door::whole_suite(&call.command);
    let (reason, id) = match ended {
        Some((door::Closing::Exit(exit), _)) => {
            return ExitCode::from(u8::try_from(exit).unwrap_or(1));
        }
        Some((door::Closing::Owed(rows), _)) => {
            // Every row runs, also after one failed; the exit is the first that is not 0 (R27).
            let mut first = 0;
            for row in &rows {
                let begun = Instant::now();
                say("check: on this host (skip_rows_owed)");
                let how = Call {
                    dir: call.dir.clone(),
                    timeout: call.timeout,
                    command: vec!["bash".into(), "-c".into(), row.how.clone()],
                    reason: None,
                    no_wait: call.no_wait,
                    here: false,
                    cloud_only: false,
                };
                let ran = here(&how, tree, deadline, false);
                report(at, &row.call, &ran, seconds_of(begun.elapsed()), tree);
                if first == 0 {
                    first = ran.exit;
                }
            }
            return ExitCode::from(u8::try_from(first).unwrap_or(1));
        }
        Some((door::Closing::Refused(code, field), _))
            if code == "reason_required" || code == "whole_suite_refused" =>
        {
            return refuse(&code, &field);
        }
        _ if blocked => return refuse("whole_suite_refused", "command"),
        Some((door::Closing::Here(reason), id)) => (reason, id),
        Some((door::Closing::Refused(..), id)) => ("door_refused".to_owned(), id),
        Some((door::Closing::Ended(_), _)) | None => ("no_door".to_owned(), None),
    };
    let ran = if kept_off(&reason, pc) {
        say_not_run(&reason, true);
        Ran {
            exit: 75,
            started: false,
            lock_wait: None,
            failed: None,
            reason_override: None,
        }
    } else {
        local(&reason)
    };
    if let Some(id) = id {
        report(at, &id, &ran, seconds_of(started.elapsed()), tree);
    }
    ExitCode::from(u8::try_from(ran.exit).unwrap_or(1))
}
/// The stage's report of a call the door left to it, one `checked` request (R20): the call, the exit status
/// (null when the command did not start), the seconds, the wait of R5 and the head of R2. A report
/// the door does not take is said and changes no exit status.
fn report(at: &Path, id: &str, ran: &Ran, seconds: f64, tree: &Tree) {
    let report = json!({"door": 1, "verb": "checked", "call": id,
        "exit": ran.started.then_some(ran.exit),
        "seconds": seconds,
        "lock_wait_seconds": ran.lock_wait, "head": tree.head});
    if door::ask(at, &report, |_, _| {}) != Some(door::Closing::Exit(0)) {
        say("check: the door took no report of this call");
    }
}
fn on_host_line(host: &str, probe: &Probe) -> String {
    format!(
        "check: on {host} ({} CPUs, load {}, {} MB available)",
        probe.cpus,
        probe.load,
        probe.available_mb()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: specs/ap/check.md#R27
    #[test]
    fn the_last_skipped_line_is_read_wherever_the_stream_splits_it() {
        let ids = |w: &[&str]| Named::Ids(w.iter().map(|s| (*s).to_owned()).collect());
        let read = |text: &[u8], cut: usize| {
            let mut l = SkippedLine::default();
            l.feed(&text[..cut]);
            l.feed(&text[cut..]);
            l.finish()
        };
        let cases: [(&[u8], Named); 9] = [
            (b"one\ncheck: ok\n", Named::None),
            (b"check: skipped a b-1\ncheck: ok\n", ids(&["a", "b-1"])),
            // A later readable line replaces an earlier one, unread or not.
            (b"check: skipped A\ncheck: skipped c\n", ids(&["c"])),
            (b"check: skipped c\ncheck: skipped c  d\n", Named::Unread),
            (
                b"check: skipped c\ncheck: skipped d\ncheck: ok\n",
                ids(&["d"]),
            ),
            // Not at the head of the line, or not with its space: not a skipped line.
            (
                b" check: skipped c\ncheck: skipped\nxcheck: skipped c\n",
                Named::None,
            ),
            (b"check: skipped c d", ids(&["c", "d"])),
            (b"check: skipped \n", Named::Unread),
            (b"check: skipped c\r\n", Named::Unread),
        ];
        for (text, want) in cases {
            for cut in 0..=text.len() {
                assert_eq!(read(text, cut), want, "{text:?} cut at {cut}");
            }
        }
    }

    // spec: specs/ap/check.md#R27
    #[test]
    fn a_skipped_line_is_buffered_to_64_kib_and_other_long_lines_change_nothing() {
        let line = |head: &str, n: usize| {
            let mut v = head.as_bytes().to_vec();
            v.resize(head.len() + n, b'a');
            v.push(b'\n');
            v
        };
        let run = |lines: &[Vec<u8>], by: usize| {
            let mut l = SkippedLine::default();
            for chunk in lines.concat().chunks(by) {
                l.feed(chunk);
            }
            l.finish()
        };
        let head = "check: skipped ";
        let at_bound = line(head, SKIPPED_MAX - head.len());
        let over = line(head, SKIPPED_MAX - head.len() + 1);
        let other = line("other ", 3 * SKIPPED_MAX);
        let after = b"check: skipped z\n".to_vec();
        for by in [1, 7, 8192, 100_000] {
            assert!(
                matches!(run(std::slice::from_ref(&at_bound), by), Named::Ids(_)),
                "{by}"
            );
            assert_eq!(run(std::slice::from_ref(&over), by), Named::Unread, "{by}");
            // A long line of other output changes nothing, before or after a readable line.
            let want = Named::Ids(vec!["z".to_owned()]);
            assert_eq!(run(&[other.clone(), after.clone()], by), want, "{by}");
            assert_eq!(run(&[after.clone(), other.clone()], by), want, "{by}");
            assert_eq!(run(std::slice::from_ref(&other), by), Named::None, "{by}");
            // A readable line replaces an unread one.
            assert_eq!(run(&[over.clone(), after.clone()], by), want, "{by}");
        }
        let mut l = SkippedLine::default();
        l.feed(&after);
        l.broken = true;
        assert_eq!(l.finish(), Named::Unread);
    }

    // spec: specs/ap/check.md#R27
    #[test]
    fn a_green_check_leaves_owed_only_what_it_names_or_guards() {
        let owed = |a: &[&str], b: &[&str]| {
            vec![
                Owed {
                    ids: a.iter().map(|s| (*s).to_owned()).collect(),
                    how: "one".to_owned(),
                },
                Owed {
                    ids: b.iter().map(|s| (*s).to_owned()).collect(),
                    how: "two".to_owned(),
                },
            ]
        };
        let names = |w: &[&str]| Named::Ids(w.iter().map(|s| (*s).to_owned()).collect());
        let guarded = ["c".to_owned()];
        let rows = || owed(&["a", "b"], &["c"]);
        assert_eq!(owed_after_pc(rows(), &guarded, &Named::Unread), rows());
        assert_eq!(
            owed_after_pc(rows(), &guarded, &Named::None),
            vec![Owed {
                ids: vec!["c".to_owned()],
                how: "two".to_owned()
            }]
        );
        assert_eq!(
            owed_after_pc(rows(), &[], &names(&["b"])),
            vec![Owed {
                ids: vec!["b".to_owned()],
                how: "one".to_owned()
            }]
        );
        assert_eq!(owed_after_pc(rows(), &[], &Named::None), vec![]);
    }

    /// A fixed Git call of a test's own repository.
    fn test_git(dir: &Path, args: &[&str]) {
        let st = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .unwrap();
        assert!(st.success(), "git {args:?} failed");
    }

    /// The base text of `run.sh` in [`guard_repo`].
    const BASE_SCRIPT: &str = "echo a\n: \"$Id$\"\n";

    /// A worktree whose base, which `refs/remotes/origin/main` names, holds `run.sh` and a table
    /// with the `vps` row `a` covering `cover.rs`; `cover.rs` is then changed, so the row is met.
    fn guard_repo(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ap-check-guard-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ci")).unwrap();
        test_git(&dir, &["init", "-q"]);
        let row = json!({"id": "a", "file": "tests/a.rs", "covers": ["cover.rs"], "runs_on": "vps", "how": "true"});
        fs::write(
            dir.join("ci/skips.json"),
            json!({"rows": [row]}).to_string(),
        )
        .unwrap();
        fs::write(dir.join("cover.rs"), "one\n").unwrap();
        fs::write(dir.join("run.sh"), BASE_SCRIPT).unwrap();
        test_git(&dir, &["add", "-A"]);
        test_git(&dir, &["commit", "-q", "-m", "base"]);
        test_git(&dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        fs::write(dir.join("cover.rs"), "two\n").unwrap();
        dir
    }

    // spec: specs/ap/check.md#R50
    #[test]
    fn r50_no_attribute_and_no_nul_byte_hides_a_line_from_the_guard() {
        // (case, the files the worktree then holds, whether the guard of row `a` holds)
        type Case = (&'static str, &'static [(&'static str, &'static [u8])], bool);
        let cases: [Case; 6] = [
            (
                "a-nul-byte-and-no-name",
                &[("run.sh", b"echo a\n: \"$Id$\"\n# \0\necho b\n")],
                false,
            ),
            (
                "attribute-no-diff",
                &[
                    (".gitattributes", b"run.sh -diff\n"),
                    ("run.sh", b"echo a\n: \"$Id$\"\nCHECK_SKIPS=x\n"),
                ],
                true,
            ),
            (
                "nul-byte-in-a-comment",
                &[("run.sh", b"echo a\n: \"$Id$\"\n# \0\nCHECK_SKIPS=x\n")],
                true,
            ),
            (
                "nul-byte-in-the-name",
                &[("run.sh", b"echo a\n: \"$Id$\"\nCHECK_\0SKIPS=x\n")],
                true,
            ),
            (
                "attribute-ident",
                &[
                    (".gitattributes", b"run.sh ident\n"),
                    ("run.sh", b"echo a\n: \"$Id: `export CHECK_SKIPS=x` $\"\n"),
                ],
                true,
            ),
            (
                "untracked-nul-byte-in-the-name",
                &[("new.sh", b"CHECK_\0SKIPS=x\n")],
                true,
            ),
        ];
        let mut wrong = vec![];
        for (name, files, want) in cases {
            let dir = guard_repo(name);
            for (path, bytes) in files {
                fs::write(dir.join(path), bytes).unwrap();
            }
            let Skips::Owed(_, guarded) = skip_reading(&Ctx::own(), dir.to_str().unwrap()) else {
                panic!("{name}: no owed row");
            };
            if guarded.contains(&"a".to_owned()) != want {
                wrong.push(name);
            }
            let _ = fs::remove_dir_all(&dir);
        }
        assert!(wrong.is_empty(), "guard wrong for {wrong:?}");
    }

    // spec: specs/ap/check.md#R50
    #[test]
    fn r50_a_git_that_cannot_say_fails_closed() {
        const GIT: &str = r#"#!/bin/sh
all=" $* "
case "$BREAK:$all" in
    listing:*" -G "*) ;;
    listing:*" --name-only "*) exit 128 ;;
    others:*" ls-files "*) exit 128 ;;
    naming:*" -G "*) exit 128 ;;
    grep:*" grep "*) exit 128 ;;
esac
exec /usr/bin/git "$@"
"#;
        let dir = guard_repo("cannot-say");
        fs::write(dir.join("new.sh"), "echo new\n").unwrap();
        let bin = dir.with_extension("bin");
        fs::create_dir_all(&bin).unwrap();
        // Written by a child, so that no thread of this process holds the script open to write.
        let st = Command::new("sh")
            .args([
                "-c",
                "printf '%s' \"$1\" > \"$2\" && chmod 755 \"$2\"",
                "sh",
                GIT,
            ])
            .arg(bin.join("git"))
            .status()
            .unwrap();
        assert!(st.success());
        let read = |broken: &str| {
            let path = format!("{}:/usr/bin:/bin", bin.display());
            let vars = vec![
                ("PATH".to_owned(), path),
                ("BREAK".to_owned(), broken.to_owned()),
            ];
            skip_reading(
                &Ctx::of(Arc::new(vars), Arc::new(Own)),
                dir.to_str().unwrap(),
            )
        };
        let mut wrong = vec![];
        for broken in ["listing", "others"] {
            if !matches!(read(broken), Skips::Unread) {
                wrong.push(broken);
            }
        }
        for broken in ["naming", "grep"] {
            if !matches!(read(broken), Skips::Owed(_, g) if g == ["a"]) {
                wrong.push(broken);
            }
        }
        assert!(matches!(read("nothing"), Skips::Owed(_, g) if g.is_empty()));
        assert!(wrong.is_empty(), "not closed for {wrong:?}");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&bin);
    }

    // spec: specs/ap/check.md#R11
    #[test]
    fn the_status_line_is_taken_out_wherever_the_stream_splits_it() {
        let nonce = "0f0e0d0c-0b0a-4908-8706-050403020100";
        for (low, want) in [("1234", Some(1234)), ("-", None)] {
            let text = format!("one\ntwo\0ap-check {nonce} 255 {low}\n");
            let bytes = text.as_bytes();
            for cut in 0..bytes.len() {
                let mut f = Filter::new(nonce);
                let mut out = f.feed(&bytes[..cut]);
                out.extend(f.feed(&bytes[cut..]));
                out.extend(f.finish());
                assert_eq!(out, b"one\ntwo", "cut at {cut}");
                assert_eq!(f.status, Some(255), "cut at {cut}");
                assert_eq!(f.min_wsl_available_mb, want, "cut at {cut}");
            }
        }
        // A status line without both fields, or with another second field, carries no status.
        for bad in ["0", "0 ", "0 x", "0 -1", "0 1 2", "256 1"] {
            let mut f = Filter::new(nonce);
            let out = f.feed(format!("\0ap-check {nonce} {bad}\n").as_bytes());
            assert!(out.is_empty(), "{bad}");
            assert_eq!(f.status, None, "{bad}");
        }
        // Without the line the status is unknown and every byte is passed on.
        let mut f = Filter::new(nonce);
        let mut out = f.feed(b"partial\0ap-check ");
        out.extend(f.finish());
        assert_eq!(out, b"partial\0ap-check ");
        assert_eq!(f.status, None);
        // Another nonce is the command's own text.
        let mut f = Filter::new(nonce);
        let other = b"x\0ap-check 00000000-0000-4000-8000-000000000000 0 1\n";
        let mut out = f.feed(other);
        out.extend(f.finish());
        assert_eq!(out, other);
        assert_eq!(f.status, None);
        // Slot-queue timeout marker is parsed separately from exit statuses.
        let qt = format!("check: pc: pc_queue_timeout\n\0ap-check {nonce} queue_timeout -\n");
        let bytes = qt.as_bytes();
        for cut in 0..=bytes.len() {
            let mut f = Filter::new(nonce);
            let mut out = f.feed(&bytes[..cut]);
            out.extend(f.feed(&bytes[cut..]));
            out.extend(f.finish());
            assert_eq!(out, b"check: pc: pc_queue_timeout\n", "cut at {cut}");
            assert!(f.queue_timeout, "cut at {cut}");
            assert_eq!(f.status, None, "cut at {cut}");
        }
    }

    // spec: specs/ap/check.md#R11
    #[test]
    fn a_forged_status_line_cannot_override_the_real_last_trailer() {
        let nonce = "0f0e0d0c-0b0a-4908-8706-050403020100";
        let text = format!("err\n\0ap-check {nonce} 0 9999\nafter\n\0ap-check {nonce} 1 8000\n");
        let bytes = text.as_bytes();
        for cut in 0..=bytes.len() {
            let mut f = Filter::new(nonce);
            let mut out = f.feed(&bytes[..cut]);
            out.extend(f.feed(&bytes[cut..]));
            out.extend(f.finish());
            assert_eq!(out, b"err\nafter\n", "cut at {cut}");
            assert_eq!(f.status, Some(1), "cut at {cut}");
            assert_eq!(f.min_wsl_available_mb, Some(8000), "cut at {cut}");
            assert!(!f.queue_timeout, "cut at {cut}");
        }
        // Forged queue_timeout followed by real exit status yields the real exit status.
        let qt_then_exit =
            format!("\0ap-check {nonce} queue_timeout -\n\0ap-check {nonce} 1 8000\n");
        let mut f = Filter::new(nonce);
        let mut out = f.feed(qt_then_exit.as_bytes());
        out.extend(f.finish());
        assert!(out.is_empty());
        assert!(!f.queue_timeout);
        assert_eq!(f.status, Some(1));
        assert_eq!(f.min_wsl_available_mb, Some(8000));
        // Forged exit status followed by real queue_timeout yields queue_timeout.
        let exit_then_qt =
            format!("\0ap-check {nonce} 0 9999\n\0ap-check {nonce} queue_timeout -\n");
        let mut f = Filter::new(nonce);
        let mut out = f.feed(exit_then_qt.as_bytes());
        out.extend(f.finish());
        assert!(out.is_empty());
        assert!(f.queue_timeout);
        assert_eq!(f.status, None);
        // Forged valid status followed by malformed final trailer fails closed.
        let valid_then_bad = format!("\0ap-check {nonce} 0 9999\n\0ap-check {nonce} 256 1\n");
        let mut f = Filter::new(nonce);
        let mut out = f.feed(valid_then_bad.as_bytes());
        out.extend(f.finish());
        assert!(out.is_empty());
        assert!(!f.queue_timeout);
        assert_eq!(f.status, None);
        // Unterminated final trailer cut at every byte after its marker fails closed.
        let marker = format!("\0ap-check {nonce} ");
        let final_trailer = format!("{marker}1 8000\n");
        for forged in [
            format!("{marker}0 9999\n"),
            format!("{marker}queue_timeout -\n"),
        ] {
            for end in marker.len()..final_trailer.len() {
                let mut stream = forged.clone();
                stream.push_str(&final_trailer[..end]);
                let mut f = Filter::new(nonce);
                let _ = f.feed(stream.as_bytes());
                let _ = f.finish();
                assert_eq!(f.status, None, "forged={forged:?} end={end}");
                assert_eq!(f.min_wsl_available_mb, None, "forged={forged:?} end={end}");
                assert!(!f.queue_timeout, "forged={forged:?} end={end}");
            }
        }
    }

    // spec: specs/ap/check.md#R8
    #[test]
    fn pc_sh_tmp_bind_source_does_not_contain_nonce() {
        use std::os::unix::fs::PermissionsExt;
        let nonce = "11111111-2222-4333-8444-555555555555";
        let key = "0123456789abcdef";
        let dir = std::env::temp_dir().join(format!("ap-pc-nonce-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let work = dir.join("work");
        let bin = dir.join("bin");
        let home = dir.join("home");
        let repo = dir.join("repo");
        let pdir = dir.join("payload");
        let args_file = dir.join("bwrap.args");
        for d in [&work, &bin, &home, &repo, &pdir, &pdir.join("empty")] {
            fs::create_dir_all(d).unwrap();
        }
        let bwrap = bin.join("bwrap");
        fs::write(
            &bwrap,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\n",
                args_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        let git_ok = |args: &[&str]| {
            let st = Command::new("git")
                .current_dir(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        git_ok(&["init", "-q", "-b", "main"]);
        git_ok(&["config", "user.email", "test@example.invalid"]);
        git_ok(&["config", "user.name", "Test"]);
        git_ok(&["commit", "-q", "--allow-empty", "-m", "init"]);
        let head = String::from_utf8(
            Command::new("git")
                .current_dir(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        fs::write(pdir.join("head"), head).unwrap();
        git_ok(&[
            "bundle",
            "create",
            pdir.join("head.bundle").to_str().unwrap(),
            "HEAD",
        ]);
        for name in ["exclude", "global-excludes", "index-info"] {
            fs::write(pdir.join(name), "").unwrap();
        }
        assert!(
            Command::new("tar")
                .current_dir(&pdir)
                .args(["-cf", "tree.tar", "-C", "empty", "."])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("tar")
                .current_dir(&pdir)
                .args([
                    "-cf",
                    "payload.tar",
                    "head",
                    "head.bundle",
                    "exclude",
                    "global-excludes",
                    "index-info",
                    "tree.tar",
                ])
                .status()
                .unwrap()
                .success()
        );
        let payload = fs::File::open(pdir.join("payload.tar")).unwrap();
        let out = Command::new("bash")
            .args([
                "-c",
                PC_SCRIPT,
                "ap-check",
                work.to_str().unwrap(),
                key,
                nonce,
                "60",
                "true",
            ])
            .env_clear()
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .stdin(payload)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "pc.sh failed: {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        let args_text = fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = args_text.lines().collect();
        let tmp_bind = args
            .windows(3)
            .find(|w| w[0] == "--bind" && w[2] == "/tmp")
            .map(|w| w[1])
            .expect("pc.sh must bind a source directory to /tmp");
        assert!(
            !tmp_bind.contains(nonce),
            "bound /tmp source must not contain nonce: {tmp_bind}"
        );
        assert!(
            !args.iter().any(|a| a.contains(nonce)),
            "no bwrap argument may contain nonce: {args:?}"
        );
        let repo_dir = work.join("repos").join(key);
        let tree_dir = work.join("trees").join(key);
        assert!(
            !repo_dir.join("FETCH_HEAD").exists(),
            "repo FETCH_HEAD must not exist after pc.sh run"
        );
        let mut stack = vec![repo_dir, tree_dir];
        let nonce_bytes = nonce.as_bytes();
        while let Some(cur) = stack.pop() {
            for entry in fs::read_dir(&cur).unwrap() {
                let p = entry.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(bytes) = fs::read(&p) {
                    assert!(
                        !bytes.windows(nonce_bytes.len()).any(|w| w == nonce_bytes),
                        "sandbox-visible file contains nonce: {}",
                        p.display()
                    );
                }
            }
        }
        assert!(
            !std::path::Path::new(tmp_bind).exists(),
            "random tmp dir must be cleaned up after exit: {tmp_bind}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R2
    #[test]
    fn github_remotes_are_named_by_owner_and_name() {
        for (url, want) in [
            ("https://github.com/o/r.git", Some("o/r")),
            ("https://github.com/o/r", Some("o/r")),
            ("https://x-access-token@github.com/o/r.git", Some("o/r")),
            ("git@github.com:o/r.git", Some("o/r")),
            ("ssh://git@github.com/o/r", Some("o/r")),
            ("https://gitlab.com/o/r.git", None),
            ("https://github.com.evil/o/r", None),
            ("/srv/r.git", None),
            ("https://github.com/o", None),
            ("https://github.com/o/r/x", None),
        ] {
            assert_eq!(github(url).as_deref(), want, "{url}");
        }
    }

    // spec: specs/ap/check.md#R16
    #[test]
    fn the_member_hosts_is_read_or_refused_by_its_member() {
        let pc = json!({"ssh": "u@pc-1", "work": "/home/u/work/ap-checks", "busy_load": 0.75});
        assert_eq!(hosts(&json!({})).unwrap(), None);
        assert_eq!(
            hosts(&json!({"hosts": {"pc": pc}})).unwrap(),
            Some(Pc {
                ssh: "u@pc-1".into(),
                work: "/home/u/work/ap-checks".into(),
                busy_load: 0.75,
                min_available_mb: 2048,
                review_min_available_mb: 1000,
                max_slots: 3,
                cargo_jobs: 6,
                slot_wait_seconds: 180,
                max_authors: None,
                stages: None,
                windows: None,
            })
        );
        let refused = |v: Value| hosts(&json!({"hosts": v})).unwrap_err().detail;
        let starts = |v: Value, member: &str| {
            let d = refused(v);
            assert!(
                d.as_str().unwrap().starts_with(&format!("{member} ")),
                "{d}"
            );
        };
        starts(json!([]), "hosts");
        starts(json!({"pc": pc, "other": pc}), "hosts");
        starts(json!({"pc": {"ssh": "u@h", "work": "/w"}}), "hosts.pc");
        let with = |k: &str, v: Value| {
            let mut p = pc.clone();
            p[k] = v;
            json!({"pc": p})
        };
        for bad in ["u", "u@", "@h", "U@h", "u@h;x", "u@h h", "u@-h"] {
            starts(with("ssh", json!(bad)), "hosts.pc.ssh");
        }
        for bad in ["w", "/", "/a/../b", "/a//b", "/a/", "/a b", "/a/$x"] {
            starts(with("work", json!(bad)), "hosts.pc.work");
        }
        for bad in [json!(0.05), json!(1.5), json!("0.5"), json!(null)] {
            starts(with("busy_load", bad), "hosts.pc.busy_load");
        }
        assert_eq!(
            hosts(&json!({"hosts": with("busy_load", json!(1))}))
                .unwrap()
                .unwrap()
                .busy_load,
            1.0
        );
        for bad in [
            json!(-1),
            json!(1_048_577),
            json!(2048.5),
            json!(8192.0),
            json!("2048"),
            json!(null),
        ] {
            starts(with("min_available_mb", bad), "hosts.pc.min_available_mb");
        }
        for good in [0, 4096, 1_048_576] {
            let read = hosts(&json!({"hosts": with("min_available_mb", json!(good))}));
            assert_eq!(read.unwrap().unwrap().min_available_mb, good);
        }
        for bad in [
            json!(-1),
            json!(1_048_577),
            json!(1000.5),
            json!(1000.0),
            json!("1000"),
            json!(null),
        ] {
            starts(
                with("review_min_available_mb", bad),
                "hosts.pc.review_min_available_mb",
            );
        }
        for good in [0, 1000, 4096, 1_048_576] {
            let read = hosts(&json!({"hosts": with("review_min_available_mb", json!(good))}));
            assert_eq!(read.unwrap().unwrap().review_min_available_mb, good);
        }
        for bad in [json!(0), json!(33), json!(3.5), json!("3"), json!(null)] {
            starts(with("max_slots", bad.clone()), "hosts.pc.max_slots");
            starts(with("max_authors", bad), "hosts.pc.max_authors");
        }
        for good in [1, 3, 32] {
            assert_eq!(
                hosts(&json!({"hosts": with("max_slots", json!(good))}))
                    .unwrap()
                    .unwrap()
                    .max_slots,
                good
            );
        }
        for bad in [json!(0), json!(65), json!(6.5), json!("6"), json!(null)] {
            starts(with("cargo_jobs", bad), "hosts.pc.cargo_jobs");
        }
        for good in [1, 6, 64] {
            assert_eq!(
                hosts(&json!({"hosts": with("cargo_jobs", json!(good))}))
                    .unwrap()
                    .unwrap()
                    .cargo_jobs,
                good
            );
        }
        for bad in [
            json!(-1),
            json!(3601),
            json!(1.5),
            json!("180"),
            json!(null),
        ] {
            starts(with("slot_wait_seconds", bad), "hosts.pc.slot_wait_seconds");
        }
        for good in [0, 180, 3600] {
            assert_eq!(
                hosts(&json!({"hosts": with("slot_wait_seconds", json!(good))}))
                    .unwrap()
                    .unwrap()
                    .slot_wait_seconds,
                good
            );
        }
        // Any other new member is refused as before.
        starts(with("max_jobs", json!(4)), "hosts.pc");
    }

    // spec: specs/ap/check.md#R16
    #[test]
    fn the_member_stages_is_the_stage_account_or_refused_by_its_member() {
        let pc = json!({"ssh": "u@pc-1", "work": "/w", "busy_load": 0.5});
        let with = |v: Value| {
            let mut p = pc.clone();
            p["stages"] = v;
            json!({"hosts": {"pc": p}})
        };
        let read = hosts(&with(json!({"ssh": "stage@pc-1", "work": "/w/stages"})));
        assert_eq!(
            read.unwrap().unwrap().stages,
            Some(Stages {
                ssh: "stage@pc-1".into(),
                work: "/w/stages".into()
            })
        );
        assert_eq!(
            hosts(&json!({"hosts": {"pc": pc}}))
                .unwrap()
                .unwrap()
                .stages,
            None
        );
        let starts = |v: Value, member: &str| {
            let d = hosts(&with(v)).unwrap_err().detail;
            assert!(
                d.as_str().unwrap().starts_with(&format!("{member} ")),
                "{d}"
            );
        };
        let good = json!({"ssh": "stage@pc-1", "work": "/w/stages"});
        for bad in [
            json!([]),
            json!(null),
            json!({"ssh": "stage@pc-1"}),
            json!({"work": "/w/stages"}),
            json!({"ssh": "stage@pc-1", "work": "/w/stages", "x": 1}),
        ] {
            starts(bad, "hosts.pc.stages");
        }
        for bad in ["u", "U@h", "u@", "u@h h"] {
            let mut g = good.clone();
            g["ssh"] = json!(bad);
            starts(g, "hosts.pc.stages.ssh");
        }
        for bad in ["w", "/a/../b", "/a b", "/"] {
            let mut g = good.clone();
            g["work"] = json!(bad);
            starts(g, "hosts.pc.stages.work");
        }
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn the_probe_reads_cpus_load_and_linux_memory_in_mb_rounded_down() {
        let p = probe_line("22 1.50 15022080 3761152\r ").unwrap();
        assert_eq!(
            p,
            Probe {
                cpus: 22,
                load: "1.50".into(),
                wsl_mb: 14670,
                windows_mb: None,
                windows_unknown: None,
            }
        );
        assert_eq!(p.available_mb(), 14670);
        // 2,047 MB and 1,023 kB is 2,047 MB.
        assert_eq!(probe_line("4 0.1 2097151 ").unwrap().wsl_mb, 2047);
        // Any fourth field is ignored; windows_mb is read from windows.json in place_pc.
        for windows in ["", " ", "x", "12 34", "-5", "1.5", "3761152"] {
            let p = probe_line(&format!("4 0.1 2097152 {windows}")).unwrap();
            assert_eq!(
                (p.windows_mb, p.available_mb()),
                (None, 2048),
                "{windows:?}"
            );
        }
        assert_eq!(
            probe_line("4 0.1 409600").unwrap().windows_mb,
            None,
            "no fourth field"
        );
        // The CPUs, the load or the Linux memory unread: no answer.
        for bad in [
            "",
            "4 0.1  100",
            "4 0.1 x 100",
            "0 0.1 100 100",
            "4 x 100 100",
            "4 0.1",
        ] {
            assert_eq!(probe_line(bad), None, "{bad:?}");
        }
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn the_pc_takes_the_call_when_not_busy_and_with_enough_memory() {
        let pc = Pc {
            ssh: "u@h".into(),
            work: "/w".into(),
            busy_load: 0.75,
            min_available_mb: 2048,
            review_min_available_mb: 1000,
            max_slots: 3,
            cargo_jobs: 6,
            slot_wait_seconds: 180,
            max_authors: None,
            stages: None,
            windows: Some(Windows {
                target: "/etc/agent-platform/pc-memory/target.json".into(),
                min_free_mb: 2048,
            }),
        };
        let probe = |load: &str, wsl: u64, windows: Option<u64>| Probe {
            cpus: 4,
            load: load.into(),
            wsl_mb: wsl,
            windows_mb: windows,
            windows_unknown: None,
        };
        assert_eq!(placement(&pc, &probe("2.99", 2048, None)), None);
        assert_eq!(placement(&pc, &probe("2.99", 9000, Some(2048))), None);
        // High instantaneous load still routes to the PC slot queue when memory is sufficient.
        assert_eq!(placement(&pc, &probe("3.00", 9000, None)), None);
        assert_eq!(placement(&pc, &probe("12.00", 2048, Some(4096))), None);
        // Low memory falls back regardless of load.
        assert_eq!(
            placement(&pc, &probe("3.00", 10, None)),
            Some("pc_memory_low")
        );
        assert_eq!(
            placement(&pc, &probe("0.1", 2047, Some(9000))),
            Some("pc_memory_low")
        );
        assert_eq!(
            placement(&pc, &probe("0.1", 9000, Some(2047))),
            Some("pc_memory_low")
        );
        // Windows floor is separate: without hosts.pc.windows it is not judged.
        let no_win = Pc {
            windows: None,
            ..pc.clone()
        };
        assert_eq!(placement(&no_win, &probe("0.1", 9000, Some(500))), None);
        let none = Pc {
            min_available_mb: 0,
            windows: None,
            ..pc
        };
        assert_eq!(placement(&none, &probe("0.1", 0, Some(0))), None);
    }

    // spec: specs/ap/check.md#R19
    #[test]
    fn the_engine_is_the_third_word_of_ont_version_and_a_pin_it_does_not_name_differs() {
        let rev = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(engine_line(&format!("ont 0.1.0 {rev}")), Some(rev.into()));
        assert_eq!(
            engine_line(&format!(" ont  0.2.0\t{rev}\r")),
            Some(rev.into())
        );
        for bad in [
            String::new(),
            format!("ont {rev}"),
            format!("ont 0.1.0 {rev} extra"),
            format!("ontx 0.1.0 {rev}"),
            format!("ont 0.1.0 {}", rev.to_uppercase()),
            format!("ont 0.1.0 {}", &rev[..39]),
            format!("ont 0.1.0 {rev}0"),
            "ont 0.1.0 not-a-revision".into(),
        ] {
            assert_eq!(engine_line(&bad), None, "{bad:?}");
        }
        // No engine named: the PC's engine does not matter. A name: only the same revision is equal.
        assert!(!engine_differs(None, None));
        assert!(!engine_differs(None, Some(rev)));
        assert!(!engine_differs(Some(rev), Some(rev)));
        assert!(engine_differs(Some(rev), None));
        let other = "1123456789abcdef0123456789abcdef01234567";
        assert!(engine_differs(Some(rev), Some(other)));
        // A name that is not 40 hexadecimal digits equals none.
        for pin in ["", "abc", "0123456789ABCDEF0123456789ABCDEF01234567"] {
            assert!(engine_differs(Some(pin), Some(pin)), "{pin:?}");
        }
    }

    // spec: specs/ap/check.md#R25
    #[test]
    fn an_installed_engine_names_an_id_by_its_whole_version_line() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        let other = "1123456789abcdef0123456789abcdef01234567";
        assert!(version_names(id, &format!("ont 0.1.0 {id}")));
        for bad in [
            String::new(),
            format!("ont {id}"),
            format!("ont  0.1.0 {id}"),
            format!("ontx 0.1.0 {id}"),
            format!("ont 0.1.0 {id} x"),
            format!("ont 0.1.0 {other}"),
            format!("ont 0.1.0 {}", id.to_uppercase()),
        ] {
            assert!(!version_names(id, &bad), "{bad:?}");
        }
    }

    // spec: specs/ap/check.md#R4
    // spec: specs/ap/check.md#R19
    #[test]
    fn the_probe_answers_its_readings_the_engine_and_the_head() {
        let rev = "0123456789abcdef0123456789abcdef01234567";
        let head = "89abcdef0123456789abcdef0123456789abcdef";
        let a = probe_answer(&format!("4 0.5 2097152 \nont 0.1.0 {rev}\n{head}\n")).unwrap();
        assert_eq!(a.probe.cpus, 4);
        assert_eq!(a.engine.as_deref(), Some(rev));
        assert_eq!(a.head.as_deref(), Some(head));
        // Without an engine, and without a HEAD at all (its file absent): still an answer.
        let a = probe_answer(&format!("4 0.5 2097152 \n\n{head}")).unwrap();
        assert_eq!((a.engine, a.head.as_deref()), (None, Some(head)));
        let a = probe_answer("4 0.5 2097152 \nont: not found\n").unwrap();
        assert_eq!((a.engine, a.head), (None, None));
        assert_eq!(probe_answer("4 0.5 2097152").unwrap().engine, None);
        // The readings unread: no answer, whatever the engine.
        assert_eq!(probe_answer(&format!("4 0.5\nont 0.1.0 {rev}\n")), None);
        assert_eq!(probe_answer(""), None);
    }

    #[test]
    fn a_quoted_word_is_one_word_of_the_shell() {
        let word = "it's $HOME `x` \"y\"";
        let out = Command::new("sh")
            .args(["-c", &format!("printf %s {}", quote(word))])
            .output()
            .unwrap();
        assert_eq!(out.stdout, word.as_bytes());
    }

    // spec: specs/ap/check.md#R16
    #[test]
    fn r16_hosts_cloud_is_validated_and_absent_cloud_behaves_unchanged() {
        let pc = json!({"ssh": "apcheck@ap-checks", "work": "/home/apcheck/work/ap-checks", "busy_load": 1.0});
        let start = json!({
            "project": "project-7a7ef156-6ea9-43dd-a46",
            "zone": "asia-northeast3-a",
            "instance": "gce-checks",
        });
        let cloud = json!({
            "ssh": "apcheck@gce-checks",
            "work": "/home/apcheck/work/ap-checks",
            "busy_load": 1.0,
            "start": start,
        });
        // Without `cloud`, `all_hosts` returns `cloud: None`.
        let without = all_hosts(&json!({"hosts": {"pc": pc}})).unwrap().unwrap();
        assert_eq!(without.cloud, None);
        // With `cloud` defaults (`min_available_mb = 2048`, `wait_seconds = 240`).
        let with = all_hosts(&json!({"hosts": {"pc": pc, "cloud": cloud}}))
            .unwrap()
            .unwrap();
        assert_eq!(
            with.cloud,
            Some(Cloud {
                ssh: "apcheck@gce-checks".into(),
                work: "/home/apcheck/work/ap-checks".into(),
                busy_load: 1.0,
                min_available_mb: 2048,
                start: CloudStart {
                    project: "project-7a7ef156-6ea9-43dd-a46".into(),
                    zone: "asia-northeast3-a".into(),
                    instance: "gce-checks".into(),
                },
                wait_seconds: 240,
                monthly_hours: 100,
            })
        );
        // Explicit `min_available_mb` and `wait_seconds` bounds (30 and 600).
        for (mb, wait) in [(0, 30), (4096, 600)] {
            let mut c = cloud.clone();
            c["min_available_mb"] = json!(mb);
            c["wait_seconds"] = json!(wait);
            let h = all_hosts(&json!({"hosts": {"pc": pc, "cloud": c}}))
                .unwrap()
                .unwrap();
            let cl = h.cloud.unwrap();
            assert_eq!((cl.min_available_mb, cl.wait_seconds), (mb, wait));
        }
        let starts = |v: Value, member: &str| {
            let d = all_hosts(&json!({"hosts": v})).unwrap_err().detail;
            assert!(
                d.as_str().unwrap().starts_with(&format!("{member} ")),
                "expected {member}, got {d}"
            );
        };
        // `cloud` without `pc`, or unknown host key.
        starts(json!({"cloud": cloud}), "hosts");
        starts(json!({"pc": pc, "cloud": cloud, "extra": pc}), "hosts");
        // Malformed `hosts.cloud`.
        starts(json!({"pc": pc, "cloud": []}), "hosts.cloud");
        starts(
            json!({"pc": pc, "cloud": {"ssh": "apcheck@gce-checks", "work": "/w", "busy_load": 1.0}}),
            "hosts.cloud",
        );
        let with_cloud = |k: &str, v: Value| {
            let mut c = cloud.clone();
            c[k] = v;
            json!({"pc": pc, "cloud": c})
        };
        starts(with_cloud("extra", json!(1)), "hosts.cloud");
        for bad in [
            "root@gce-checks",
            "user@gce-checks",
            "apcheck@",
            "apcheck@-bad",
            "apcheck@a b",
        ] {
            starts(with_cloud("ssh", json!(bad)), "hosts.cloud.ssh");
        }
        for bad in ["rel", "/", "/a/../b", "/a b"] {
            starts(with_cloud("work", json!(bad)), "hosts.cloud.work");
        }
        for bad in [json!(0.05), json!(1.1), json!("1.0")] {
            starts(with_cloud("busy_load", bad), "hosts.cloud.busy_load");
        }
        for bad in [json!(-1), json!(1_048_577), json!("2048")] {
            starts(
                with_cloud("min_available_mb", bad),
                "hosts.cloud.min_available_mb",
            );
        }
        for bad in [json!(29), json!(601), json!(120.5), json!("240")] {
            starts(with_cloud("wait_seconds", bad), "hosts.cloud.wait_seconds");
        }
        for bad in [json!(0), json!(745), json!(100.5), json!("100")] {
            starts(
                with_cloud("monthly_hours", bad),
                "hosts.cloud.monthly_hours",
            );
        }
        let ok_hours = all_hosts(&json!({"hosts": with_cloud("monthly_hours", json!(744))}))
            .unwrap()
            .unwrap();
        assert_eq!(ok_hours.cloud.unwrap().monthly_hours, 744);
        let default_hours = all_hosts(&json!({"hosts": with_cloud("wait_seconds", json!(240))}))
            .unwrap()
            .unwrap();
        assert_eq!(default_hours.cloud.unwrap().monthly_hours, 100);
        starts(with_cloud("start", json!({})), "hosts.cloud.start");
        starts(
            with_cloud(
                "start",
                json!({"project": "p", "zone": "z", "instance": "i", "extra": "x"}),
            ),
            "hosts.cloud.start",
        );
        for field in ["project", "zone", "instance"] {
            for bad in ["", "-flag", "UPPER", "has space", "a/b", "a_b"] {
                let mut st = start.clone();
                st[field] = json!(bad);
                starts(
                    with_cloud("start", st),
                    &format!("hosts.cloud.start.{field}"),
                );
            }
        }
    }

    type LaunchCall = (Vec<String>, Vec<(String, String)>);

    struct FakeCloudSys {
        root: PathBuf,
        clock: Instant,
        wall: SystemTime,
        env: Vec<(String, String)>,
        calls: Vec<(String, Vec<String>)>,
        launches: Vec<LaunchCall>,
        gcloud_describe: Result<String, ()>,
        gcloud_describe_seq: std::collections::VecDeque<Result<String, ()>>,
        gcloud_start_ok: bool,
        gcloud_resume_ok: bool,
        pc_ping_ok: bool,
        cloud_ping_fail_count: usize,
        cloud_pings_seen: usize,
        ssh_replies: std::collections::VecDeque<(i32, String)>,
        local_ont_bytes: Vec<u8>,
        local_ont_pin: String,
        accepted_review: bool,
        prior_cloud_attempts: Vec<Value>,
        start_install_hosts: Vec<String>,
        start_install_params: Vec<Value>,
        close_install_outcomes: Vec<String>,
        open_finding_params: Vec<Value>,
        /// The `credit_pool` rows `ont get` answers, by native key (R35); any other is `unavailable`.
        credit_pools: BTreeMap<String, Value>,
        /// Hosts with an active hold reported by `sql_check_host` (R4).
        held_hosts: std::collections::BTreeSet<String>,
    }
    impl Drop for FakeCloudSys {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    impl FakeCloudSys {
        fn new(pin: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("ap-check-cloud-unit-{}-{id}", std::process::id()));
            let _ = fs::create_dir_all(&root);
            let checks_log = root.join("checks.jsonl").to_string_lossy().into_owned();
            let usage_file = root.join("cloud-usage.json").to_string_lossy().into_owned();
            let deliver_lock = root.join("ap-deliver.lock").to_string_lossy().into_owned();
            // Default wall clock: 2026-12-09T04:00:00Z
            let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_796_788_800);
            Self {
                root,
                clock: Instant::now(),
                wall,
                env: vec![
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("HOME".into(), "/root".into()),
                    ("USER".into(), "root".into()),
                    ("LOGNAME".into(), "root".into()),
                    ("SECRET_TOKEN".into(), "must-not-reach-tailscale".into()),
                    ("AP_CHECKS_LOG".into(), checks_log),
                    ("AP_CLOUD_USAGE_FILE".into(), usage_file),
                    ("AP_DELIVER_LOCK".into(), deliver_lock),
                ],
                calls: vec![],
                launches: vec![],
                gcloud_describe: Ok(r#"{"status":"TERMINATED"}"#.into()),
                gcloud_describe_seq: std::collections::VecDeque::new(),
                gcloud_start_ok: true,
                gcloud_resume_ok: true,
                pc_ping_ok: false,
                cloud_ping_fail_count: 0,
                cloud_pings_seen: 0,
                ssh_replies: std::collections::VecDeque::new(),
                local_ont_bytes: b"fake-ont-binary".to_vec(),
                local_ont_pin: pin.to_owned(),
                accepted_review: true,
                prior_cloud_attempts: vec![],
                start_install_hosts: vec![],
                start_install_params: vec![],
                close_install_outcomes: vec![],
                open_finding_params: vec![],
                credit_pools: BTreeMap::new(),
                held_hosts: std::collections::BTreeSet::new(),
            }
        }
        fn hosts_with_cloud(wait_seconds: u64) -> Hosts {
            Hosts {
                pc: Pc {
                    ssh: "apcheck@ap-checks".into(),
                    work: "/home/apcheck/work/ap-checks".into(),
                    busy_load: 1.0,
                    min_available_mb: 2048,
                    review_min_available_mb: 1000,
                    max_slots: 3,
                    cargo_jobs: 6,
                    slot_wait_seconds: 180,
                    max_authors: None,
                    stages: None,
                    windows: None,
                },
                cloud: Some(Cloud {
                    ssh: "apcheck@gce-checks".into(),
                    work: "/home/apcheck/work/ap-checks".into(),
                    busy_load: 1.0,
                    min_available_mb: 2048,
                    start: CloudStart {
                        project: "project-7a7ef156-6ea9-43dd-a46".into(),
                        zone: "asia-northeast3-a".into(),
                        instance: "gce-checks".into(),
                    },
                    wait_seconds,
                    monthly_hours: DEFAULT_CLOUD_MONTHLY_HOURS,
                }),
            }
        }
    }
    impl System for FakeCloudSys {
        fn call(&mut self, program: &str, argv: &[String], input: &Value, _ms: u64) -> Reply {
            self.calls.push((program.to_owned(), argv.to_vec()));
            if program == "gcloud" {
                if argv.get(2).map(String::as_str) == Some("describe") {
                    let next = self
                        .gcloud_describe_seq
                        .pop_front()
                        .unwrap_or_else(|| self.gcloud_describe.clone());
                    return match next {
                        Ok(out) => Ok(crate::host::Reply {
                            success: true,
                            exit: Some(0),
                            bytes: out.as_bytes().to_vec(),
                            stdout: out.as_bytes().to_vec(),
                        }),
                        Err(()) => Ok(crate::host::Reply {
                            success: false,
                            exit: Some(1),
                            bytes: b"describe failed".to_vec(),
                            stdout: vec![],
                        }),
                    };
                }
                if argv.get(2).map(String::as_str) == Some("start") {
                    return Ok(crate::host::Reply {
                        success: self.gcloud_start_ok,
                        exit: Some(if self.gcloud_start_ok { 0 } else { 1 }),
                        bytes: vec![],
                        stdout: vec![],
                    });
                }
                if argv.get(2).map(String::as_str) == Some("resume") {
                    return Ok(crate::host::Reply {
                        success: self.gcloud_resume_ok,
                        exit: Some(if self.gcloud_resume_ok { 0 } else { 1 }),
                        bytes: vec![],
                        stdout: vec![],
                    });
                }
            }
            if program.ends_with("/ont") && argv == ["--version"] {
                let line = format!("ont 0.1.0 {}\n", self.local_ont_pin);
                return Ok(crate::host::Reply {
                    success: true,
                    exit: Some(0),
                    bytes: line.as_bytes().to_vec(),
                    stdout: line.as_bytes().to_vec(),
                });
            }
            if program == "ont" {
                if argv == ["fn", "sql_check_host"] {
                    let host = input
                        .pointer("/parameters/host")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let holds = u64::from(self.held_hosts.contains(host));
                    let body = json!({
                        "function": "sql_check_host",
                        "answer": {
                            "host": host,
                            "declared": true,
                            "answers": true,
                            "free": true,
                            "active_holds": holds,
                            "admitted": holds == 0
                        }
                    })
                    .to_string()
                    .into_bytes();
                    return Ok(crate::host::Reply {
                        success: true,
                        exit: Some(0),
                        bytes: body.clone(),
                        stdout: body,
                    });
                }
                if argv.first().map(String::as_str) == Some("get") {
                    let key = input["id"]["native_key"].as_str().unwrap_or_default();
                    let body = match self.credit_pools.get(key) {
                        Some(fields) => {
                            let fields: serde_json::Map<String, Value> = fields
                                .as_object()
                                .into_iter()
                                .flatten()
                                .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                                .collect();
                            json!({"status": "ok", "result": {"objects": [{
                                "id": input["id"].clone(),
                                "head": "r1",
                                "observations": [{"revision": "r1", "fields": fields}]
                            }]}})
                        }
                        None => json!({"status": "refused", "code": "unavailable"}),
                    }
                    .to_string()
                    .into_bytes();
                    let found = self.credit_pools.contains_key(key);
                    return Ok(crate::host::Reply {
                        success: found,
                        exit: Some(if found { 0 } else { 2 }),
                        bytes: body.clone(),
                        stdout: body,
                    });
                }
                if argv.first().map(String::as_str) == Some("search") {
                    let clauses = input.pointer("/where/all").and_then(Value::as_array);
                    let is_running = clauses.is_some_and(|a| {
                        a.iter().any(|c| c == &json!({"eq": ["status", "running"]}))
                    });
                    let has_commit = clauses.is_some_and(|a| {
                        a.iter()
                            .any(|c| c.pointer("/eq/0").and_then(Value::as_str) == Some("commit"))
                    });
                    let mut objects = vec![];
                    if !is_running {
                        if !has_commit {
                            // Timer-limit search over all attempts of target `/usr/local/bin/ont`.
                            objects.extend(self.prior_cloud_attempts.clone());
                        } else if self.accepted_review {
                            objects.push(json!({
                                "id": crate::host::id("install", "local-1"),
                                "head": {
                                    "fields": {
                                        "host": {"value": crate::host::id("host", "local")},
                                        "status": {"value": "closed"},
                                        "outcome": {"value": "installed"},
                                        "started_at": {"value": "2026-12-09T01:00:00Z"},
                                        "closed_at": {"value": "2026-12-09T01:01:00Z"},
                                        "head": {"value": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
                                        "review": {"value": crate::host::id("review", "rev-1")},
                                        "reviews": {"value": [crate::host::id("review", "rev-1")]},
                                        "repository": {"value": "park-kyungchan/lifecycle-platform"},
                                    }
                                }
                            }));
                        }
                    }
                    let body = json!({
                        "status": "ok",
                        "result": {
                            "basis": {"qualified": true},
                            "objects": objects,
                            "continuation": null
                        }
                    })
                    .to_string()
                    .into_bytes();
                    return Ok(crate::host::Reply {
                        success: true,
                        exit: Some(0),
                        bytes: body.clone(),
                        stdout: body,
                    });
                }
                if argv.first().map(String::as_str) == Some("action") {
                    let action_type = input["action_type"].as_str().unwrap_or_default();
                    if action_type == "start_install" {
                        if let Some(h) = input
                            .pointer("/parameters/host/native_key")
                            .and_then(Value::as_str)
                        {
                            self.start_install_hosts.push(h.to_owned());
                        }
                        self.start_install_params.push(input["parameters"].clone());
                        let body = json!({
                            "status": "ok",
                            "result": {
                                "outcome": "applied",
                                "edits": [{
                                    "change": "initial",
                                    "id": crate::host::id("install", "cloud-inst-1")
                                }]
                            }
                        })
                        .to_string()
                        .into_bytes();
                        return Ok(crate::host::Reply {
                            success: true,
                            exit: Some(0),
                            bytes: body.clone(),
                            stdout: body,
                        });
                    }
                    if action_type == "close_install" {
                        if let Some(o) =
                            input.pointer("/parameters/outcome").and_then(Value::as_str)
                        {
                            self.close_install_outcomes.push(o.to_owned());
                        }
                        let body =
                            json!({"status": "ok", "result": {"outcome": "applied", "edits": []}})
                                .to_string()
                                .into_bytes();
                        return Ok(crate::host::Reply {
                            success: true,
                            exit: Some(0),
                            bytes: body.clone(),
                            stdout: body,
                        });
                    }
                    if action_type == "open_finding" {
                        self.open_finding_params.push(input["parameters"].clone());
                        let body = json!({
                            "status": "ok",
                            "result": {
                                "outcome": "applied",
                                "edits": [{
                                    "change": "initial",
                                    "id": input["parameters"]["finding"].clone()
                                }]
                            }
                        })
                        .to_string()
                        .into_bytes();
                        return Ok(crate::host::Reply {
                            success: true,
                            exit: Some(0),
                            bytes: body.clone(),
                            stdout: body,
                        });
                    }
                }
            }
            Err(fail("process_failed", program, Value::Null))
        }
        fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
            if path == "/usr/local/bin/ont" {
                return Ok(self.local_ont_bytes.clone());
            }
            if Path::new(path).starts_with(&self.root) {
                return fs::read(path);
            }
            Err(std::io::ErrorKind::NotFound.into())
        }
        fn environment(&self) -> Vec<(String, String)> {
            self.env.clone()
        }
        fn now(&self) -> Instant {
            self.clock
        }
        fn wall(&self) -> SystemTime {
            self.wall
        }
        fn pause(&mut self, duration: Duration) {
            if duration >= Duration::from_secs(1) {
                self.clock += duration;
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        fn launch(
            &mut self,
            argv: &[String],
            env: &[(String, String)],
            _cwd: &str,
            files: [File; 3],
        ) -> std::io::Result<Child> {
            // Verify TAILSCALE_ENV filter strips secrets before every tailscale call (R7).
            assert!(
                !env.iter().any(|(k, _)| k == "SECRET_TOKEN"),
                "secret leaked to tailscale env: {env:?}"
            );
            self.launches.push((argv.to_vec(), env.to_vec()));
            let [stdin, stdout, stderr] = files;
            let (exit, out) = if argv.get(1).map(String::as_str) == Some("ping") {
                let target = argv.last().map(String::as_str).unwrap_or("");
                if target == "ap-checks" {
                    (if self.pc_ping_ok { 0 } else { 1 }, String::new())
                } else {
                    self.cloud_pings_seen += 1;
                    let ok = self.cloud_pings_seen > self.cloud_ping_fail_count;
                    (if ok { 0 } else { 1 }, String::new())
                }
            } else {
                self.ssh_replies.pop_front().unwrap_or((1, String::new()))
            };
            Command::new("sh")
                .args([
                    "-c",
                    "printf '%s' \"$1\"; exit \"$2\"",
                    "sh",
                    &out,
                    &exit.to_string(),
                ])
                .env_clear()
                .stdin(stdin)
                .stdout(stdout)
                .stderr(stderr)
                .spawn()
        }
    }

    // spec: specs/ap/check.md#R35
    #[test]
    fn budget_floor_of_a_gcp_pool_keeps_the_cloud_host_asleep() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let place = |sys: &mut FakeCloudSys, timeout: u64| {
            let deadline = sys.now() + Duration::from_secs(timeout);
            place_hosts(
                sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: None,
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            )
        };
        let gcloud = |sys: &FakeCloudSys| sys.calls.iter().filter(|(p, _)| p == "gcloud").count();
        let gets = |sys: &FakeCloudSys| {
            sys.calls
                .iter()
                .filter(|(p, a)| p == "ont" && a.first().map(String::as_str) == Some("get"))
                .count()
        };
        let pool = |units: &str, floor: Value, expires: Option<&str>| {
            let mut v = json!({
                "provider": "gcp-vertex-ai",
                "pool_kind": "monthly_credit",
                "priority": 2,
                "remaining_units": units,
                "budget_floor_usd_micros": floor,
            });
            if let Some(at) = expires {
                v["expires_at"] = json!(at);
            }
            v
        };
        let with = |pools: &[(&str, Value)]| {
            let mut sys = FakeCloudSys::new("1111111111111111111111111111111111111111");
            for (k, v) in pools {
                sys.credit_pools.insert((*k).to_owned(), v.clone());
            }
            sys
        };

        // 7,500 KRW is 5 USD at the runner's rate: at the floor, no gcloud call and the reason names it.
        let mut sys = with(&[(
            "gcp-gdp-monthly",
            pool("KRW-7500 of 300000", json!(5_000_000), None),
        )]);
        assert_eq!(
            place(&mut sys, 2700),
            Place::Here("budget_floor gcp-gdp-monthly 5", None)
        );
        assert_eq!(gcloud(&sys), 0, "{:?}", sys.calls);
        assert_eq!(gets(&sys), 1);

        // The second pool under its floor, the first with none: named with a fractional floor.
        let mut sys = with(&[
            (
                "gcp-gdp-monthly",
                pool("KRW-150000 of 300000", Value::Null, None),
            ),
            (
                "gcp-free-trial",
                pool(
                    "KRW-100 of 400000",
                    json!(2_500_000),
                    Some("2027-03-09T00:00:00Z"),
                ),
            ),
        ]);
        assert_eq!(
            place(&mut sys, 2700),
            Place::Here("budget_floor gcp-free-trial 2.5", None)
        );
        assert_eq!((gcloud(&sys), gets(&sys)), (0, 2));

        // A negative or non-integer floor fails closed: no wake, the pool named.
        for bad in [json!(-1), json!(1.5), json!("5000000"), json!(true)] {
            let mut sys = with(&[("gcp-gdp-monthly", pool("KRW-150000 of 300000", bad, None))]);
            assert_eq!(
                place(&mut sys, 2700),
                Place::Here("floor_invalid gcp-gdp-monthly", None)
            );
            assert_eq!(gcloud(&sys), 0);
        }

        // Above the floor, no floor, an expired pool, a row that cannot be read (absent, another
        // currency, unknown units, an unparsable expiry) or no store at all: the wake goes on as before.
        let open = [
            vec![(
                "gcp-gdp-monthly",
                pool("KRW-7502 of 300000", json!(5_000_000), None),
            )],
            vec![(
                "gcp-gdp-monthly",
                pool("KRW-0 of 300000", Value::Null, None),
            )],
            vec![(
                "gcp-free-trial",
                pool(
                    "KRW-0 of 400000",
                    json!(9_000_000),
                    Some("2026-12-01T00:00:00Z"),
                ),
            )],
            vec![(
                "gcp-gdp-monthly",
                pool("USD-1 of 300", json!(5_000_000), None),
            )],
            vec![("gcp-gdp-monthly", pool("unknown", json!(5_000_000), None))],
            vec![(
                "gcp-gdp-monthly",
                pool("KRW-1 of 300000", json!(5_000_000), Some("soon")),
            )],
            vec![],
        ];
        for pools in open {
            let mut sys = with(&pools);
            let placed = place(&mut sys, 2700);
            assert!(
                !matches!(placed, Place::Here(r, _) if r.starts_with("budget_floor") || r.starts_with("floor_invalid")),
                "{pools:?}: {placed:?}"
            );
            assert!(gcloud(&sys) > 0, "{pools:?}: the wake must go on");
            assert_eq!(gets(&sys), 2);
        }

        // The refusals before it keep their order: a short timeout on a stopped VM reads no pool
        // and only describes the instance once (no start or resume).
        let mut sys = with(&[(
            "gcp-gdp-monthly",
            pool("KRW-0 of 300000", json!(5_000_000), None),
        )]);
        assert_eq!(place(&mut sys, 600), Place::Here("pc_unreachable", None));
        assert_eq!((gcloud(&sys), gets(&sys)), (1, 0));
        assert!(
            sys.calls
                .iter()
                .filter(|(p, _)| p == "gcloud")
                .all(|(_, a)| a.iter().any(|w| w == "describe")),
            "{:?}",
            sys.calls
        );
    }

    // spec: specs/ap/check.md#R35
    #[test]
    fn budget_floor_reads_krw_units_and_prints_usd() {
        assert_eq!(krw_remaining("KRW-7500 of 300000"), Some(7500));
        assert_eq!(krw_remaining("KRW-7500.9 of 300000.0"), Some(7500));
        for bad in [
            "USD-1 of 2",
            "KRW-1",
            "KRW- of 2",
            "KRW-1 of x",
            "KRW-1.of 2",
            "unknown",
        ] {
            assert_eq!(krw_remaining(bad), None, "{bad}");
        }
        assert_eq!(usd_text(5_000_000), "5");
        assert_eq!(usd_text(2_500_000), "2.5");
        assert_eq!(usd_text(1_234_567), "1.234567");
        assert_eq!(usd_text(10), "0.00001");
        assert_eq!(usd_text(0), "0");
        let a = interned("budget_floor x 1".to_owned());
        let b = interned("budget_floor x 1".to_owned());
        assert!(std::ptr::eq(a, b));
    }

    /// The PC's answer to a probe: `mb` available, its account's engine at `engine`.
    fn pc_probe(mb: u64, engine: &str) -> (i32, String) {
        (0, format!("12 0.10 {} \nont 0.1.0 {engine}\n", mb * 1024))
    }
    const OLD: &str = "0000000000000000000000000000000000000001";
    const NEW: &str = "1111111111111111111111111111111111111111";
    /// The world of the waiting tests: the PC answers, the cloud host runs, the worktree names `NEW`.
    fn answering_pc(replies: &[(i32, String)]) -> FakeCloudSys {
        let mut sys = FakeCloudSys::new(NEW);
        sys.pc_ping_ok = true;
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies.extend(replies.iter().cloned());
        sys
    }
    /// The placement of a call with `timeout`, the lines it says and the seconds it waits.
    fn placed_within(
        sys: &mut FakeCloudSys,
        slot_wait_seconds: u64,
        timeout: u64,
    ) -> (Place, Vec<String>, u64) {
        let mut hosts = FakeCloudSys::hosts_with_cloud(240);
        hosts.pc.slot_wait_seconds = slot_wait_seconds;
        let (scratch, begun, mut said) = (std::env::temp_dir(), sys.now(), vec![]);
        let place = place_hosts_noted(
            sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(NEW),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &json!({}),
                deadline: begun + Duration::from_secs(timeout),
                scratch: &scratch,
            },
            &mut |line| said.push(line.to_owned()),
        );
        (place, said, (sys.now() - begun).as_secs())
    }
    fn deliver_lock_held(sys: &FakeCloudSys) -> File {
        let lock = File::create(sys.root.join("ap-deliver.lock")).unwrap();
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
        lock
    }
    fn on_cloud_for(place: &Place) -> Option<&'static str> {
        match place {
            Place::Cloud { reason, .. } => Some(reason),
            _ => None,
        }
    }

    // spec: specs/ap/check.md#R19
    // spec: specs/ap/check.md#R44
    #[test]
    fn a_pc_at_the_old_engine_is_waited_for_while_a_delivery_runs() {
        let mut sys = answering_pc(&[pc_probe(8192, OLD), pc_probe(8192, NEW)]);
        let _delivery = deliver_lock_held(&sys);
        let (place, said, waited) = placed_within(&mut sys, 180, 2700);
        assert!(matches!(place, Place::Pc { .. }), "{place:?}");
        assert_eq!(
            said,
            ["check: waiting up to 180s for the pc (pc_engine_differs)"]
        );
        assert_eq!(waited, 5);
        // The delivery pushes; this call does not, and wakes nothing.
        assert!(sys.start_install_hosts.is_empty());
        assert!(sys.calls.iter().all(|(p, _)| p != "gcloud"));
    }

    // spec: specs/ap/check.md#R19
    // spec: specs/ap/deliver.md#R62
    #[test]
    fn a_pc_that_comes_back_at_the_old_engine_gets_the_new_one_before_the_call() {
        let mut sys = answering_pc(&[
            pc_probe(8192, OLD),
            (
                0,
                format!("SHA256 {}\nVERSION ont 0.1.0 {OLD}\n", "a".repeat(64)),
            ),
            (0, "RESULT installed ok -\n".into()),
            pc_probe(8192, NEW),
        ]);
        let (place, said, waited) = placed_within(&mut sys, 180, 2700);
        assert!(matches!(place, Place::Pc { .. }), "{place:?}");
        assert_eq!((said, waited), (vec![], 0));
        assert_eq!(sys.start_install_hosts, ["pc"]);
        assert_eq!(sys.close_install_outcomes, ["installed"]);
    }

    // spec: specs/ap/check.md#R44
    #[test]
    fn a_wait_for_the_pc_ends_at_its_bound_on_the_cloud_host() {
        // Looks at 0, 5 and 10 seconds, then the cloud host, with the PC's reason.
        let old = pc_probe(8192, OLD);
        let mut sys = answering_pc(&[old.clone(), old.clone(), old.clone(), pc_probe(8192, NEW)]);
        let _delivery = deliver_lock_held(&sys);
        let (place, said, waited) = placed_within(&mut sys, 10, 2700);
        assert_eq!(on_cloud_for(&place), Some("pc_engine_differs"), "{place:?}");
        assert_eq!((said.len(), waited), (1, 10), "{said:?}");
        // At most half of what is left of the timeout; too little is left to wake a cloud host.
        let mut sys = answering_pc(&[old.clone(), old.clone(), old]);
        let _delivery = deliver_lock_held(&sys);
        let (place, said, waited) = placed_within(&mut sys, 180, 8);
        assert!(
            matches!(place, Place::Here("pc_engine_differs", Some(_))),
            "{place:?}"
        );
        assert_eq!(
            (said[0].as_str(), waited),
            ("check: waiting up to 4s for the pc (pc_engine_differs)", 4)
        );
    }

    // spec: specs/ap/check.md#R44
    #[test]
    fn a_pc_short_of_memory_is_waited_for_and_then_the_cloud_host_takes_the_call() {
        let low = pc_probe(100, NEW);
        let mut sys = answering_pc(&[low.clone(), pc_probe(8192, NEW)]);
        let (place, said, waited) = placed_within(&mut sys, 180, 2700);
        assert!(matches!(place, Place::Pc { .. }), "{place:?}");
        assert_eq!(
            (said[0].as_str(), waited),
            ("check: waiting up to 180s for the pc (pc_memory_low)", 5)
        );
        let mut sys = answering_pc(&[low.clone(), low.clone(), pc_probe(8192, NEW)]);
        let (place, _, _) = placed_within(&mut sys, 5, 2700);
        assert_eq!(on_cloud_for(&place), Some("pc_memory_low"), "{place:?}");
        // Neither takes it: this host, with the PC's reason and readings, and the cloud's reason said.
        let mut sys = answering_pc(&[low]);
        sys.gcloud_describe = Err(());
        let (place, said, _) = placed_within(&mut sys, 0, 2700);
        assert!(
            matches!(&place, Place::Here("pc_memory_low", Some(p)) if p.available_mb() == 100),
            "{place:?}"
        );
        assert_eq!(said, ["check: cloud not used (cloud_start_failed)"]);
    }

    // spec: specs/ap/check.md#R19
    #[test]
    fn a_refused_push_to_the_pc_is_said_and_not_waited_for() {
        let mut sys = answering_pc(&[
            pc_probe(8192, OLD),
            (
                0,
                format!("SHA256 {}\nVERSION ont 0.1.0 {OLD}\n", "a".repeat(64)),
            ),
            pc_probe(8192, NEW),
        ]);
        sys.accepted_review = false;
        let (place, said, waited) = placed_within(&mut sys, 180, 2700);
        assert_eq!(on_cloud_for(&place), Some("pc_engine_differs"), "{place:?}");
        assert_eq!(
            said,
            ["check: pc engine sync refused (not_accepted: no_local_installed_attempt)"]
        );
        assert_eq!(waited, 0);
        assert!(sys.start_install_hosts.is_empty());
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_absent_from_policy_keeps_pc_unreachable_without_gcloud() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        // 1. Policy without `cloud` -> unchanged `pc_unreachable`, zero `gcloud` calls.
        let mut sys = FakeCloudSys::new(pin);
        let mut hosts = FakeCloudSys::hosts_with_cloud(240);
        hosts.cloud = None;
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: None,
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(p, Place::Here("pc_unreachable", None));
        assert!(sys.calls.iter().all(|(prog, _)| prog != "gcloud"));
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_pc_down_vm_stopped_starts_waits_and_places_on_cloud() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let head = "2222222222222222222222222222222222222222";
        let mut sys = FakeCloudSys::new(pin);
        sys.cloud_ping_fail_count = 2; // Fails twice while booting, then succeeds on 3rd ping.
        sys.ssh_replies
            .push_back((0, format!("12 0.25 25165824 \nont 0.1.0 {pin}\n{head}\n")));
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(
            p,
            Place::Cloud {
                probe: Probe {
                    cpus: 12,
                    load: "0.25".into(),
                    wsl_mb: 24576,
                    windows_mb: None,
                    windows_unknown: None,
                },
                pc_probe: None,
                head: Some(head.into()),
                reason: "pc_unreachable",
            }
        );
        assert_eq!(sys.cloud_pings_seen, 3);
        let gcloud_calls: Vec<&[String]> = sys
            .calls
            .iter()
            .filter(|(p, _)| p == "gcloud")
            .map(|(_, a)| a.as_slice())
            .collect();
        assert_eq!(gcloud_calls.len(), 3);
        assert_eq!(
            gcloud_calls[0],
            &[
                "compute",
                "instances",
                "describe",
                "gce-checks",
                "--zone",
                "asia-northeast3-a",
                "--project",
                "project-7a7ef156-6ea9-43dd-a46",
                "--format=json(status,lastStartTimestamp,lastStopTimestamp,lastSuspendedTimestamp)",
            ]
        );
        assert_eq!(
            gcloud_calls[1],
            &[
                "compute",
                "instances",
                "start",
                "gce-checks",
                "--zone",
                "asia-northeast3-a",
                "--project",
                "project-7a7ef156-6ea9-43dd-a46",
                "--quiet",
            ]
        );
        assert_eq!(gcloud_calls[2], gcloud_calls[0]);
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_already_running_skips_start_and_failures_return_reason_words() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(30);

        // Already RUNNING -> describe only, no start.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        assert!(matches!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(pin),
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                }
            ),
            Place::Cloud { .. }
        ));
        assert_eq!(
            sys.calls.iter().filter(|(p, _)| p == "gcloud").count(),
            1,
            "RUNNING VM must not call gcloud start"
        );

        // Start failure -> cloud_start_failed.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_start_ok = false;
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: None,
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                }
            ),
            Place::Here("cloud_start_failed", None)
        );

        // Wait timeout -> cloud_unreachable (virtual clock advances instantly).
        let mut sys = FakeCloudSys::new(pin);
        sys.cloud_ping_fail_count = usize::MAX;
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: None,
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                }
            ),
            Place::Here("cloud_unreachable", None)
        );

        // Busy cloud -> cloud_busy with probe readings kept.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, "12 12.00 25165824 \n\n".into()));
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: None,
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                }
            ),
            Place::Here(
                "cloud_busy",
                Some(Probe {
                    cpus: 12,
                    load: "12.00".into(),
                    wsl_mb: 24576,
                    windows_mb: None,
                    windows_unknown: None,
                })
            )
        );

        // Low memory cloud -> cloud_memory_low with probe readings kept.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, "12 0.10 1048576 \n\n".into()));
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: None,
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                }
            ),
            Place::Here(
                "cloud_memory_low",
                Some(Probe {
                    cpus: 12,
                    load: "0.10".into(),
                    wsl_mb: 1024,
                    windows_mb: None,
                    windows_unknown: None,
                })
            )
        );
    }

    // spec: specs/ap/check.md#R19
    // spec: specs/ap/deliver.md#R63
    // spec: specs/ap/deliver.md#R69
    #[test]
    fn cloud_engine_differs_runs_gated_push_then_places_or_falls_back_when_unaccepted() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let head = "2222222222222222222222222222222222222222";
        let hosts = FakeCloudSys::hosts_with_cloud(240);

        // 1. Accepted local install -> gated push succeeds (host "cloud") -> re-probe matches -> Place::Cloud.
        let mut sys = FakeCloudSys::new(new_pin);
        // Probe 1: old engine on cloud.
        sys.ssh_replies.push_back((
            0,
            format!("12 0.20 25165824 \nont 0.1.0 {old_pin}\n{head}\n"),
        ));
        // deliver::pc_probe_with: reports old binary.
        sys.ssh_replies.push_back((
            0,
            format!("SHA256 {}\nVERSION ont 0.1.0 {old_pin}\n", "a".repeat(64)),
        ));
        // deliver::PC_INSTALL_SCRIPT: reports installed.
        sys.ssh_replies.push_back((
            0,
            "RESULT installed ok /home/apcheck/.cargo/bin/ont.before-aaaaaaaaaaaa\n".into(),
        ));
        // Re-probe: now reports new_pin!
        sys.ssh_replies.push_back((
            0,
            format!("12 0.20 25165824 \nont 0.1.0 {new_pin}\n{head}\n"),
        ));
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(
            placed,
            Place::Cloud {
                probe: Probe {
                    cpus: 12,
                    load: "0.20".into(),
                    wsl_mb: 24576,
                    windows_mb: None,
                    windows_unknown: None,
                },
                pc_probe: None,
                head: Some(head.into()),
                reason: "pc_unreachable",
            }
        );
        assert_eq!(sys.start_install_hosts, vec!["cloud"]);
        assert_eq!(sys.close_install_outcomes, vec!["installed"]);

        // 2. No accepted local install -> review gate refuses push -> cloud_engine_differs with probe kept.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.accepted_review = false;
        sys.ssh_replies.push_back((
            0,
            format!("12 0.20 25165824 \nont 0.1.0 {old_pin}\n{head}\n"),
        ));
        sys.ssh_replies.push_back((
            0,
            format!("SHA256 {}\nVERSION ont 0.1.0 {old_pin}\n", "a".repeat(64)),
        ));
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(
            placed,
            Place::Here(
                "cloud_engine_differs",
                Some(Probe {
                    cpus: 12,
                    load: "0.20".into(),
                    wsl_mb: 24576,
                    windows_mb: None,
                    windows_unknown: None,
                })
            )
        );
        assert!(sys.start_install_hosts.is_empty());
    }

    fn describe_json(status: &str, start: Option<&str>, stop: Option<&str>) -> String {
        let mut obj = serde_json::Map::new();
        obj.insert("status".into(), json!(status));
        if let Some(s) = start {
            obj.insert("lastStartTimestamp".into(), json!(s));
        }
        if let Some(e) = stop {
            obj.insert("lastStopTimestamp".into(), json!(e));
        }
        Value::Object(obj).to_string()
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_rfc3339_and_month_boundary_splitting() {
        let z = parse_rfc3339_utc_secs("2026-12-31T20:00:00Z").unwrap();
        let pst = parse_rfc3339_utc_secs("2026-12-31T12:00:00.000-08:00").unwrap();
        let kst = parse_rfc3339_utc_secs("2027-01-01T05:00:00+09:00").unwrap();
        assert!((z - pst).abs() < 1e-6);
        assert!((z - kst).abs() < 1e-6);
        let frac = parse_rfc3339_utc_secs("2026-12-31T20:00:00.250Z").unwrap();
        assert!(((frac - z) - 0.25).abs() < 1e-6);
        assert!(parse_rfc3339_utc_secs("2024-02-29T12:00:00Z").is_some());
        assert!(parse_rfc3339_utc_secs("2025-02-29T12:00:00Z").is_none());
        assert!(parse_rfc3339_utc_secs("not-a-timestamp").is_none());

        // Span crossing 2026-12 -> 2027-01: 4 h in Dec, 6 h in Jan.
        let start = parse_rfc3339_utc_secs("2026-12-31T20:00:00Z").unwrap();
        let stop = parse_rfc3339_utc_secs("2027-01-01T06:00:00Z").unwrap();
        let (dec_s, dec_e) = utc_month_bounds("2026-12").unwrap();
        let (jan_s, jan_e) = utc_month_bounds("2027-01").unwrap();
        assert!((span_overlap_in_month(start, stop, dec_s, dec_e) - 14_400.0).abs() < 1e-6);
        assert!((span_overlap_in_month(start, stop, jan_s, jan_e) - 21_600.0).abs() < 1e-6);
    }

    // spec: specs/ap/check.md#R4
    // spec: specs/ap/check.md#R16
    #[test]
    fn cloud_budget_meters_closed_spans_dedups_splits_months_and_resets() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(pin);

        // Pre-seed cloud-usage.json with a Nov->Dec cross-month span (2 h in Dec) plus 32 closed
        // 3 h spans in Dec (= 98 h total in 2026-12).
        let mut spans = serde_json::Map::new();
        spans.insert(
            "2026-11-30T20:00:00Z".into(),
            json!("2026-12-01T02:00:00Z"), // 4 h Nov (ignored) + 2 h Dec
        );
        let base_dec = 1_796_083_200_u64; // 2026-12-01T00:00:00Z
        for i in 0..32_u64 {
            let s = stamp(UNIX_EPOCH + Duration::from_secs(base_dec + 86_400 + i * 14_400));
            let e =
                stamp(UNIX_EPOCH + Duration::from_secs(base_dec + 86_400 + i * 14_400 + 10_800));
            spans.insert(s, json!(e));
        }
        let usage_path = sys.root.join("cloud-usage.json");
        fs::write(&usage_path, json!({ "spans": spans }).to_string()).unwrap();

        // Next describe reports a new closed 3 h span (98 + 3 = 101 h >= 100 h cap):
        // must stop BEFORE calling `gcloud start` and open ONE act finding.
        let s33 = "2026-12-09T00:00:00-00:00";
        let e33 = "2026-12-09T03:00:00Z";
        sys.gcloud_describe = Ok(describe_json("TERMINATED", Some(s33), Some(e33)));
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(p, Place::Here("cloud_budget", None));
        let gcloud_verbs: Vec<&str> = sys
            .calls
            .iter()
            .filter(|(prog, _)| prog == "gcloud")
            .filter_map(|(_, a)| a.get(2).map(String::as_str))
            .collect();
        assert_eq!(gcloud_verbs, vec!["describe"], "must not start VM past cap");
        assert_eq!(sys.open_finding_params.len(), 1);
        assert_eq!(
            sys.open_finding_params[0]["finding"]["native_key"],
            "cloud-budget-2026-12"
        );
        assert_eq!(sys.open_finding_params[0]["severity"], "act");
        assert_eq!(sys.open_finding_params[0]["kind"], "incident");

        // Second call in the same month: pre-describe closed sum already >= 100 h ->
        // cloud_budget with ZERO additional gcloud calls and no second finding.
        let before_calls = sys.calls.len();
        let deadline = sys.now() + Duration::from_secs(2700);
        let p2 = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(p2, Place::Here("cloud_budget", None));
        assert!(
            sys.calls[before_calls..]
                .iter()
                .all(|(prog, _)| prog != "gcloud"),
            "already-exceeded closed spans must skip gcloud"
        );
        assert_eq!(sys.open_finding_params.len(), 1);

        // Next UTC calendar month (2027-01): a span crossing Dec 31 -> Jan 1 counts only its Jan
        // portion (2 h), so budget resets and cloud wakes normally; repeated describe with the
        // same lastStartTimestamp never double-counts the span.
        sys.wall = UNIX_EPOCH + Duration::from_secs(1_798_761_600 + 10_800); // 2027-01-01T03:00:00Z
        sys.gcloud_describe = Ok(describe_json(
            "TERMINATED",
            Some("2026-12-31T20:00:00Z"),
            Some("2027-01-01T02:00:00Z"),
        ));
        sys.ssh_replies
            .push_back((0, format!("12 0.15 25165824 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let p3 = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(p3, Place::Cloud { .. }), "{p3:?}");
        // Same describe a second time -> still exactly 2.0 h in 2027-01 (deduplicated by lastStartTimestamp).
        sys.ssh_replies
            .push_back((0, format!("12 0.15 25165824 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let p4 = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(p4, Place::Cloud { .. }), "{p4:?}");
        let usage: Value = serde_json::from_slice(&fs::read(&usage_path).unwrap()).unwrap();
        assert_eq!(usage["month"], "2027-01");
        assert!(
            (usage["total_hours"].as_f64().unwrap() - 2.0).abs() < 1e-6,
            "{usage}"
        );
    }

    // spec: specs/ap/check.md#R4
    // Review N1 failing input A: PC off for a week, a check every 15 min (~8 min each) so the
    // VM never hits its 10-minute idle stop and stays RUNNING continuously. The cap must fire at
    // 100.0 real VM-hours (call 400), not after ~187 VM-hours on day 8.
    #[test]
    fn cloud_budget_failing_input_a_continuous_running_vm_caps_at_100_real_hours() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(pin);
        let t0 = UNIX_EPOCH + Duration::from_secs(1_796_083_200); // 2026-12-01T00:00:00Z
        let t0_stamp = stamp(t0);
        sys.wall = t0;
        sys.gcloud_describe = Ok(describe_json("TERMINATED", None, None));

        let mut on_cloud = 0usize;
        let mut first_budget_call = None;
        for i in 0..420usize {
            if i == 1 {
                // VM started on call 0 and stays RUNNING continuously across 15-minute intervals.
                sys.gcloud_describe = Ok(describe_json("RUNNING", Some(&t0_stamp), None));
            }
            if i == 402 {
                // After cap stops routing to cloud, VM idle-stops 10 minutes after last check.
                let stop_stamp = stamp(t0 + Duration::from_secs(100 * 3600 + 600));
                sys.gcloud_describe = Ok(describe_json(
                    "TERMINATED",
                    Some(&t0_stamp),
                    Some(&stop_stamp),
                ));
            }
            sys.ssh_replies
                .push_back((0, format!("12 0.15 25165824 \nont 0.1.0 {pin}\n")));
            let deadline = sys.now() + Duration::from_secs(2700);
            let p = place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(pin),
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            );
            match p {
                Place::Cloud { .. } => on_cloud += 1,
                Place::Here("cloud_budget", None) => {
                    sys.ssh_replies.clear();
                    first_budget_call.get_or_insert(i);
                }
                other => panic!("call {i}: unexpected {other:?}"),
            }
            sys.clock += Duration::from_secs(900);
            sys.wall += Duration::from_secs(900);
        }
        // Calls 0..=399 span 0h00m..=99h45m (< 100h); call 400 is at exactly 100h00m -> cloud_budget!
        assert_eq!(on_cloud, 400);
        assert_eq!(first_budget_call, Some(400));
        assert_eq!(sys.open_finding_params.len(), 1);
        let usage: Value =
            serde_json::from_slice(&fs::read(sys.root.join("cloud-usage.json")).unwrap()).unwrap();
        assert!(
            usage["total_hours"].as_f64().unwrap() >= 100.0,
            "closed span must persist >= 100 h: {usage}"
        );
        // Once the closed span (>= 100 h) is recorded at call 402, calls 403..420 do zero gcloud calls.
        let before = sys.calls.len();
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(pin),
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            ),
            Place::Here("cloud_budget", None)
        );
        assert!(sys.calls[before..].iter().all(|(p, _)| p != "gcloud"));
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_usage_flock_prevents_lost_updates_under_concurrency() {
        let dir = std::env::temp_dir().join(format!("ap-check-usage-flock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let usage_path = dir.join("cloud-usage.json").to_string_lossy().into_owned();
        let base = 1_796_083_200_u64; // 2026-12-01T00:00:00Z
        let wall = UNIX_EPOCH + Duration::from_secs(base + 10 * 86_400);

        let mut handles = Vec::new();
        for t in 0..8_u64 {
            let path = usage_path.clone();
            handles.push(std::thread::spawn(move || {
                for j in 0..5_u64 {
                    let idx = t * 10 + j;
                    let start = stamp(UNIX_EPOCH + Duration::from_secs(base + idx * 7200));
                    let stop = stamp(UNIX_EPOCH + Duration::from_secs(base + idx * 7200 + 3600));
                    let desc = InstanceDescribe {
                        status: "TERMINATED".into(),
                        last_start: Some(start),
                        last_stop: Some(stop),
                        last_suspended: None,
                    };
                    let _ = record_cloud_describe(&path, wall, &desc);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let u = load_cloud_usage_file(&usage_path);
        assert_eq!(
            u.spans.len(),
            40,
            "all 40 concurrent spans must be preserved"
        );
        assert!((u.month_closed_seconds("2026-12") - 40.0 * 3600.0).abs() < 1e-6);
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R4
    // spec: specs/ap/check.md#R19
    // Review N1 failing input B (reused from /tmp/gce-r2-repro.patch): after a cloud push at
    // `new_pin` ends `failed_restored`, repeated calls with the PC off and VM stopped must
    // NOT wake the VM (zero `gcloud start`/`resume` calls) and return `cloud_engine_differs`.
    #[test]
    fn cloud_suppressed_pin_never_wakes_stopped_vm_failing_input_b() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("TERMINATED", None, None));
        sys.prior_cloud_attempts.push(json!({
            "id": crate::host::id("install", "cloud-prev-fail"),
            "head": {"fields": {
                "host": {"value": crate::host::id("host", "cloud")},
                "kind": {"value": "forward"},
                "commit": {"value": new_pin},
                "status": {"value": "closed"},
                "outcome": {"value": "failed_restored"},
                "started_at": {"value": "2026-12-09T02:00:00Z"},
            }}
        }));
        let mut starts = 0usize;
        for _ in 0..48 {
            let before = sys.calls.len();
            let deadline = sys.now() + Duration::from_secs(2700);
            let p = place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(new_pin),
                    repository: "park-kyungchan/lifecycle-platform",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            );
            assert_eq!(p, Place::Here("cloud_engine_differs", None));
            starts += sys.calls[before..]
                .iter()
                .filter(|(prog, a)| {
                    prog == "gcloud"
                        && matches!(a.get(2).map(String::as_str), Some("start" | "resume"))
                })
                .count();
            sys.clock += Duration::from_secs(900);
            sys.wall += Duration::from_secs(900);
        }
        assert_eq!(starts, 0, "suppressed pin must never wake the stopped VM");

        // Also holds when SUSPENDED (no gcloud resume).
        sys.gcloud_describe = Ok(describe_json("SUSPENDED", None, None));
        let before = sys.calls.len();
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(new_pin),
                    repository: "park-kyungchan/lifecycle-platform",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            ),
            Place::Here("cloud_engine_differs", None)
        );
        assert!(
            sys.calls[before..].iter().all(|(prog, a)| {
                prog != "gcloud"
                    || !matches!(a.get(2).map(String::as_str), Some("start" | "resume"))
            }),
            "suppressed pin must not resume a SUSPENDED VM"
        );

        // Moving the worktree to a different pin (`old_pin`) while the newest ended cloud attempt
        // failed (`failed_restored`) must ALSO skip waking the stopped VM (timer limits over all
        // host attempts, R4/R19).
        sys.gcloud_describe = Ok(describe_json("TERMINATED", None, None));
        let before = sys.calls.len();
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts_noted(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(old_pin),
                    repository: "park-kyungchan/lifecycle-platform",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
                &mut |line| notes.push(line.to_owned()),
            ),
            Place::Here("cloud_engine_differs", None)
        );
        assert!(
            sys.calls[before..].iter().all(|(prog, a)| {
                prog != "gcloud"
                    || !matches!(a.get(2).map(String::as_str), Some("start" | "resume"))
            }),
            "moved pin must not wake stopped VM while host is suppressed"
        );
        assert_eq!(
            notes,
            vec!["check: cloud engine sync refused (pre_wake: suppressed)"]
        );

        // `held_by_rollback` on the host also skips waking a stopped VM without starting it.
        sys.prior_cloud_attempts.push(json!({
            "id": crate::host::id("install", "cloud-rollback"),
            "head": {"fields": {
                "host": {"value": crate::host::id("host", "cloud")},
                "kind": {"value": "rollback"},
                "commit": {"value": old_pin},
                "status": {"value": "closed"},
                "outcome": {"value": "installed"},
                "started_at": {"value": "2026-12-09T02:30:00Z"},
            }}
        }));
        let before = sys.calls.len();
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        assert_eq!(
            place_hosts_noted(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(new_pin),
                    repository: "park-kyungchan/lifecycle-platform",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
                &mut |line| notes.push(line.to_owned()),
            ),
            Place::Here("cloud_engine_differs", None)
        );
        assert!(
            sys.calls[before..].iter().all(|(prog, a)| {
                prog != "gcloud"
                    || !matches!(a.get(2).map(String::as_str), Some("start" | "resume"))
            }),
            "held_by_rollback must not wake stopped VM"
        );
        assert_eq!(
            notes,
            vec!["check: cloud engine sync refused (pre_wake: held_by_rollback)"]
        );

        // Once a newer `installed` attempt for `new_pin` clears suppression, `new_pin` wakes again
        // (because the VM is already at `new_pin`) and a brand-new pin wakes normally too.
        sys.prior_cloud_attempts.push(json!({
            "id": crate::host::id("install", "cloud-lead-ok"),
            "head": {"fields": {
                "host": {"value": crate::host::id("host", "cloud")},
                "kind": {"value": "forward"},
                "commit": {"value": new_pin},
                "status": {"value": "closed"},
                "outcome": {"value": "installed"},
                "started_at": {"value": "2026-12-09T03:00:00Z"},
            }}
        }));
        sys.ssh_replies
            .push_back((0, format!("12 0.15 25165824 \nont 0.1.0 {new_pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        assert!(matches!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(new_pin),
                    repository: "park-kyungchan/lifecycle-platform",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            ),
            Place::Cloud { .. }
        ));
        let next_pin = "2222222222222222222222222222222222222222";
        sys.ssh_replies
            .push_back((0, format!("12 0.15 25165824 \nont 0.1.0 {next_pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        assert!(matches!(
            place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(next_pin),
                    repository: "park-kyungchan/lifecycle-platform",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            ),
            Place::Cloud { .. }
        ));
    }

    // spec: specs/ap/deliver.md#R62
    // spec: specs/ap/check.md#R19
    #[test]
    fn cloud_engine_push_respects_deliver_lock_and_skips_when_busy() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, format!("12 0.20 25165824 \nont 0.1.0 {old_pin}\n")));

        // Hold the deliver lock exclusively so ap check cannot push or reconcile running attempts.
        let lock_path = sys.root.join("ap-deliver.lock");
        let held = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        rustix::fs::flock(&held, rustix::fs::FlockOperation::NonBlockingLockExclusive).unwrap();

        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(
            placed,
            Place::Here("cloud_engine_differs", Some(_))
        ));
        // The `sql_check_host` hold check (R4) and `credit_pool` reads (R35) come before any wake;
        // nothing else reaches the store.
        assert!(
            sys.calls.iter().all(|(p, a)| p != "ont"
                || a.first().map(String::as_str) == Some("get")
                || *a == ["fn", "sql_check_host"]),
            "busy deliver lock must skip all store/reconcile/push calls: {:?}",
            sys.calls
        );
        drop(held);
    }

    // spec: specs/ap/deliver.md#R41
    // spec: specs/ap/deliver.md#R62
    // spec: specs/ap/check.md#R19
    #[test]
    fn cloud_engine_push_enforces_timer_limits_and_uses_timer_by() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);

        // 1. A prior cloud `failed_restored` attempt suppresses automatic ap check pushes.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.prior_cloud_attempts.push(json!({
            "id": crate::host::id("install", "cloud-prev-fail"),
            "head": {
                "fields": {
                    "host": {"value": crate::host::id("host", "cloud")},
                    "kind": {"value": "forward"},
                    "commit": {"value": new_pin},
                    "status": {"value": "closed"},
                    "outcome": {"value": "failed_restored"},
                    "started_at": {"value": "2026-12-09T02:00:00Z"},
                }
            }
        }));
        sys.ssh_replies
            .push_back((0, format!("12 0.20 25165824 \nont 0.1.0 {old_pin}\n")));
        sys.ssh_replies.push_back((
            0,
            format!("SHA256 {}\nVERSION ont 0.1.0 {old_pin}\n", "a".repeat(64)),
        ));
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(
            placed,
            Place::Here("cloud_engine_differs", Some(_))
        ));
        assert!(
            sys.start_install_hosts.is_empty(),
            "suppressed push must not start a new install attempt"
        );

        // 2. When not suppressed, start_install uses automatic `timer:ap-check` `by` (no Lead override).
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, format!("12 0.20 25165824 \nont 0.1.0 {old_pin}\n")));
        sys.ssh_replies.push_back((
            0,
            format!("SHA256 {}\nVERSION ont 0.1.0 {old_pin}\n", "a".repeat(64)),
        ));
        sys.ssh_replies.push_back((
            0,
            "RESULT installed ok /home/apcheck/.cargo/bin/ont.before-aaaaaaaaaaaa\n".into(),
        ));
        sys.ssh_replies
            .push_back((0, format!("12 0.20 25165824 \nont 0.1.0 {new_pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(placed, Place::Cloud { .. }), "{placed:?}");
        assert_eq!(sys.start_install_params.len(), 1);
        assert_eq!(sys.start_install_params[0]["by"], "timer:ap-check");
        assert!(sys.start_install_params[0].get("reason").is_none());
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_wake_requires_wait_seconds_plus_post_wake_and_run_reserve() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);

        // Timeout < wait_seconds + 150 + 600 (= 990 s) -> describes once, does not wake a stopped
        // VM, and returns pc_unreachable.
        for secs in [200_u64, 840, 989] {
            let mut sys = FakeCloudSys::new(pin);
            let deadline = sys.now() + Duration::from_secs(secs);
            let p = place_hosts(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(pin),
                    repository: "o/r",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
            );
            assert_eq!(p, Place::Here("pc_unreachable", None), "timeout={secs}");
            let gcalls: Vec<_> = sys
                .calls
                .iter()
                .filter(|(prog, _)| prog == "gcloud")
                .collect();
            assert_eq!(gcalls.len(), 1, "short timeout {secs}: {gcalls:?}");
            assert!(
                gcalls[0].1.iter().any(|w| w == "describe"),
                "short timeout {secs} must only describe: {gcalls:?}"
            );
        }

        // Timeout 990 s (== wait_seconds + 750) -> wakes VM and places on cloud, and even if boot
        // uses the full 240 s + worst-case probe/push/re-probe (135 s), >= 600 s remain.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {pin}\n")));
        let t0 = sys.now();
        let deadline = t0 + Duration::from_secs(990);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(p, Place::Cloud { .. }), "{p:?}");

        // Slow boot that exhausts all 240 s of wait_seconds leaves >= 750 s (>= 600 s + 150 s setup).
        let mut sys = FakeCloudSys::new(pin);
        sys.cloud_ping_fail_count = usize::MAX;
        let t0 = sys.now();
        let deadline = t0 + Duration::from_secs(990);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        let left = deadline.saturating_duration_since(sys.now());
        assert!(
            left >= Duration::from_secs(
                CLOUD_POST_WAKE_RESERVE_SECONDS + CLOUD_RUN_RESERVE_SECONDS
            ),
            "left {left:?}"
        );
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn r4_short_timeout_running_ping_fails_without_retry() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.cloud_ping_fail_count = usize::MAX;
        let deadline = sys.now() + Duration::from_secs(600);
        let mut notes = vec![];
        let p = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "example/repo",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        let gcloud_calls: Vec<_> = sys
            .calls
            .iter()
            .filter(|(prog, _)| prog == "gcloud")
            .map(|(_, a)| a.get(2).cloned().unwrap_or_default())
            .collect();
        let cloud_ssh_calls = sys
            .launches
            .iter()
            .filter(|(a, _)| {
                a.get(1).map(String::as_str) == Some("ssh")
                    && a.iter().any(|w| w.ends_with("@gce-checks"))
            })
            .count();
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        assert_eq!(
            notes,
            vec!["check: cloud unreachable (stage ping, 0s since wake)"]
        );
        assert_eq!(gcloud_calls, vec!["describe"]);
        assert_eq!(sys.cloud_pings_seen, 1);
        assert_eq!(cloud_ssh_calls, 0);
        assert!(sys.start_install_hosts.is_empty());
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn r4_short_timeout_running_probe_fails_without_retry() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        let deadline = sys.now() + Duration::from_secs(600);
        let mut notes = vec![];
        let p = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "example/repo",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        let gcloud_calls: Vec<_> = sys
            .calls
            .iter()
            .filter(|(prog, _)| prog == "gcloud")
            .map(|(_, a)| a.get(2).cloned().unwrap_or_default())
            .collect();
        let cloud_ssh_calls = sys
            .launches
            .iter()
            .filter(|(a, _)| {
                a.get(1).map(String::as_str) == Some("ssh")
                    && a.iter().any(|w| w.ends_with("@gce-checks"))
            })
            .count();
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        assert_eq!(
            notes,
            vec!["check: cloud unreachable (stage probe, 0s since wake)"]
        );
        assert_eq!(gcloud_calls, vec!["describe"]);
        assert_eq!(sys.cloud_pings_seen, 1);
        assert_eq!(cloud_ssh_calls, 1);
        assert!(sys.start_install_hosts.is_empty());
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn r4_short_timeout_running_engine_differs_skips_push() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        for (held, pc_reason) in [(false, "pc_unreachable"), (true, "pc_held")] {
            let mut sys = FakeCloudSys::new(new_pin);
            if held {
                sys.held_hosts.insert("pc".into());
            }
            sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
            sys.ssh_replies
                .push_back((0, format!("8 0.10 12582912 \nont 0.1.0 {old_pin}\n")));
            let deadline = sys.now() + Duration::from_secs(600);
            let mut notes = vec![];
            let p = place_hosts_noted(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(new_pin),
                    repository: "example/repo",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
                &mut |line| notes.push(line.to_owned()),
            );
            let gcloud_calls: Vec<_> = sys
                .calls
                .iter()
                .filter(|(prog, _)| prog == "gcloud")
                .map(|(_, a)| a.get(2).cloned().unwrap_or_default())
                .collect();
            let cloud_ssh_calls = sys
                .launches
                .iter()
                .filter(|(a, _)| {
                    a.get(1).map(String::as_str) == Some("ssh")
                        && a.iter().any(|w| w.ends_with("@gce-checks"))
                })
                .count();
            assert_eq!(p, Place::Here(pc_reason, None), "held={held}");
            assert_eq!(
                notes,
                vec!["check: cloud not used (short_timeout)"],
                "held={held}"
            );
            assert_eq!(gcloud_calls, vec!["describe"], "held={held}");
            assert_eq!(sys.cloud_pings_seen, 1, "held={held}");
            assert_eq!(cloud_ssh_calls, 1, "held={held}");
            assert!(sys.start_install_hosts.is_empty(), "held={held}");
        }
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn r4_short_timeout_passed_deadline_skips_describe() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        for (held, pc_reason) in [(false, "pc_unreachable"), (true, "pc_held")] {
            let mut sys = FakeCloudSys::new(new_pin);
            if held {
                sys.held_hosts.insert("pc".into());
            }
            sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
            let deadline = sys.now();
            let mut notes = vec![];
            let p = place_hosts_noted(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(new_pin),
                    repository: "example/repo",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
                &mut |line| notes.push(line.to_owned()),
            );
            let gcloud_calls: Vec<_> = sys
                .calls
                .iter()
                .filter(|(prog, _)| prog == "gcloud")
                .map(|(_, a)| a.get(2).cloned().unwrap_or_default())
                .collect();
            let cloud_ssh_calls = sys
                .launches
                .iter()
                .filter(|(a, _)| {
                    a.get(1).map(String::as_str) == Some("ssh")
                        && a.iter().any(|w| w.ends_with("@gce-checks"))
                })
                .count();
            assert_eq!(p, Place::Here(pc_reason, None), "held={held}");
            assert_eq!(
                notes,
                vec!["check: cloud not used (short_timeout)"],
                "held={held}"
            );
            assert!(gcloud_calls.is_empty(), "held={held}");
            assert_eq!(sys.cloud_pings_seen, 0, "held={held}");
            assert_eq!(cloud_ssh_calls, 0, "held={held}");
            assert!(sys.start_install_hosts.is_empty(), "held={held}");
        }
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn r4_short_timeout_describe_fails_uses_pc_reason() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        for (held, pc_reason) in [(false, "pc_unreachable"), (true, "pc_held")] {
            let mut sys = FakeCloudSys::new(new_pin);
            if held {
                sys.held_hosts.insert("pc".into());
            }
            sys.gcloud_describe = Err(());
            let deadline = sys.now() + Duration::from_secs(600);
            let mut notes = vec![];
            let p = place_hosts_noted(
                &mut sys,
                &hosts,
                &Placement {
                    key: "0123456789abcdef",
                    pin: Some(new_pin),
                    repository: "example/repo",
                    store_req: &store_req,
                    deadline,
                    scratch: &scratch,
                },
                &mut |line| notes.push(line.to_owned()),
            );
            let gcloud_calls: Vec<_> = sys
                .calls
                .iter()
                .filter(|(prog, _)| prog == "gcloud")
                .map(|(_, a)| a.get(2).cloned().unwrap_or_default())
                .collect();
            let cloud_ssh_calls = sys
                .launches
                .iter()
                .filter(|(a, _)| {
                    a.get(1).map(String::as_str) == Some("ssh")
                        && a.iter().any(|w| w.ends_with("@gce-checks"))
                })
                .count();
            assert_eq!(p, Place::Here(pc_reason, None), "held={held}");
            assert_eq!(
                notes,
                vec!["check: cloud not used (short_timeout)"],
                "held={held}"
            );
            assert_eq!(gcloud_calls, vec!["describe"], "held={held}");
            assert_eq!(sys.cloud_pings_seen, 0, "held={held}");
            assert_eq!(cloud_ssh_calls, 0, "held={held}");
            assert!(sys.start_install_hosts.is_empty(), "held={held}");
        }
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn r4_short_timeout_open_span_past_monthly_cap_returns_cloud_budget() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let new_pin = "1111111111111111111111111111111111111111";
        let mut hosts = FakeCloudSys::hosts_with_cloud(240);
        hosts.cloud.as_mut().unwrap().monthly_hours = 1;
        let mut sys = FakeCloudSys::new(new_pin);
        // Default wall is 2026-12-09T04:00:00Z; open span of 2h exceeds 1h cap with no closed spans.
        sys.gcloud_describe =
            Ok(r#"{"status":"RUNNING","lastStartTimestamp":"2026-12-09T02:00:00Z"}"#.into());
        let deadline = sys.now() + Duration::from_secs(600);
        let mut notes = vec![];
        let p = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "example/repo",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        let gcloud_calls: Vec<_> = sys
            .calls
            .iter()
            .filter(|(prog, _)| prog == "gcloud")
            .map(|(_, a)| a.get(2).cloned().unwrap_or_default())
            .collect();
        let cloud_ssh_calls = sys
            .launches
            .iter()
            .filter(|(a, _)| {
                a.get(1).map(String::as_str) == Some("ssh")
                    && a.iter().any(|w| w.ends_with("@gce-checks"))
            })
            .count();
        assert_eq!(p, Place::Here("cloud_budget", None));
        assert_eq!(gcloud_calls, vec!["describe"]);
        assert_eq!(sys.cloud_pings_seen, 0);
        assert_eq!(cloud_ssh_calls, 0);
        assert!(
            !notes.iter().any(|l| l.contains("short_timeout")),
            "{notes:?}"
        );
        assert_eq!(sys.open_finding_params.len(), 1);
        assert_eq!(
            sys.open_finding_params[0]["finding"]["native_key"],
            "cloud-budget-2026-12"
        );
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_is_not_used_while_the_pc_answers() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let mut sys = FakeCloudSys::new(pin);
        sys.pc_ping_ok = true;
        sys.ssh_replies
            .push_back((0, "22 0.50 16777216 \n\n".into()));
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: None,
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(p, Place::Pc { .. }), "{p:?}");
        assert!(sys.calls.iter().all(|(prog, _)| prog != "gcloud"));
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_handles_stopping_by_waiting_and_suspended_by_resuming() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);

        // 1. STOPPING -> STOPPING -> TERMINATED: waits out STOPPING, then calls `start`.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe_seq
            .push_back(Ok(r#"{"status":"STOPPING"}"#.into()));
        sys.gcloud_describe_seq
            .push_back(Ok(r#"{"status":"STOPPING"}"#.into()));
        sys.gcloud_describe_seq
            .push_back(Ok(r#"{"status":"TERMINATED"}"#.into()));
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(p, Place::Cloud { .. }), "{p:?}");
        let verbs: Vec<&str> = sys
            .calls
            .iter()
            .filter(|(prog, _)| prog == "gcloud")
            .filter_map(|(_, a)| a.get(2).map(String::as_str))
            .collect();
        assert_eq!(
            verbs,
            vec!["describe", "describe", "describe", "start", "describe"]
        );

        // 2. SUSPENDED -> calls `resume` (not `start`) and re-describes.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe = Ok(r#"{"status":"SUSPENDED"}"#.into());
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(p, Place::Cloud { .. }), "{p:?}");
        let verbs: Vec<&str> = sys
            .calls
            .iter()
            .filter(|(prog, _)| prog == "gcloud")
            .filter_map(|(_, a)| a.get(2).map(String::as_str))
            .collect();
        assert_eq!(verbs, vec!["describe", "resume", "describe"]);
    }

    // spec: specs/ap/check.md#R19
    #[test]
    fn cloud_engine_push_unreachable_reports_cloud_unreachable() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        // First probe reports old engine; push's probe SSH fails (exit 255 -> unreachable).
        sys.ssh_replies
            .push_back((0, format!("12 0.20 25165824 \nont 0.1.0 {old_pin}\n")));
        sys.ssh_replies.push_back((255, String::new()));
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(placed, Place::Here("cloud_unreachable", None));
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_probe_retries_within_wait_seconds_after_early_ping() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(60);

        // 1. Ping succeeds immediately, first two SSH probes fail while SSH finishes booting,
        // third succeeds within `wait_seconds` -> Place::Cloud.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe_seq
            .push_back(Ok(describe_json("TERMINATED", None, None)));
        sys.gcloud_describe_seq.push_back(Ok(describe_json(
            "RUNNING",
            Some("2026-12-09T05:46:25Z"),
            None,
        )));
        sys.ssh_replies.push_back((255, String::new()));
        sys.ssh_replies.push_back((255, String::new()));
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(placed, Place::Cloud { .. }), "{placed:?}");
        let ssh_calls = sys
            .launches
            .iter()
            .filter(|(a, _)| a.get(1).map(String::as_str) == Some("ssh"))
            .count();
        assert_eq!(ssh_calls, 3, "probe must retry after early ping");

        // 2. If SSH probe keeps failing until `wait_seconds` expires -> cloud_unreachable.
        let mut sys = FakeCloudSys::new(pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", Some("2026-12-09T05:46:25Z"), None));
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(placed, Place::Here("cloud_unreachable", None));
    }

    // spec: specs/ap/check.md#R19
    #[test]
    fn cloud_engine_sync_refusal_reasons_are_emitted_as_one_line_notes() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(60);

        // 1. Review gate refusal -> `not_accepted: no_local_installed_attempt`.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.accepted_review = false;
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {old_pin}\n")));
        sys.ssh_replies.push_back((0, "ABSENT\n".into()));
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert!(matches!(
            placed,
            Place::Here("cloud_engine_differs", Some(_))
        ));
        assert_eq!(
            notes,
            vec!["check: cloud engine sync refused (not_accepted: no_local_installed_attempt)"]
        );

        // 2. Deliver lock busy -> `deliver_lock_busy`.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {old_pin}\n")));
        let held = crate::deliver::take_deliver_lock(&sys.env).expect("lock held");
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        drop(held);
        assert!(matches!(
            placed,
            Place::Here("cloud_engine_differs", Some(_))
        ));
        assert_eq!(
            notes,
            [
                "check: waiting up to 60s for the cloud (cloud_engine_differs)",
                "check: cloud engine sync refused (deliver_lock_busy)"
            ]
        );
        // The delivery that holds the lock renews the cloud host while the call waits.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.ssh_replies
            .extend([pc_probe(8192, old_pin), pc_probe(8192, new_pin)]);
        let _held = crate::deliver::take_deliver_lock(&sys.env).expect("lock held");
        let (place, said, waited) = placed_within(&mut sys, 180, 2700);
        assert_eq!(on_cloud_for(&place), Some("pc_unreachable"), "{place:?}");
        assert_eq!((said.len(), waited), (1, 5), "{said:?}");

        // 3. Push installed, but re-probe still sees no `ont` -> `reprobe_mismatch`.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.accepted_review = true;
        sys.ssh_replies
            .push_back((0, "12 0.10 25165824 \n\n".into())); // initial probe: no ont
        sys.ssh_replies.push_back((0, "ABSENT\n".into())); // push probe
        sys.ssh_replies
            .push_back((0, "RESULT installed ok\n".into())); // push install ok
        sys.ssh_replies
            .push_back((0, "12 0.10 25165824 \n\n".into())); // reprobe: still none
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert!(matches!(
            placed,
            Place::Here("cloud_engine_differs", Some(_))
        ));
        assert_eq!(
            notes,
            vec![format!(
                "check: cloud engine sync refused (reprobe_mismatch: expected {new_pin}, got none)"
            )]
        );
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_usage_records_open_start_after_wake_and_closes_across_idle_stop_and_manual_start() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(60);
        let mut sys = FakeCloudSys::new(pin);
        let usage_path = sys.root.join("cloud-usage.json");
        let usage_str = usage_path.to_string_lossy().into_owned();

        // Seed the earlier 03:03-03:18 closed span.
        fs::write(
            &usage_path,
            json!({
                "spans": {
                    "2026-12-09T03:03:55Z": "2026-12-09T03:18:53Z"
                }
            })
            .to_string(),
        )
        .unwrap();

        // 1. At 05:46:20Z, ap check wakes the stopped VM, re-describes RUNNING with
        // lastStartTimestamp 05:46:25Z, then ping times out -> cloud_unreachable fallback.
        sys.wall = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T05:46:25Z").unwrap() as u64);
        sys.gcloud_describe_seq.push_back(Ok(describe_json(
            "TERMINATED",
            Some("2026-12-09T03:03:55Z"),
            Some("2026-12-09T03:18:53Z"),
        )));
        sys.gcloud_describe_seq.push_back(Ok(describe_json(
            "RUNNING",
            Some("2026-12-09T05:46:25Z"),
            Some("2026-12-09T03:18:53Z"),
        )));
        sys.cloud_ping_fail_count = usize::MAX;
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        let u1 = load_cloud_usage_file(&usage_str);
        assert_eq!(
            u1.open_start.as_deref(),
            Some("2026-12-09T05:46:25Z"),
            "open_start must be persisted right after wake even on cloud_unreachable fallback"
        );

        // 2. VM idle-stops at 06:10:52Z (never described), then is started manually at 06:18:09Z.
        // At 06:20:49Z, next describe sees RUNNING with lastStart 06:18:09Z and lastStop 06:10:52Z.
        sys.wall = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T06:20:49Z").unwrap() as u64);
        sys.cloud_ping_fail_count = 0;
        sys.gcloud_describe = Ok(describe_json(
            "RUNNING",
            Some("2026-12-09T06:18:09Z"),
            Some("2026-12-09T06:10:52Z"),
        ));
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let p2 = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert!(matches!(p2, Place::Cloud { .. }), "{p2:?}");
        let u2 = load_cloud_usage_file(&usage_str);
        assert_eq!(
            u2.spans.get("2026-12-09T05:46:25Z").map(String::as_str),
            Some("2026-12-09T06:10:52Z"),
            "05:46:25Z-06:10:52Z run must be closed and preserved: {:?}",
            u2.spans
        );
        assert_eq!(u2.open_start.as_deref(), Some("2026-12-09T06:18:09Z"));

        // 3. When a newer start arrives without a usable stop timestamp after open_start, close
        // the prior open_start at the new start so the run is still counted.
        let desc_no_stop = InstanceDescribe {
            status: "RUNNING".into(),
            last_start: Some("2026-12-09T07:00:00Z".into()),
            last_stop: Some("2026-12-09T06:10:52Z".into()),
            last_suspended: None,
        };
        let wall3 = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T07:05:00Z").unwrap() as u64);
        let _ = record_cloud_describe(&usage_str, wall3, &desc_no_stop);
        let u3 = load_cloud_usage_file(&usage_str);
        assert_eq!(
            u3.spans.get("2026-12-09T06:18:09Z").map(String::as_str),
            Some("2026-12-09T07:00:00Z")
        );

        // 4. When a newer run has already TERMINATED before the next describe, close the old
        // open_start at the new start (avoiding overlap) AND close the newer run at its stop.
        let desc_newer_stopped = InstanceDescribe {
            status: "TERMINATED".into(),
            last_start: Some("2026-12-09T08:00:00Z".into()),
            last_stop: Some("2026-12-09T08:20:00Z".into()),
            last_suspended: None,
        };
        let wall4 = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T08:25:00Z").unwrap() as u64);
        let _ = record_cloud_describe(&usage_str, wall4, &desc_newer_stopped);
        let u4 = load_cloud_usage_file(&usage_str);
        assert_eq!(
            u4.spans.get("2026-12-09T07:00:00Z").map(String::as_str),
            Some("2026-12-09T08:00:00Z")
        );
        assert_eq!(
            u4.spans.get("2026-12-09T08:00:00Z").map(String::as_str),
            Some("2026-12-09T08:20:00Z")
        );
        assert_eq!(u4.open_start, None);
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn cloud_usage_counts_suspended_runs_via_last_suspended_timestamp() {
        let dir = std::env::temp_dir().join(format!("ap-check-suspend-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let usage_path = dir.join("cloud-usage.json").to_string_lossy().into_owned();

        // 1. VM running since 10:00:00Z.
        let running = parse_instance_describe(
            r#"{"status":"RUNNING","lastStartTimestamp":"2026-12-09T10:00:00Z","lastStopTimestamp":"2026-12-09T08:00:00Z"}"#,
        )
        .unwrap();
        let w1 = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T11:00:00Z").unwrap() as u64);
        let s1 = record_cloud_describe(&usage_path, w1, &running);
        assert!((s1.open_seconds - 3600.0).abs() < 1e-6);

        // 2. VM is suspended at 12:30:00Z: lastStopTimestamp is still 08:00:00Z (< start), while
        // lastSuspendedTimestamp is 12:30:00Z -> must record the 2.5 h span.
        let suspended = parse_instance_describe(
            r#"{"status":"SUSPENDED","lastStartTimestamp":"2026-12-09T10:00:00Z","lastStopTimestamp":"2026-12-09T08:00:00Z","lastSuspendedTimestamp":"2026-12-09T12:30:00Z"}"#,
        )
        .unwrap();
        let w2 = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T13:00:00Z").unwrap() as u64);
        let s2 = record_cloud_describe(&usage_path, w2, &suspended);
        assert!(
            (s2.closed_seconds - 9000.0).abs() < 1e-6,
            "got {}",
            s2.closed_seconds
        );
        assert_eq!(s2.open_seconds, 0.0);
        let u = load_cloud_usage_file(&usage_path);
        assert_eq!(
            u.spans.get("2026-12-09T10:00:00Z").map(String::as_str),
            Some("2026-12-09T12:30:00Z")
        );
        assert_eq!(u.open_start, None);
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R8
    // spec: specs/ap/check.md#R19
    #[test]
    fn r8_r19_probe_and_pc_script_find_cargo_bin_without_profile_path() {
        let dir = std::env::temp_dir().join(format!("ap-check-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cargo_bin = dir.join(".cargo/bin");
        fs::create_dir_all(&cargo_bin).unwrap();
        let pin = "e3c39c05a016b340f1a0834e06173bc07aac494c";
        let ont_path = cargo_bin.join("ont");
        fs::write(&ont_path, format!("#!/bin/sh\necho 'ont 0.1.0 {pin}'\n")).unwrap();
        fs::set_permissions(&ont_path, fs::Permissions::from_mode(0o755)).unwrap();
        let cargo_path = cargo_bin.join("cargo");
        fs::write(&cargo_path, "#!/bin/sh\necho fake-cargo\n").unwrap();
        fs::set_permissions(&cargo_path, fs::Permissions::from_mode(0o755)).unwrap();
        // Write a .profile that intentionally does NOT add ~/.cargo/bin to PATH.
        fs::write(dir.join(".profile"), "# no cargo path\n").unwrap();

        // 1. PROBE must still find `ont` in `$HOME/.cargo/bin`.
        let out = Command::new("bash")
            .args(["-c", PROBE, "ap-check-probe", "/nonexistent-repo"])
            .env_clear()
            .env("HOME", &dir)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let ans = probe_answer(&String::from_utf8_lossy(&out.stdout)).expect("probe answer");
        assert_eq!(ans.engine.as_deref(), Some(pin));

        // 2. pc.sh preamble must prepend `$HOME/.cargo/bin` so `cargo` is found.
        let preamble: String = PC_SCRIPT
            .lines()
            .skip_while(|l| !l.contains("$HOME/.profile"))
            .take(5)
            .collect::<Vec<_>>()
            .join("\n");
        let check_script = format!("{preamble}\ncommand -v cargo\n");
        let out2 = Command::new("bash")
            .args(["-c", &check_script])
            .env_clear()
            .env("HOME", &dir)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(out2.status.success(), "{out2:?}");
        assert_eq!(
            String::from_utf8_lossy(&out2.stdout).trim(),
            cargo_path.to_string_lossy()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R4
    // Review R1 finding 1 (blocking): when the post-start describe fails, `open_start` is saved
    // at wall time W > real `lastStartTimestamp` S. A later describe with `lastStartTimestamp` S
    // <= W is the same run and must NOT close W->E alongside S->E.
    #[test]
    fn cloud_usage_wall_fallback_open_start_never_double_counts_same_run() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let mut sys = FakeCloudSys::new(pin);
        let usage_str = sys
            .root
            .join("cloud-usage.json")
            .to_string_lossy()
            .into_owned();
        sys.wall = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T05:46:50Z").unwrap() as u64);
        sys.gcloud_describe_seq.push_back(Ok(describe_json(
            "TERMINATED",
            Some("2026-12-09T03:03:55Z"),
            Some("2026-12-09T03:18:53Z"),
        )));
        sys.gcloud_describe_seq.push_back(Err(())); // post-start describe fails once
        sys.cloud_ping_fail_count = usize::MAX;
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
        );
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        let u1 = load_cloud_usage_file(&usage_str);
        assert_eq!(u1.open_start.as_deref(), Some("2026-12-09T05:46:50Z"));

        // Next describe at 07:00Z shows TERMINATED with real lastStart 05:46:25Z (< W) and
        // lastStop 06:10:52Z. Must record ONLY 03:03:55->03:18:53 and 05:46:25->06:10:52.
        let wall_stop = UNIX_EPOCH
            + Duration::from_secs(parse_rfc3339_utc_secs("2026-12-09T07:00:00Z").unwrap() as u64);
        let desc = InstanceDescribe {
            status: "TERMINATED".into(),
            last_start: Some("2026-12-09T05:46:25Z".into()),
            last_stop: Some("2026-12-09T06:10:52Z".into()),
            last_suspended: None,
        };
        let snap = record_cloud_describe(&usage_str, wall_stop, &desc);
        let u2 = load_cloud_usage_file(&usage_str);
        assert_eq!(u2.open_start, None);
        assert_eq!(u2.spans.len(), 2, "must not double-count: {:?}", u2.spans);
        assert_eq!(
            u2.spans.get("2026-12-09T03:03:55Z").map(String::as_str),
            Some("2026-12-09T03:18:53Z")
        );
        assert_eq!(
            u2.spans.get("2026-12-09T05:46:25Z").map(String::as_str),
            Some("2026-12-09T06:10:52Z")
        );
        let expected = (parse_rfc3339_utc_secs("2026-12-09T06:10:52Z").unwrap()
            - parse_rfc3339_utc_secs("2026-12-09T05:46:25Z").unwrap())
            + (parse_rfc3339_utc_secs("2026-12-09T03:18:53Z").unwrap()
                - parse_rfc3339_utc_secs("2026-12-09T03:03:55Z").unwrap());
        assert!(
            (snap.closed_seconds - expected).abs() < 1e-6,
            "expected {expected}s, got {}s",
            snap.closed_seconds
        );
    }

    // spec: specs/ap/check.md#R4
    // Review R1 finding 2: closing an old `open_start` against a later start after an unobserved
    // gap must be capped at `open_start + CLOUD_MAX_RUN_SECONDS` (3 h hard stop + 10 min idle
    // stop = 11,400 s), never counting stopped days as uptime.
    #[test]
    fn cloud_usage_bounds_unobserved_gap_to_max_single_run() {
        let sys = FakeCloudSys::new("1111111111111111111111111111111111111111");
        let usage_str = sys
            .root
            .join("cloud-usage.json")
            .to_string_lossy()
            .into_owned();
        let at =
            |t: &str| UNIX_EPOCH + Duration::from_secs(parse_rfc3339_utc_secs(t).unwrap() as u64);

        // 1. Describe sees VM RUNNING from 12-09 05:46:25Z, then VM idle-stops unobserved.
        let d1 = InstanceDescribe {
            status: "RUNNING".into(),
            last_start: Some("2026-12-09T05:46:25Z".into()),
            last_stop: None,
            last_suspended: None,
        };
        let _ = record_cloud_describe(&usage_str, at("2026-12-09T05:47:00Z"), &d1);

        // 2. Two days later a manual 10-minute run (12-11 06:00 -> 06:10); next describe sees it
        // TERMINATED. First span must close at 12-09 05:46:25 + 3h10m = 12-09 08:56:25Z, NOT
        // 12-11 06:00:00Z.
        let d2 = InstanceDescribe {
            status: "TERMINATED".into(),
            last_start: Some("2026-12-11T06:00:00Z".into()),
            last_stop: Some("2026-12-11T06:10:00Z".into()),
            last_suspended: None,
        };
        let snap = record_cloud_describe(&usage_str, at("2026-12-11T07:00:00Z"), &d2);
        let u = load_cloud_usage_file(&usage_str);
        assert_eq!(u.open_start, None);
        assert_eq!(
            u.spans.get("2026-12-09T05:46:25Z").map(String::as_str),
            Some("2026-12-09T08:56:25Z"),
            "unobserved gap must be bounded to CLOUD_MAX_RUN_SECONDS (3h10m): {:?}",
            u.spans
        );
        assert_eq!(
            u.spans.get("2026-12-11T06:00:00Z").map(String::as_str),
            Some("2026-12-11T06:10:00Z")
        );
        let expected = CLOUD_MAX_RUN_SECONDS as f64 + 600.0;
        assert!(
            (snap.closed_seconds - expected).abs() < 1e-6,
            "expected {expected}s, got {}s",
            snap.closed_seconds
        );

        // 3. Intermediate-stop long gap (lastStop lies between open_start and new_start, but
        // > open_start + CLOUD_MAX_RUN_SECONDS) is also capped at open_start + 3h10m.
        let d3 = InstanceDescribe {
            status: "RUNNING".into(),
            last_start: Some("2026-12-12T01:00:00Z".into()),
            last_stop: Some("2026-12-11T06:10:00Z".into()),
            last_suspended: None,
        };
        let _ = record_cloud_describe(&usage_str, at("2026-12-12T01:01:00Z"), &d3);
        let d4 = InstanceDescribe {
            status: "RUNNING".into(),
            last_start: Some("2026-12-14T09:00:00Z".into()),
            last_stop: Some("2026-12-13T10:00:00Z".into()),
            last_suspended: None,
        };
        let _ = record_cloud_describe(&usage_str, at("2026-12-14T09:05:00Z"), &d4);
        let u2 = load_cloud_usage_file(&usage_str);
        assert_eq!(
            u2.spans.get("2026-12-12T01:00:00Z").map(String::as_str),
            Some("2026-12-12T04:10:00Z"),
            "intermediate stop > 3h10m must also be capped: {:?}",
            u2.spans
        );
    }

    // spec: specs/ap/check.md#R4
    // spec: specs/ap/check.md#R19
    // Review R1 finding 3: pre-wake suppression applies ONLY when a push would be needed. When
    // the newest ended cloud attempt left the VM at the requested pin (e.g. `failed_restored` to
    // P1 after a failed push of P2), the stopped VM must still wake and run without pushing.
    #[test]
    fn cloud_prewake_allows_wake_when_newest_ended_attempt_left_vm_at_pin() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let p1 = "1111111111111111111111111111111111111111";
        let p2 = "2222222222222222222222222222222222222222";
        let hosts = FakeCloudSys::hosts_with_cloud(240);

        // 1. Cloud attempts: installed P1 (02:00Z), then failed_restored P2 (from P1, to P1, 03:00Z).
        // Worktree is back at P1 -> VM already holds P1, so it MUST wake and place on cloud.
        let mut sys = FakeCloudSys::new(p1);
        sys.gcloud_describe_seq
            .push_back(Ok(describe_json("TERMINATED", None, None)));
        sys.gcloud_describe = Ok(describe_json("RUNNING", Some("2026-12-09T04:00:00Z"), None));
        sys.prior_cloud_attempts.push(json!({
            "id": crate::host::id("install", "c1"),
            "head": {"fields": {
                "host": {"value": crate::host::id("host", "cloud")},
                "kind": {"value": "forward"},
                "commit": {"value": p1},
                "status": {"value": "closed"},
                "outcome": {"value": "installed"},
                "started_at": {"value": "2026-12-09T02:00:00Z"},
            }}
        }));
        sys.prior_cloud_attempts.push(json!({
            "id": crate::host::id("install", "c2"),
            "head": {"fields": {
                "host": {"value": crate::host::id("host", "cloud")},
                "kind": {"value": "forward"},
                "commit": {"value": p2},
                "from": {"value": p1},
                "status": {"value": "closed"},
                "outcome": {"value": "failed_restored"},
                "to": {"value": p1},
                "started_at": {"value": "2026-12-09T03:00:00Z"},
            }}
        }));
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {p1}\n")));
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(p1),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert!(matches!(placed, Place::Cloud { .. }), "{placed:?}");
        assert!(
            sys.calls
                .iter()
                .any(|(prog, a)| prog == "gcloud" && a.get(2).map(String::as_str) == Some("start")),
            "stopped VM already at P1 must wake"
        );
        assert!(
            sys.start_install_hosts.is_empty(),
            "no push should be attempted when VM already holds P1"
        );
        assert!(notes.is_empty(), "unexpected notes: {notes:?}");

        // 2. With the exact same history, requesting P2 (which WOULD need a push) still skips
        // waking the stopped VM with `pre_wake: suppressed`.
        sys.gcloud_describe_seq
            .push_back(Ok(describe_json("TERMINATED", None, None)));
        let before = sys.calls.len();
        let mut notes2 = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let placed2 = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(p2),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes2.push(line.to_owned()),
        );
        assert_eq!(placed2, Place::Here("cloud_engine_differs", None));
        assert!(
            sys.calls[before..]
                .iter()
                .all(|(prog, a)| prog != "gcloud" || a.get(2).map(String::as_str) != Some("start")),
            "requesting P2 must stay suppressed before wake"
        );
        assert_eq!(
            notes2,
            vec!["check: cloud engine sync refused (pre_wake: suppressed)"]
        );
    }

    // spec: specs/ap/check.md#R4
    // spec: specs/ap/check.md#R19
    // Review R1 finding 4: every `cloud_unreachable` fallback emits one stderr note naming the
    // stage (`ping`, `probe`, `push`, `reprobe`) and seconds since wake.
    #[test]
    fn cloud_unreachable_emits_stage_and_elapsed_seconds_note() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(60);

        // 1. Ping stage timeout.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.cloud_ping_fail_count = usize::MAX;
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        assert_eq!(
            notes,
            vec!["check: cloud unreachable (stage ping, 60s since wake)"]
        );

        // 2. Probe stage timeout after ping succeeds.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        assert_eq!(
            notes,
            vec!["check: cloud unreachable (stage probe, 60s since wake)"]
        );

        // 3. Push stage unreachable.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {old_pin}\n")));
        sys.ssh_replies.push_back((255, String::new())); // push probe unreachable
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        assert_eq!(
            notes,
            vec!["check: cloud unreachable (stage push, 0s since wake)"]
        );

        // 4. Reprobe stage unreachable after push installs.
        let mut sys = FakeCloudSys::new(new_pin);
        sys.gcloud_describe = Ok(describe_json("RUNNING", None, None));
        sys.ssh_replies
            .push_back((0, format!("12 0.10 25165824 \nont 0.1.0 {old_pin}\n")));
        sys.ssh_replies.push_back((0, "ABSENT\n".into())); // push probe
        sys.ssh_replies
            .push_back((0, "RESULT installed ok\n".into())); // push install
        sys.ssh_replies.push_back((255, String::new())); // reprobe fails
        let mut notes = vec![];
        let deadline = sys.now() + Duration::from_secs(2700);
        let p = place_hosts_noted(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(new_pin),
                repository: "park-kyungchan/lifecycle-platform",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert_eq!(p, Place::Here("cloud_unreachable", None));
        assert_eq!(
            notes,
            vec!["check: cloud unreachable (stage reprobe, 0s since wake)"]
        );
    }

    // spec: specs/ap/check.md#R8
    // spec: specs/ap/check.md#R19
    // Review R1 finding 5: if an older `ont` sits earlier on PATH, probe/reprobe and pc.sh must
    // still read `~/.cargo/bin/ont` first (matching the fixed path `DEFAULT_CLOUD_ONT` that push
    // writes), even when `~/.profile` appended `~/.cargo/bin` at the end of PATH.
    #[test]
    fn r8_r19_probe_and_pc_script_prefer_cargo_bin_over_earlier_path_ont() {
        let dir = std::env::temp_dir().join(format!("ap-check-path-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sys_bin = dir.join("sysbin");
        let cargo_bin = dir.join(".cargo/bin");
        fs::create_dir_all(&sys_bin).unwrap();
        fs::create_dir_all(&cargo_bin).unwrap();

        let old_pin = "0000000000000000000000000000000000000001";
        let new_pin = "e3c39c05a016b340f1a0834e06173bc07aac494c";
        let sys_ont = sys_bin.join("ont");
        fs::write(&sys_ont, format!("#!/bin/sh\necho 'ont 0.1.0 {old_pin}'\n")).unwrap();
        fs::set_permissions(&sys_ont, fs::Permissions::from_mode(0o755)).unwrap();
        let cargo_ont = cargo_bin.join("ont");
        fs::write(
            &cargo_ont,
            format!("#!/bin/sh\necho 'ont 0.1.0 {new_pin}'\n"),
        )
        .unwrap();
        fs::set_permissions(&cargo_ont, fs::Permissions::from_mode(0o755)).unwrap();

        let base_path = format!("{}:/usr/bin:/bin", sys_bin.display());
        let preamble: String = PC_SCRIPT
            .lines()
            .skip_while(|l| !l.contains("$HOME/.profile"))
            .take(5)
            .collect::<Vec<_>>()
            .join("\n");
        let check_ont = format!("{preamble}\ncommand -v ont\n");

        for profile in [
            "# no cargo bin in profile\n",
            "PATH=\"$PATH:$HOME/.cargo/bin\"\n",
        ] {
            fs::write(dir.join(".profile"), profile).unwrap();

            let out = Command::new("bash")
                .args(["-c", PROBE, "ap-check-probe", "/nonexistent-repo"])
                .env_clear()
                .env("HOME", &dir)
                .env("PATH", &base_path)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            let ans = probe_answer(&String::from_utf8_lossy(&out.stdout)).expect("probe answer");
            assert_eq!(
                ans.engine.as_deref(),
                Some(new_pin),
                "PROBE must prefer ~/.cargo/bin/ont over earlier PATH ont (profile: {profile:?})"
            );

            let out2 = Command::new("bash")
                .args(["-c", &check_ont])
                .env_clear()
                .env("HOME", &dir)
                .env("PATH", &base_path)
                .output()
                .unwrap();
            assert!(out2.status.success(), "{out2:?}");
            assert_eq!(
                String::from_utf8_lossy(&out2.stdout).trim(),
                cargo_ont.to_string_lossy(),
                "pc.sh must prefer ~/.cargo/bin/ont over earlier PATH ont (profile: {profile:?})"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R15
    #[test]
    fn the_names_of_failed_tests_are_read_wherever_the_streams_split_them() {
        let text = b"test a::x ... FAILED\r\nFAIL: t (m.C.t)\ntest a::x ... FAILED\nERROR: \n\
                     FAIL \ntest b ... ok\nFAIL script\ntest c ... FAILED";
        let want = ["a::x", "t (m.C.t)", "script", "c"];
        for cut in 0..=text.len() {
            let names = Collector::default();
            names.feed(OUT, &text[..cut]);
            names.feed(OUT, &text[cut..]);
            // The streams alternate: the other one holds nothing.
            names.feed(ERR, b"");
            assert_eq!(names.of(1), None, "{cut}: not read to the end");
            names.end(OUT);
            names.end(ERR);
            assert_eq!(names.of(1), Some(want.map(str::to_owned).to_vec()), "{cut}");
            assert_eq!(names.of(0), Some(vec![]), "{cut}");
        }
    }

    // spec: specs/ap/check.md#R15
    #[test]
    fn a_failed_read_leaves_the_names_unknown_and_a_long_line_is_read_by_its_ends() {
        let names = Collector::default();
        names.feed(OUT, b"test a ... FAILED\n");
        names.end(OUT);
        names.end(ERR);
        names.fail();
        assert_eq!(names.of(2), None);
        assert_eq!(names.of(0), Some(vec![]));

        let long = format!(
            "test {} ... FAILED\nFAIL: {}\n",
            "x".repeat(5000),
            "y".repeat(5000)
        );
        let names = Collector::default();
        for chunk in long.as_bytes().chunks(7) {
            names.feed(ERR, chunk);
        }
        names.end(OUT);
        names.end(ERR);
        assert_eq!(names.of(1), Some(vec!["x".repeat(300), "y".repeat(300)]));
        // A long line that is no failed-test line names nothing.
        let names = Collector::default();
        names.feed(
            OUT,
            format!("test {} ... ok\n", "x".repeat(5000)).as_bytes(),
        );
        names.end(OUT);
        names.end(ERR);
        assert_eq!(names.of(1), Some(vec![]));
    }

    #[test]
    fn command_scope_and_verify_ready_in_log_cases() {
        let s = |xs: &[&str]| xs.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert_eq!(command_scope(&s(&["./check"])), "full");
        assert_eq!(command_scope(&s(&["./check", "all"])), "full");
        assert_eq!(command_scope(&s(&["./check", "test"])), "full");
        assert_eq!(
            command_scope(&s(&["./check", "python", "--jobs", "4"])),
            "resolved"
        );
        assert_eq!(
            command_scope(&s(&["./check", "python", "--part", "1/2"])),
            "filtered"
        );
        assert_eq!(
            command_scope(&s(&["./check", "python", "--jobs", "4", "--part", "1/2"])),
            "filtered"
        );
        assert_eq!(
            command_scope(&s(&["./check", "python", "--part", "1/2", "--jobs", "4"])),
            "filtered"
        );
        assert_eq!(command_scope(&s(&["./check", "shell"])), "filtered");
        assert_eq!(command_scope(&s(&["./check", "lint"])), "resolved");
        assert_eq!(
            command_scope(&s(&["./check", "test", "--shard", "check"])),
            "filtered"
        );
        assert_eq!(
            command_scope(&s(&["cargo", "test", "-p", "ap", "--lib"])),
            "filtered"
        );

        let repo = "park-kyungchan/lifecycle-platform";
        let head = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let legacy =
            json!({"repository": repo, "head": head, "scope": "full", "exit": 0}).to_string();
        assert_eq!(
            verify_ready_in_log(&legacy, repo, head),
            Err("no_clean_passing_check")
        );
        let dirty =
            json!({"repository": repo, "head": head, "dirty": true, "scope": "full", "exit": 0})
                .to_string();
        assert_eq!(
            verify_ready_in_log(&dirty, repo, head),
            Err("no_clean_passing_check")
        );
        let filtered = json!({"repository": repo, "head": head, "dirty": false, "scope": "filtered", "exit": 0}).to_string();
        assert_eq!(
            verify_ready_in_log(&filtered, repo, head),
            Err("no_clean_passing_check")
        );
        let part_row = json!({"repository": repo, "head": head, "dirty": false, "scope": command_scope(&s(&["./check", "python", "--part", "1/2"])), "exit": 0}).to_string();
        assert_eq!(
            verify_ready_in_log(&part_row, repo, head),
            Err("no_clean_passing_check")
        );
        let bad_hr = json!({"repository": repo, "head": head, "head_reported": 123, "dirty": false, "scope": "full", "exit": 0}).to_string();
        assert_eq!(
            verify_ready_in_log(&bad_hr, repo, head),
            Err("no_clean_passing_check")
        );
        let mismatch = json!({"repository": repo, "head": head, "head_reported": other, "dirty": false, "scope": "full", "exit": 0}).to_string();
        assert_eq!(
            verify_ready_in_log(&mismatch, repo, head),
            Err("no_clean_passing_check")
        );
        let resolved = json!({"repository": repo, "head": head, "dirty": false, "scope": "resolved", "exit": 0}).to_string();
        assert_eq!(verify_ready_in_log(&resolved, repo, head), Ok("resolved"));
        let full = json!({"repository": repo, "head": head, "head_reported": head, "dirty": false, "scope": "full", "exit": 0}).to_string();
        assert_eq!(
            verify_ready_in_log(&format!("{resolved}\n{full}"), repo, head),
            Ok("full")
        );
    }

    #[test]
    fn capture_provenance_leaves_index_untouched() {
        let dir = std::env::temp_dir().join(format!("ap-check-prov-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        fs::write(dir.join("a.txt"), "one\n").unwrap();
        run_git(&["add", "a.txt"]);
        run_git(&["commit", "-q", "-m", "init"]);
        let ctx = Ctx::own();
        let (dirty0, tree0) = capture_provenance(&ctx, dir.to_str().unwrap());
        assert_eq!((dirty0, tree0), (false, None));
        let idx_before = fs::read(dir.join(".git/index")).unwrap();
        // Hidden untracked files config must not hide dirty worktrees from provenance.
        run_git(&["config", "status.showUntrackedFiles", "no"]);
        fs::write(dir.join("untracked.txt"), "two\n").unwrap();
        let (dirty1, tree1) = capture_provenance(&ctx, dir.to_str().unwrap());
        assert!(dirty1);
        assert!(tree1.as_deref().is_some_and(is_hex));
        let idx_after = fs::read(dir.join(".git/index")).unwrap();
        assert_eq!(idx_before, idx_after, "real .git/index must stay untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R4
    // spec: specs/ap/check.md#R44
    #[test]
    fn r4_r44_holds_on_pc_route_to_cloud_and_hold_on_cloud_blocks_wake() {
        // PC held and cloud free: skips PC ping and places on cloud with reason `pc_held`.
        let mut sys = FakeCloudSys::new(NEW);
        sys.held_hosts.insert("pc".into());
        sys.pc_ping_ok = true;
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies.push_back((
            0,
            format!("8 0.50 16777216 \nont 0.1.0 {NEW}\nref: refs/heads/main\n"),
        ));
        let (place, notes, _) = placed_within(&mut sys, 0, 1200);
        assert_eq!(on_cloud_for(&place), Some("pc_held"), "{place:?} {notes:?}");
        assert!(
            !sys.calls
                .iter()
                .any(|(p, a)| p == "tailscale" && a.iter().any(|w| w == "ap-checks")),
            "held PC was pinged: {:?}",
            sys.calls
        );

        // Both PC and cloud held: neither is pinged or woken, and cloud refusal is noted.
        let mut sys = FakeCloudSys::new(NEW);
        sys.held_hosts.insert("pc".into());
        sys.held_hosts.insert("cloud".into());
        sys.pc_ping_ok = true;
        let (place, notes, _) = placed_within(&mut sys, 0, 1200);
        assert!(matches!(place, Place::Here("pc_held", None)), "{place:?}");
        assert!(
            notes
                .iter()
                .any(|n| n == "check: cloud not used (cloud_held)"),
            "{notes:?}"
        );
        assert!(
            !sys.calls
                .iter()
                .any(|(p, _)| p == "tailscale" || p == "gcloud"),
            "held workers were contacted: {:?}",
            sys.calls
        );

        // PC unreachable and cloud held: stops at `cloud_held` without calling gcloud.
        let mut sys = FakeCloudSys::new(NEW);
        sys.held_hosts.insert("cloud".into());
        let (place, _, _) = placed_within(&mut sys, 0, 1200);
        assert!(
            matches!(place, Place::Here("cloud_held", None)),
            "{place:?}"
        );
        assert!(
            !sys.calls.iter().any(|(p, _)| p == "gcloud"),
            "held cloud was described or started: {:?}",
            sys.calls
        );
    }

    // spec: specs/ap/check.md#R47
    #[test]
    fn r47_a_policy_with_a_pc_keeps_a_call_no_worker_took_off_this_host() {
        for yes in [
            "pc_unreachable",
            "pc_queue_timeout",
            "pc_lost",
            "pc_held",
            "cloud_lost",
            "budget_floor x 5",
            "skip_paths_unread",
        ] {
            assert!(kept_off(yes, true) && kept_off(yes, false), "{yes}");
        }
        // Without a worker in the policy these run here; with one they do not.
        for policy in ["no_door", "door_refused", "not_a_worktree"] {
            assert!(
                kept_off(policy, true) && !kept_off(policy, false),
                "{policy}"
            );
        }
        for no in ["no_pc_in_policy", "skip_rows_here"] {
            assert!(!kept_off(no, true) && !kept_off(no, false), "{no}");
        }
    }

    #[test]
    fn no_wait_lock_contention_returns_75_and_lock_busy() {
        let _launch = crate::host::LAUNCH
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "ap-check-lock75-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join("build.lock");
        let held = File::create(&lock_path).unwrap();
        rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
        let err = try_lock_no_wait(lock_path.to_str().unwrap()).unwrap_err();
        assert_eq!(err.exit, 75);
        assert!(!err.started);
        assert_eq!(err.lock_wait, Some(0.0));
        assert_eq!(err.reason_override, Some("lock_busy"));
        // Explicit LOCK_UN releases the shared OFD lock immediately even if a sibling thread forked.
        rustix::fs::flock(&held, rustix::fs::FlockOperation::Unlock).unwrap();
        drop(held);
        assert!(try_lock_no_wait(lock_path.to_str().unwrap()).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R23
    // spec: specs/ap/review.md#R13
    #[test]
    fn skip_rows_parser_forms() {
        let ok = r#"{"rows": [{"id": "row-1", "file": "ci/x.sh", "covers": ["src/a.rs", "docs/**"], "runs_on": "vps", "how": "bash ci/x.sh"}]}"#;
        assert_eq!(
            skip_rows(ok),
            Some(vec![(
                "row-1".to_owned(),
                "vps".to_owned(),
                vec!["src/a.rs".to_owned(), "docs/**".to_owned()]
            )])
        );
        assert_eq!(skip_rows(r#"{"rows": []}"#), Some(vec![]));
        for bad in [
            "invented\n",
            r#"{"rows": [], "more": 1}"#,
            r#"{"rows": [{"id": "Upper", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "ci", "how": "x"}]}"#,
            r#"{"rows": [{"id": "a", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "ci", "how": "x"}, {"id": "a", "file": "ci/y.sh", "covers": ["docs/y"], "runs_on": "ci", "how": "y"}]}"#,
            r#"{"rows": [{"id": "x", "file": "ci/**", "covers": ["docs/x"], "runs_on": "ci", "how": "x"}]}"#,
            r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": [], "runs_on": "ci", "how": "x"}]}"#,
            r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/*"], "runs_on": "ci", "how": "x"}]}"#,
            r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "pc", "how": "x"}]}"#,
            r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "ci"}]}"#,
            r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "ci", "how": "  "}]}"#,
            r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "ci", "how": "a\nb"}]}"#,
        ] {
            assert_eq!(skip_rows(bad), None, "{bad}");
        }
    }

    // spec: specs/ap/check.md#R51
    #[test]
    fn r51_stage_lock_is_exclusive_and_close_on_exec() {
        let stage = own_temp_dir().expect("own_temp_dir creates and locks staging dir");
        let dir = stage.0.clone();
        let lock_file = stage.1.as_ref().expect("Stage holds lock descriptor");
        let flags = rustix::io::fcntl_getfd(lock_file).expect("fcntl_getfd");
        assert!(
            flags.contains(rustix::io::FdFlags::CLOEXEC),
            "stage lock fd must be close-on-exec"
        );
        let other = File::open(dir.join(STAGE_LOCK)).expect("open stage lock");
        let err = rustix::fs::flock(&other, rustix::fs::FlockOperation::NonBlockingLockExclusive)
            .expect_err("held lock must refuse another exclusive flock");
        assert_eq!(err, rustix::io::Errno::WOULDBLOCK);
        drop(other);
        drop(stage);
        assert!(!dir.exists(), "dropping Stage removes directory");
    }

    // spec: specs/ap/check.md#R51
    #[test]
    fn r51_sweep_caps_at_50_and_ignores_non_matching_names() {
        assert!(is_stage_dir_name(OsStr::new(
            "ap-check.01234567-89ab-cdef-0123-456789abcdef"
        )));
        assert!(is_stage_dir_name(OsStr::new("ap-check.123.0")));
        for bad in [
            "ap-check.notes",
            "ap-check.01234567-89AB-cdef-0123-456789abcdef",
            "ap-check.123.0.1",
            "ap-check.123.",
            "ap-check..0",
            "ap-check-123.0",
            "other.123.0",
        ] {
            assert!(!is_stage_dir_name(OsStr::new(bad)), "{bad}");
        }

        let dir = std::env::temp_dir().join(format!(
            "ap-check-sweep-cap-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let old = SystemTime::now() - Duration::from_secs(7 * 3600);
        for i in 0..55 {
            let entry = dir.join(format!("ap-check.{i}.0"));
            fs::create_dir(&entry).unwrap();
            File::open(&entry).unwrap().set_modified(old).unwrap();
        }
        let err_buf = Arc::new(Mutex::new(Vec::new()));
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Io for Capture {
            fn out(&self, _bytes: &[u8]) {}
            fn err(&self, bytes: &[u8]) {
                self.0.lock().unwrap().extend_from_slice(bytes);
            }
        }
        let ctx = Ctx::of(Arc::new(vec![]), Arc::new(Capture(err_buf.clone())));
        sweep_left_stages(&ctx, &dir);
        let remaining = fs::read_dir(&dir).unwrap().count();
        assert_eq!(remaining, 5, "at most 50 directories removed in one sweep");
        let text = String::from_utf8(err_buf.lock().unwrap().clone()).unwrap();
        assert_eq!(text, "check: swept 50 left staging directories\n");

        // Second sweep removes the remaining 5.
        err_buf.lock().unwrap().clear();
        sweep_left_stages(&ctx, &dir);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let text = String::from_utf8(err_buf.lock().unwrap().clone()).unwrap();
        assert_eq!(text, "check: swept 5 left staging directories\n");

        // Third sweep removes nothing and says nothing.
        err_buf.lock().unwrap().clear();
        sweep_left_stages(&ctx, &dir);
        assert!(err_buf.lock().unwrap().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R51
    #[test]
    fn r51_sweep_handles_ap_stage_dirs() {
        use rustix::fs::{AtFlags, CWD, FlockOperation, Timespec, Timestamps, flock, utimensat};

        assert!(is_stage_dir_name(OsStr::new(
            "ap-stage.01234567-89ab-cdef-0123-456789abcdef"
        )));
        for bad in [
            "ap-stage.123.0",
            "ap-stage.notes",
            "ap-stage.01234567-89AB-cdef-0123-456789abcdef",
            "ap-stage-01234567-89ab-cdef-0123-456789abcdef",
        ] {
            assert!(!is_stage_dir_name(OsStr::new(bad)), "{bad}");
        }

        let dir = std::env::temp_dir().join(format!(
            "ap-check-sweep-stage-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("symlink-target");
        fs::create_dir(&target).unwrap();
        let target_file = target.join("keep.txt");
        fs::write(&target_file, "keep\n").unwrap();

        let h7 = SystemTime::now() - Duration::from_secs(7 * 3600);
        let h26 = SystemTime::now() - Duration::from_secs(26 * 3600);
        let set_mtime = |path: &Path, at: SystemTime| {
            File::open(path).unwrap().set_modified(at).unwrap();
        };

        // Free lock, 7h: removed.
        let free_7h = dir.join("ap-stage.11111111-1111-1111-1111-111111111111");
        fs::create_dir(&free_7h).unwrap();
        fs::write(free_7h.join(STAGE_LOCK), "").unwrap();
        set_mtime(&free_7h, h7);

        // Held lock, 26h: kept.
        let held_26h = dir.join("ap-stage.22222222-2222-2222-2222-222222222222");
        fs::create_dir(&held_26h).unwrap();
        let held = File::create(held_26h.join(STAGE_LOCK)).unwrap();
        flock(&held, FlockOperation::NonBlockingLockExclusive).unwrap();
        set_mtime(&held_26h, h26);

        // No lock, 7h: kept (older ap call may live up to 24h).
        let unlocked_7h = dir.join("ap-stage.33333333-3333-3333-3333-333333333333");
        fs::create_dir(&unlocked_7h).unwrap();
        set_mtime(&unlocked_7h, h7);

        // No lock, 26h: removed.
        let unlocked_26h = dir.join("ap-stage.44444444-4444-4444-4444-444444444444");
        fs::create_dir(&unlocked_26h).unwrap();
        set_mtime(&unlocked_26h, h26);

        // Symlink, 26h: link and target kept.
        set_mtime(&target, h26);
        let link = dir.join("ap-stage.55555555-5555-5555-5555-555555555555");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let d = h26.duration_since(UNIX_EPOCH).unwrap();
        let ts = Timespec {
            tv_sec: i64::try_from(d.as_secs()).unwrap(),
            tv_nsec: d.subsec_nanos().into(),
        };
        utimensat(
            CWD,
            &link,
            &Timestamps {
                last_access: ts,
                last_modification: ts,
            },
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .unwrap();

        // Foreign names, 26h: kept.
        let foreign_notes = dir.join("ap-stage.notes");
        fs::create_dir(&foreign_notes).unwrap();
        set_mtime(&foreign_notes, h26);
        let foreign_pid = dir.join("ap-stage.123.0");
        fs::create_dir(&foreign_pid).unwrap();
        set_mtime(&foreign_pid, h26);

        // ap-check without lock, 7h: still removed under present rule.
        let check_7h = dir.join("ap-check.66666666-6666-6666-6666-666666666666");
        fs::create_dir(&check_7h).unwrap();
        set_mtime(&check_7h, h7);

        let err_buf = Arc::new(Mutex::new(Vec::new()));
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Io for Capture {
            fn out(&self, _bytes: &[u8]) {}
            fn err(&self, bytes: &[u8]) {
                self.0.lock().unwrap().extend_from_slice(bytes);
            }
        }
        let ctx = Ctx::of(Arc::new(vec![]), Arc::new(Capture(err_buf.clone())));
        sweep_left_stages(&ctx, &dir);

        let text = String::from_utf8(err_buf.lock().unwrap().clone()).unwrap();
        assert_eq!(text, "check: swept 3 left staging directories\n");
        assert!(!free_7h.exists(), "free locked ap-stage 7h must be swept");
        assert!(held_26h.exists(), "held locked ap-stage 26h must stay");
        assert!(unlocked_7h.exists(), "unlocked ap-stage 7h must stay");
        assert!(
            !unlocked_26h.exists(),
            "unlocked ap-stage 26h must be swept"
        );
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "symlink must stay"
        );
        assert!(target_file.exists(), "symlink target must stay");
        assert!(foreign_notes.exists(), "ap-stage.notes must stay");
        assert!(foreign_pid.exists(), "ap-stage.123.0 must stay");
        assert!(
            !check_7h.exists(),
            "unlocked ap-check 7h must still be swept"
        );

        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R51
    #[test]
    fn r51_sweep_uses_15_minute_age_for_free_locks() {
        use rustix::fs::{FlockOperation, flock};

        let dir = std::env::temp_dir().join(format!(
            "ap-check-sweep-15m-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let m5 = SystemTime::now() - Duration::from_secs(5 * 60);
        let m16 = SystemTime::now() - Duration::from_secs(16 * 60);
        let h26 = SystemTime::now() - Duration::from_secs(26 * 3600);
        let set_mtime = |path: &Path, at: SystemTime| {
            File::open(path).unwrap().set_modified(at).unwrap();
        };

        let mut held_files = Vec::new();
        let mut make = |name: &str, with_lock: bool, hold: bool, at: SystemTime| {
            let p = dir.join(name);
            fs::create_dir(&p).unwrap();
            if with_lock {
                let f = File::create(p.join(STAGE_LOCK)).unwrap();
                if hold {
                    flock(&f, FlockOperation::NonBlockingLockExclusive).unwrap();
                    held_files.push(f);
                }
            }
            set_mtime(&p, at);
            p
        };

        let mut gone = Vec::new();
        let mut kept = Vec::new();
        // Free lock, 16m: swept for both kinds.
        gone.push(make(
            "ap-check.10000000-0000-0000-0000-000000000001",
            true,
            false,
            m16,
        ));
        gone.push(make(
            "ap-stage.10000000-0000-0000-0000-000000000002",
            true,
            false,
            m16,
        ));
        // Free lock, 5m: stays for both kinds.
        kept.push(make(
            "ap-check.10000000-0000-0000-0000-000000000003",
            true,
            false,
            m5,
        ));
        kept.push(make(
            "ap-stage.10000000-0000-0000-0000-000000000004",
            true,
            false,
            m5,
        ));
        // Held lock, 16m and 26h: stays at any age for both kinds.
        kept.push(make(
            "ap-check.10000000-0000-0000-0000-000000000005",
            true,
            true,
            m16,
        ));
        kept.push(make(
            "ap-stage.10000000-0000-0000-0000-000000000006",
            true,
            true,
            m16,
        ));
        kept.push(make(
            "ap-check.10000000-0000-0000-0000-000000000007",
            true,
            true,
            h26,
        ));
        kept.push(make(
            "ap-stage.10000000-0000-0000-0000-000000000008",
            true,
            true,
            h26,
        ));
        // No lock file, 16m: stays for both kinds.
        kept.push(make(
            "ap-check.10000000-0000-0000-0000-000000000009",
            false,
            false,
            m16,
        ));
        kept.push(make(
            "ap-stage.10000000-0000-0000-0000-00000000000a",
            false,
            false,
            m16,
        ));

        let err_buf = Arc::new(Mutex::new(Vec::new()));
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Io for Capture {
            fn out(&self, _bytes: &[u8]) {}
            fn err(&self, bytes: &[u8]) {
                self.0.lock().unwrap().extend_from_slice(bytes);
            }
        }
        let ctx = Ctx::of(Arc::new(vec![]), Arc::new(Capture(err_buf.clone())));
        sweep_left_stages(&ctx, &dir);

        let text = String::from_utf8(err_buf.lock().unwrap().clone()).unwrap();
        assert_eq!(text, "check: swept 2 left staging directories\n");
        for p in &gone {
            assert!(!p.exists(), "should be swept: {}", p.display());
        }
        for p in &kept {
            assert!(p.exists(), "should stay: {}", p.display());
        }

        drop(held_files);
        let _ = fs::remove_dir_all(&dir);
    }

    // spec: specs/ap/check.md#R51
    #[test]
    fn r51_payload_removes_parts_after_tar() {
        let base = std::env::temp_dir().join(format!(
            "ap-check-payload-parts-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .expect("run git");
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "t@example.com"]);
        run_git(&["config", "user.name", "t"]);
        fs::write(repo.join("a.txt"), "hello\n").unwrap();
        run_git(&["add", "a.txt"]);
        run_git(&["commit", "-q", "-m", "init"]);

        let head = String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();
        let tree = Tree {
            dir: repo.to_str().unwrap().to_owned(),
            head,
            repository: "example/repo".to_owned(),
            dirty: false,
            worktree_tree: None,
        };
        let stage = create_locked_stage(base.join("stage")).unwrap();
        let ctx = Ctx::own();
        let out = payload(&ctx, &tree, None, &stage.0).expect("payload succeeds");
        assert_eq!(out, stage.0.join("payload.tar"));
        assert!(out.is_file(), "payload.tar must exist");
        assert!(!stage.0.join("p").exists(), "parts dir p/ must be removed");

        let listing = String::from_utf8(
            Command::new("tar")
                .arg("-tf")
                .arg(&out)
                .output()
                .expect("tar -tf")
                .stdout,
        )
        .unwrap();
        let members: Vec<&str> = listing.lines().collect();
        for name in [
            "head",
            "index-info",
            "exclude",
            "global-excludes",
            "tree.tar",
            "head.bundle",
        ] {
            assert!(members.contains(&name), "missing {name} in {members:?}");
        }

        drop(stage);
        let _ = fs::remove_dir_all(&base);
    }

    // spec: specs/ap/check.md#R4
    #[test]
    fn probe_holds_no_word_of_powershell() {
        assert!(
            !PROBE.to_ascii_lowercase().contains("powershell"),
            "PROBE still mentions powershell: {PROBE}"
        );
    }

    // spec: specs/ap/check.md#R52
    #[test]
    fn r52_cloud_only_never_probes_pc_and_records_cloud_busy_unit() {
        let pin = "1111111111111111111111111111111111111111";
        let hosts = FakeCloudSys::hosts_with_cloud(240);
        let cloud = hosts.cloud.as_ref().unwrap();
        let mut sys = FakeCloudSys::new(pin);
        sys.pc_ping_ok = true;
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        // Load 9.00 on 8 CPUs >= busy_load (1.0) * 8 -> cloud_busy.
        sys.ssh_replies
            .push_back((0, format!("8 9.00 12582912 \nont 0.1.0 {pin}\n")));
        let deadline = sys.now() + Duration::from_secs(2700);
        let mut notes = vec![];
        let p = place_cloud_only_noted(
            &mut sys,
            cloud,
            &Placement {
                key: "0123456789abcdef",
                pin: Some(pin),
                repository: "example/repo",
                store_req: &json!({}),
                deadline,
                scratch: &std::env::temp_dir(),
            },
            &mut |line| notes.push(line.to_owned()),
        );
        assert_eq!(
            p,
            Place::Here(
                "cloud_busy",
                Some(Probe {
                    cpus: 8,
                    load: "9.00".into(),
                    wsl_mb: 12288,
                    windows_mb: None,
                    windows_unknown: None,
                })
            )
        );
        assert!(
            !sys.calls
                .iter()
                .any(|(prog, a)| prog == "ont" && a.iter().any(|w| w == "pc")),
            "must not check PC hold: {:?}",
            sys.calls
        );
        assert!(
            !sys.launches.iter().any(|(a, _)| a
                .iter()
                .any(|w| w == "ap-checks" || w == "apcheck@ap-checks")),
            "must not ping or ssh PC: {:?}",
            sys.launches
        );
    }

    fn temp_log_ctx(log_path: &Path, policy_file: Option<&str>) -> Ctx {
        struct Sink;
        impl Io for Sink {
            fn out(&self, _bytes: &[u8]) {}
            fn err(&self, _bytes: &[u8]) {}
        }
        let mut vars = vec![(
            "AP_CHECKS_LOG".to_owned(),
            log_path.to_string_lossy().into_owned(),
        )];
        if let Some(pf) = policy_file {
            vars.push(("AP_POLICY_FILE".to_owned(), pf.to_owned()));
        }
        Ctx::of(Arc::new(vars), Arc::new(Sink))
    }

    fn sample_tree_call() -> (Tree, Call) {
        (
            Tree {
                dir: "/tmp/repo".into(),
                repository: "example/repo".into(),
                head: "a".repeat(40),
                dirty: false,
                worktree_tree: None,
            },
            Call {
                dir: "/tmp/repo".into(),
                timeout: 60,
                command: vec!["true".into()],
                here: false,
                no_wait: false,
                cloud_only: false,
                reason: None,
            },
        )
    }

    fn sample_reported(end: SystemTime, policy_file: Option<&'static Path>) -> Reported<'static> {
        Reported {
            end,
            seconds: 0.25,
            reason: "here_asked",
            cloud_reason: None,
            dir: "/tmp/repo",
            head: Some("a".repeat(40)),
            repository: Some("example/repo".into()),
            command: &[],
            exit: Some(0),
            lock_wait: None,
            run: "/tmp/run.json",
            head_reported: None,
            probe: None,
            policy_file,
        }
    }

    // spec: specs/ap/check.md#R15
    #[test]
    fn r15_default_policy_omits_policy_file() {
        let root = std::env::temp_dir().join(format!(
            "ap-check-r15-default-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let log = root.join("checks.jsonl");
        let (tree, call) = sample_tree_call();
        let now = SystemTime::now();
        for pf in [None, Some(""), Some("/etc/agent-platform/policy.json")] {
            let ctx = temp_log_ctx(&log, None);
            let policy_path = pf.map(Path::new);
            record(
                &ctx,
                now,
                0.1,
                "local",
                Some("here_asked"),
                None,
                &tree,
                &call,
                0,
                None,
                None,
                policy_path,
                None,
                None,
                None,
                None,
            );
            record_reported(&ctx, &sample_reported(now, policy_path));
        }
        let rows: Vec<Value> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(rows.len(), 6);
        for row in &rows {
            assert!(row.get("policy_file").is_none(), "{row}");
        }
    }

    // spec: specs/ap/check.md#R15
    #[test]
    fn r15_non_default_policy_file_recorded() {
        let root = std::env::temp_dir().join(format!(
            "ap-check-r15-nondefault-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let log = root.join("checks.jsonl");
        // Leave AP_POLICY_FILE unset in ctx to prove record/record_reported read the passed policy path.
        let ctx = temp_log_ctx(&log, None);
        let policy_path = Some(Path::new("/tmp/custom-policy.json"));
        let (tree, call) = sample_tree_call();
        let now = SystemTime::now();
        record(
            &ctx,
            now,
            0.1,
            "local",
            Some("here_asked"),
            None,
            &tree,
            &call,
            0,
            None,
            None,
            policy_path,
            None,
            None,
            None,
            None,
        );
        record_reported(&ctx, &sample_reported(now, policy_path));
        let rows: Vec<Value> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row["policy_file"], "/tmp/custom-policy.json", "{row}");
        }
    }

    // spec: specs/ap/check.md#R15
    #[test]
    fn r15_cloud_fallback_preserves_pc_probe() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let hosts = FakeCloudSys::hosts_with_cloud(30);
        let mut sys = FakeCloudSys::new("1111111111111111111111111111111111111111");
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, "12 0.25 25165824 \n\n".into()));
        let pc_p = Probe {
            cpus: 22,
            load: "0.50".into(),
            wsl_mb: 12000,
            windows_mb: Some(1200),
            windows_unknown: None,
        };
        let deadline = sys.now() + Duration::from_secs(2700);
        let (placed, _) = place_after_pc_detailed(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: None,
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            ("pc_memory_low", Some(pc_p.clone())),
            &mut |_| {},
        );
        let Place::Cloud {
            probe: cloud_p,
            pc_probe,
            reason,
            ..
        } = placed
        else {
            panic!("expected Place::Cloud, got {placed:?}");
        };
        assert_eq!(reason, "pc_memory_low");
        assert_eq!(cloud_p.cpus, 12);
        assert_eq!(pc_probe.as_ref(), Some(&pc_p));

        let root = std::env::temp_dir().join(format!(
            "ap-check-r15-pcprobe-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let log = root.join("checks.jsonl");
        let ctx = temp_log_ctx(&log, None);
        let (tree, call) = sample_tree_call();
        let now = SystemTime::now();
        record(
            &ctx,
            now,
            0.5,
            "cloud",
            Some(reason),
            None,
            &tree,
            &call,
            0,
            Some(&cloud_p),
            pc_probe.as_ref(),
            None,
            Some(20000),
            None,
            Some(vec![]),
            None,
        );
        // Non-cloud rows must never emit pc_probe even if Some is passed.
        record(
            &ctx,
            now,
            0.5,
            "local",
            Some("here_asked"),
            None,
            &tree,
            &call,
            0,
            Some(&cloud_p),
            pc_probe.as_ref(),
            None,
            None,
            None,
            Some(vec![]),
            None,
        );
        let rows: Vec<Value> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let _ = fs::remove_dir_all(&root);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["pc_cpus"], 12);
        assert_eq!(rows[0]["pc_available_mb"], 24576);
        assert_eq!(rows[0]["pc_windows_available_mb"], Value::Null);
        assert_eq!(
            rows[0]["pc_probe"],
            json!({
                "cpus": 22,
                "load": 0.5,
                "wsl_available_mb": 12000,
                "windows_available_mb": 1200,
                "windows_unknown": Value::Null,
                "available_mb": 12000,
            })
        );
        assert!(rows[1].get("pc_probe").is_none(), "{}", rows[1]);
    }

    // spec: specs/ap/check.md#R15
    #[test]
    fn r15_cloud_only_and_pc_unreachable_omit_pc_probe() {
        let scratch = std::env::temp_dir();
        let store_req = json!({});
        let hosts = FakeCloudSys::hosts_with_cloud(30);
        let cloud = hosts.cloud.as_ref().unwrap();

        let mut sys = FakeCloudSys::new("1111111111111111111111111111111111111111");
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, "12 0.25 25165824 \n\n".into()));
        let deadline = sys.now() + Duration::from_secs(2700);
        let p_only = place_cloud_only_noted(
            &mut sys,
            cloud,
            &Placement {
                key: "0123456789abcdef",
                pin: None,
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            &mut |_| {},
        );
        let Place::Cloud {
            probe: cloud_p,
            pc_probe: pc_only,
            ..
        } = p_only
        else {
            panic!("expected Place::Cloud for cloud_only, got {p_only:?}");
        };
        assert_eq!(pc_only, None);

        let mut sys = FakeCloudSys::new("1111111111111111111111111111111111111111");
        sys.gcloud_describe = Ok(r#"{"status":"RUNNING"}"#.into());
        sys.ssh_replies
            .push_back((0, "12 0.25 25165824 \n\n".into()));
        let deadline = sys.now() + Duration::from_secs(2700);
        let (p_unreach, _) = place_after_pc_detailed(
            &mut sys,
            &hosts,
            &Placement {
                key: "0123456789abcdef",
                pin: None,
                repository: "o/r",
                store_req: &store_req,
                deadline,
                scratch: &scratch,
            },
            ("pc_unreachable", None),
            &mut |_| {},
        );
        let Place::Cloud {
            pc_probe: pc_unreach,
            ..
        } = p_unreach
        else {
            panic!("expected Place::Cloud for pc_unreachable, got {p_unreach:?}");
        };
        assert_eq!(pc_unreach, None);

        let root = std::env::temp_dir().join(format!(
            "ap-check-r15-nopcprobe-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let log = root.join("checks.jsonl");
        let ctx = temp_log_ctx(&log, None);
        let (tree, call) = sample_tree_call();
        record(
            &ctx,
            SystemTime::now(),
            0.5,
            "cloud",
            Some("pc_unreachable"),
            None,
            &tree,
            &call,
            0,
            Some(&cloud_p),
            pc_unreach.as_ref(),
            None,
            Some(20000),
            None,
            Some(vec![]),
            None,
        );
        let row: Value = serde_json::from_str(fs::read_to_string(&log).unwrap().trim()).unwrap();
        let _ = fs::remove_dir_all(&root);
        assert!(row.get("pc_probe").is_none(), "{row}");
    }
}
