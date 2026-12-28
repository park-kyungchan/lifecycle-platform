//! `ap deliver` against a fake host (README "Delivery"). The fake `System` is a small model of the
//! world the command reads: the clone (a first-parent chain of merges, each with a second parent
//! and a tree), the pair (the commit `ap --version` of the installed file names and the commit
//! whose content the tree holds), the store (reviews and install attempts, searched by `all` of
//! `eq`), `df`, `flock`, and the installers, which change the pair as the case says and print
//! what the case says from a real child. Every call is recorded in order. No test builds,
//! installs, fetches or touches the host's store; the lock, the backup directories, the reports
//! and the state directory are files of a temporary directory.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::deliver::{accepts_request, check_request, execute};
use ap::host::{Answer, Failure, Host, Reply, System};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::atomic::{AtomicU32, Ordering},
};

static MARKS: AtomicU32 = AtomicU32::new(0);
/// A command that runs `program` behind a wrapper `sh`, which writes a marker file after its `exec` and
/// then execs the program: `spawn_marked` waits for that file. `spawn()` returns before the child has closed
/// the descriptors it was forked with (a close that is deferred past the end of its `exec`), and until then
/// the child still holds the open file description of every lock of this process; the marker shows that it
/// no longer does. Arguments, environment and standard streams are set on the result as on any command.
fn marked(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mark = std::env::temp_dir().join(format!(
        "ap-exec-{}-{}",
        std::process::id(),
        MARKS.fetch_add(1, Ordering::SeqCst)
    ));
    let mut c = Command::new("sh");
    c.args(["-c", ": > \"$1\"; shift; exec \"$@\"", "sh"])
        .arg(mark)
        .arg(program);
    c
}
/// `spawn_marked` starts a command made by `marked` and returns once its marker exists, that is once the
/// child's `exec` is done. It takes no lock: the caller holds `LAUNCH`, or is inside a launch that deliver
/// holds it for.
trait SpawnMarked {
    fn spawn_marked(&mut self) -> std::io::Result<Child>;
}
impl SpawnMarked for Command {
    fn spawn_marked(&mut self) -> std::io::Result<Child> {
        let mark = PathBuf::from(self.get_args().nth(3).expect("a command of `marked`"));
        let child = self.spawn()?;
        for _ in 0..200_000 {
            if mark.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        let _ = std::fs::remove_file(&mark);
        Ok(child)
    }
}
/// Starts `cmd` under the process-wide launch lock of the library (poison-tolerant), held only across
/// the start: a child started while a deliver call has the host lock inheritable would hold that lock.
fn spawn_locked(cmd: &mut Command) -> std::io::Result<Child> {
    let _g = ap::host::LAUNCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cmd.spawn_marked()
}
/// `Command::output` with the spawn under the lock; the wait runs after the guard is dropped.
fn output_locked(cmd: &mut Command) -> std::io::Result<Output> {
    spawn_locked(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?
    .wait_with_output()
}
/// `Command::status` with the spawn under the lock.
fn status_locked(cmd: &mut Command) -> std::io::Result<ExitStatus> {
    spawn_locked(cmd)?.wait()
}
/// Runs `program` with `argv` and optional JSON `input` under `ap::host::LAUNCH` via `marked`,
/// matching `Host::call`'s `Reply` shape while preventing any child from inheriting another
/// test's `AP_DELIVER_LOCK` descriptor across fork-to-exec or installer launches.
fn call_locked(program: &str, argv: &[String], input: &Value) -> Answer {
    use std::os::unix::process::ExitStatusExt;
    let failed = || Failure {
        code: "process_failed",
        field: program.into(),
        detail: Value::Null,
    };
    let mut cmd = marked(program);
    cmd.args(argv);
    let out = if input.is_null() {
        output_locked(&mut cmd).map_err(|_| failed())?
    } else {
        let body = serde_json::to_vec(input).map_err(|_| failed())?;
        let mut child = spawn_locked(
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )
        .map_err(|_| failed())?;
        if let Some(mut stdin) = child.stdin.take() {
            std::io::Write::write_all(&mut stdin, &body).map_err(|_| failed())?;
        }
        child.wait_with_output().map_err(|_| failed())?
    };
    let exit = out
        .status
        .code()
        .or_else(|| out.status.signal().map(|n| 128 + n));
    let bytes = if out.stdout.is_empty() {
        out.stderr
    } else {
        out.stdout.clone()
    };
    Ok(Reply {
        success: out.status.success(),
        exit,
        bytes,
        stdout: out.stdout,
    })
}
/// Real `System` for R75 scratch-repo calls that synchronizes every subprocess spawn with
/// `ap::host::LAUNCH` so parallel `deliver` tests never inherit another test's deliver lock.
struct LockedHost;
impl System for LockedHost {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        call_locked(program, args, input)
    }
    fn cwd(&self) -> std::io::Result<PathBuf> {
        Host.cwd()
    }
    fn environment(&self) -> Vec<(String, String)> {
        Host.environment()
    }
}

static NEXT: AtomicU32 = AtomicU32::new(0);
const TARGET: &str = "/usr/local/bin/ap";
const STARTED: &str = "2026-11-14T10:00:00Z";
const TARBALL: &str = "agents-before-20261114T100001Z-7.tar";

/// A commit of the chain: `c(0)` is installed, `c(k)` is the tip.
fn c(n: u32) -> String {
    format!("{n:040}")
}
/// The second parent of `c(n)`: the head a review accepted.
fn h(n: u32) -> String {
    format!("{:040}", 100 + n)
}
fn tree(n: u32) -> String {
    format!("{:040}", 200 + n)
}
/// A commit the clone knows that is not on the chain.
fn other() -> String {
    format!("{:040}", 999)
}
fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn target() -> Value {
    oid("installed_artifact", TARGET)
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}
fn content(commit: &str, file: &str) -> Vec<u8> {
    format!("{file} at {commit}\n").into_bytes()
}
fn binary(commit: &str) -> Vec<u8> {
    format!("ap binary of {commit}").into_bytes()
}
/// A tar archive (ustar) of the content tree of `label` (None: a half-swapped tree), as
/// install-content.sh keeps one of the tree it replaces.
fn tar(label: Option<&str>) -> Vec<u8> {
    tar_files(label, &[])
}
fn tar_files(label: Option<&str>, extra: &[String]) -> Vec<u8> {
    let mut out = vec![];
    let mut files: Vec<&str> = vec!["AGENTS.md", "skills/a/SKILL.md"];
    files.extend(extra.iter().map(String::as_str));
    for f in files {
        let data = label.map_or(b"half swapped".to_vec(), |l| content(l, f));
        let mut h = [0u8; 512];
        h[..f.len()].copy_from_slice(f.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
        h[156] = b'0';
        h[257..265].copy_from_slice(b"ustar\x0000");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend(h);
        out.extend(&data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend([0u8; 1024]);
    out
}
fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// An entry of `deploy/`: its mode, its object type and its bytes.
type Unit = (&'static str, &'static str, Vec<u8>);
/// A setup of the fake and the `systemctl` calls it leads to.
type Case = (fn(&mut W), &'static [&'static str]);

struct Commit {
    id: String,
    parents: Vec<String>,
    tree: String,
}
/// What one installer does: the commit it leaves the file or the tree at (None: unchanged), its
/// exit and what it prints.
#[derive(Clone)]
struct Inst {
    file: Option<Option<String>>,
    tree: Option<Option<String>>,
    exit: i32,
    out: String,
    err: String,
}
enum Start {
    Json(Value),
    Fail,
}

type ProbeEnv = (String, String, Vec<(String, String)>);

struct W {
    t: PathBuf,
    /// Every program, in order: (program, arguments, JSON body, or for a launch its cwd and env).
    calls: Vec<(String, Vec<String>, Value)>,
    chain: Vec<Commit>,
    heads: BTreeMap<String, String>,
    file: Option<String>,
    tree: Option<String>,
    bytes: Vec<u8>,
    reviews: Vec<Value>,
    merges: Vec<Value>,
    installs: Vec<Value>,
    schema: u64,
    tip_schema: u64,
    ont: String,
    pin: String,
    free: u64,
    build_busy: bool,
    build_released: bool,
    fetch_fails: bool,
    start: Option<Start>,
    close_fails: bool,
    index_fails: bool,
    inst: BTreeMap<&'static str, Inst>,
    /// For each launch: whether the lock's descriptor was open in this process without
    /// close-on-exec, so that the child inherits it.
    lock_inherited: Vec<bool>,
    /// Whether this process says that a delivery wants the build lock, at each launch (R26).
    build_wanted: Vec<bool>,
    /// The same for each call of a program that is no launch: none of them inherits the lock.
    call_inherited: Vec<bool>,
    /// A second call, started while this one runs (at its `df`).
    nested: Option<Box<W>>,
    nested_result: Option<(Value, u8)>,
    /// The host lock (`AP_DELIVER_LOCK`); two fakes of one test may share it.
    lock: String,
    /// The tip's `content/` is the installed commit's: both have the same `content/SHA256SUMS`.
    same_content: bool,
    /// The clone's `origin/main` at its first read, when it is not the tip (a dead call's clone).
    origin_once: Option<String>,
    /// The clone cannot answer: `git show` and `rev-parse` fail.
    lost: bool,
    /// `INVOCATION_ID` of the environment.
    invocation: Option<String>,
    /// The tarballs `install-content.sh rollback-check` refuses; and a script that does not know the
    /// verb (it answers exit 2 for every tarball).
    refused: Vec<String>,
    old_script: bool,
    /// Every `rollback-check` asked, in order: (script, tarball). It is no installer and no row of
    /// `calls`.
    checks: Vec<(String, String)>,
    /// Whether the request still carries the member `engine`, which is accepted and ignored (R14).
    engine: bool,
    /// What `install-ont.sh install` and `rollback` leave the engine at (None: unchanged), and
    /// their exits.
    ont_install: (Option<String>, i32),
    ont_rollback: (Option<String>, i32),
    /// The mode of `ontology/migrate` at the tip (None: absent), its exit, and each run: its
    /// arguments and the marker as it was then.
    migrate_mode: Option<&'static str>,
    /// `deploy/roles.json` at the tip, and whether the clone answers for it.
    roles_blob: Option<&'static str>,
    roles_git_fails: bool,
    migrate_exit: i32,
    migrates: Vec<(Vec<String>, Option<String>)>,
    backup_fails: bool,
    legacy_backup_shape: bool,
    schema_install_fails: bool,
    /// `ont schema plan` fails (refused).
    schema_plan_fails: bool,
    /// `ont schema plan` breaking flag, uncovered pointers, and plan digest.
    schema_breaking: bool,
    schema_uncovered: Vec<String>,
    schema_plan_sha256: String,
    /// `--accepted-by` passed to each `ont schema install` (None when omitted).
    schema_accepted_by: Vec<Option<String>>,
    /// Commits returned by `git rev-list --first-parent <from>..<tip> -- ontology/work.schema.json`.
    schema_commits: Vec<String>,
    /// Unit objects answered by `ont get`.
    units_store: Vec<Value>,
    /// The install answers ok and the store's version stays.
    schema_noop: bool,
    /// The marker as it was at each `ont schema install`.
    marker_at_install: Vec<Option<String>>,
    /// `git ls-tree` of the tip fails.
    ls_tree_fails: bool,
    /// The checkouts a request's `checkouts` names, as the fake models them; with `real_git` the
    /// commands of a checkout run the real `git` instead.
    cos: Vec<Co>,
    real_git: bool,
    /// `deploy/` of each commit (none named: an empty directory): name, mode, object type, bytes.
    deploy: BTreeMap<String, BTreeMap<String, Unit>>,
    /// `scripts/` of each commit (none named: none): name, mode, object type, bytes.
    scripts: BTreeMap<String, BTreeMap<String, Unit>>,
    /// `git ls-tree <commit> -- scripts/...` fails.
    scripts_fail: bool,
    /// `schemas/` of each commit (none named: none): name, mode, object type, bytes.
    schemas: BTreeMap<String, BTreeMap<String, Unit>>,
    /// `git ls-tree <commit> -- schemas/...` fails.
    schemas_fail: bool,
    pg_corpus_present: bool,
    pg_corpus_mode: Option<&'static str>,
    /// `git ls-tree <commit> deploy/` fails; a checkout fails.
    units_fail: bool,
    checkout_fails: bool,
    /// The unit files whose `git show` fails.
    lost_units: Vec<String>,
    /// The `systemctl` calls (their words joined by a space) that exit 1, and the timers
    /// `is-enabled` does not answer `enabled` for.
    systemctl_fails: Vec<String>,
    not_enabled: Vec<String>,
    /// The length of `calls` at each `rollback-check`.
    checks_at: Vec<usize>,
    /// The configuration files (`specs/ap/deliver.md` R53 to R57, R71 to R74): what each run of
    /// `host/scripts/install-etc.sh` exits and prints on stderr, in order.
    xruns: Vec<(i32, String)>,
    /// `etc` names the delivered repository itself (R71); the `HEAD` of the repository's clone, which a
    /// checkout of it moves (None: `rev-parse` fails).
    own_etc: bool,
    rhead: Option<String>,
    /// A checkout of the repository's clone fails, and nothing else does.
    rcheckout_fails: bool,
    /// PC push (`specs/ap/deliver.md` R60 to R63): optional `pc` member of request, how
    /// `tailscale ssh` behaves, local `ont` fault injection, and virtual clock for timeouts.
    pc: Option<Value>,
    pc_ssh: PcSsh,
    /// Simulated per-host `sql_check_host` response for `push_remote_engine` (missing => `active_holds: 0`).
    host_holds: std::collections::BTreeMap<String, Result<u64, String>>,
    ont_unreadable: bool,
    ont_version_bad: bool,
    extra_env: Vec<(String, String)>,
    clock_offset: std::time::Duration,
    advance_on_pause: std::time::Duration,
    /// The engine of the tip (`specs/ap/deliver.md` R66): `pin` is the Git tree id of its `engine/`;
    /// the tip holds no `engine/`; `git ls-tree` of its `engine` fails.
    neither: bool,
    engine_ls_fails: bool,
    /// The name of the delivered repository, which names its clone `state/<name>`.
    name: &'static str,
    /// Optional host policy file path returned by `System::policy_file` (for R60/R62 tests).
    policy: Option<PathBuf>,
    /// Optional real Git directory whose accept calls run real `git` (R75 tests).
    real_accept: BTreeMap<String, String>,
    /// Optional simulated unreadable commit for `accept::tree` (R75 decision 4 test).
    unreadable_accept: Option<String>,
    /// Optional scripted `(exit, stdout)` answers for `merge-base <first> <second>` in fake git
    /// (R75 decision 4 tests).
    merge_base_reply: BTreeMap<(String, String), (i32, String)>,
    /// Optional scripted `(exit, stdout)` answers for `merge-tree --write-tree <first> <second>`
    /// in fake git (R75 decision 4 tests).
    merge_tree_reply: BTreeMap<(String, String), (i32, String)>,
    /// Optional override for `System::wall()` (R76 tests).
    wall_override: Option<std::time::SystemTime>,
    /// Optional scripted reply for the next `mark_merge_installed` action (R76 tests).
    mark_merge_reply: Option<Value>,
    /// Optional mock for the check runs of the tip, also as the Actions API shows them (R82..R85).
    gh_ci: Option<GhCiMock>,
    /// Recorded `gh` argv invocations (HF-2 R82..R85).
    gh_calls: Vec<Vec<String>>,
    /// Recorded `gh` env keys passed via `call_env` (never values).
    gh_env_keys: Vec<Vec<String>>,
    /// Optional mock for PG DDL capability/check-ddl probes (R80 `pg_ddl` pass member).
    pg_ddl_mock: Option<PgDdlMock>,
    /// Commits whose Git tree omits `content/SHA256SUMS` (R15 tree-computed manifest tests).
    no_sums: std::collections::BTreeSet<String>,
    /// Extra owned files under `content/` (for example paths containing a space).
    extra_content: Vec<String>,
    /// Per-path host content overrides: `Some(bytes)` simulates drift, `None` simulates a missing file.
    tree_overrides: BTreeMap<String, Option<Vec<u8>>>,
    /// GitHub's answers about the run of the train that tested the tip (R87).
    hub: Option<Hub>,
    /// The policy of the tip has the switch of R87 on.
    tip_switch: bool,
    /// The call dies at its n-th program, before the program did anything.
    kill_at: Option<usize>,
    /// Scripted replies for R90/R91 pre-swap probes keyed by `(which, probe_name)`.
    probe_mock: BTreeMap<(String, String), std::collections::VecDeque<ProbeReply>>,
    /// Recorded `(which, probe_name, env)` for R90/R91 probe invocations.
    probe_envs: Vec<ProbeEnv>,
    /// Simulated duration added to `clock_offset` after each probe call.
    probe_advance: std::time::Duration,
    /// Ordered `(which, probe_name)` list of probe calls seen.
    probe_seen: Vec<(String, String)>,
    /// Count of `git show <commit>:host/etc/agent-platform/policy.json` calls seen.
    tip_policy_calls: usize,
    /// Optional scripted reply for the 2nd (probe) `git show` of tip policy.
    probe_tip_policy_reply: Option<ProbeReply>,
    /// Simulated duration added to `clock_offset` on the 2nd (probe) `git show` of tip policy.
    probe_tip_policy_advance: std::time::Duration,
    /// Recorded `ms` timeout passed to the 2nd (probe) `git show` of tip policy.
    probe_tip_policy_ms: Option<u64>,
    /// When true, probe calls for `ap` invoke the real binary via `Host::call_env`.
    real_ap_probes: bool,
    /// Optional `PATH` override passed to real `ap` probes.
    real_probe_path: Option<String>,
    /// Optional real built `ap` binary path substituted for both installed and staged probes.
    real_ap_bin: Option<String>,
}

#[derive(Clone)]
enum PgDdlMock {
    HeldLegacy,
    CurrentOk,
    CheckDdlFailed,
}

#[derive(Clone)]
enum GhCiMock {
    OkJson(Value),
    Raw {
        success: bool,
        exit: Option<i32>,
        stdout: String,
    },
    SpawnError,
    Panic,
}

/// The check runs `v` of the tip as the Actions API shows them at `path`: each is the one job of a
/// workflow run of its own, newer with a higher id and newest with no usable one; a check of another
/// app is a job of another workflow file. A check that names a `run_attempt` is a job of a run at its
/// second attempt. None when `path` asks for the check runs themselves.
fn actions_view(v: &Value, path: &str) -> Option<Value> {
    let mut checks = v["check_runs"].as_array().cloned();
    if let Some(all) = checks.as_mut() {
        all.sort_by_key(|c| c["id"].as_u64().filter(|id| *id > 0).unwrap_or(u64::MAX));
    }
    if let Some((_, rest)) = path.split_once("/actions/runs?head_sha=") {
        let (sha, page) = rest.split_once('&')?;
        let Some(all) = checks else {
            return Some(json!({"total_count": v["total_count"]}));
        };
        let runs: Vec<Value> = (1..)
            .zip(&all)
            .filter(|_| page.ends_with("&page=1"))
            .map(|(id, c): (u64, _)| {
                let file = if c["app"]["id"] == 15368 {
                    "rust"
                } else {
                    "other"
                };
                json!({"id": id, "head_sha": sha, "event": "workflow_dispatch",
                    "path": format!(".github/workflows/{file}.yml"), "status": c["status"],
                    "conclusion": c["conclusion"], "created_at": "2026-12-20T09:00:00Z",
                    "run_attempt": c["run_attempt"].as_u64().map_or(1, |_| 2)})
            })
            .collect();
        return Some(json!({"total_count": v["total_count"], "workflow_runs": runs}));
    }
    let id = path.split_once("/actions/runs/")?.1;
    let id: usize = id.split_once("/jobs?filter=latest&")?.0.parse().ok()?;
    let mut job = checks?[id - 1].clone();
    if job["run_attempt"].is_null() {
        job["run_attempt"] = json!(1);
    }
    Some(json!({"total_count": 1, "jobs": [job]}))
}

#[derive(Clone)]
enum PcSsh {
    Local,
    /// `Local` for every login but this one, which answers as an unreachable node (exit 255).
    LocalExcept(String),
    Script(std::collections::VecDeque<(i32, String)>),
    Hang,
}

impl W {
    /// Two merges after the installed commit: c(0) <- c(1) <- c(2), each accepted.
    fn new() -> Self {
        Self::with(2)
    }
    fn with(k: u32) -> Self {
        let t = std::env::temp_dir().join(format!(
            "ap-deliver-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&t);
        for d in [
            "bin",
            "backup",
            "agents",
            "content-backup",
            "reports",
            "units",
            "ont-bin",
            "ont-state/install",
            "ont-state/ont/v2",
        ] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        let mut chain = vec![Commit {
            id: c(0),
            parents: vec![],
            tree: tree(0),
        }];
        let mut heads = BTreeMap::new();
        for n in 1..=k {
            chain.push(Commit {
                id: c(n),
                parents: vec![c(n - 1), h(n)],
                tree: tree(n),
            });
            heads.insert(h(n), tree(n));
        }
        let tip = c(k);
        let installed = c(0);
        let mut w = Self {
            t,
            calls: vec![],
            chain,
            heads,
            file: Some(installed.clone()),
            tree: Some(installed.clone()),
            bytes: binary(&installed),
            reviews: vec![],
            merges: vec![],
            installs: vec![],
            schema: 8,
            tip_schema: 8,
            ont: "e".repeat(40),
            pin: "e".repeat(40),
            free: 50_000,
            build_busy: false,
            build_released: false,
            fetch_fails: false,
            start: None,
            close_fails: false,
            index_fails: false,
            inst: BTreeMap::new(),
            lock_inherited: vec![],
            build_wanted: vec![],
            call_inherited: vec![],
            nested: None,
            nested_result: None,
            lock: String::new(),
            same_content: false,
            origin_once: None,
            lost: false,
            invocation: None,
            refused: vec![],
            old_script: false,
            checks: vec![],
            engine: false,
            ont_install: (None, 0),
            ont_rollback: (None, 0),
            migrate_mode: None,
            roles_blob: None,
            roles_git_fails: false,
            migrate_exit: 0,
            migrates: vec![],
            backup_fails: false,
            legacy_backup_shape: false,
            schema_install_fails: false,
            schema_plan_fails: false,
            schema_breaking: false,
            schema_uncovered: vec![],
            schema_plan_sha256: "d".repeat(64),
            schema_accepted_by: vec![],
            schema_commits: vec![],
            units_store: vec![],
            schema_noop: false,
            marker_at_install: vec![],
            ls_tree_fails: false,
            cos: vec![],
            real_git: false,
            deploy: BTreeMap::new(),
            scripts: BTreeMap::new(),
            scripts_fail: false,
            schemas: BTreeMap::new(),
            schemas_fail: false,
            pg_corpus_present: false,
            pg_corpus_mode: None,
            units_fail: false,
            checkout_fails: false,
            lost_units: vec![],
            systemctl_fails: vec![],
            not_enabled: vec![],
            checks_at: vec![],
            xruns: vec![],
            own_etc: false,
            rhead: None,
            rcheckout_fails: false,
            pc: None,
            pc_ssh: PcSsh::Local,
            host_holds: std::collections::BTreeMap::new(),
            ont_unreadable: false,
            ont_version_bad: false,
            extra_env: vec![],
            clock_offset: std::time::Duration::ZERO,
            advance_on_pause: std::time::Duration::ZERO,
            neither: false,
            engine_ls_fails: false,
            name: "r",
            policy: None,
            real_accept: BTreeMap::new(),
            unreadable_accept: None,
            merge_base_reply: BTreeMap::new(),
            merge_tree_reply: BTreeMap::new(),
            wall_override: None,
            mark_merge_reply: None,
            gh_ci: None,
            gh_calls: vec![],
            gh_env_keys: vec![],
            pg_ddl_mock: None,
            no_sums: std::collections::BTreeSet::new(),
            extra_content: vec![],
            tree_overrides: BTreeMap::new(),
            hub: None,
            tip_switch: true,
            kill_at: None,
            probe_mock: BTreeMap::new(),
            probe_envs: vec![],
            probe_advance: std::time::Duration::ZERO,
            probe_seen: vec![],
            tip_policy_calls: 0,
            probe_tip_policy_reply: None,
            probe_tip_policy_advance: std::time::Duration::ZERO,
            probe_tip_policy_ms: None,
            real_ap_probes: false,
            real_probe_path: None,
            real_ap_bin: None,
        };
        w.lock = w.p("deliver.lock");
        for n in 1..=k {
            w.review(n, "o/r", "accept", "closed");
        }
        // Noise every search meets: a running review without a verdict, a repair, and an accepting
        // review of another repository, all of a head of the chain.
        w.review_row(json!({"head": h(1), "kind": "packet", "status": "running"}));
        w.review(1, "o/r", "repair", "closed");
        w.review(k, "x/other", "accept", "closed");
        let tarball = w.p(&format!("content-backup/{TARBALL}"));
        w.inst = BTreeMap::from([
            ("ap", installer(Some(&tip), None, 0, "", "")),
            (
                "content",
                installer(
                    None,
                    Some(&tip),
                    0,
                    &format!("installed {tip} files=2 paths=2 backup={tarball}\n"),
                    "",
                ),
            ),
            (
                "ap-rollback",
                installer(
                    Some(&installed),
                    None,
                    0,
                    &format!("ap 0.1.0 {installed}\n"),
                    "",
                ),
            ),
            (
                "content-rollback",
                installer(None, Some(&installed), 0, "rolled back\n", ""),
            ),
        ]);
        w
    }
}
fn installer(file: Option<&str>, tree: Option<&str>, exit: i32, out: &str, err: &str) -> Inst {
    Inst {
        file: file.map(|f| Some(f.to_owned())),
        tree: tree.map(|t| Some(t.to_owned())),
        exit,
        out: out.into(),
        err: err.into(),
    }
}
impl W {
    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_str().unwrap().to_owned()
    }
    /// The entry `deploy/<name>` (or `scripts/<name>` or `schemas/<name>`) of `commit`: its mode,
    /// object type and bytes.
    fn unit_at(&self, commit: &str, name: &str) -> Option<Unit> {
        if let Some(n) = name.strip_prefix("scripts/") {
            self.scripts.get(commit)?.get(n).cloned()
        } else if let Some(n) = name.strip_prefix("schemas/") {
            self.schemas.get(commit)?.get(n).cloned()
        } else {
            self.deploy.get(commit)?.get(name).cloned()
        }
    }
    /// `schemas/<name>` with `bytes` and `mode` at each commit c(n) of `ns`.
    fn schema(
        &mut self,
        ns: impl IntoIterator<Item = u32>,
        name: &str,
        mode: &'static str,
        bytes: &str,
    ) {
        for n in ns {
            let entry = (mode, "blob", bytes.as_bytes().to_vec());
            self.schemas
                .entry(c(n))
                .or_default()
                .insert(name.into(), entry);
        }
    }
    /// `scripts/<name>` with `bytes` and `mode` at each commit c(n) of `ns`.
    fn script(
        &mut self,
        ns: impl IntoIterator<Item = u32>,
        name: &str,
        mode: &'static str,
        bytes: &str,
    ) {
        for n in ns {
            let entry = (mode, "blob", bytes.as_bytes().to_vec());
            self.scripts
                .entry(c(n))
                .or_default()
                .insert(name.into(), entry);
        }
    }
    /// `deploy/<name>` with `bytes` at each commit c(n) of `ns`.
    fn unit(&mut self, ns: impl IntoIterator<Item = u32>, name: &str, bytes: &str) {
        for n in ns {
            let entry = ("100644", "blob", bytes.as_bytes().to_vec());
            self.deploy
                .entry(c(n))
                .or_default()
                .insert(name.into(), entry);
        }
    }
    /// The host's copy of a unit file, under `AP_UNIT_DIR`.
    fn host(&self, name: &str) -> String {
        self.p(&format!("units/{name}"))
    }
    /// The `systemctl` calls, in order, their words joined by a space.
    fn systemctl(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|(p, _, _)| p == "systemctl")
            .map(|(_, a, _)| a.join(" "))
            .collect()
    }
    fn tip(&self) -> String {
        self.chain.last().unwrap().id.clone()
    }
    fn tarball(&self) -> String {
        self.p(&format!("content-backup/{TARBALL}"))
    }
    /// A closed (or other `status`) review of `h(n)` with a report file whose digest it names.
    fn review(&mut self, n: u32, repository: &str, verdict: &str, status: &str) -> Value {
        let key = format!("rv-{}", self.reviews.len() + 1);
        let report = self.p(&format!("reports/{key}.md"));
        let bytes = format!("Verdict: {verdict}\n{}\n", h(n));
        std::fs::write(&report, &bytes).unwrap();
        let row = json!({"id": oid("review", &key), "kind": "packet", "head": h(n), "status": status,
            "verdict": verdict, "repository": repository, "report": report,
            "report_sha256": sha(bytes.as_bytes()), "closed_at": format!("2026-11-13T00:00:{:02}Z", self.reviews.len())});
        self.reviews.push(row.clone());
        row["id"].clone()
    }
    fn review_row(&mut self, mut row: Value) {
        row["id"] = oid("review", &format!("rv-{}", self.reviews.len() + 1));
        self.reviews.push(row);
    }
    /// The id of the accepting review of `h(n)` in `o/r` that the fixture made first.
    fn accepting(&self, n: u32) -> Value {
        self.reviews
            .iter()
            .find(|r| r["head"] == h(n) && r["verdict"] == "accept" && r["repository"] == "o/r")
            .unwrap()["id"]
            .clone()
    }
    fn request(&self) -> Value {
        let mut r = json!({"repository":"o/r","url":"https://example.invalid/o/r.git","state":self.p("state"),
            "build_lock":self.p("build.lock"),"by":"session-1","reason":"after a merge"});
        if self.engine {
            r["engine"] = json!({"repository": "o/engine", "url": EURL});
        }
        if self.own_etc {
            r["etc"] = json!({"repository": "o/r", "url": "https://example.invalid/other/r.git"});
        }
        if let Some(pc) = &self.pc {
            r["pc"] = pc.clone();
        }
        r
    }
    fn run(&mut self) -> (Value, u8) {
        let r = self.request();
        execute(self, &r)
    }
    fn run_with(&mut self, r: &Value) -> (Value, u8) {
        execute(self, r)
    }
    /// The timer's request: none of `by`, `reason`, `past`, `rollback`.
    fn timer(&self) -> Value {
        let mut r = self.request();
        let o = r.as_object_mut().unwrap();
        o.remove("by");
        o.remove("reason");
        r
    }
    /// A Lead's rollback request.
    fn rollback(&self) -> Value {
        let mut r = self.request();
        r["rollback"] = json!(true);
        r
    }
    /// A running attempt of the target that a dead call left.
    fn dead_attempt(&mut self, commit: &str, from: &str, from_sha256: &str) -> Value {
        let id = oid("install", "act-dead");
        self.installs.push(
            json!({"id": id, "target": target(), "kind": "forward", "repository": "o/r",
            "commit": commit, "attempt": 1, "from": from, "from_sha256": from_sha256, "by": "dead",
            "status": "running", "started_at": STARTED, "running_in": target()}),
        );
        id
    }
    /// A closed attempt of the target, older than every attempt a call starts and than a dead
    /// call's; each one newer than the one before.
    fn closed(&mut self, kind: &str, commit: &str, from: &str, outcome: &str, by: &str) -> Value {
        let n = self.installs.len();
        let id = oid("install", &format!("act-closed-{n}"));
        self.installs.push(
            json!({"id": id, "target": target(), "kind": kind, "repository": "o/r", "commit": commit,
            "attempt": 1, "from": from, "from_sha256": sha(&binary(from)), "by": by, "status": "closed",
            "started_at": format!("2026-11-14T09:{n:02}:00Z"), "outcome": outcome,
            "closed_at": format!("2026-11-14T09:{n:02}:30Z")}),
        );
        id
    }
    fn launched(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|(p, _, _)| p == "bash" || p.ends_with("/ontology/migrate"))
            .map(|(p, a, _)| {
                if p != "bash" {
                    return "migrate".to_owned();
                }
                let script = if a[0].ends_with("install-ap.sh") {
                    "ap"
                } else if a[0].ends_with("install-ont.sh") {
                    "ont"
                } else if a[0].ends_with("install-etc.sh") {
                    "etc"
                } else {
                    "content"
                };
                if script == "etc" && a[1] == "check" {
                    "etc-check".into()
                } else if a[1] == "rollback" {
                    format!("{script}-rollback")
                } else if a[1] == "backup" {
                    format!("{script}-backup")
                } else {
                    script.into()
                }
            })
            .collect()
    }
    fn applies(&self, action: &str) -> Vec<Value> {
        self.calls
            .iter()
            .filter(|(p, a, b)| {
                p == "ont" && a.first().is_some_and(|x| x == "action") && b["action_type"] == action
            })
            .map(|(_, _, b)| b.clone())
            .collect()
    }
    fn searches(&self) -> Vec<Value> {
        self.calls
            .iter()
            .filter(|(p, a, _)| p == "ont" && a.first().is_some_and(|x| x == "search"))
            .map(|(_, _, b)| b.clone())
            .collect()
    }
    fn last(&self) -> Option<Value> {
        let bytes = std::fs::read(self.p("state/last.json")).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
    fn ok(v: Value) -> Answer {
        let stdout = serde_json::to_vec(&v).unwrap();
        Ok(Reply {
            success: v["status"] == "ok",
            exit: None,
            bytes: stdout.clone(),
            stdout,
        })
    }
    fn text(success: bool, text: &str) -> Answer {
        Ok(Reply {
            success,
            exit: Some(if success { 0 } else { 1 }),
            bytes: text.as_bytes().to_vec(),
            stdout: text.as_bytes().to_vec(),
        })
    }
    fn merge_row(
        &mut self,
        status: &str,
        outcome: &str,
        merged_commit: &str,
        check_conclusion: &str,
        repository: &str,
    ) -> Value {
        let key = format!("mg-{}", self.merges.len() + 1);
        let id = oid("merge", &key);
        self.merges.push(json!({
            "id": id,
            "status": status,
            "outcome": outcome,
            "merged_commit": merged_commit,
            "check_conclusion": check_conclusion,
            "repository": repository,
        }));
        id
    }
    /// The commit whose files `content/` of `commit` holds.
    fn label(&self, commit: &str) -> String {
        if self.same_content && commit == self.tip() {
            c(0)
        } else {
            commit.to_owned()
        }
    }
    fn sums(&self, commit: &str) -> String {
        let commit = &self.label(commit);
        let mut files: Vec<&str> = vec!["AGENTS.md", "skills/a/SKILL.md"];
        files.extend(self.extra_content.iter().map(String::as_str));
        files.sort();
        files
            .into_iter()
            .map(|f| format!("{}  {f}\n", sha(&content(commit, f))))
            .collect()
    }
    fn reply(exit: i32, text: &str) -> Answer {
        Ok(Reply {
            success: exit == 0,
            exit: Some(exit),
            bytes: text.as_bytes().to_vec(),
            stdout: text.as_bytes().to_vec(),
        })
    }
    fn env_git(&mut self, a: &[String], body: &Value, ms: u64) -> Answer {
        assert_eq!(a.first().map(String::as_str), Some("-i"), "{a:?}");
        let git_pos = a
            .iter()
            .position(|x| x == "git")
            .unwrap_or_else(|| panic!("expected git in env call: {a:?}"));
        let mut git_dir: Option<String> = None;
        let mut saw_path = false;
        let mut saw_home = false;
        let mut saw_global = false;
        let mut saw_system = false;
        let mut saw_nosystem = false;
        let mut saw_attr_nosystem = false;
        for kv in &a[1..git_pos] {
            let (k, v) = kv
                .split_once('=')
                .unwrap_or_else(|| panic!("expected KEY=VAL in env call: {a:?}"));
            match k {
                "PATH" => saw_path = !v.is_empty(),
                "HOME" => saw_home = !v.is_empty(),
                "GIT_DIR" => git_dir = Some(v.to_owned()),
                "GIT_CONFIG_GLOBAL" => saw_global = v == "/dev/null",
                "GIT_CONFIG_SYSTEM" => saw_system = v == "/dev/null",
                "GIT_CONFIG_NOSYSTEM" => saw_nosystem = v == "1",
                "GIT_ATTR_NOSYSTEM" => saw_attr_nosystem = v == "1",
                other => panic!("unexpected env var {other} in env call: {a:?}"),
            }
        }
        assert!(
            saw_path && saw_home && saw_global && saw_system && saw_nosystem && saw_attr_nosystem,
            "missing required env isolation in {a:?}"
        );
        let git_args = &a[git_pos + 1..];
        assert!(
            git_args.len() >= 3 && git_args[0] == "-C" && git_args[2] == "--no-replace-objects",
            "expected git -C <dir> --no-replace-objects in {a:?}"
        );
        let dir = &git_args[1];
        if let Some(temp_dir) = git_dir {
            assert_eq!(
                dir, &temp_dir,
                "R75 temp bare call must pass -C <temp>: {a:?}"
            );
            let temp = std::path::Path::new(&temp_dir);
            assert!(temp.join("HEAD").is_file(), "missing HEAD in {temp_dir}");
            assert!(temp.join("refs").is_dir(), "missing refs/ in {temp_dir}");
            let cfg = std::fs::read_to_string(temp.join("config"))
                .unwrap_or_else(|e| panic!("missing config in {temp_dir}: {e}"));
            assert!(
                cfg.contains("[core]")
                    && cfg.contains("repositoryformatversion = 0")
                    && cfg.contains("bare = true"),
                "unexpected temp bare config: {cfg:?}"
            );
            let alt = std::fs::read_to_string(temp.join("objects/info/alternates"))
                .unwrap_or_else(|e| panic!("missing alternates in {temp_dir}: {e}"))
                .trim()
                .to_owned();
            assert!(
                std::path::Path::new(&alt).is_absolute(),
                "alternates must be absolute: {alt:?}"
            );
            let alt_canon = std::fs::canonicalize(&alt).unwrap_or_else(|_| PathBuf::from(&alt));
            for real_dir in self.real_accept.values() {
                let real_obj = PathBuf::from(real_dir).join(".git/objects");
                let real_canon = std::fs::canonicalize(&real_obj).unwrap_or(real_obj);
                if alt_canon == real_canon {
                    return call_locked("/usr/bin/env", a, body);
                }
            }
            let clone = self.p(&format!("state/{}", self.name));
            assert_eq!(
                alt,
                format!("{clone}/.git/objects"),
                "unexpected alternates {alt:?} in {a:?}"
            );
            let mut rewritten = git_args.to_vec();
            rewritten[1] = clone;
            return self.git(&rewritten, ms);
        }
        if let Some(real_dir) = self.real_accept.get(dir).cloned() {
            if git_args[3..] == ["rev-parse", "--git-path", "objects"] {
                return Self::text(true, &format!("{real_dir}/.git/objects\n"));
            }
            let mut rewritten = a.to_vec();
            rewritten[git_pos + 2] = real_dir;
            return call_locked("/usr/bin/env", &rewritten, body);
        }
        self.git(git_args, ms)
    }
    fn git(&mut self, a: &[String], ms: u64) -> Answer {
        if a[0] == "--no-optional-locks" {
            return self.checkout(a, ms);
        }
        let clone = self.p(&format!("state/{}", self.name));
        if a[0] == "init" {
            assert_eq!(a, args(&["init", "--quiet", &clone]));
            return Self::text(true, "");
        }
        assert_eq!(&a[..2], ["-C", clone.as_str()], "{a:?}");
        let rest: Vec<&str> = a[2..].iter().map(String::as_str).collect();
        match rest.as_slice() {
            ["fetch", ..] => Self::text(!self.fetch_fails, ""),
            ["show" | "rev-parse" | "ls-tree", ..] if self.lost => Self::text(false, ""),
            ["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"] => {
                let origin = self.origin_once.take().unwrap_or_else(|| self.tip());
                Self::text(!self.fetch_fails, &format!("{origin}\n"))
            }
            ["checkout", "--quiet", "--force", "--detach", k] => {
                let fails = self.checkout_fails || self.rcheckout_fails;
                if !fails {
                    self.rhead = Some((*k).to_owned());
                }
                Self::text(!fails, "")
            }
            ["rev-parse", "--verify", "HEAD^{commit}"] => match &self.rhead {
                Some(h) => Self::text(true, &format!("{h}\n")),
                None => Self::text(false, ""),
            },
            ["ls-tree", "-r", "-z", commit, "content/"] => {
                let mut entries: Vec<String> = vec![
                    "AGENTS.md".into(),
                    "README.md".into(),
                    "skills/a/SKILL.md".into(),
                ];
                if !self.no_sums.contains(*commit) {
                    entries.push("SHA256SUMS".into());
                }
                entries.extend(self.extra_content.iter().cloned());
                entries.sort();
                let mut out = Vec::new();
                for rel in entries {
                    let bytes = if rel == "README.md" {
                        b"repo readme\n".to_vec()
                    } else if rel == "SHA256SUMS" {
                        self.sums(commit).into_bytes()
                    } else {
                        content(&self.label(commit), &rel)
                    };
                    out.extend_from_slice(
                        format!("100644 blob {}\tcontent/{rel}\0", &sha(&bytes)[..40]).as_bytes(),
                    );
                }
                Ok(Reply {
                    success: true,
                    exit: Some(0),
                    bytes: out.clone(),
                    stdout: out,
                })
            }
            ["ls-tree", k, "deploy/"] => {
                let lines: String = self
                    .deploy
                    .get(*k)
                    .into_iter()
                    .flatten()
                    .map(|(n, (mode, kind, b))| {
                        format!("{mode} {kind} {}\tdeploy/{n}\n", &sha(b)[..40])
                    })
                    .collect();
                Self::text(!self.units_fail, &lines)
            }
            ["ls-tree", k, "--", paths @ ..] if paths.iter().all(|p| p.starts_with("scripts/")) => {
                let lines: String = paths
                    .iter()
                    .filter_map(|p| {
                        let (mode, kind, b) = self.unit_at(k, p)?;
                        Some(format!("{mode} {kind} {}\t{p}\n", &sha(&b)[..40]))
                    })
                    .collect();
                Self::text(!self.scripts_fail, &lines)
            }
            ["ls-tree", k, "--", paths @ ..] if paths.iter().all(|p| p.starts_with("schemas/")) => {
                let lines: String = paths
                    .iter()
                    .filter_map(|p| {
                        let (mode, kind, b) = self.unit_at(k, p)?;
                        Some(format!("{mode} {kind} {}\t{p}\n", &sha(&b)[..40]))
                    })
                    .collect();
                Self::text(!self.schemas_fail, &lines)
            }
            ["ls-tree", k, path]
                if path.starts_with("deploy/")
                    || path.starts_with("scripts/")
                    || path.starts_with("schemas/") =>
            {
                let line = self
                    .unit_at(k, path.strip_prefix("deploy/").unwrap_or(path))
                    .map_or(String::new(), |(mode, kind, b)| {
                        format!("{mode} {kind} {}\t{path}\n", &sha(&b)[..40])
                    });
                Self::text(true, &line)
            }
            [
                "rev-list",
                "--first-parent",
                range,
                "--",
                "ontology/work.schema.json",
            ] if range.contains("..") => {
                let lines = if self.schema_commits.is_empty() {
                    String::new()
                } else {
                    format!("{}\n", self.schema_commits.join("\n"))
                };
                Self::text(true, &lines)
            }
            ["rev-list", "--first-parent", base, "--", path] => {
                let name = path.strip_prefix("deploy/").unwrap_or(path);
                let mut at = self.chain.iter().find(|x| x.id == *base);
                let mut lines = String::new();
                while let Some(x) = at {
                    let parent = self.chain.iter().find(|p| x.parents.first() == Some(&p.id));
                    let before = parent.and_then(|p| self.unit_at(&p.id, name));
                    if self.unit_at(&x.id, name) != before {
                        lines.push_str(&format!("{}\n", x.id));
                    }
                    at = parent;
                }
                Self::text(true, &lines)
            }
            ["ls-tree", tip, "--", "deploy/roles.json"] => {
                assert_eq!(*tip, self.tip());
                let entry = self.roles_blob.map_or(String::new(), |_| {
                    format!("100644 blob {}\tdeploy/roles.json\n", "b".repeat(40))
                });
                Self::text(!self.roles_git_fails, &entry)
            }
            ["ls-tree", tip, "--", "engine"] => {
                assert_eq!(*tip, self.tip());
                let entry = match self.neither {
                    true => String::new(),
                    false => format!("040000 tree {}\tengine\n", self.pin),
                };
                Self::text(!self.engine_ls_fails, &entry)
            }
            [
                "ls-tree",
                _tip,
                "--",
                "engine/crates/ont-pg/src/bin/ont-pg-corpus.rs",
            ] => {
                let line = if self.pg_corpus_present {
                    format!(
                        "100644 blob {}\tengine/crates/ont-pg/src/bin/ont-pg-corpus.rs\n",
                        "c".repeat(40)
                    )
                } else {
                    String::new()
                };
                Self::text(true, &line)
            }
            ["ls-tree", tip, "--", "ontology/migrate"] => {
                assert_eq!(*tip, self.tip());
                let entry = self.migrate_mode.map_or(String::new(), |m| {
                    format!("{m} blob {}\tontology/migrate\n", "a".repeat(40))
                });
                Self::text(!self.ls_tree_fails, &entry)
            }
            ["show", spec] => {
                let (commit, path) = spec.split_once(':').unwrap();
                match path {
                    "content/SHA256SUMS" => {
                        if self.no_sums.contains(commit) {
                            Self::text(false, "")
                        } else {
                            Self::text(true, &self.sums(commit))
                        }
                    }
                    "content/README.md" => Self::text(true, "repo readme\n"),
                    p if p.starts_with("content/") => {
                        let rel = &p[8..];
                        let bytes = content(&self.label(commit), rel);
                        Ok(Reply {
                            success: true,
                            exit: Some(0),
                            bytes: bytes.clone(),
                            stdout: bytes,
                        })
                    }
                    "host/etc/agent-platform/policy.json" => {
                        self.tip_policy_calls += 1;
                        if self.tip_policy_calls >= 2 {
                            self.probe_tip_policy_ms = Some(ms);
                            self.clock_offset += self.probe_tip_policy_advance;
                            if let Some(reply) = self.probe_tip_policy_reply.clone() {
                                return match reply {
                                    ProbeReply::Timeout => Err(Failure {
                                        code: "process_failed",
                                        field: "git".to_owned(),
                                        detail: json!({"cause": "timeout", "ms": ms, "bound_ms": ms}),
                                    }),
                                    ProbeReply::Exit(code, out) => W::reply(code, &out),
                                };
                            }
                        }
                        Self::text(
                            true,
                            &json!({"deliver": {"train_release": self.tip_switch}}).to_string(),
                        )
                    }
                    "deploy/roles.json" => {
                        Self::text(self.roles_blob.is_some(), self.roles_blob.unwrap_or(""))
                    }
                    "ontology/work.schema.json" => Self::text(
                        true,
                        &json!({"format": 1, "version": self.tip_schema}).to_string(),
                    ),
                    p if p.starts_with("scripts/") || p.starts_with("schemas/") => {
                        match self.unit_at(commit, p) {
                            Some((_, "blob", b)) => {
                                Self::text(true, &String::from_utf8(b).unwrap())
                            }
                            _ => Self::text(false, ""),
                        }
                    }
                    p if p.starts_with("deploy/") => match self.unit_at(commit, &p[7..]) {
                        _ if self.lost_units.iter().any(|n| p[7..] == **n) => Self::text(false, ""),
                        Some((_, "blob", b)) => Self::text(true, &String::from_utf8(b).unwrap()),
                        _ => Self::text(false, ""),
                    },
                    _ => panic!("unexpected show {spec}"),
                }
            }
            ["rev-list", "--first-parent", "--parents", range] => {
                let (from, to) = range.split_once("..").unwrap();
                let Some(to_idx) = self.chain.iter().position(|c| c.id == to) else {
                    return Self::text(false, "");
                };
                if let Some(from_idx) = self.chain.iter().position(|c| c.id == from)
                    && from_idx >= to_idx
                {
                    return Self::text(true, "");
                }
                let mut lines = vec![];
                for commit in self.chain[..=to_idx].iter().rev() {
                    if commit.id == from {
                        break;
                    }
                    let mut words = vec![commit.id.clone()];
                    words.extend(commit.parents.iter().cloned());
                    lines.push(words.join(" "));
                }
                Self::text(true, &format!("{}\n", lines.join("\n")))
            }
            [
                "--no-replace-objects",
                "rev-list",
                "--parents",
                "-n",
                "1",
                spec,
            ] => {
                let commit = spec.strip_suffix("^{commit}").unwrap();
                if self.unreadable_accept.as_deref() == Some(commit) {
                    return Ok(Reply {
                        success: false,
                        exit: Some(128),
                        bytes: vec![],
                        stdout: vec![],
                    });
                }
                match self.chain.iter().find(|c| c.id == commit) {
                    Some(c) => {
                        let mut words = vec![c.id.clone()];
                        words.extend(c.parents.iter().cloned());
                        Self::text(true, &format!("{}\n", words.join(" ")))
                    }
                    None => Self::text(false, ""),
                }
            }
            ["--no-replace-objects", "rev-parse", "--git-path", "objects"] => {
                if self.lost {
                    Self::text(false, "")
                } else {
                    Self::text(true, &format!("{clone}/.git/objects\n"))
                }
            }
            ["--no-replace-objects", "rev-parse", own, second] => {
                let commit = own.strip_suffix("^{tree}").unwrap();
                let c = self.chain.iter().find(|c| c.id == commit).unwrap();
                assert_eq!(*second, format!("{}^{{tree}}", c.parents[1]));
                match c.parents.get(1).and_then(|p| self.heads.get(p)) {
                    Some(t) => Self::text(true, &format!("{}\n{t}\n", c.tree)),
                    None => Self::text(false, ""),
                }
            }
            ["--no-replace-objects", "merge-base", first, second] => {
                if let Some((exit, out)) = self
                    .merge_base_reply
                    .get(&((*first).to_owned(), (*second).to_owned()))
                {
                    Self::reply(*exit, out)
                } else {
                    Self::text(true, &format!("{first}\n"))
                }
            }
            ["--no-replace-objects", ..] if rest.contains(&"merge-tree") => {
                for setting in [
                    "merge.renames=true",
                    "merge.renameLimit=0",
                    "diff.renameLimit=0",
                    "merge.directoryRenames=false",
                    "merge.renormalize=false",
                    "core.autocrlf=false",
                    "diff.algorithm=myers",
                    "merge.default=text",
                    "core.attributesFile=/dev/null",
                ] {
                    assert!(
                        rest.windows(2).any(|w| w[0] == "-c" && w[1] == setting),
                        "missing -c {setting} in {rest:?}"
                    );
                }
                let mt = rest.iter().position(|w| *w == "merge-tree").unwrap();
                assert_eq!(rest.get(mt + 1), Some(&"--write-tree"), "{rest:?}");
                let (first, second) = (rest[mt + 2], rest[mt + 3]);
                if let Some((exit, out)) = self
                    .merge_tree_reply
                    .get(&(first.to_owned(), second.to_owned()))
                {
                    Self::reply(*exit, out)
                } else {
                    panic!("unexpected merge-tree call without scripted reply: {a:?}");
                }
            }
            ["rev-parse", own, second] => {
                let commit = own.strip_suffix("^{tree}").unwrap();
                assert_eq!(*second, format!("{commit}^2^{{tree}}"));
                let c = self.chain.iter().find(|c| c.id == commit).unwrap();
                match c.parents.get(1).and_then(|p| self.heads.get(p)) {
                    Some(t) => Self::text(true, &format!("{}\n{t}\n", c.tree)),
                    None => Self::text(false, ""),
                }
            }
            _ => panic!("unexpected git call {a:?}"),
        }
    }
    fn store(&mut self, a: &[String], body: &Value) -> Answer {
        let schema = json!({"work": {"sha256": "f".repeat(64), "version": self.schema}});
        match a[0].as_str() {
            "--version" => Self::text(true, &format!("ont 0.1.0 {}\n", self.ont)),
            "backup" => {
                assert_eq!(a, args(&["backup"]));
                let path = self.p("ont-state/ont/v2/backup/work-20261117T000000Z.sqlite");
                let status = if self.backup_fails { "refused" } else { "ok" };
                let result = if self.legacy_backup_shape {
                    json!({"path": path})
                } else {
                    json!({"files": [
                        {"domain": "academy_memory", "path": self.p("ont-state/ont/v2/backup/academy_memory-20261117T000000Z.sqlite"), "sha256": "a".repeat(64)},
                        {"domain": "work", "path": path, "sha256": "b".repeat(64)}
                    ], "retention_failure": null})
                };
                Self::ok(json!({"status": status, "result": result, "schema": schema}))
            }
            "get" => {
                assert_eq!(a, args(&["get"]));
                let target_id = &body["id"];
                let objects: Vec<Value> = self
                    .units_store
                    .iter()
                    .filter(|u| &u["id"] == target_id)
                    .map(|u| {
                        let fields: serde_json::Map<String, Value> = u
                            .as_object()
                            .unwrap()
                            .iter()
                            .filter(|(k, _)| *k != "id")
                            .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                            .collect();
                        json!({
                            "id": u["id"],
                            "head": "rev-1",
                            "observations": [{
                                "revision": "rev-1",
                                "change": "initial",
                                "fields": fields,
                            }]
                        })
                    })
                    .collect();
                Self::ok(json!({"status": "ok", "result": {"objects": objects}, "schema": schema}))
            }
            "schema" => {
                let (clone, tip) = (self.p(&format!("state/{}", self.name)), self.tip());
                if a.get(1).map(String::as_str) == Some("plan") {
                    assert_eq!(
                        a,
                        args(&[
                            "schema",
                            "plan",
                            &format!("{clone}/ontology/work.schema.json")
                        ])
                    );
                    if self.schema_plan_fails {
                        return Self::ok(json!({"status": "refused", "code": "schema_violation"}));
                    }
                    return Self::ok(json!({
                        "status": "ok",
                        "domain": "work",
                        "from": {"version": self.schema, "sha256": "e".repeat(64)},
                        "to": {"version": self.tip_schema, "sha256": "f".repeat(64)},
                        "breaking": self.schema_breaking,
                        "changes": [],
                        "uncovered": self.schema_uncovered,
                        "plan_sha256": self.schema_plan_sha256,
                    }));
                }
                let want = args(&[
                    "schema",
                    "install",
                    "--from",
                    &clone,
                    "--commit",
                    &tip,
                    "--path",
                    "ontology/work.schema.json",
                ]);
                let accepted_by = if a == want {
                    None
                } else if a.len() == want.len() + 2
                    && a[..want.len()] == want[..]
                    && a[want.len()] == "--accepted-by"
                {
                    Some(a[want.len() + 1].clone())
                } else {
                    panic!("unexpected ont schema call {a:?}");
                };
                self.schema_accepted_by.push(accepted_by);
                let marker = std::fs::read_to_string(self.p("state/migrate.pending")).ok();
                self.marker_at_install.push(marker);
                if self.schema_install_fails {
                    return Self::ok(json!({"status": "refused", "code": "schema_invalid"}));
                }
                if !self.schema_noop {
                    self.schema = self.tip_schema;
                }
                Self::ok(json!({"status": "ok", "result": {"version": self.schema}}))
            }
            "index" => {
                assert_eq!(a, args(&["index", "--source", "installed_binaries"]));
                let status = if self.index_fails { "refused" } else { "ok" };
                Self::ok(
                    json!({"status": status, "result": {"sources": [{"source": "installed_binaries", "status": status}]}, "schema": schema}),
                )
            }
            "search" => {
                let kind = body["object_type"].as_str().unwrap();
                let (rows, allowed): (&Vec<Value>, &[&str]) = match kind {
                    "review" => (&self.reviews, &["kind", "head", "status"]),
                    "install" => (
                        &self.installs,
                        &["target", "status", "commit", "kind", "owner_word"],
                    ),
                    "merge" => (
                        &self.merges,
                        &["outcome", "merged_commit", "check_conclusion"],
                    ),
                    _ => panic!("unexpected search {body}"),
                };
                let all = body["where"]["all"].as_array().unwrap();
                // The engine answers `qualified: false` to a filter on an optional property as soon
                // as one scanned object lacks it.
                let qualified = all
                    .iter()
                    .all(|f| allowed.contains(&f["eq"][0].as_str().unwrap()));
                let objects: Vec<Value> = rows
                    .iter()
                    .filter(|r| {
                        all.iter()
                            .all(|f| r[f["eq"][0].as_str().unwrap()] == f["eq"][1])
                    })
                    .map(|r| {
                        let fields: serde_json::Map<String, Value> = r
                            .as_object()
                            .unwrap()
                            .iter()
                            .filter(|(k, _)| *k != "id")
                            .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                            .collect();
                        json!({"id": r["id"], "head": {"fields": fields}})
                    })
                    .collect();
                Self::ok(
                    json!({"status": "ok", "result": {"basis": {"qualified": qualified, "unresolved_excluded": 0},
                    "objects": objects, "continuation": null, "kind": "object_set"}, "schema": schema}),
                )
            }
            "action" => {
                assert_eq!(a, args(&["action", "apply", "--client", "ap-deliver"]));
                assert_eq!(body["agent"], "ap-deliver");
                assert_eq!(body["role"], "deliver");
                let rid = body["request_id"].as_str().unwrap().to_owned();
                let p = body["parameters"].clone();
                if body["action_type"] == "start_install" {
                    match self.start.take() {
                        Some(Start::Json(v)) => return Self::ok(v),
                        Some(Start::Fail) => {
                            return Err(Failure {
                                code: "process_failed",
                                field: "ont".into(),
                                detail: Value::Null,
                            });
                        }
                        None => (),
                    }
                    let id = oid("install", &format!("act-{rid}"));
                    if self.installs.iter().any(|i| i["id"] == id) {
                        return Self::ok(
                            json!({"status": "ok", "result": {"outcome": "already_applied", "edits": [{"change": "initial", "id": id}]}}),
                        );
                    }
                    if self
                        .installs
                        .iter()
                        .any(|i| i["target"] == p["target"] && i["status"] == "running")
                    {
                        return Self::ok(
                            json!({"status": "refused", "code": "submission_criteria", "failed": ["install_running"]}),
                        );
                    }
                    let mut row = p.clone();
                    let started = format!("2026-11-14T11:00:{:02}Z", self.installs.len());
                    (row["id"], row["status"], row["started_at"]) =
                        (id.clone(), json!("running"), json!(started));
                    row["running_in"] = p["target"].clone();
                    self.installs.push(row);
                    return Self::ok(
                        json!({"status": "ok", "result": {"outcome": "applied", "edits": [{"change": "initial", "id": id}]}, "schema": schema}),
                    );
                }
                if body["action_type"] == "mark_merge_installed" {
                    if let Some(reply) = self.mark_merge_reply.take() {
                        return Self::ok(reply);
                    }
                    if let Some(inst) = p.get("install") {
                        let ok_inst = self.installs.iter().any(|i| {
                            &i["id"] == inst
                                && i["status"] == "closed"
                                && i["outcome"] == "installed"
                        });
                        if !ok_inst {
                            return Self::ok(json!({
                                "status": "refused",
                                "code": "submission_criteria",
                                "failed": ["install_not_closed"]
                            }));
                        }
                    }
                    let Some(row) = self.merges.iter_mut().find(|m| m["id"] == p["merge"]) else {
                        return Self::ok(json!({
                            "status": "refused",
                            "code": "submission_criteria",
                            "failed": ["merge_not_landed"]
                        }));
                    };
                    if row["outcome"] != "landed" || !row["installed_at"].is_null() {
                        return Self::ok(json!({
                            "status": "refused",
                            "code": "submission_criteria",
                            "failed": ["merge_not_landed"]
                        }));
                    }
                    row["installed_at"] = json!("2026-11-14T12:00:00Z");
                    row["install_seconds"] = p["install_seconds"].clone();
                    if let Some(inst) = p.get("install") {
                        row["install"] = inst.clone();
                    }
                    return Self::ok(json!({
                        "status": "ok",
                        "result": {"outcome": "applied", "edits": [{"change": "update", "id": p["merge"]}]},
                        "schema": schema
                    }));
                }
                assert_eq!(body["action_type"], "close_install");
                if self.close_fails {
                    return Err(Failure {
                        code: "process_failed",
                        field: "ont".into(),
                        detail: Value::Null,
                    });
                }
                let row = self
                    .installs
                    .iter_mut()
                    .find(|i| i["id"] == p["install"])
                    .unwrap();
                if row["status"] != "running" {
                    return Self::ok(
                        json!({"status": "refused", "code": "submission_criteria", "failed": ["install_not_running"]}),
                    );
                }
                for (k, v) in p.as_object().unwrap() {
                    if k != "install" {
                        row[k] = v.clone();
                    }
                }
                row["status"] = json!("closed");
                row.as_object_mut().unwrap().remove("running_in");
                let edits = json!([{"change": "update", "id": p["install"]}, {"change": "update", "id": p["install"]}]);
                Self::ok(
                    json!({"status": "ok", "result": {"outcome": "applied", "edits": edits}, "schema": schema}),
                )
            }
            "fn" => {
                assert_eq!(a, args(&["fn", "sql_check_host"]));
                let host = body["parameters"]["host"].as_str().unwrap_or("");
                match self.host_holds.get(host) {
                    None | Some(Ok(0)) => Self::ok(json!({
                        "status": "ok",
                        "function": "sql_check_host",
                        "answer": {
                            "host": host,
                            "active_holds": 0,
                            "admitted": true
                        }
                    })),
                    Some(Ok(n)) => Self::ok(json!({
                        "status": "ok",
                        "function": "sql_check_host",
                        "answer": {
                            "host": host,
                            "active_holds": n,
                            "admitted": false
                        }
                    })),
                    Some(Err(code)) => Self::ok(json!({
                        "status": "refused",
                        "code": code
                    })),
                }
            }
            _ => panic!("unexpected ont call {a:?}"),
        }
    }
}
impl Drop for W {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.t);
    }
}
/// Whether this process holds `path` open on a descriptor without close-on-exec.
fn inherited(path: &str) -> bool {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .any(|e| {
            let fd = e.file_name().to_string_lossy().into_owned();
            let to = std::fs::read_link(e.path()).ok();
            let flags =
                std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap_or_default();
            let flags = flags
                .lines()
                .find_map(|l| l.strip_prefix("flags:"))
                .and_then(|f| u32::from_str_radix(f.trim(), 8).ok());
            to.is_some_and(|t| t.to_str() == Some(path))
                && flags.is_some_and(|f| f & 0o2_000_000 == 0)
        })
}
/// Whether a process holds a record lock (`fcntl`) on `path`, as /proc/locks lists it.
fn record_locked(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let inode = format!(":{}", meta.ino());
    let locks = std::fs::read_to_string("/proc/locks").unwrap();
    locks.lines().any(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        f.get(1) == Some(&"POSIX") && f.get(5).is_some_and(|file| file.ends_with(&inode))
    })
}
impl System for W {
    fn call(&mut self, program: &str, a: &[String], body: &Value, ms: u64) -> Answer {
        self.call_inherited.push(inherited(&self.lock));
        if program == "bash" && a.len() == 3 && a[1] == "rollback-check" {
            self.checks.push((a[0].clone(), a[2].clone()));
            self.checks_at.push(self.calls.len());
            return Self::text(!self.old_script && !self.refused.contains(&a[2]), "");
        }
        self.calls.push((program.into(), a.to_vec(), body.clone()));
        self.dies();
        if program.starts_with(&self.p("state/release/")) {
            return released(program, a, body);
        }
        if program == self.p("ont-bin/ont") {
            if let Some(mock) = &self.pg_ddl_mock {
                if a == ["help"] {
                    return match mock {
                        PgDdlMock::HeldLegacy => {
                            Self::text(true, r#"{"commands":[{"command":"schema check"}]}"#)
                        }
                        PgDdlMock::CurrentOk | PgDdlMock::CheckDdlFailed => {
                            Self::text(true, r#"{"commands":[{"command":"pg check-ddl"}]}"#)
                        }
                    };
                }
                if a.first().map(String::as_str) == Some("pg")
                    && a.get(1).map(String::as_str) == Some("check-ddl")
                {
                    return match mock {
                        PgDdlMock::CurrentOk => Self::text(
                            true,
                            &json!({
                                "ok": true,
                                "phase": "active",
                                "hot_pack_version": 2,
                                "expected_hot_pack_version": 2,
                                "pack_upgrade_required": false,
                                "pack_version_newer": false,
                                "installed_ddl_digest": "d".repeat(64),
                            })
                            .to_string(),
                        ),
                        PgDdlMock::CheckDdlFailed => Self::text(false, "pg check-ddl failed\n"),
                        PgDdlMock::HeldLegacy => {
                            panic!("unexpected ont pg check-ddl on HeldLegacy")
                        }
                    };
                }
            }
            assert_eq!(a, ["--version"]);
            if self.ont_version_bad {
                return Self::text(true, "ont 0.1.0 unknown\n");
            }
            return Self::text(true, &format!("ont 0.1.0 {}\n", self.ont));
        }
        if program == self.p("bin/ap") {
            assert_eq!(a, ["--version"]);
            return match &self.file {
                Some(f) => Self::text(true, &format!("ap 0.1.0 {f}\n")),
                None => Self::text(false, ""),
            };
        }
        match program {
            "bash" if a.len() >= 10 && a[0] == "-c" && a[2] == "ap-deliver-ont-pg-corpus" => {
                let script = &a[1];
                assert!(script.contains("unset GIT_DIR"), "missing unset GIT_DIR");
                assert!(
                    script.contains("cd \"$tmp/engine\""),
                    "missing cd $tmp/engine"
                );
                assert!(
                    script.contains("timeout --kill-after=20s"),
                    "missing timeout --kill-after=20s"
                );
                assert!(
                    script.contains("> \"$tmp/build.log\" 2>&1"),
                    "missing build.log redirect"
                );
                assert!(
                    script.contains("10485760"),
                    "missing 10 GiB free-space check"
                );
                assert!(
                    script.contains("install -m 0600"),
                    "missing 0600 rollback mode"
                );
                assert!(script.contains("target_symlink"), "missing symlink refusal");
                let tree = &a[5];
                let state = &a[6];
                let bin_dir = &a[7];
                match self.pg_corpus_mode {
                    Some("install") => {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::create_dir_all(state).unwrap();
                        std::fs::create_dir_all(bin_dir).unwrap();
                        let target = format!("{bin_dir}/ont-pg-corpus");
                        let mut rb = String::new();
                        if let Ok(old) = std::fs::read(&target) {
                            let old_sha = sha(&old);
                            rb = format!("{state}/ont-pg-corpus.before-{}", &old_sha[..12]);
                            std::fs::write(&rb, &old).unwrap();
                            std::fs::set_permissions(&rb, std::fs::Permissions::from_mode(0o600))
                                .unwrap();
                        }
                        let new_bytes = b"#!/bin/sh\necho ont-pg-corpus\n";
                        let new_sha = sha(new_bytes);
                        std::fs::write(&target, new_bytes).unwrap();
                        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                            .unwrap();
                        std::fs::write(format!("{state}/ont-pg-corpus.tree"), format!("{tree}\n"))
                            .unwrap();
                        Self::text(true, &format!("OK {new_sha} {rb}\n"))
                    }
                    _ => Self::text(false, "build failed\n"),
                }
            }
            "/usr/bin/env" => self.env_git(a, body, ms),
            "git" => self.git(a, ms),
            "ont" => self.store(a, body),
            "df" => {
                assert_eq!(a, args(&["-BM", "--output=avail", &self.p("state")]));
                if let Some(mut second) = self.nested.take() {
                    let r = second.request();
                    self.nested_result = Some(execute(&mut *second, &r));
                }
                Self::text(true, &format!("Avail\n{}M\n", self.free))
            }
            "systemctl" => {
                assert_eq!(ms, 120_000);
                let words = a.join(" ");
                if a[0] == "is-enabled" {
                    let on = !self.not_enabled.contains(&a[1]);
                    return Self::text(on, if on { "enabled\n" } else { "disabled\n" });
                }
                Self::text(!self.systemctl_fails.contains(&words), "")
            }
            "flock" => {
                if a[0] == "-n" {
                    assert_eq!(a, args(&["-n", &self.p("build.lock"), "true"]));
                    Self::text(!self.build_busy, "")
                } else {
                    assert!(self.applies("start_install").is_empty() && self.launched().is_empty());
                    assert_eq!(a, args(&["-w", "3", &self.p("build.lock"), "true"]));
                    assert_eq!(ms, 13_000);
                    Self::text(self.build_released, "")
                }
            }
            "docker" if self.pg_ddl_mock.is_some() => Self::text(true, ""),
            "gh" if self.hub.is_some() => {
                self.gh_calls.push(a.to_vec());
                let tip = self.tip();
                let hub = self.hub.as_mut().unwrap();
                let wf = hub.expected_workflow.rsplit('/').next().unwrap();
                let runs = format!(
                    "repos/o/r/actions/workflows/{wf}/runs?branch={}&event=push&head_sha={tip}&per_page=20",
                    hub.expected_branch,
                );
                let artifacts = format!(
                    "repos/o/r/actions/runs/{}/artifacts?per_page=100",
                    hub.run["id"]
                );
                assert_eq!((a.len(), a[0].as_str()), (2, "api"));
                match a[1].as_str() {
                    p if p == runs => {
                        hub.run_reads += 1;
                        let mut run = hub.run.clone();
                        let found: Vec<Value> = if hub.run_reads <= hub.appear_after {
                            vec![]
                        } else {
                            if hub.run_reads <= hub.appear_after + hub.complete_after
                                && run.is_object()
                            {
                                run["status"] = json!("in_progress");
                            }
                            Some(run).filter(Value::is_object).into_iter().collect()
                        };
                        let total = hub.runs_total.clone().unwrap_or_else(|| json!(found.len()));
                        Self::text(
                            !hub.down,
                            &json!({"total_count": total, "workflow_runs": found}).to_string(),
                        )
                    }
                    p if p == artifacts => {
                        let total = hub
                            .artifacts_total
                            .clone()
                            .unwrap_or_else(|| json!(hub.artifacts.len()));
                        Self::text(
                            true,
                            &json!({"total_count": total, "artifacts": hub.artifacts}).to_string(),
                        )
                    }
                    p => panic!("unexpected read of GitHub: {p}"),
                }
            }
            "gh" => {
                self.gh_calls.push(a.to_vec());
                match self.gh_ci.clone() {
                    Some(GhCiMock::OkJson(v)) => {
                        let v = actions_view(&v, a.get(1).map_or("", String::as_str)).unwrap_or(v);
                        Self::text(true, &v.to_string())
                    }
                    Some(GhCiMock::Raw {
                        success,
                        exit,
                        stdout,
                    }) => Ok(Reply {
                        success,
                        exit,
                        bytes: stdout.as_bytes().to_vec(),
                        stdout: stdout.as_bytes().to_vec(),
                    }),
                    Some(GhCiMock::SpawnError) => Err(Failure {
                        code: "process_failed",
                        field: "gh".into(),
                        detail: Value::Null,
                    }),
                    Some(GhCiMock::Panic) => {
                        panic!("unexpected gh call during offline path: {a:?}")
                    }
                    None => panic!("unexpected program gh {a:?}"),
                }
            }
            _ => panic!("unexpected program {program} {a:?}"),
        }
    }
    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        if program == "gh" {
            self.gh_env_keys
                .push(env.iter().map(|(k, _)| (*k).to_owned()).collect());
        }
        if let Some((which, name)) = self.probe_kind(program, args) {
            self.calls
                .push((program.into(), args.to_vec(), input.clone()));
            self.dies();
            self.probe_seen.push((which.to_owned(), name.to_owned()));
            self.probe_envs.push((
                which.to_owned(),
                name.to_owned(),
                env.iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            ));
            self.clock_offset += self.probe_advance;
            if self.real_ap_probes && program.ends_with("/ap") {
                let mut e: Vec<(&str, &str)> = env.to_vec();
                if let Some(p) = self.real_probe_path.as_deref() {
                    e.push(("PATH", p));
                }
                let bin = self.real_ap_bin.as_deref().unwrap_or(program);
                return ap::deliver::run_probe_command(bin, args, input, ms, &e);
            }
            return self.probe_reply(which, name, ms);
        }
        self.call(program, args, input, ms)
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path == self.p("ont-bin/ont") {
            if self.ont_unreadable {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            if let Ok(bytes) = std::fs::read(path) {
                return Ok(bytes);
            }
            return Ok(engine_binary(&self.ont));
        }
        if path == self.p("bin/ap") {
            return match self.file {
                Some(_) => Ok(self.bytes.clone()),
                None => Err(std::io::ErrorKind::NotFound.into()),
            };
        }
        if let Some(rel) = path.strip_prefix(&format!("{}/", self.p("agents"))) {
            if let Some(ov) = self.tree_overrides.get(rel) {
                return match ov {
                    Some(bytes) => Ok(bytes.clone()),
                    None => Err(std::io::ErrorKind::NotFound.into()),
                };
            }
            return match &self.tree {
                Some(t) => Ok(content(&self.label(t), rel)),
                None => Ok(b"half swapped".to_vec()),
            };
        }
        if !std::fs::metadata(path)?.is_file() {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        std::fs::read(path)
    }
    fn path_exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists() || path.ends_with("/ont/v2")
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        self.lock_inherited.push(inherited(&self.lock));
        self.build_wanted.push(record_locked(&self.p("build.lock")));
        let env_map: serde_json::Map<String, Value> =
            env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        self.calls.push((
            argv[0].clone(),
            argv[1..].to_vec(),
            json!({"cwd": cwd, "env": env_map}),
        ));
        self.dies();
        if argv[0] == "prlimit" {
            return self.launch_download(argv, files);
        }
        if argv[0] == "tailscale" {
            assert_eq!(argv.len(), 4, "tailscale argv: {argv:?}");
            assert_eq!(argv[1], "ssh");
            let [stdin, stdout, stderr] = files;
            return match &mut self.pc_ssh {
                PcSsh::LocalExcept(login) if *login == argv[2] => marked("sh")
                    .args(["-c", "exit 255"])
                    .env_clear()
                    .stdin(stdin)
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn_marked(),
                PcSsh::Local | PcSsh::LocalExcept(_) => marked("sh")
                    .args(["-c", &argv[3]])
                    .stdin(stdin)
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn_marked(),
                PcSsh::Script(q) => {
                    let (exit, out) = q.pop_front().unwrap_or((1, String::new()));
                    marked("sh")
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
                        .spawn_marked()
                }
                PcSsh::Hang => marked("sh")
                    .args(["-c", "sleep 60"])
                    .stdin(stdin)
                    .stdout(stdout)
                    .stderr(stderr)
                    .spawn_marked(),
            };
        }
        if argv[0].ends_with("/ontology/migrate") || argv[1].ends_with("/scripts/install-ont.sh") {
            return self.launch_engine(argv, files);
        }
        if argv[1].ends_with("/scripts/install-etc.sh") {
            return self.launch_etc(argv, files);
        }
        assert_eq!(argv[0], "bash");
        let script = if argv[1].ends_with("/scripts/install-ap.sh") {
            "ap"
        } else {
            assert!(argv[1].ends_with("/scripts/install-content.sh"));
            "content"
        };
        let name = if argv[2] == "rollback" {
            format!("{script}-rollback")
        } else if argv[2] == "backup" {
            format!("{script}-backup")
        } else {
            script.to_owned()
        };
        if name == "ap-backup" {
            let inst = self.inst.get("ap-backup").cloned();
            let (exit, out, err) = match inst {
                Some(i) => (i.exit, i.out, i.err),
                None => {
                    let s = sha(&self.bytes);
                    let kept = self.p(&format!("backup/ap.before-{}", &s[..7]));
                    std::fs::write(&kept, &self.bytes).unwrap();
                    (0, format!("backup={kept}\nsha256={s}\n"), String::new())
                }
            };
            let [stdin, stdout, stderr] = files;
            return marked("sh")
                .args([
                    "-c",
                    "printf '%s' \"$1\"; printf '%s' \"$2\" >&2; exit \"$3\"",
                    "sh",
                ])
                .args([&out, &err, &exit.to_string()])
                .env_clear()
                .stdin(stdin)
                .stdout(stdout)
                .stderr(stderr)
                .spawn_marked();
        }
        if name == "content-backup" {
            let inst = self.inst.get("content-backup").cloned();
            let (exit, out, err) = match inst {
                Some(i) => (i.exit, i.out, i.err),
                None => {
                    let before = self.tree.as_deref().map(|t| self.label(t));
                    let path = self.tarball();
                    let bytes = tar_files(before.as_deref(), &self.extra_content);
                    let s = sha(&bytes);
                    std::fs::write(&path, &bytes).unwrap();
                    let base = std::path::Path::new(&path)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    std::fs::write(format!("{path}.sha256"), format!("{s}  {base}\n")).unwrap();
                    std::fs::write(format!("{path}.paths"), "AGENTS.md\nskills/a\n").unwrap();
                    (0, format!("backup={path}\nsha256={s}\n"), String::new())
                }
            };
            let [stdin, stdout, stderr] = files;
            return marked("sh")
                .args([
                    "-c",
                    "printf '%s' \"$1\"; printf '%s' \"$2\" >&2; exit \"$3\"",
                    "sh",
                ])
                .args([&out, &err, &exit.to_string()])
                .env_clear()
                .stdin(stdin)
                .stdout(stdout)
                .stderr(stderr)
                .spawn_marked();
        }
        let inst = self.inst[name.as_str()].clone();
        if name == "ap" && inst.file.is_some() && self.file.is_some() {
            // install-ap.sh keeps the previous file as ap.before-<first 7 hex of its sha256>.
            let kept = self.p(&format!("backup/ap.before-{}", &sha(&self.bytes)[..7]));
            std::fs::write(kept, &self.bytes).unwrap();
        }
        if name == "content" && inst.exit != 2 {
            // The tarball it prints, or the fixture's: the tree it replaces.
            let printed = [(&inst.out, "backup="), (&inst.err, "kept copy ")]
                .into_iter()
                .find_map(|(text, marker)| Some(text.split_once(marker)?.1.trim().to_owned()));
            let before = self.tree.as_deref().map(|t| self.label(t));
            let path = printed.unwrap_or_else(|| self.tarball());
            std::fs::write(path, tar_files(before.as_deref(), &self.extra_content)).unwrap();
        }
        if let Some(f) = inst.file {
            self.bytes = binary(f.as_deref().unwrap_or("none"));
            self.file = f;
        }
        if let Some(t) = inst.tree {
            self.tree = t;
        }
        let [stdin, stdout, stderr] = files;
        marked("sh")
            .args([
                "-c",
                "printf '%s' \"$1\"; printf '%s' \"$2\" >&2; exit \"$3\"",
                "sh",
            ])
            .args([&inst.out, &inst.err, &inst.exit.to_string()])
            .env_clear()
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn_marked()
    }
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now() + self.clock_offset
    }
    fn wall(&self) -> std::time::SystemTime {
        self.wall_override
            .unwrap_or_else(|| std::time::SystemTime::now() + self.clock_offset)
    }
    fn pause(&mut self, duration: std::time::Duration) {
        if self.advance_on_pause.is_zero() {
            std::thread::sleep(duration);
        } else {
            self.clock_offset += self.advance_on_pause;
        }
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    fn environment(&self) -> Vec<(String, String)> {
        vec![
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("AP_INSTALL_DIR".into(), self.p("bin")),
            ("AP_BACKUP_DIR".into(), self.p("backup")),
            ("AP_CONTENT_DST".into(), self.p("agents")),
            ("AP_CONTENT_BACKUP_DIR".into(), self.p("content-backup")),
            ("AP_DELIVER_LOCK".into(), self.lock.clone()),
            ("AP_UNIT_DIR".into(), self.p("units")),
            ("AP_INSTALL_LOCK".into(), self.p("install.lock")),
            ("AP_LIB_DIR".into(), self.p("lib")),
            ("AP_SHARE_DIR".into(), self.p("share")),
            ("ONT_INSTALL_BIN_DIR".into(), self.p("ont-bin")),
            ("ONT_INSTALL_STATE_DIR".into(), self.p("ont-state")),
        ]
        .into_iter()
        .chain(self.invocation.clone().map(|v| ("INVOCATION_ID".into(), v)))
        .chain(self.extra_env.clone())
        .collect()
    }
}

fn end(v: &Value) -> (&str, &str) {
    (
        v["end"].as_str().unwrap_or("?"),
        v["code"].as_str().unwrap_or(""),
    )
}
/// The call refused with `code`, exit 2, called no installer and applied no `start_install`.
fn refused(w: &W, v: &Value, exit: u8, code: &str) {
    assert_eq!((end(v), exit), (("refused", code), 2), "{v}");
    assert!(w.launched().is_empty(), "an installer ran: {v}");
    assert!(
        w.installs.iter().all(|i| i["by"] != "session-1"),
        "an attempt was applied: {v}"
    );
    assert_eq!(v["installers"], json!([]));
    assert_eq!(w.last().as_ref(), Some(v));
}
fn rows(v: &Value) -> Vec<(String, Value, Value)> {
    v["installers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["name"].as_str().unwrap().to_owned(),
                r["exit"].clone(),
                r["code"].clone(),
            )
        })
        .collect()
}
fn row(name: &str, exit: i64, code: Option<&str>) -> (String, Value, Value) {
    (name.into(), json!(exit), json!(code))
}
fn kept(w: &W) -> String {
    w.p(&format!("backup/ap.before-{}", &sha(&binary(&c(0)))[..7]))
}

// ---- D1 no effect without a newly applied attempt ------------------------------------------------

// spec: specs/ap/deliver.md#R27
#[test]
fn d1_no_installer_when_start_is_refused() {
    let mut w = W::new();
    w.start = Some(Start::Json(
        json!({"status": "refused", "code": "submission_criteria", "failed": ["review_not_accepting"]}),
    ));
    let (v, exit) = w.run();
    refused(&w, &v, exit, "store_refused");
    assert_eq!(v["detail"], json!({"store": "review_not_accepting"}));
    assert_eq!(w.applies("start_install").len(), 1);
}

// spec: specs/ap/deliver.md#R27
#[test]
fn d1_no_installer_when_start_is_already_applied() {
    let mut w = W::new();
    let id = oid("install", "act-earlier");
    w.start = Some(Start::Json(
        json!({"status": "ok", "result": {"outcome": "already_applied", "edits": [{"change": "initial", "id": id}]}}),
    ));
    let (v, exit) = w.run();
    refused(&w, &v, exit, "store_refused");
    assert_eq!(v["detail"], json!({"store": "already_applied"}));
    assert_eq!(v["install"], Value::Null);
}

// spec: specs/ap/deliver.md#R27
#[test]
fn d1_no_installer_when_the_store_fails() {
    let mut w = W::new();
    w.start = Some(Start::Fail);
    let (v, exit) = w.run();
    refused(&w, &v, exit, "store_unreadable");
    assert_eq!(v["detail"], json!({"store": null}));
    // An answer that is not JSON is a failure too.
    let mut w = W::new();
    w.start = Some(Start::Json(json!("not an object")));
    let (v, exit) = w.run();
    refused(&w, &v, exit, "store_unreadable");
}

// ---- D3 one commit -----------------------------------------------------------------------------

// spec: specs/ap/deliver.md#R15
// spec: specs/ap/deliver.md#R29
#[test]
fn d3_installed_needs_both_reads() {
    let mut w = W::new();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        (v["outcome"].clone(), v["to"].clone()),
        (json!("installed"), json!(c(2)))
    );
    assert_eq!(
        rows(&v),
        [
            row("ap-backup", 0, None),
            row("content-backup", 0, None),
            row("content", 0, None),
            row("ap", 0, None),
        ]
    );
    // Both installers exit 0 and the tree is still at the installed commit: not installed. Both
    // content (unconditionally, to revert any additive skills / .content-paths) and binary roll back.
    let mut w = W::new();
    w.inst.get_mut("content").unwrap().tree = None;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("failed_restored", ""), 3), "{v}");
    assert_eq!(
        w.launched(),
        [
            "ap-backup",
            "content-backup",
            "content",
            "ap",
            "content-rollback",
            "ap-rollback"
        ]
    );
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        (close["outcome"].clone(), close["to"].clone()),
        (json!("failed_restored"), json!(c(0)))
    );
    // The file stays where it was and the tree moves: not installed either.
    let mut w = W::new();
    w.inst.get_mut("ap").unwrap().file = None;
    let (v, _) = w.run();
    assert_ne!(v["outcome"], "installed", "{v}");
    assert_eq!(
        w.launched(),
        [
            "ap-backup",
            "content-backup",
            "content",
            "ap",
            "content-rollback"
        ]
    );
}

// spec: specs/ap/deliver.md#R29
// spec: specs/ap/deliver.md#R34
#[test]
fn d3_content_failure_rolls_the_binary_back() {
    let mut w = W::new();
    let tarball = w.tarball();
    let content = w.inst.get_mut("content").unwrap();
    (content.tree, content.exit, content.out) = (None, 1, String::new());
    content.err =
        format!("install_failed_restored@/x: the previous files are back; kept copy {tarball}\n");
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "content_failed_restored"), 3),
        "{v}"
    );
    assert_eq!(
        rows(&v),
        [
            row("ap-backup", 0, None),
            row("content-backup", 0, None),
            row("content", 1, Some("content_failed_restored")),
            row("content-rollback", 0, None),
        ]
    );
    assert_eq!(w.file.as_deref(), Some(c(0).as_str()));
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(close["code"], "content_failed_restored");
    assert_eq!(
        (
            close["rollback_binary"].clone(),
            close["rollback_content"].clone()
        ),
        (json!(kept(&w)), json!(tarball))
    );
}

// spec: specs/ap/deliver.md#R29
#[test]
fn d3_rollback_that_fails_ends_failed() {
    let mut w = W::new();
    let tarball = w.tarball();
    let content = w.inst.get_mut("content").unwrap();
    (content.tree, content.exit, content.out) = (Some(None), 1, String::new());
    content.err =
        format!("restore_failed@/x/AGENTS.md\ninstall_failed_restored@/x: kept copy {tarball}\n");
    let back = w.inst.get_mut("content-rollback").unwrap();
    (back.tree, back.exit, back.err) = (None, 2, "refuse: tarball missing\n".into());
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed", "content_failed_restored"), 4),
        "{v}"
    );
    assert_eq!(
        rows(&v),
        [
            row("ap-backup", 0, None),
            row("content-backup", 0, None),
            row("content", 1, Some("content_failed_restored")),
            row("content-rollback", 2, Some("content_refused")),
        ]
    );
    let rollback = w.calls.iter().rfind(|(p, _, _)| p == "bash").unwrap();
    assert_eq!(rollback.1[1..], [String::from("rollback"), tarball]);
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        (close["outcome"].clone(), close["to"].clone()),
        (json!("failed"), json!("neither"))
    );
}

// spec: specs/ap/deliver.md#R29
// spec: specs/ap/deliver.md#R34
#[test]
fn d3_install_busy_is_not_started() {
    let mut w = W::new();
    w.inst.insert(
        "ap-backup",
        installer(None, None, 1, "", "install_busy@install-ap.sh:40\n"),
    );
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("not_started", "install_busy"), 3), "{v}");
    assert_eq!(rows(&v), [row("ap-backup", 1, Some("install_busy"))]);
    // Another code of the installer with the pair where it was: failed_restored.
    let mut w = W::new();
    let ap = w.inst.get_mut("ap").unwrap();
    (ap.file, ap.exit, ap.err) = (
        None,
        1,
        "compiling\nbuild_failed@install-ap.sh:151\n".into(),
    );
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "build_failed"), 3),
        "{v}"
    );
}

// spec: specs/ap/deliver.md#R29
#[test]
fn d3_no_printed_tarball_no_content_rollback() {
    let mut w = W::new();
    let content = w.inst.get_mut("content").unwrap();
    (content.tree, content.exit, content.out) = (Some(None), 3, String::new());
    content.err = "tar: write error\n".into();
    w.inst.insert(
        "content-rollback",
        installer(None, None, 2, "", "refuse: tarball missing\n"),
    );
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("failed", "content_exit_3"), 4), "{v}");
    assert_eq!(
        w.launched(),
        ["ap-backup", "content-backup", "content", "content-rollback"]
    );
    assert_eq!(v["to"], "neither");
}

/// Tip and `from` have the same `content/SHA256SUMS`, so the tree passes both manifests; the
/// installers' lock stops the backup installer and the file stays at `from`: the pair is at `from`.
// spec: specs/ap/deliver.md#R15
#[test]
fn d3_same_content_install_busy_is_not_started() {
    let mut w = W::new();
    w.same_content = true;
    w.inst.insert(
        "ap-backup",
        installer(None, None, 1, "", "install_busy@install-ap.sh:40\n"),
    );
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("not_started", "install_busy"), 3), "{v}");
    assert_eq!(
        (v["outcome"].clone(), v["to"].clone()),
        (json!("not_started"), json!(c(0)))
    );
    assert_eq!(w.launched(), ["ap-backup"]);
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        (close["outcome"].clone(), close["to"].clone()),
        (json!("not_started"), json!(c(0)))
    );
}

// spec: specs/ap/deliver.md#R15
#[test]
fn d3_same_content_failed_build_is_failed_restored() {
    let mut w = W::new();
    w.same_content = true;
    let ap = w.inst.get_mut("ap").unwrap();
    (ap.file, ap.exit, ap.err) = (None, 1, "build_failed@install-ap.sh:151\n".into());
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "build_failed"), 3),
        "{v}"
    );
    assert_eq!(v["to"], c(0));
    assert_eq!(
        w.launched(),
        [
            "ap-backup",
            "content-backup",
            "content",
            "ap",
            "content-rollback"
        ]
    );
}

/// A failed install keeps the tail of what the failed installer wrote: `<state>/output/<key>.log`,
/// mode 0600 in a directory 0700, at most 65,536 bytes, the files beyond the 20 newest removed first;
/// the record names the path, and no text of it is in the record or the store.
// spec: specs/ap/deliver.md#R65
#[test]
fn failed_install_keeps_output() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut w = W::new();
    let dir = w.t.join("state/output");
    std::fs::create_dir_all(&dir).unwrap();
    let base = std::time::SystemTime::now() - std::time::Duration::from_secs(10_000);
    for n in 0..22u64 {
        let f = std::fs::File::create(dir.join(format!("old-{n:02}.log"))).unwrap();
        f.set_modified(base + std::time::Duration::from_secs(n * 10))
            .unwrap();
    }
    let ap = w.inst.get_mut("ap").unwrap();
    let noise = "x".repeat(70_000);
    (ap.file, ap.exit) = (None, 1);
    ap.out = "stdout line\n".into();
    ap.err = format!("{noise}error[E0432]: unresolved import\nbuild_failed@install-ap.sh:151\n");
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "build_failed"), 3),
        "{v}"
    );
    let key = format!("act-ap.{}.1", c(2));
    let path = w.p(&format!("state/output/{key}.log"));
    assert_eq!(v["output"], json!(path), "{v}");
    assert_eq!(w.last().as_ref(), Some(&v));
    let kept = std::fs::read_to_string(&path).unwrap();
    assert_eq!(kept.len(), 65_536);
    assert!(kept.ends_with("error[E0432]: unresolved import\nbuild_failed@install-ap.sh:151\n"));
    assert!(!kept.contains("stdout line"));
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    // The 20 newest of the earlier files stay, the two oldest go, and the new file is the 21st.
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 21, "{names:?}");
    assert!(!names.contains(&"old-00.log".to_owned()) && !names.contains(&"old-01.log".to_owned()));
    assert!(names.contains(&"old-02.log".to_owned()) && names.contains(&format!("{key}.log")));
    // Nothing of the text is in the record or in any call to the store.
    assert!(!v.to_string().contains("unresolved import"));
    assert!(
        w.calls
            .iter()
            .all(|(_, _, b)| !b.to_string().contains("unresolved import"))
    );
}

/// An attempt that ends installed keeps no file and has `output` null; so does a call refused before
/// its installers ran.
// spec: specs/ap/deliver.md#R65
#[test]
fn installed_keeps_no_output() {
    let mut w = W::new();
    let ap = w.inst.get_mut("ap").unwrap();
    (ap.out, ap.err) = ("compiling\n".into(), "warning: noise\n".into());
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["output"], Value::Null);
    assert!(!w.t.join("state/output").exists());
    let mut w = W::new();
    w.free = 1;
    let (v, _) = w.run();
    assert_eq!(end(&v), ("refused", "disk_low"), "{v}");
    assert_eq!(v["output"], Value::Null);
    assert!(!w.t.join("state/output").exists());
}

/// The file is at the tip and the content installer refuses or fails and restores: the tree it
/// leaves passes the tip's manifest too, so the pair is at the tip.
// spec: specs/ap/deliver.md#R15
// spec: specs/ap/deliver.md#R30
#[test]
fn d3_same_content_content_installer_fails_is_installed() {
    for (exit_code, code) in [(1, "content_failed_restored"), (2, "content_refused")] {
        let mut w = W::new();
        w.same_content = true;
        let tarball = w.tarball();
        let content = w.inst.get_mut("content").unwrap();
        (content.tree, content.exit, content.out) = (None, exit_code, String::new());
        content.err = format!("install_failed_restored@/x: kept copy {tarball}\n");
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("failed_restored", code), 3), "{v}");
        assert_eq!(
            (v["outcome"].clone(), v["to"].clone()),
            (json!("failed_restored"), json!(c(0)))
        );
        assert_eq!(
            w.launched(),
            ["ap-backup", "content-backup", "content", "content-rollback"]
        );
        assert_eq!(w.applies("close_install")[0]["parameters"]["code"], code);
    }
}

// ---- D4 accepted -------------------------------------------------------------------------------

fn not_accepted(w: &mut W, commit: &str, why: &str) {
    let (v, exit) = w.run();
    refused(w, &v, exit, "not_accepted");
    assert_eq!(v["detail"], json!({"commit": commit, "why": why}));
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_not_on_chain() {
    let mut w = W::new();
    (w.file, w.tree, w.bytes) = (Some(other()), Some(other()), binary(&other()));
    not_accepted(&mut w, &other(), "not_on_chain");
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_not_a_merge() {
    let mut w = W::new();
    w.chain[1].parents.truncate(1);
    not_accepted(&mut w, &c(1), "not_a_merge");
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_tree_differs() {
    let mut w = W::new();
    w.chain[1].tree = tree(77);
    not_accepted(&mut w, &c(1), "tree_differs");
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_no_accepting_review() {
    let mut w = W::new();
    // Left: the running review, the repair and an accepting review of another repository.
    w.reviews
        .retain(|r| !(r["head"] == h(1) && r["verdict"] == "accept" && r["repository"] == "o/r"));
    w.review(1, "x/other", "accept", "closed");
    not_accepted(&mut w, &c(1), "no_accepting_review");
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_revoked_review() {
    let mut w = W::new();
    let id = w.accepting(2);
    w.reviews.iter_mut().find(|r| r["id"] == id).unwrap()["status"] = json!("revoked");
    not_accepted(&mut w, &c(2), "no_accepting_review");
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_report_missing_at_tip() {
    // A report that is gone below the tip does not matter.
    let mut w = W::new();
    let first = w
        .reviews
        .iter()
        .find(|r| r["id"] == w.accepting(1))
        .unwrap()["report"]
        .clone();
    std::fs::remove_file(first.as_str().unwrap()).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let mut w = W::new();
    let tip = w
        .reviews
        .iter()
        .find(|r| r["id"] == w.accepting(2))
        .unwrap()["report"]
        .clone();
    std::fs::remove_file(tip.as_str().unwrap()).unwrap();
    not_accepted(&mut w, &c(2), "report_missing");
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_report_differs_at_tip() {
    let mut w = W::new();
    let tip = w
        .reviews
        .iter()
        .find(|r| r["id"] == w.accepting(2))
        .unwrap()["report"]
        .clone();
    std::fs::write(tip.as_str().unwrap(), "Verdict: accept\nchanged\n").unwrap();
    not_accepted(&mut w, &c(2), "report_differs");
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_past_exempts() {
    let mut w = W::new();
    w.chain[1].parents.truncate(1);
    w.reviews.retain(|r| r["head"] != h(1));
    let mut r = w.request();
    r["past"] = json!([c(1)]);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let start = &w.applies("start_install")[0]["parameters"];
    assert_eq!(start["past"], c(1));
    assert_eq!(start["reviews"], json!([w.accepting(2)]));
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_tip_in_past_is_checked() {
    let mut w = W::new();
    w.reviews.retain(|r| r["head"] != h(2));
    let mut r = w.request();
    r["past"] = json!([c(2)]);
    let (v, exit) = w.run_with(&r);
    refused(&w, &v, exit, "not_accepted");
    assert_eq!(
        v["detail"],
        json!({"commit": c(2), "why": "no_accepting_review"})
    );
}

// spec: specs/ap/deliver.md#R25
#[test]
fn d4_past_not_on_chain() {
    let mut w = W::new();
    let mut r = w.request();
    r["past"] = json!([c(1), other()]);
    let (v, exit) = w.run_with(&r);
    refused(&w, &v, exit, "past_not_on_chain");
    assert_eq!(v["detail"], json!({"commit": other()}));
    // The installed commit itself is not one of the commits after it.
    let mut w = W::new();
    let mut r = w.request();
    r["past"] = json!([c(0)]);
    let (v, exit) = w.run_with(&r);
    refused(&w, &v, exit, "past_not_on_chain");
}

// spec: specs/ap/deliver.md#R19
#[test]
fn d4_search_names_required_properties_only() {
    let mut w = W::new();
    w.dead_attempt(&c(2), &c(0), &sha(&binary(&c(0))));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let searches = w.searches();
    assert!(searches.len() >= 4, "{searches:?}");
    for s in &searches {
        let allowed: &[&str] = match s["object_type"].as_str().unwrap() {
            "review" => &["kind", "head", "status"],
            "install" => &["target", "status", "commit", "kind"],
            "merge" => &["outcome", "status"],
            other => panic!("search of {other}"),
        };
        for f in s["where"]["all"].as_array().unwrap() {
            assert!(allowed.contains(&f["eq"][0].as_str().unwrap()), "{s}");
        }
    }
    // The accepting reviews are the ones of this repository, compared on the answer.
    assert_eq!(
        w.applies("start_install")[0]["parameters"]["reviews"],
        json!([w.accepting(1), w.accepting(2)])
    );
}

// ---- D5 a refusal and `current` apply nothing ---------------------------------------------------

// spec: specs/ap/deliver.md#R20
// spec: specs/ap/deliver.md#R22
// spec: specs/ap/deliver.md#R23
#[test]
fn d5_refusals_apply_nothing() {
    type Setup = fn(&mut W) -> Value;
    let cases: Vec<(&str, Setup)> = vec![
        ("attempt_running", |w| {
            // A dead rollback at neither of its commits is not repaired.
            w.dead_attempt(&c(2), &c(0), "0");
            w.installs[0]["kind"] = json!("rollback");
            (w.file, w.tree) = (Some(c(1)), Some(c(1)));
            w.request()
        }),
        ("fetch_failed", |w| {
            w.fetch_fails = true;
            w.request()
        }),
        ("pair_differs", |w| {
            w.tree = Some(c(2));
            w.request()
        }),
        ("engine_differs", |w| {
            w.ont_version_bad = true;
            w.request()
        }),
        ("schema_differs", |w| {
            w.tip_schema = 7;
            w.request()
        }),
        ("not_accepted", |w| {
            w.chain[2].tree = tree(5);
            w.request()
        }),
        ("past_not_on_chain", |w| {
            let mut r = w.request();
            r["past"] = json!([other()]);
            r
        }),
        ("disk_low", |w| {
            w.free = 100;
            w.request()
        }),
        ("build_busy", |w| {
            w.build_busy = true;
            w.request()
        }),
        ("store_refused", |w| {
            w.start = Some(Start::Json(
                json!({"status": "refused", "code": "submission_criteria", "failed": ["install_running"]}),
            ));
            w.request()
        }),
        ("store_unreadable", |w| {
            w.start = Some(Start::Fail);
            w.request()
        }),
    ];
    for (code, setup) in cases {
        let mut w = W::new();
        let r = setup(&mut w);
        let (v, exit) = w.run_with(&r);
        refused(&w, &v, exit, code);
        assert!(w.applies("close_install").is_empty(), "{code}: {v}");
    }
    // Step 1 (R20): the host lock is held by another process, so the call is `busy` before any
    // step: no installer, no store read of the pair, no attempt applied.
    let mut w = W::new();
    let mut holder = spawn_locked(
        marked("flock")
            .args(["-n", &w.lock, "-c", "echo held; exec sleep 60"])
            .stdout(std::process::Stdio::piped()),
    )
    .unwrap();
    let mut held = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(holder.stdout.take().unwrap()),
        &mut held,
    )
    .unwrap();
    assert_eq!(held, "held\n", "the holder took the lock");
    let (v, exit) = w.run();
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert_eq!((end(&v), exit), (("refused", "busy"), 2), "{v}");
    assert!(w.launched().is_empty(), "an installer ran: {v}");
    assert!(w.applies("start_install").is_empty(), "{v}");
    assert!(w.applies("close_install").is_empty(), "{v}");
    assert_eq!(v["installers"], json!([]));
    // At the tip already: `current`, exit 0, no index, no start, no installer.
    let mut w = W::new();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert!(w.launched().is_empty());
    assert!(
        w.calls
            .iter()
            .all(|(p, a, _)| !(p == "ont" && (a[0] == "action" || a[0] == "index")))
    );
    assert_eq!(v["outcome"], Value::Null);
}

// spec: specs/ap/deliver.md#R26
#[test]
fn d5_disk_low() {
    let mut w = W::new();
    w.free = 10_239;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "disk_low");
    let mut w = W::new();
    w.free = 10_240;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
}

// spec: specs/ap/deliver.md#R26
#[test]
fn d5_build_busy() {
    let mut w = W::new();
    w.build_busy = true;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "build_busy");
    assert!(
        w.calls
            .iter()
            .all(|(p, a, _)| !(p == "ont" && a[0] == "index"))
    );
}

// spec: specs/ap/deliver.md#R24
// spec: specs/ap/deliver.md#R40
#[test]
fn d5_engine_differs() {
    // An engine whose revision cannot be read: refused, whatever the tip names.
    let mut w = W::new();
    w.ont_version_bad = true;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "engine_differs");
    assert_eq!(
        v["detail"],
        json!({"tip": "e".repeat(40), "installed": null})
    );
    // Another revision is no refusal: the call installs the engine of the tip (R67).
    let mut w = W::new();
    w.ont = "b".repeat(40);
    w.ont_install = (Some("e".repeat(40)), 0);
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].clone()),
        (("installed", ""), 0, json!(ENGINE)),
        "{v}"
    );
}

// spec: specs/ap/deliver.md#R24
// spec: specs/ap/deliver.md#R40
#[test]
fn d5_schema_differs() {
    // A lower version is refused; a higher one is installed (R44).
    let mut w = W::new();
    w.tip_schema = 7;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "schema_differs");
    assert_eq!(v["detail"], json!({"tip": 7, "installed": 8}));
    let mut w = W::new();
    w.tip_schema = 9;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["schema"]["to"], 9);
}

// spec: specs/ap/deliver.md#R23
#[test]
fn d5_pair_differs() {
    // The file at the tip and the tree at the installed commit; the file at I and the tree at
    // none; no file at all.
    for (file, tree) in [
        (Some(c(2)), Some(c(0))),
        (Some(c(0)), None),
        (None, Some(c(0))),
    ] {
        let mut w = W::new();
        (w.file, w.tree) = (file, tree);
        let (v, exit) = w.run();
        refused(&w, &v, exit, "pair_differs");
        assert_eq!(v["tip"], c(2));
    }
}

// ---- D6 a dead call's attempt is closed only by a read ------------------------------------------

/// Strip and validate timing fields added to `close_install` by unit p1-w3-telemetry-adhoc.
/// Dead-call and repair closes happen before `room()`, so `deliver_wait_seconds` must be absent;
/// `build_seconds` must be present iff an installer ran during repair.
fn close_without_timings(p: &Value, expect_build: bool) -> Value {
    let mut out = p.clone();
    let obj = out.as_object_mut().unwrap();
    let dur = obj.remove("duration_seconds");
    assert!(
        dur.as_ref().and_then(Value::as_i64).is_some_and(|n| n >= 0),
        "expected non-negative integer duration_seconds in {p}"
    );
    assert!(
        obj.get("deliver_wait_seconds").is_none(),
        "unexpected deliver_wait_seconds in dead/repair close: {p}"
    );
    let build = obj.remove("build_seconds");
    if expect_build {
        assert!(
            build
                .as_ref()
                .and_then(Value::as_i64)
                .is_some_and(|n| n >= 0),
            "expected non-negative integer build_seconds in {p}"
        );
    } else {
        assert!(
            build.is_none(),
            "unexpected build_seconds when no installer ran: {p}"
        );
    }
    out
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_dead_call_at_from_is_closed_not_started() {
    let mut w = W::new();
    let id = w.dead_attempt(&c(2), &c(0), &sha(&binary(&c(0))));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let closes = w.applies("close_install");
    assert_eq!(
        close_without_timings(&closes[0]["parameters"], false),
        json!({"install": id, "outcome": "not_started", "to": c(0), "code": "dead_call"})
    );
    assert_eq!(closes[0]["request_id"], "act-dead.close");
    assert_eq!(
        v["closed"],
        json!({"install": id, "outcome": "not_started"})
    );
    // The call went on: the next attempt of this commit is 2.
    assert_eq!(
        (
            v["attempt"].clone(),
            w.applies("start_install")[0]["request_id"].clone()
        ),
        (json!(2), json!(format!("ap.{}.2", c(2))))
    );
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_dead_call_at_commit_is_closed_installed() {
    let mut w = W::new();
    let from_sha = sha(&binary(&c(0)));
    let id = w.dead_attempt(&c(2), &c(0), &from_sha);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    // The file handle counts only when the kept copy's whole digest is `from_sha256`.
    std::fs::write(kept(&w), binary(&c(0))).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        close_without_timings(close, false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w)})
    );
    assert_eq!(v["closed"], json!({"install": id, "outcome": "installed"}));
    assert!(w.launched().is_empty());
}

// spec: specs/ap/deliver.md#R18
#[test]
fn d6_dead_call_at_commit_records_the_oldest_tarball() {
    let mut w = W::new();
    let id = w.dead_attempt(&c(2), &c(0), &sha(&binary(&c(0))));
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    // Older than `started_at` (10:00:00); of the start's second but of another tree; then the oldest
    // that holds the tree of `from`, then a later one; and files that are not tarballs.
    tarball_at(&w, "095959Z-1", Some(0));
    tarball_at(&w, "100000Z-2", Some(1));
    let oldest = tarball_at(&w, "100500Z-3", Some(0));
    tarball_at(&w, "100600Z-4", Some(0));
    for name in [
        "agents-before-20261114T100000Z-2.tar.sha256",
        "agents-before-20261114T093000Z-4.tar.paths",
    ] {
        std::fs::write(w.p(&format!("content-backup/{name}")), b"x").unwrap();
    }
    let (v, _) = w.run();
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        close_without_timings(close, false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_content": oldest}),
        "{v}"
    );
}

// ---- D6 the repair of a dead install call ------------------------------------------------------

/// A dead call's attempt of c(2) from c(0); the kept copy of c(0)'s file is on disk.
fn dead_forward(w: &mut W, file: Option<u32>, tree: Option<u32>) -> Value {
    let id = w.dead_attempt(&c(2), &c(0), &sha(&binary(&c(0))));
    std::fs::write(kept(w), binary(&c(0))).unwrap();
    (w.file, w.tree) = (file.map(c), tree.map(c));
    w.bytes = binary(w.file.as_deref().unwrap_or("none"));
    id
}
/// A tarball stamped `stamp` that holds the tree of `c(n)` (None: a half-swapped tree).
fn tarball_at(w: &W, stamp: &str, n: Option<u32>) -> String {
    let path = w.p(&format!(
        "content-backup/agents-before-20261114T{stamp}.tar"
    ));
    std::fs::write(&path, tar(n.map(c).as_deref())).unwrap();
    path
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_repair_forward_installs_the_missing_part() {
    // The file at the commit and the tree at `from`: only the content installer.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(0));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(w.launched(), ["content"]);
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], true),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w),
            "rollback_content": w.tarball()})
    );
    assert_eq!(v["closed"], json!({"install": id, "outcome": "installed"}));
    // The file at `from` and the tree at the commit: only the file installer.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(0), Some(2));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(w.launched(), ["ap"]);
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], true),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w)})
    );
    // Both at neither: both installers, for the attempt's commit.
    let mut w = W::new();
    dead_forward(&mut w, None, None);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(w.launched(), ["ap", "content"]);
    let words: Vec<_> = w
        .calls
        .iter()
        .filter(|(p, _, _)| p == "bash")
        .map(|(_, a, _)| a[1..].to_vec())
        .collect();
    assert_eq!(
        words,
        [args(&["install", &c(2)]), args(&["install", &c(2)])]
    );
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_repair_falls_back_to_the_rollback() {
    // The clone's origin/main is not the attempt's commit: no installer, the command's rollback.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), None);
    let tarball = tarball_at(&w, "100003Z-9", Some(0));
    w.origin_once = Some(c(1));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        w.launched(),
        [
            "ap-rollback",
            "content-rollback",
            "ap-backup",
            "content-backup",
            "content",
            "ap",
        ]
    );
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], false),
        json!({"install": id, "outcome": "failed_restored", "to": c(0), "rollback_binary": kept(&w),
            "rollback_content": tarball})
    );
    assert_eq!(
        v["closed"],
        json!({"install": id, "outcome": "failed_restored"})
    );
    // The installer called again leaves the tree off the commit: the same rollback.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), None);
    let tarball = tarball_at(&w, "100003Z-9", Some(0));
    let content = w.inst.get_mut("content").unwrap();
    (content.tree, content.exit, content.out) = (None, 2, String::new());
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "content_refused"), 3),
        "{v}"
    );
    assert_eq!(
        w.launched()[..3],
        ["content", "ap-rollback", "content-rollback"]
    );
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        close_without_timings(close, true),
        json!({"install": id, "outcome": "failed_restored", "to": c(0), "rollback_binary": kept(&w),
            "rollback_content": tarball, "code": "content_refused"})
    );
}

// spec: specs/ap/deliver.md#R18
#[test]
fn d6_repair_uses_the_oldest_tarball() {
    // The dead call's tarball (10:00:05) is the handle: not a tarball of another tree in the start's
    // second, not the one the second install printed (a tarball of a half-swapped tree).
    for fallback in [false, true] {
        let mut w = W::new();
        let id = dead_forward(&mut w, Some(2), None);
        // A tarball of the start's second that holds another tree is passed over.
        tarball_at(&w, "100000Z-1", Some(1));
        let first = tarball_at(&w, "100005Z-2", Some(0));
        let second = w.p("content-backup/agents-before-20261114T100009Z-3.tar");
        w.inst.get_mut("content").unwrap().out = format!("installed backup={second}\n");
        if fallback {
            w.origin_once = Some(c(1));
        }
        let (v, _) = w.run();
        let close = &w.applies("close_install")[0]["parameters"];
        assert_eq!(close["install"], id);
        assert_eq!(close["rollback_content"], json!(first), "{v}");
        if fallback {
            let rollback = w
                .calls
                .iter()
                .find(|(p, a, _)| p == "bash" && a[0].ends_with("install-content.sh"))
                .unwrap();
            assert_eq!(rollback.1[1..], [String::from("rollback"), first.clone()]);
        }
    }
}

// spec: specs/ap/deliver.md#R18
#[test]
fn d6_handle_is_the_tarball_that_holds_the_tree_of_from() {
    // Two tarballs of the second of `started_at`: the one of another tree is passed over, the one
    // that holds the tree of `from` is the handle.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(2));
    tarball_at(&w, "100000Z-1", Some(1));
    let held = tarball_at(&w, "100000Z-2", Some(0));
    w.run();
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w),
            "rollback_content": held})
    );
    // None that passes (another tree, a half-swapped tree, no archive at all): no handle.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(2));
    tarball_at(&w, "100000Z-1", Some(1));
    tarball_at(&w, "100001Z-2", None);
    std::fs::write(
        w.p("content-backup/agents-before-20261114T100002Z-3.tar"),
        b"tar",
    )
    .unwrap();
    w.run();
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w)})
    );
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_a_close_after_an_unrecorded_repair_records_no_partial_tree() {
    // The repair keeps a tarball of the half-swapped tree, installs the tree, and its close is not
    // applied: `unrecorded`. The next call closes the attempt by the read at its commit; the
    // tarball of the partial tree is never its handle.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), None);
    w.close_fails = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("unrecorded", ""), 5), "{v}");
    assert!(std::fs::exists(w.tarball()).unwrap());
    assert_eq!(v["rollback_content"], Value::Null);
    w.close_fails = false;
    // The first call launched the content installer with the lock inheritable: wait for any child
    // another test started in that window to let it go.
    w.settle();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    let closes = w.applies("close_install");
    assert_eq!(
        close_without_timings(&closes.last().unwrap()["parameters"], false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w)})
    );
}

// spec: specs/ap/deliver.md#R18
#[test]
fn d6_repair_never_records_its_own_tarball_of_a_partial_tree() {
    // No tarball of the dead call, and the tree at no manifest: the repair's content install keeps a
    // tarball of the half-swapped tree, which is never the handle.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), None);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(w.launched(), ["content"]);
    assert!(std::fs::exists(w.tarball()).unwrap());
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], true),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w)})
    );
    // The same with the fallback: no content rollback with that tarball.
    let mut w = W::new();
    dead_forward(&mut w, Some(2), None);
    let content = w.inst.get_mut("content").unwrap();
    content.tree = None;
    let (v, _) = w.run();
    assert_eq!(w.launched()[..2], ["content", "ap-rollback"], "{v}");
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        (close["outcome"].clone(), close.get("rollback_content")),
        (json!("failed"), None),
        "{v}"
    );
    // The tree at `from` when the repair began: its own printed tarball holds that tree.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(0));
    w.run();
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], true),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w),
            "rollback_content": w.tarball()})
    );
}

// spec: specs/ap/deliver.md#R29
#[test]
fn d3_first_installer_fails_after_it_replaced_the_file() {
    // Different manifests: content stays at `from` while ap replaced the file -> ap is rolled back;
    // the pair is at `from`.
    let mut w = W::new();
    w.inst.get_mut("content").unwrap().tree = None;
    let ap = w.inst.get_mut("ap").unwrap();
    (ap.exit, ap.err) = (1, "restore_failed@install-ap.sh:250\n".into());
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "restore_failed"), 3),
        "{v}"
    );
    assert_eq!(
        rows(&v),
        [
            row("ap-backup", 0, None),
            row("content-backup", 0, None),
            row("content", 0, None),
            row("ap", 1, Some("restore_failed")),
            row("content-rollback", 0, None),
            row("ap-rollback", 0, None)
        ]
    );
    assert_eq!(w.file.as_deref(), Some(c(0).as_str()));
    // Identical manifests: the pair is at the tip, the read decides; the record keeps the code.
    let mut w = W::new();
    w.same_content = true;
    let ap = w.inst.get_mut("ap").unwrap();
    (ap.exit, ap.err) = (1, "restore_failed@install-ap.sh:250\n".into());
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", "restore_failed"), 0), "{v}");
    assert_eq!(
        rows(&v),
        [
            row("ap-backup", 0, None),
            row("content-backup", 0, None),
            row("content", 0, None),
            row("ap", 1, Some("restore_failed")),
        ]
    );
    assert_eq!(
        w.applies("close_install")[0]["parameters"]["code"],
        "restore_failed"
    );
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_repair_that_fails_ends_the_call_failed() {
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), None);
    let tarball = tarball_at(&w, "100003Z-9", Some(0));
    w.origin_once = Some(c(1));
    let back = w.inst.get_mut("ap-rollback").unwrap();
    (back.file, back.exit, back.err) = (None, 1, "rollback_move_failed@install-ap.sh:9\n".into());
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed", "rollback_move_failed"), 4),
        "{v}"
    );
    assert_eq!(v["closed"], json!({"install": id, "outcome": "failed"}));
    assert_eq!(
        (v["outcome"].clone(), v["to"].clone(), v["install"].clone()),
        (json!("failed"), json!("neither"), id.clone())
    );
    assert_eq!(
        (v["from"].clone(), v["tip"].clone()),
        (json!(c(0)), Value::Null)
    );
    assert_eq!(
        (v["rollback_binary"].clone(), v["rollback_content"].clone()),
        (json!(kept(&w)), json!(tarball))
    );
    assert_eq!(
        w.applies("close_install")[0]["parameters"]["outcome"],
        "failed"
    );
    // The call ended there: no fetch, no attempt.
    assert!(
        !w.calls
            .iter()
            .any(|(p, a, _)| p == "git" && a[2] == "fetch")
    );
    assert!(w.applies("start_install").is_empty());
    assert_eq!(w.last(), Some(v));
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_dead_rollback_at_neither_refuses() {
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), None);
    (
        w.installs[0]["kind"],
        w.installs[0]["commit"],
        w.installs[0]["from"],
    ) = (json!("rollback"), json!(c(0)), json!(c(2)));
    let (v, exit) = w.run();
    refused(&w, &v, exit, "attempt_running");
    assert_eq!(v["detail"], json!({"install": id}));
    assert!(w.applies("close_install").is_empty());
    // A dead rollback at its `from` is closed by the read, under its own request id.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(2));
    (
        w.installs[0]["kind"],
        w.installs[0]["commit"],
        w.installs[0]["from"],
    ) = (json!("rollback"), json!(c(0)), json!(c(2)));
    let (v, _) = w.run();
    let close = &w.applies("close_install")[0];
    assert_eq!(close["request_id"], "act-dead.close");
    assert_eq!(
        close_without_timings(&close["parameters"], false),
        json!({"install": id, "outcome": "not_started", "to": c(2), "code": "dead_call"}),
        "{v}"
    );
}

// spec: specs/ap/deliver.md#R21
#[test]
fn d6_clone_that_cannot_answer_refuses() {
    for (file, tree) in [(Some(1), Some(1)), (Some(2), Some(0)), (None, None)] {
        let mut w = W::new();
        let id = dead_forward(&mut w, file, tree);
        w.lost = true;
        let (v, exit) = w.run();
        refused(&w, &v, exit, "attempt_running");
        assert_eq!(v["detail"], json!({"install": id}));
        assert!(w.applies("close_install").is_empty());
        assert_eq!(w.installs[0]["status"], "running");
    }
}

// ---- D12 a Lead's rollback ---------------------------------------------------------------------

/// The pair at c(2), installed by attempt A (forward, from c(0)) that kept both handles.
fn installed_by_a(w: &mut W) -> Value {
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let a = w.closed("forward", &c(2), &c(0), "installed", "session-0");
    let (copy, tarball) = (kept(w), w.tarball());
    std::fs::write(&copy, binary(&c(0))).unwrap();
    let tb_bytes = tar(Some(&c(0)));
    std::fs::write(&tarball, &tb_bytes).unwrap();
    let tb_name = std::path::Path::new(&tarball)
        .file_name()
        .unwrap()
        .to_string_lossy();
    std::fs::write(
        format!("{tarball}.sha256"),
        format!("{}  {tb_name}\n", sha(&tb_bytes)),
    )
    .unwrap();
    std::fs::write(format!("{tarball}.paths"), "AGENTS.md\nskills/a\n").unwrap();
    let row = w.installs.last_mut().unwrap();
    (row["rollback_binary"], row["rollback_content"]) = (json!(copy), json!(tarball));
    a
}
fn rolls(w: &mut W) -> (Value, u8) {
    let r = w.rollback();
    w.run_with(&r)
}

// spec: specs/ap/deliver.md#R19
#[test]
fn r19_every_start_install_names_the_host_local() {
    let host = oid("host", "local");
    // The pair's forward attempt.
    let mut w = W::new();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let starts = w.applies("start_install");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["parameters"]["host"], host);
    assert_eq!(w.installs[0]["host"], host);
    let close = &w.applies("close_install")[0]["parameters"];
    assert!(close.get("host").is_none(), "{close}");
    // A Lead's rollback.
    let mut w = W::new();
    installed_by_a(&mut w);
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let starts = w.applies("start_install");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["parameters"]["kind"], "rollback");
    assert_eq!(starts[0]["parameters"]["host"], host);
    assert_eq!(w.installs.last().unwrap()["host"], host);
    assert!(
        w.applies("close_install")[0]["parameters"]
            .get("host")
            .is_none()
    );
    // The engine's attempt.
    let mut w = W::engine();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let starts = w.applies("start_install");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["parameters"]["target"], etarget());
    assert_eq!(starts[0]["parameters"]["host"], host);
    assert_eq!(w.installs.last().unwrap()["host"], host);
    assert!(
        w.applies("close_install")[0]["parameters"]
            .get("host")
            .is_none()
    );
}

// spec: specs/ap/deliver.md#R19
// spec: specs/ap/deliver.md#R33
#[test]
fn d12_rollback_exact_calls() {
    let mut w = W::new();
    let a = installed_by_a(&mut w);
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let (back, here) = (c(0), c(2));
    let clone = w.p("state/r");
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let search = |all: Vec<Value>| {
        (
            "ont".to_owned(),
            args(&["search"]),
            json!({"object_type": "install", "where": {"all": all}, "limit": 200}),
        )
    };
    let show = |commit: &str| {
        (
            "git".to_owned(),
            args(&[
                "-C",
                &clone,
                "show",
                &format!("{commit}:content/SHA256SUMS"),
            ]),
            Value::Null,
        )
    };
    let version = (w.p("bin/ap"), args(&["--version"]), Value::Null);
    let apply = |body: Value| {
        (
            "ont".to_owned(),
            args(&["action", "apply", "--client", "ap-deliver"]),
            body,
        )
    };
    let index = (
        "ont".to_owned(),
        args(&["index", "--source", "installed_binaries"]),
        Value::Null,
    );
    let mut env: serde_json::Map<String, Value> = w
        .environment()
        .into_iter()
        .map(|(k, v)| (k, json!(v)))
        .collect();
    env.insert("CARGO_TARGET_DIR".into(), json!(w.p("state/target")));
    let launch = |script: &str, handle: &str| {
        (
            "bash".to_owned(),
            args(&[&format!("{clone}/scripts/{script}"), "rollback", handle]),
            json!({"cwd": clone, "env": env}),
        )
    };
    let id = oid("install", &format!("act-ap.{back}.rb1"));
    let git = |words: &[&str]| {
        let mut a = args(&["-C", &clone]);
        a.extend(args(words));
        ("git".to_owned(), a, Value::Null)
    };
    let want = vec![
        search(vec![eq("target", target()), eq("status", json!("running"))]),
        // Step 2 on every call: the PC's running attempts of the engine, then the engine's (R61).
        search(vec![
            eq("target", etarget()),
            eq("status", json!("running")),
        ]),
        search(vec![
            eq("target", etarget()),
            eq("status", json!("running")),
        ]),
        version.clone(),
        show(&here),
        // The clone at C, the commit the pair was read at, before any of its scripts (R47).
        git(&["checkout", "--quiet", "--force", "--detach", &here]),
        search(vec![
            eq("target", target()),
            eq("commit", json!(here)),
            eq("kind", json!("forward")),
        ]),
        // The recorded tarball is checked against the manifest of the commit it rolls back to; the
        // read after the installers uses the same manifest (one read per commit and call).
        show(&back),
        index.clone(),
        search(vec![
            eq("target", target()),
            eq("commit", json!(back)),
            eq("kind", json!("rollback")),
        ]),
        apply(
            json!({"action_type": "start_install", "request_id": format!("ap.{back}.rb1"), "agent": "ap-deliver", "role": "deliver",
            "parameters": {"target": target(), "kind": "rollback", "repository": "o/r", "commit": back, "attempt": 1,
                "from": here, "from_sha256": sha(&binary(&here)), "rolls_back": a, "by": "session-1",
                "reason": "after a merge", "host": oid("host", "local")}}),
        ),
        launch("install-content.sh", &w.tarball()),
        launch("install-ap.sh", &kept(&w)),
        version,
        // The unit files of A's `from` and of C (R48).
        git(&["ls-tree", &back, "deploy/"]),
        git(&["ls-tree", &here, "deploy/"]),
        apply(
            json!({"action_type": "close_install", "request_id": format!("ap.{back}.rb1.close"), "agent": "ap-deliver", "role": "deliver",
            "parameters": {"install": id, "outcome": "installed", "to": back}}),
        ),
        index,
        // The runners and confined service scripts/schema of A's `from` (R77, R92).
        git(&[
            "ls-tree",
            &back,
            "--",
            "scripts/ap-adhoc-run",
            "scripts/ap-batch-claude",
            "scripts/ap-batch-vertex",
            "scripts/ap-dashboard-feed",
            "scripts/ap-observatory-page",
        ]),
        git(&[
            "ls-tree",
            &back,
            "--",
            "schemas/lifecycle-arch-snapshot-v1.schema.json",
        ]),
        // backup-store.sh of A's `from`.
        git(&["ls-tree", &back, "--", "scripts/backup-store.sh"]),
    ];
    assert_eq!(w.calls.len(), want.len(), "{:#?}", w.calls);
    for (n, (got, want)) in w.calls.iter().zip(&want).enumerate() {
        if got.2["action_type"] == "close_install" {
            let mut norm = got.clone();
            norm.2["parameters"] = close_without_timings(&got.2["parameters"], false);
            assert_eq!(&norm, want, "call {n}");
        } else {
            assert_eq!(got, want, "call {n}");
        }
    }
    let rec = json!({"by": "session-1", "tip": null, "from": here, "end": "installed", "outcome": "installed",
        "code": null, "install": id, "attempt": 1, "to": back, "rollback_binary": null, "rollback_content": null,
        "index": {"before": "ok", "after": "ok"}, "closed": null});
    for (k, value) in rec.as_object().unwrap() {
        assert_eq!(&v[k], value, "{k}");
    }
    assert_eq!(
        rows(&v),
        [
            row("content-rollback", 0, None),
            row("ap-rollback", 0, None)
        ]
    );
    assert_eq!(members(&v), sorted());
}

// spec: specs/ap/deliver.md#R33
#[test]
fn d12_nothing_to_roll_back() {
    let setups: [fn(&mut W); 4] = [
        // No attempt at all.
        |_| (),
        // A forward attempt of the commit that did not end installed.
        |w| {
            w.closed("forward", &c(2), &c(0), "failed_restored", "s");
        },
        // An installed forward attempt of another commit.
        |w| {
            w.closed("forward", &c(1), &c(0), "installed", "s");
        },
        // An installed attempt of the commit of kind rollback.
        |w| {
            w.closed("rollback", &c(2), &c(1), "installed", "s");
        },
    ];
    for setup in setups {
        let mut w = W::new();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        std::fs::write(kept(&w), binary(&c(0))).unwrap();
        setup(&mut w);
        let (v, exit) = rolls(&mut w);
        refused(&w, &v, exit, "nothing_to_roll_back");
        assert!(w.applies("start_install").is_empty());
        assert_eq!(v["detail"], Value::Null);
    }
    // The pair at no single commit.
    let mut w = W::new();
    installed_by_a(&mut w);
    w.tree = Some(c(1));
    let (v, exit) = rolls(&mut w);
    refused(&w, &v, exit, "pair_differs");
}

// spec: specs/ap/deliver.md#R17
// spec: specs/ap/deliver.md#R33
#[test]
fn d12_kept_copy_digest_differs() {
    let mut w = W::new();
    installed_by_a(&mut w);
    std::fs::write(kept(&w), b"other bytes").unwrap();
    let (v, exit) = rolls(&mut w);
    refused(&w, &v, exit, "nothing_to_roll_back");
    let mut w = W::new();
    installed_by_a(&mut w);
    std::fs::remove_file(kept(&w)).unwrap();
    let (v, exit) = rolls(&mut w);
    refused(&w, &v, exit, "nothing_to_roll_back");
}

// spec: specs/ap/deliver.md#R33
#[test]
fn d12_no_content_handle_and_content_differs() {
    let mut w = W::new();
    installed_by_a(&mut w);
    w.installs[0]
        .as_object_mut()
        .unwrap()
        .remove("rollback_content");
    let (v, exit) = rolls(&mut w);
    refused(&w, &v, exit, "nothing_to_roll_back");
    // The same manifest at both commits: the file alone is rolled back.
    let mut w = W::new();
    w.same_content = true;
    installed_by_a(&mut w);
    w.installs[0]
        .as_object_mut()
        .unwrap()
        .remove("rollback_content");
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(w.launched(), ["ap-rollback"]);
}

// spec: specs/ap/deliver.md#R18
// spec: specs/ap/deliver.md#R33
#[test]
fn d12_recorded_tarball_that_does_not_hold_the_tree_counts_as_absent() {
    // The recorded tarball holds another tree: absent; the manifests differ, so nothing to roll back.
    for other in [Some(c(1)), None] {
        let mut w = W::new();
        installed_by_a(&mut w);
        std::fs::write(w.tarball(), tar(other.as_deref())).unwrap();
        let (v, exit) = rolls(&mut w);
        refused(&w, &v, exit, "nothing_to_roll_back");
    }
    // The same manifest at both commits: the file alone, never a content rollback with that tarball.
    let mut w = W::new();
    w.same_content = true;
    installed_by_a(&mut w);
    std::fs::write(w.tarball(), tar(None)).unwrap();
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(w.launched(), ["ap-rollback"]);
}

// spec: specs/ap/deliver.md#R33
// spec: specs/ap/deliver.md#R34
#[test]
fn d12_content_refusal_is_not_started() {
    let mut w = W::new();
    installed_by_a(&mut w);
    let back = w.inst.get_mut("content-rollback").unwrap();
    (back.tree, back.exit, back.err) = (None, 2, "refuse: tarball missing\n".into());
    let (v, exit) = rolls(&mut w);
    assert_eq!(
        (end(&v), exit),
        (("not_started", "content_refused"), 3),
        "{v}"
    );
    assert_eq!(w.launched(), ["content-rollback"]);
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(
        (close["outcome"].clone(), close["to"].clone()),
        (json!("not_started"), json!(c(2)))
    );
}

// spec: specs/ap/deliver.md#R33
// spec: specs/ap/deliver.md#R34
#[test]
fn d12_content_exit_1_skips_the_binary() {
    let mut w = W::new();
    installed_by_a(&mut w);
    let back = w.inst.get_mut("content-rollback").unwrap();
    (back.tree, back.exit) = (None, 1);
    let (v, exit) = rolls(&mut w);
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "content_failed_restored"), 3),
        "{v}"
    );
    assert_eq!(w.launched(), ["content-rollback"]);
    // Exit 1 with the tree at no commit: failed, and still no file rollback.
    let mut w = W::new();
    installed_by_a(&mut w);
    let back = w.inst.get_mut("content-rollback").unwrap();
    (back.tree, back.exit) = (Some(None), 1);
    let (v, exit) = rolls(&mut w);
    assert_eq!(
        (end(&v), exit, v["to"].clone()),
        (("failed", "content_failed_restored"), 4, json!("neither")),
        "{v}"
    );
    assert_eq!(w.launched(), ["content-rollback"]);
}

// spec: specs/ap/deliver.md#R33
#[test]
fn d12_binary_failure_ends_failed() {
    let mut w = W::new();
    installed_by_a(&mut w);
    let back = w.inst.get_mut("ap-rollback").unwrap();
    (back.file, back.exit, back.err) = (None, 1, "rollback_move_failed@install-ap.sh:9\n".into());
    let (v, exit) = rolls(&mut w);
    assert_eq!(
        (end(&v), exit, v["to"].clone()),
        (("failed", "rollback_move_failed"), 4, json!("neither")),
        "{v}"
    );
    assert_eq!(w.launched(), ["content-rollback", "ap-rollback"]);
}

// spec: specs/ap/deliver.md#R12
// spec: specs/ap/deliver.md#R13
#[test]
fn d12_request_forms() {
    let cases: [(&[&str], Value, &str); 9] = [
        (&["by", "reason"], json!({"rollback": true}), "by"),
        (&["reason"], json!({"rollback": true}), "reason"),
        (&[], json!({"rollback": true, "past": [c(1)]}), "past"),
        (&[], json!({"rollback": false}), "rollback"),
        (&[], json!({"rollback": "yes"}), "rollback"),
        (&["reason"], json!({}), "reason"),
        (&["by"], json!({}), "by"),
        (&["by", "reason"], json!({"past": [c(1)]}), "by"),
        (&["by", "reason"], json!({"rollback": null}), "rollback"),
    ];
    for (remove, add, field) in cases {
        let mut w = W::new();
        let mut r = w.request();
        for k in remove {
            r.as_object_mut().unwrap().remove(*k);
        }
        for (k, v) in add.as_object().unwrap() {
            r[k] = v.clone();
        }
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (v["code"].as_str(), exit, v["detail"].clone()),
            (Some("invalid_input"), 2, json!({ "field": field })),
            "{r}"
        );
        assert!(w.calls.is_empty());
    }
    // The three forms that are admitted.
    let forms: [fn(&W) -> Value; 3] = [W::request, W::timer, W::rollback];
    for form in forms {
        let mut w = W::new();
        let r = form(&w);
        let (v, _) = w.run_with(&r);
        assert_ne!(v["code"], "invalid_input", "{r}");
    }
}

// ---- D2 the timer's limits ---------------------------------------------------------------------

/// The timer's call ended on a limit: no installer, no attempt, nothing after step 6.
fn limited(w: &W, v: &Value, exit: u8, code: &str, want: u8, install: &Value) {
    assert_eq!((end(v), exit), (("refused", code), want), "{v}");
    assert_eq!(v["detail"], json!({ "install": install }));
    assert!(w.launched().is_empty());
    assert!(w.applies("start_install").is_empty());
    assert!(!w.calls.iter().any(|(p, _, _)| p == "df"), "{v}");
    assert_eq!(w.last().as_ref(), Some(v));
}
fn tick(w: &mut W) -> (Value, u8) {
    let r = w.timer();
    w.run_with(&r)
}
/// The pair at c(1), which a Lead's install call installed last.
fn at_one(w: &mut W) {
    (w.file, w.tree, w.bytes) = (Some(c(1)), Some(c(1)), binary(&c(1)));
}

// spec: specs/ap/deliver.md#R32
#[test]
fn d2_timer_is_suppressed_after_a_failure() {
    for outcome in ["failed_restored", "failed"] {
        let mut w = W::new();
        let id = w.closed("forward", &c(2), &c(0), outcome, "timer:1");
        let (v, exit) = tick(&mut w);
        limited(&w, &v, exit, "suppressed", 3, &id);
    }
    // Lifted by a Lead's install call that ended installed.
    let mut w = W::with(3);
    at_one(&mut w);
    w.closed("forward", &c(1), &c(0), "failed_restored", "timer:1");
    w.closed("forward", &c(1), &c(0), "installed", "session-0");
    let (v, exit) = tick(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
}

// spec: specs/ap/deliver.md#R32
#[test]
fn d2_not_started_does_not_lift_the_suppression() {
    let mut w = W::new();
    let failed = w.closed("forward", &c(2), &c(0), "failed", "timer:1");
    w.closed("forward", &c(2), &c(0), "not_started", "session-0");
    w.closed("rollback", &c(0), &c(2), "not_started", "session-0");
    let (v, exit) = tick(&mut w);
    limited(&w, &v, exit, "suppressed", 3, &failed);
}

// spec: specs/ap/deliver.md#R32
#[test]
fn d2_timer_is_held_by_a_rollback() {
    let mut w = W::new();
    w.closed("forward", &c(1), &c(0), "installed", "session-0");
    let rb = w.closed("rollback", &c(0), &c(1), "installed", "session-0");
    w.closed("forward", &c(2), &c(0), "not_started", "timer:1");
    let (v, exit) = tick(&mut w);
    limited(&w, &v, exit, "held_by_rollback", 2, &rb);
    // Lifted by a Lead's install call that ended installed.
    let mut w = W::with(3);
    at_one(&mut w);
    w.closed("rollback", &c(0), &c(1), "installed", "session-0");
    w.closed("forward", &c(1), &c(0), "installed", "session-0");
    let (v, exit) = tick(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
}

// spec: specs/ap/deliver.md#R32
#[test]
fn d2_timer_attempt_exists() {
    for outcome in ["installed", "failed_restored", "failed"] {
        let mut w = W::new();
        at_one(&mut w);
        let id = w.closed("forward", &c(2), &c(0), outcome, "timer:1");
        w.closed("forward", &c(1), &c(0), "installed", "session-0");
        let (v, exit) = tick(&mut w);
        limited(&w, &v, exit, "attempt_exists", 2, &id);
    }
}

// spec: specs/ap/deliver.md#R32
#[test]
fn d2_timer_attempts_exhausted() {
    let mut w = W::new();
    for _ in 0..2 {
        w.closed("forward", &c(2), &c(0), "not_started", "timer:1");
    }
    let third = w.closed("forward", &c(2), &c(0), "not_started", "timer:1");
    let (v, exit) = tick(&mut w);
    limited(&w, &v, exit, "attempts_exhausted", 3, &third);
    // Two are not three: the third attempt runs.
    let mut w = W::new();
    for _ in 0..2 {
        w.closed("forward", &c(2), &c(0), "not_started", "timer:1");
    }
    let (v, exit) = tick(&mut w);
    assert_eq!(
        (end(&v), exit, v["attempt"].clone()),
        (("installed", ""), 0, json!(3)),
        "{v}"
    );
}

// spec: specs/ap/deliver.md#R32
#[test]
fn d2_limits_count_forward_attempts_only() {
    let mut w = W::new();
    w.closed("rollback", &c(2), &c(1), "installed", "session-0");
    w.closed("forward", &c(0), &c(2), "installed", "session-0");
    for _ in 0..3 {
        w.closed("rollback", &c(2), &c(0), "not_started", "session-0");
    }
    let (v, exit) = tick(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
}

// spec: specs/ap/deliver.md#R32
#[test]
fn d2_lead_request_has_no_limits() {
    let setups: [fn(&mut W); 4] = [
        |w| {
            w.closed("forward", &c(2), &c(0), "failed", "timer:1");
        },
        |w| {
            w.closed("rollback", &c(0), &c(1), "installed", "session-0");
        },
        |w| {
            w.closed("forward", &c(2), &c(0), "installed", "timer:1");
        },
        |w| {
            for _ in 0..3 {
                w.closed("forward", &c(2), &c(0), "not_started", "timer:1");
            }
        },
    ];
    for setup in setups {
        let mut w = W::new();
        setup(&mut w);
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
        assert_eq!(v["by"], "session-1");
    }
}

// spec: specs/ap/deliver.md#R12
#[test]
fn d2_timer_by_is_the_invocation() {
    for (invocation, by) in [
        (Some("6a1f0c"), "timer:6a1f0c"),
        (None, "timer"),
        (Some(""), "timer"),
    ] {
        let mut w = W::new();
        w.invocation = invocation.map(str::to_owned);
        let (v, exit) = tick(&mut w);
        assert_eq!(
            (end(&v), exit, v["by"].clone()),
            (("installed", ""), 0, json!(by))
        );
        let start = &w.applies("start_install")[0]["parameters"];
        assert_eq!(start["by"], by);
        assert!(start.get("reason").is_none(), "{start}");
        assert_eq!(w.installs[0]["by"], by);
    }
}

// spec: specs/ap/deliver.md#R32
// spec: specs/ap/deliver.md#R36
#[test]
fn d2_pair_differs_of_the_timer_exits_3_and_names_the_attempt() {
    // After `failed` the pair is at no commit: the timer's call ends at step 4, exit 3, and names the
    // newest attempt that did not end `not_started`.
    let mut w = W::new();
    let failed = w.closed("forward", &c(2), &c(0), "failed", "timer:1");
    w.closed("forward", &c(2), &c(0), "not_started", "session-0");
    w.tree = None;
    let (v, exit) = tick(&mut w);
    assert_eq!((end(&v), exit), (("refused", "pair_differs"), 3), "{v}");
    assert_eq!(v["detail"], json!({ "install": failed }));
    assert!(w.launched().is_empty() && w.applies("start_install").is_empty());
    assert_eq!(w.last().as_ref(), Some(&v));
    // No such attempt: null.
    let mut w = W::new();
    w.closed("forward", &c(2), &c(0), "not_started", "timer:1");
    w.tree = None;
    let (v, exit) = tick(&mut w);
    assert_eq!(
        (end(&v), exit, v["detail"].clone()),
        (("refused", "pair_differs"), 3, Value::Null)
    );
    // A Lead's request keeps exit 2 and no detail.
    let mut w = W::new();
    w.closed("forward", &c(2), &c(0), "failed", "timer:1");
    w.tree = None;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "pair_differs");
    assert_eq!(v["detail"], Value::Null);
}

/// A running attempt that a call could not settle ends the timer's call with exit 3, as
/// `pair_differs` does, so that `ap-deliver.service` stays failed until a call settled it; a Lead's
/// request keeps exit 2. The three ways: a dead rollback at neither commit, a clone that cannot
/// answer, a close the store did not apply.
// spec: specs/ap/deliver.md#R36
#[test]
fn d2_attempt_running_of_the_timer_exits_3() {
    type Setup = fn(&mut W) -> Value;
    let setups: [(&str, Setup); 3] = [
        ("a dead rollback at neither commit", |w| {
            let id = w.dead_attempt(&c(2), &c(0), "0");
            w.installs[0]["kind"] = json!("rollback");
            (w.file, w.tree) = (Some(c(1)), Some(c(1)));
            id
        }),
        ("a clone that cannot answer", |w| {
            let id = dead_forward(w, Some(1), Some(1));
            w.lost = true;
            id
        }),
        ("a close the store did not apply", |w| {
            let id = dead_forward(w, Some(0), Some(0));
            w.close_fails = true;
            id
        }),
    ];
    for (what, setup) in setups {
        let mut w = W::new();
        let id = setup(&mut w);
        let (v, exit) = tick(&mut w);
        assert_eq!(
            (end(&v), exit),
            (("refused", "attempt_running"), 3),
            "{what}: {v}"
        );
        assert_eq!(v["detail"], json!({"install": id}), "{what}");
        assert!(
            w.launched().is_empty() && w.installs[0]["status"] == "running",
            "{what}"
        );
        assert_eq!(w.last().as_ref(), Some(&v), "{what}");
        // The same state, a Lead's request: exit 2, as before.
        let mut w = W::new();
        setup(&mut w);
        let (v, exit) = w.run();
        refused(&w, &v, exit, "attempt_running");
    }
}

// spec: specs/ap/deliver.md#R36
#[test]
fn d2_exit_codes_of_the_limits() {
    type Setup = fn(&mut W);
    let setups: [(Setup, &str, u8); 4] = [
        (
            |w| {
                w.closed("forward", &c(2), &c(0), "failed_restored", "timer:1");
            },
            "suppressed",
            3,
        ),
        (
            |w| {
                w.closed("rollback", &c(0), &c(1), "installed", "session-0");
            },
            "held_by_rollback",
            2,
        ),
        (
            |w| {
                w.closed("forward", &c(2), &c(0), "installed", "timer:1");
            },
            "attempt_exists",
            2,
        ),
        (
            |w| {
                for _ in 0..3 {
                    w.closed("forward", &c(2), &c(0), "not_started", "timer:1");
                }
            },
            "attempts_exhausted",
            3,
        ),
    ];
    for (setup, code, want) in setups {
        let mut w = W::new();
        setup(&mut w);
        let (v, exit) = tick(&mut w);
        assert_eq!((end(&v), exit), (("refused", code), want), "{v}");
    }
}

// ---- D7 the record -----------------------------------------------------------------------------

const MEMBERS: [&str; 25] = [
    "at",
    "by",
    "repository",
    "target",
    "tip",
    "from",
    "end",
    "outcome",
    "code",
    "detail",
    "install",
    "attempt",
    "installers",
    "to",
    "rollback_binary",
    "rollback_content",
    "index",
    "closed",
    "units",
    "output",
    "schema",
    "roles",
    "merges",
    "scripts",
    "probes",
];
fn members(v: &Value) -> Vec<String> {
    let mut keys: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}
fn sorted() -> Vec<String> {
    let mut m: Vec<String> = MEMBERS.iter().map(|s| (*s).to_owned()).collect();
    m.sort();
    m
}
fn sorted_with_ci_gate() -> Vec<String> {
    let mut m = sorted();
    m.push("ci_gate".into());
    m.sort();
    m
}

// spec: specs/ap/deliver.md#R11
// spec: specs/ap/deliver.md#R31
// spec: specs/ap/deliver.md#R35
#[test]
fn d7_record_members_and_last_json() {
    let mut w = W::new();
    let (v, _) = w.run();
    assert_eq!(members(&v), sorted_with_ci_gate());
    assert_eq!(w.last(), Some(v.clone()));
    let at = v["at"].as_str().unwrap();
    assert!(at.ends_with('Z') && at.len() == 20, "{at}");
    let start = &w.applies("start_install")[0];
    let want = json!({"by": "session-1", "repository": "o/r", "target": TARGET, "tip": c(2), "from": c(0),
        "end": "installed", "outcome": "installed", "code": null, "detail": null, "install": oid("install", &format!("act-ap.{}.1", c(2))),
        "attempt": 1, "to": c(2), "rollback_binary": kept(&w), "rollback_content": w.tarball(),
        "index": {"before": "ok", "after": "ok"}, "closed": null});
    for (k, value) in want.as_object().unwrap() {
        assert_eq!(&v[k], value, "{k}");
    }
    assert_eq!(start["parameters"]["from_sha256"], sha(&binary(&c(0))));
    // A refusal is recorded the same way; the record holds no text of a report or an installer.
    let mut w = W::new();
    w.build_busy = true;
    let (v, _) = w.run();
    assert_eq!(members(&v), sorted_with_ci_gate());
    assert_eq!(w.last(), Some(v));
    // invalid_input: printed only, nothing made.
    let mut w = W::new();
    let mut r = w.request();
    r["extra"] = json!(1);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("refused", "invalid_input"), 2));
    assert_eq!(members(&v), sorted());
    assert!(!w.t.join("state").exists());
    assert!(w.calls.is_empty());
}

// spec: specs/ap/deliver.md#R36
#[test]
fn d7_exit_codes() {
    let mut w = W::new();
    assert_eq!(w.run().1, 0);
    let mut w = W::new();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    assert_eq!(w.run().1, 0);
    let mut w = W::new();
    w.free = 1;
    assert_eq!(w.run().1, 2);
    let mut w = W::new();
    let ap = w.inst.get_mut("ap").unwrap();
    (ap.file, ap.exit, ap.err) = (None, 1, "install_busy@install-ap.sh:40\n".into());
    assert_eq!(w.run().1, 3);
    let mut w = W::new();
    w.inst.get_mut("content").unwrap().tree = None;
    assert_eq!(w.run().1, 3);
    let mut w = W::new();
    let ap_back = w.inst.get_mut("ap-rollback").unwrap();
    (ap_back.file, ap_back.exit) = (None, 1);
    w.inst.get_mut("content").unwrap().tree = None;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("failed", ""), 4), "{v}");
    let mut w = W::new();
    w.close_fails = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("unrecorded", ""), 5), "{v}");
}

// spec: specs/ap/deliver.md#R30
// spec: specs/ap/deliver.md#R35
#[test]
fn d7_unrecorded_keeps_the_outcome() {
    let mut w = W::new();
    w.close_fails = true;
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["outcome"].clone(), v["to"].clone()),
        (("unrecorded", ""), 5, json!("installed"), json!(c(2)))
    );
    assert_eq!(w.installs[0]["status"], "running");
    assert_eq!(v["install"], w.installs[0]["id"]);
    assert_eq!(w.last(), Some(v));
}

// spec: specs/ap/deliver.md#R36
#[test]
fn d7_unrecorded_failed_exits_4() {
    let mut w = W::new();
    w.close_fails = true;
    let content = w.inst.get_mut("content").unwrap();
    (content.tree, content.exit, content.out) = (Some(None), 3, String::new());
    w.inst.insert(
        "content-rollback",
        installer(None, None, 2, "", "refuse: tarball missing\n"),
    );
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["outcome"].clone()),
        (("unrecorded", "content_exit_3"), 4, json!("failed")),
        "{v}"
    );
}

// spec: specs/ap/deliver.md#R35
#[test]
fn d7_detail_per_code() {
    let mut w = W::new();
    let mut r = w.request();
    r["by"] = json!("");
    assert_eq!(w.run_with(&r).0["detail"], json!({"field": "by"}));
    for (member, value) in [
        ("repository", json!("no-slash")),
        ("url", json!(7)),
        ("state", json!("relative")),
        ("build_lock", json!("/a/../b")),
        ("reason", json!("x".repeat(401))),
        ("past", json!(["short"])),
    ] {
        let mut r = w.request();
        r[member] = value;
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (v["code"].as_str(), exit, v["detail"].clone()),
            (Some("invalid_input"), 2, json!({"field": member}))
        );
    }
    let mut r = w.request();
    r.as_object_mut().unwrap().remove("reason");
    assert_eq!(w.run_with(&r).0["detail"], json!({"field": "reason"}));
    let mut r = w.request();
    r["past"] = json!(vec![c(1); 51]);
    assert_eq!(w.run_with(&r).0["detail"], json!({"field": "past"}));
    // Codes without a detail.
    let setups: [fn(&mut W); 4] = [
        |w| w.fetch_fails = true,
        |w| w.free = 0,
        |w| w.build_busy = true,
        |w| w.tree = None,
    ];
    for setup in setups {
        let mut w = W::new();
        setup(&mut w);
        let (v, _) = w.run();
        assert_eq!(v["detail"], Value::Null, "{v}");
    }
    let mut w = W::new();
    let (v, _) = w.run();
    assert_eq!(v["detail"], Value::Null);
}

// ---- D9 one call at a time ---------------------------------------------------------------------

// spec: specs/ap/deliver.md#R16
// spec: specs/ap/deliver.md#R20
#[test]
fn d9_second_call_is_busy() {
    // While a call runs (at its `df`), a second call with another `state` and the same host lock.
    let mut w = W::new();
    let mut second = Box::new(W::new());
    second.lock = w.lock.clone();
    w.nested = Some(second);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let (second, code) = w.nested_result.clone().unwrap();
    assert_eq!((end(&second), code), (("refused", "busy"), 2), "{second}");
    assert_eq!(
        (second["detail"].clone(), second["installers"].clone()),
        (Value::Null, json!([]))
    );
    // After the first call ended the lock is free: the same second call goes on.
    let mut again = W::new();
    again.lock = w.lock.clone();
    let (v, exit) = again.run();
    assert_eq!(exit, 0, "{v}");
}

// spec: specs/ap/deliver.md#R16
#[test]
fn d9_a_child_of_another_thread_does_not_hold_the_lock() {
    // A second thread starts short-lived children all along; none of them may inherit the lock of
    // the calls the main thread makes, so no call is refused `busy`.
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                let mut child = spawn_locked(marked("sh").args(["-c", "sleep 2"])).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(1));
                child.kill().unwrap();
                child.wait().unwrap();
            }
        });
        // A failed assertion must also end the other thread, or the scope would wait for it forever.
        struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _stop = Stop(&stop);
        let mut w = W::own();
        for run in 0..30 {
            w.xruns = vec![(0, String::new()); 3];
            let (v, exit) = w.run();
            let want = if run == 0 { "installed" } else { "current" };
            assert_eq!((end(&v), exit), ((want, ""), 0), "run {run}: {v}");
        }
    });
}

// spec: specs/ap/deliver.md#R16
#[test]
fn d9_installers_inherit_the_lock() {
    let mut w = W::new();
    let (v, _) = w.run();
    assert_eq!(
        w.launched(),
        ["ap-backup", "content-backup", "content", "ap"],
        "{v}"
    );
    assert_eq!(w.lock_inherited, [true, true, true, true]);
}

// spec: specs/ap/deliver.md#R16
#[test]
fn d9_no_other_program_of_a_call_inherits_the_lock() {
    // Every installer launch saw the lock inheritable; no call of a program (the reads of the
    // pair, `git`, the build lock, `rollback-check`) did: the lock is close-on-exec again after
    // each launch, whatever the launch answered. A rollback installer is a launch and inherits it.
    let mut w = W::new();
    let (v, _) = w.run();
    assert_eq!(
        w.launched(),
        ["ap-backup", "content-backup", "content", "ap"],
        "{v}"
    );
    assert!(!w.lock_inherited.is_empty() && w.lock_inherited.iter().all(|&i| i));
    assert!(!w.call_inherited.is_empty() && w.call_inherited.iter().all(|&i| !i));
}

// ---- D10 the exact calls of one install ---------------------------------------------------------

// spec: specs/ap/deliver.md#R11
// spec: specs/ap/deliver.md#R19
// spec: specs/ap/deliver.md#R22
// spec: specs/ap/deliver.md#R27
// spec: specs/ap/deliver.md#R28
// spec: specs/ap/deliver.md#R30
// spec: specs/ap/deliver.md#R31
#[test]
fn d10_exact_calls_of_an_install() {
    let mut w = W::new();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let (tip, from) = (c(2), c(0));
    let clone = w.p("state/r");
    let git = |words: &[&str]| {
        let mut a = args(&["-C", &clone]);
        a.extend(args(words));
        ("git".to_owned(), a, Value::Null)
    };
    let path_env = w
        .environment()
        .into_iter()
        .rev()
        .find(|(k, v)| k == "PATH" && !v.is_empty())
        .map_or_else(
            || "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_owned(),
            |(_, v)| v,
        );
    let env_clone = |words: &[&str]| {
        let mut a = vec![
            "-i".to_owned(),
            format!("PATH={path_env}"),
            "HOME=/nonexistent".to_owned(),
            "GIT_CONFIG_GLOBAL=/dev/null".to_owned(),
            "GIT_CONFIG_SYSTEM=/dev/null".to_owned(),
            "GIT_CONFIG_NOSYSTEM=1".to_owned(),
            "GIT_ATTR_NOSYSTEM=1".to_owned(),
            "git".to_owned(),
            "-C".to_owned(),
            clone.clone(),
            "--no-replace-objects".to_owned(),
        ];
        a.extend(args(words));
        ("/usr/bin/env".to_owned(), a, Value::Null)
    };
    let env_temp = |words: &[&str]| {
        let mut a = vec![
            "-i".to_owned(),
            format!("PATH={path_env}"),
            "HOME=/nonexistent".to_owned(),
            "GIT_DIR=<temp>".to_owned(),
            "GIT_CONFIG_GLOBAL=/dev/null".to_owned(),
            "GIT_CONFIG_SYSTEM=/dev/null".to_owned(),
            "GIT_CONFIG_NOSYSTEM=1".to_owned(),
            "GIT_ATTR_NOSYSTEM=1".to_owned(),
            "git".to_owned(),
            "-C".to_owned(),
            "<temp>".to_owned(),
            "--no-replace-objects".to_owned(),
        ];
        a.extend(args(words));
        ("/usr/bin/env".to_owned(), a, Value::Null)
    };
    let eq = |k: &str, v: Value| json!({"eq": [k, v]});
    let search = |kind: &str, all: Vec<Value>| {
        (
            "ont".to_owned(),
            args(&["search"]),
            json!({"object_type": kind, "where": {"all": all}, "limit": 200}),
        )
    };
    let version = (w.p("bin/ap"), args(&["--version"]), Value::Null);
    let apply = |body: Value| {
        (
            "ont".to_owned(),
            args(&["action", "apply", "--client", "ap-deliver"]),
            body,
        )
    };
    let index = (
        "ont".to_owned(),
        args(&["index", "--source", "installed_binaries"]),
        Value::Null,
    );
    let mut env: serde_json::Map<String, Value> = w
        .environment()
        .into_iter()
        .map(|(k, v)| (k, json!(v)))
        .collect();
    env.insert("CARGO_TARGET_DIR".into(), json!(w.p("state/target")));
    let launch = |script: &str| {
        (
            "bash".to_owned(),
            args(&[&format!("{clone}/scripts/{script}"), "install", &tip]),
            json!({"cwd": clone, "env": env}),
        )
    };
    let launch_backup = |script: &str, extra: Option<&str>| {
        let mut argv = vec![format!("{clone}/scripts/{script}"), "backup".to_owned()];
        if let Some(e) = extra {
            argv.push(e.to_owned());
        }
        ("bash".to_owned(), argv, json!({"cwd": clone, "env": env}))
    };
    let review = |n: u32| {
        search(
            "review",
            vec![
                eq("kind", json!("packet")),
                eq("head", json!(h(n))),
                eq("status", json!("closed")),
            ],
        )
    };
    let kept = kept(&w);
    let want = vec![
        search(
            "install",
            vec![eq("target", target()), eq("status", json!("running"))],
        ),
        // Step 2 on every call: the PC's running attempts of the engine, then the engine's (R61).
        search(
            "install",
            vec![eq("target", etarget()), eq("status", json!("running"))],
        ),
        search(
            "install",
            vec![eq("target", etarget()), eq("status", json!("running"))],
        ),
        (
            "git".to_owned(),
            args(&["init", "--quiet", &clone]),
            Value::Null,
        ),
        git(&[
            "fetch",
            "--quiet",
            "--no-tags",
            "https://example.invalid/o/r.git",
            "+refs/heads/main:refs/remotes/origin/main",
        ]),
        git(&["rev-parse", "--verify", "refs/remotes/origin/main^{commit}"]),
        version.clone(),
        git(&["show", &format!("{from}:content/SHA256SUMS")]),
        // Step 5: the tree id of engine/ at T and the engine's revision (R66).
        git(&["ls-tree", &tip, "--", "engine"]),
        (w.p("ont-bin/ont"), args(&["--version"]), Value::Null),
        git(&["show", &format!("{tip}:ontology/work.schema.json")]),
        git(&[
            "rev-list",
            "--first-parent",
            "--parents",
            &format!("{from}..{tip}"),
        ]),
        env_clone(&[
            "rev-list",
            "--parents",
            "-n",
            "1",
            &format!("{}^{{commit}}", c(1)),
        ]),
        env_clone(&[
            "rev-parse",
            &format!("{}^{{tree}}", c(1)),
            &format!("{}^{{tree}}", h(1)),
        ]),
        env_clone(&["rev-parse", "--git-path", "objects"]),
        env_temp(&["merge-base", &c(0), &h(1)]),
        review(1),
        env_clone(&[
            "rev-list",
            "--parents",
            "-n",
            "1",
            &format!("{tip}^{{commit}}"),
        ]),
        env_clone(&[
            "rev-parse",
            &format!("{tip}^{{tree}}"),
            &format!("{}^{{tree}}", h(2)),
        ]),
        env_clone(&["rev-parse", "--git-path", "objects"]),
        env_temp(&["merge-base", &c(1), &h(2)]),
        review(2),
        (
            "df".to_owned(),
            args(&["-BM", "--output=avail", &w.p("state")]),
            Value::Null,
        ),
        (
            "flock".to_owned(),
            args(&["-n", &w.p("build.lock"), "true"]),
            Value::Null,
        ),
        // T is checked out once step 6 accepted it and step 7 passed (R47).
        git(&["checkout", "--quiet", "--force", "--detach", &tip]),
        // The roles file (R58).
        git(&["ls-tree", &tip, "--", "deploy/roles.json"]),
        index.clone(),
        search(
            "install",
            vec![eq("target", target()), eq("commit", json!(tip))],
        ),
        apply(
            json!({"action_type": "start_install", "request_id": format!("ap.{tip}.1"), "agent": "ap-deliver", "role": "deliver",
            "parameters": {"target": target(), "kind": "forward", "repository": "o/r", "commit": tip, "attempt": 1,
                "from": from, "from_sha256": sha(&binary(&from)), "by": "session-1", "reason": "after a merge",
                "head": h(2), "review": w.accepting(2), "reviews": [w.accepting(1), w.accepting(2)],
                "host": oid("host", "local")}}),
        ),
        launch_backup("install-ap.sh", None),
        launch_backup("install-content.sh", Some(&tip)),
        launch("install-content.sh"),
        launch("install-ap.sh"),
        version,
        git(&["show", &format!("{tip}:content/SHA256SUMS")]),
        // The unit files of T and from (R48): `deploy/` of the fake holds none.
        git(&["ls-tree", &tip, "deploy/"]),
        git(&["ls-tree", &from, "deploy/"]),
        apply(
            json!({"action_type": "close_install", "request_id": format!("act-ap.{tip}.1.close"), "agent": "ap-deliver", "role": "deliver",
            "parameters": {"install": oid("install", &format!("act-ap.{tip}.1")), "outcome": "installed", "to": tip,
                "rollback_binary": kept, "rollback_content": w.tarball()}}),
        ),
        index,
        // The runners and confined service scripts/schema of T (R77, R92), after the close and
        // before the merges of R76.
        git(&[
            "ls-tree",
            &tip,
            "--",
            "scripts/ap-adhoc-run",
            "scripts/ap-batch-claude",
            "scripts/ap-batch-vertex",
            "scripts/ap-dashboard-feed",
            "scripts/ap-observatory-page",
        ]),
        git(&[
            "ls-tree",
            &tip,
            "--",
            "schemas/lifecycle-arch-snapshot-v1.schema.json",
        ]),
        // Optional backup-store.sh and ont-pg-corpus probes (absent in mock repos).
        git(&["ls-tree", &tip, "--", "scripts/backup-store.sh"]),
        git(&[
            "ls-tree",
            &tip,
            "--",
            "engine/crates/ont-pg/src/bin/ont-pg-corpus.rs",
        ]),
        // R76: search landed merges at the end of every installed/current run.
        search("merge", vec![eq("outcome", json!("landed"))]),
    ];
    let got_calls: Vec<(String, Vec<String>, Value)> = w
        .calls
        .iter()
        .map(|(p, a, b)| {
            if p == "/usr/bin/env"
                && let Some(temp) = a
                    .iter()
                    .find_map(|x| x.strip_prefix("GIT_DIR="))
                    .map(str::to_owned)
            {
                let norm = a
                    .iter()
                    .map(|x| {
                        if let Some(d) = x.strip_prefix("GIT_DIR=")
                            && d == temp
                        {
                            "GIT_DIR=<temp>".to_owned()
                        } else if x == &temp {
                            "<temp>".to_owned()
                        } else {
                            x.clone()
                        }
                    })
                    .collect();
                (p.clone(), norm, b.clone())
            } else {
                (p.clone(), a.clone(), b.clone())
            }
        })
        .collect();
    assert_eq!(got_calls.len(), want.len(), "{got_calls:#?}");
    for (n, (got, want)) in got_calls.iter().zip(&want).enumerate() {
        if got.2["action_type"] == "close_install" {
            let mut norm = got.clone();
            let obj = norm.2["parameters"].as_object_mut().unwrap();
            for k in ["duration_seconds", "deliver_wait_seconds", "build_seconds"] {
                let v = obj.remove(k);
                assert!(
                    v.as_ref().and_then(Value::as_i64).is_some_and(|x| x >= 0),
                    "expected non-negative integer {k} in {}",
                    got.2["parameters"]
                );
            }
            assert_eq!(&norm, want, "call {n}");
        } else {
            assert_eq!(got, want, "call {n}");
        }
    }
}

// ---- the content handle is a tarball the content installer takes back ---------------------------

/// A tarball the installer would refuse (its `rollback-check` exits 2) is no handle, though its
/// members hold the tree of `from`: the oldest one the installer accepts is, and none is when it
/// refuses every one, or when the script does not know the verb. The check is asked of the script of
/// the clone, only for a tarball whose members pass.
// spec: specs/ap/deliver.md#R18
#[test]
fn d6_a_tarball_the_installer_would_refuse_is_no_handle() {
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(2));
    tarball_at(&w, "100000Z-1", Some(1));
    let refused = tarball_at(&w, "100001Z-2", Some(0));
    let taken = tarball_at(&w, "100002Z-3", Some(0));
    w.refused = vec![refused.clone()];
    w.run();
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w),
            "rollback_content": taken})
    );
    let script = w.p("state/r/scripts/install-content.sh");
    assert_eq!(
        w.checks,
        [(script.clone(), refused.clone()), (script, taken.clone())]
    );
    // The installer refuses every one: no content handle in the record, the pair untouched.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(2));
    let only = tarball_at(&w, "100001Z-1", Some(0));
    w.refused = vec![only];
    w.run();
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w)})
    );
    // A script that does not know the verb answers exit 2: the tarball is no handle.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(2));
    tarball_at(&w, "100001Z-1", Some(0));
    w.old_script = true;
    w.run();
    assert_eq!(
        close_without_timings(&w.applies("close_install")[0]["parameters"], false),
        json!({"install": id, "outcome": "installed", "to": c(2), "rollback_binary": kept(&w)})
    );
    // The tarball the content installer printed in this call is judged the same way.
    let mut w = W::new();
    w.refused = vec![w.tarball()];
    let (v, _) = w.run();
    let close = &w.applies("close_install")[0]["parameters"];
    assert!(close.get("rollback_content").is_none(), "{v} {close}");
    assert!(w.checks.iter().any(|(_, t)| *t == w.tarball()));
}

/// A recorded tarball the installer would refuse counts as absent when a rollback request reads it:
/// where the manifests differ nothing is rolled back, where they are the same the file alone is, and
/// never is the refused tarball given to the installer.
// spec: specs/ap/deliver.md#R18
#[test]
fn d12_recorded_tarball_the_installer_would_refuse_counts_as_absent() {
    let mut w = W::new();
    installed_by_a(&mut w);
    w.refused = vec![w.tarball()];
    let (v, exit) = rolls(&mut w);
    refused(&w, &v, exit, "nothing_to_roll_back");
    assert!(w.launched().is_empty());
    assert_eq!(w.checks.len(), 1);
    let mut w = W::new();
    w.same_content = true;
    installed_by_a(&mut w);
    w.refused = vec![w.tarball()];
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(w.launched(), ["ap-rollback"]);
    // A script that does not know the verb: the recorded tarball is no handle.
    let mut w = W::new();
    installed_by_a(&mut w);
    w.old_script = true;
    let (v, exit) = rolls(&mut w);
    refused(&w, &v, exit, "nothing_to_roll_back");
}

// A positive bound probes once without waiting, then waits only after contention.
fn locks(w: &W) -> Vec<Vec<String>> {
    w.calls
        .iter()
        .filter(|(p, _, _)| p == "flock")
        .map(|(_, a, _)| a.clone())
        .collect()
}

// spec: specs/ap/deliver.md#R12
#[test]
fn w1_build_wait_outside_its_range_is_refused() {
    for value in [
        json!(-1),
        json!(901),
        json!(1.0),
        json!("3"),
        json!(null),
        json!(true),
        json!([]),
        json!({}),
    ] {
        let mut w = W::new();
        let mut r = w.request();
        r["build_wait_seconds"] = value;
        let (v, exit) = w.run_with(&r);
        assert_eq!((end(&v), exit), (("refused", "invalid_input"), 2));
        assert_eq!(v["detail"], json!({"field":"build_wait_seconds"}));
        assert!(w.calls.is_empty() && !w.t.join("state").exists());
    }
}

// spec: specs/ap/deliver.md#R26
#[test]
fn w1_free_lock_is_taken_without_waiting() {
    for bound in [0, 3, 900] {
        let mut w = W::new();
        let mut r = w.request();
        r["build_wait_seconds"] = json!(bound);
        let (v, exit) = w.run_with(&r);
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
        assert_eq!(locks(&w), [args(&["-n", &w.p("build.lock"), "true"])]);
    }
}

// spec: specs/ap/deliver.md#R26
#[test]
fn w1_held_lock_is_waited_for_and_the_call_goes_on() {
    let mut w = W::new();
    (w.build_busy, w.build_released) = (true, true);
    let mut r = w.request();
    r["build_wait_seconds"] = json!(3);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        locks(&w),
        [
            args(&["-n", &w.p("build.lock"), "true"]),
            args(&["-w", "3", &w.p("build.lock"), "true"])
        ]
    );
}

// spec: specs/ap/deliver.md#R26
#[test]
fn w1_lock_held_past_the_bound_is_build_busy() {
    for bound in [0, 3] {
        let mut w = W::new();
        w.build_busy = true;
        let mut r = w.request();
        r["build_wait_seconds"] = json!(bound);
        let (v, exit) = w.run_with(&r);
        refused(&w, &v, exit, "build_busy");
        assert_eq!(locks(&w).len(), if bound == 0 { 1 } else { 2 });
        assert!(w.applies("close_install").is_empty());
    }
}

// spec: specs/ap/deliver.md#R26
#[test]
fn w2_waiting_line_only_when_the_call_waits() {
    const CASE: &str = "AP_TEST_WAIT_CASE";
    if let Ok(case) = std::env::var(CASE) {
        let mut w = W::new();
        w.build_busy = case != "free";
        let mut r = w.request();
        r["build_wait_seconds"] = json!(if case == "zero" { 0 } else { 3 });
        w.run_with(&r);
        return;
    }
    for case in ["free", "zero", "wait"] {
        let out = output_locked(
            marked(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "w2_waiting_line_only_when_the_call_waits",
                    "--nocapture",
                ])
                .env(CASE, case),
        )
        .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        let err = String::from_utf8(out.stderr).unwrap();
        if case == "wait" {
            assert_eq!(err.lines().count(), 1, "{err}");
            let v: Value = serde_json::from_str(err.trim()).unwrap();
            assert_eq!(members(&v), ["at", "seconds", "waiting"]);
            assert_eq!(v["waiting"], "build_lock");
            assert_eq!(v["seconds"], 3);
            let at = v["at"].as_str().unwrap();
            assert_eq!(at.len(), 20);
            assert!(at.ends_with('Z') && at.as_bytes()[10] == b'T');
        } else {
            assert!(err.is_empty(), "{err}");
        }
    }
}

// ---- E the engine and the schema (README "The engine and the schema") ---------------------------

const ENGINE: &str = "/usr/local/bin/ont";
/// The URL of the member `engine` a request may still carry, which is ignored.
const EURL: &str = "https://example.invalid/o/engine.git";
/// A tree id of `engine/`: `ec(0)` is installed, `ec(2)` that of the tip.
fn ec(n: u32) -> String {
    format!("{:040}", 500 + n)
}
fn engine_binary(commit: &str) -> Vec<u8> {
    format!("ont binary of {commit}").into_bytes()
}
fn etarget() -> Value {
    oid("installed_artifact", ENGINE)
}
/// Real `git` for the operations clone's `init` and `config`, so that its configuration is a file a
/// test reads back.
const MAIN: &str = "+refs/heads/main:refs/remotes/origin/main";

impl W {
    /// A request that still carries `engine` (ignored); the engine at ec(0), the tree id of `engine/` at
    /// the tip ec(2).
    fn engine() -> Self {
        let mut w = W::new();
        w.engine = true;
        for d in ["ont-bin", "ont-state/install", "ont-state/ont/v2"] {
            std::fs::create_dir_all(w.t.join(d)).unwrap();
        }
        (w.ont, w.pin) = (ec(0), ec(2));
        w.ont_install = (Some(ec(2)), 0);
        w.ont_rollback = (Some(ec(0)), 0);
        w
    }
    /// The engine already at the tree id of the tip: only the schema and the pair may move.
    fn at_pin() -> Self {
        let mut w = W::engine();
        w.ont = ec(2);
        w
    }
    fn eclosed(&mut self, kind: &str, commit: &str, from: &str, outcome: &str) -> Value {
        let id = self.closed(kind, commit, from, outcome, "timer:1");
        let row = self.installs.last_mut().unwrap();
        (row["target"], row["repository"]) = (etarget(), json!("o/r"));
        id
    }
    /// Waits until the host lock is free before a further call: a child that another test of this
    /// process started while this call's lock was inheritable may hold it a moment (as in
    /// `d9_second_call_is_busy`). No new holder can appear once the call ended.
    fn settle(&self) {
        let free = status_locked(marked("flock").args(["-w", "30", &self.lock, "true"]))
            .is_ok_and(|s| s.success());
        assert!(free, "the host lock stayed held");
    }
    fn marker_present(&self) -> bool {
        self.t.join("state/migrate.pending").exists()
    }
    fn marker(&self) -> Option<Value> {
        let bytes = std::fs::read(self.p("state/migrate.pending")).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }
    fn set_marker(&self, from: u64, to: u64) {
        std::fs::create_dir_all(self.p("state")).unwrap();
        let m = json!({"from": from, "to": to}).to_string();
        std::fs::write(self.p("state/migrate.pending"), m).unwrap();
    }
    /// The index in `calls` of the first call whose program or first argument ends with `what`.
    fn at(&self, what: &str) -> Option<usize> {
        self.calls.iter().position(|(p, a, b)| {
            p.ends_with(what)
                || a.first().is_some_and(|x| x.ends_with(what))
                || b["action_type"] == what
        })
    }
    fn at_schema_plan(&self) -> Option<usize> {
        self.calls.iter().position(|(p, a, _)| {
            p == "ont"
                && a.first().map(String::as_str) == Some("schema")
                && a.get(1).map(String::as_str) == Some("plan")
        })
    }
    fn at_schema_install(&self) -> Option<usize> {
        self.calls.iter().position(|(p, a, _)| {
            p == "ont"
                && a.first().map(String::as_str) == Some("schema")
                && a.get(1).map(String::as_str) == Some("install")
        })
    }
    /// `install-ont.sh` (it keeps the file it replaces as `ont.before-<12 hex>`) and
    /// `ontology/migrate`.
    fn launch_engine(
        &mut self,
        argv: &[String],
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        let exit = if argv[0].ends_with("/ontology/migrate") {
            let marker = std::fs::read_to_string(self.p("state/migrate.pending")).ok();
            self.migrates.push((argv[1..].to_vec(), marker));
            self.migrate_exit
        } else {
            let (after, exit) = if argv[2] == "install" {
                let old = engine_binary(&self.ont);
                let kept = format!("ont-state/install/ont.before-{}", &sha(&old)[..12]);
                std::fs::write(self.p(&kept), old).unwrap();
                self.ont_install.clone()
            } else {
                self.ont_rollback.clone()
            };
            if let Some(v) = after {
                self.ont = v;
            }
            exit
        };
        let [stdin, stdout, stderr] = files;
        marked("sh")
            .args(["-c", "exit \"$1\"", "sh", &exit.to_string()])
            .env_clear()
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn_marked()
    }
}
fn ekept(w: &W) -> String {
    let old = engine_binary(&ec(0));
    w.p(&format!(
        "ont-state/install/ont.before-{}",
        &sha(&old)[..12]
    ))
}

// spec: specs/ap/deliver.md#R67
#[test]
fn e_engine_at_from_after_the_installer_is_failed_restored() {
    let mut w = W::engine();
    w.ont_install = (None, 2);
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "engine_refused"), 3),
        "{v}"
    );
    assert_eq!(
        (v["to"].clone(), v["target"].clone()),
        (json!(ec(0)), json!(ENGINE))
    );
    assert_eq!(rows(&v), [row("ont", 2, Some("engine_refused"))]);
    assert_eq!(w.launched(), ["ont"]);
}

// spec: specs/ap/deliver.md#R67
#[test]
fn e_engine_at_neither_is_rolled_back_once() {
    let mut w = W::engine();
    w.ont_install = (Some("f".repeat(40)), 1);
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "engine_exit_1"), 3),
        "{v}"
    );
    assert_eq!(
        rows(&v),
        [
            row("ont", 1, Some("engine_exit_1")),
            row("ont-rollback", 0, None)
        ]
    );
    assert_eq!(v["to"], ec(0));
    // A rollback that leaves it at neither: failed, exit 4.
    let mut w = W::engine();
    w.ont_install = (Some("f".repeat(40)), 0);
    w.ont_rollback = (None, 2);
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["to"].clone()),
        (("failed", "engine_refused"), 4, json!("neither")),
        "{v}"
    );
    assert_eq!(w.launched(), ["ont", "ont-rollback"]);
}

// spec: specs/ap/deliver.md#R62
// spec: specs/ap/deliver.md#R26
#[test]
fn r62_a_new_engine_reaches_the_pc_before_anything_else_of_the_call() {
    let mut w = W::engine();
    // The file the installer leaves, whose bytes are pushed.
    std::fs::write(w.p("ont-bin/ont"), fake_ont_script(&ec(2))).unwrap();
    std::fs::write(w.p("build.lock"), "").unwrap();
    w.pc = Some(pc_target(&w));
    w.pc_ssh = PcSsh::Local;
    let r = w.with_checkouts(vec![Co::new(w.co_path("a"))]);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["target"], ENGINE);
    assert_eq!(
        (&v["pc"]["result"], &v["pc"]["to"]),
        (&json!("installed"), &json!(ec(2))),
        "{v}"
    );
    assert_eq!(v["checkouts"][0]["result"], "forwarded", "{v}");
    let last_push = w.calls.iter().rposition(|(p, _, _)| p == "tailscale");
    let first_checkout =
        (w.calls.iter()).position(|(p, a, _)| p == "git" && a[0] == "--no-optional-locks");
    assert!(last_push.is_some() && last_push < first_checkout);
    // The whole time an installer of the call runs, the delivery says that it wants the build lock.
    assert!(!w.build_wanted.is_empty() && w.build_wanted.iter().all(|&b| b));
    assert!(!record_locked(&w.p("build.lock")), "after the call");
}

// spec: specs/ap/deliver.md#R40
#[test]
fn e_engine_refusals_before_the_first_effect() {
    // An engine whose revision cannot be read, or an entry engine of the tip that cannot be read:
    // engine_differs.
    let mut w = W::engine();
    w.ont_version_bad = true;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "engine_differs");
    assert_eq!(v["detail"], json!({"tip": ec(2), "installed": null}));
    let mut w = W::engine();
    w.engine_ls_fails = true;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "engine_differs");
    assert_eq!(v["detail"], json!({"tip": null, "installed": ec(0)}));
    for setup in [|w: &mut W| w.free = 1, |w: &mut W| w.build_busy = true] {
        let mut w = W::engine();
        setup(&mut w);
        let (v, exit) = w.run();
        assert_eq!((end(&v).0, exit), ("refused", 2));
        assert!(w.launched().is_empty() && w.applies("start_install").is_empty());
        assert!(
            !w.calls
                .iter()
                .any(|(_, a, _)| a.contains(&w.p("state/engine")))
        );
    }
}

// spec: specs/ap/deliver.md#R41
#[test]
fn e_engine_limits_of_the_timer() {
    let pin = ec(2);
    // Three not_started attempts of one pin stop further ones; two do not.
    let mut w = W::engine();
    for _ in 0..2 {
        w.eclosed("forward", &pin, &ec(0), "not_started");
    }
    let third = w.eclosed("forward", &pin, &ec(0), "not_started");
    let (v, exit) = tick(&mut w);
    limited(&w, &v, exit, "attempts_exhausted", 3, &third);
    assert_eq!(v["target"], ENGINE);
    let mut w = W::engine();
    for _ in 0..2 {
        w.eclosed("forward", &pin, &ec(0), "not_started");
    }
    let (v, exit) = tick(&mut w);
    assert_eq!(
        (end(&v), exit, v["attempt"].clone()),
        (("installed", ""), 0, json!(3)),
        "{v}"
    );
    // A failed attempt suppresses; a rollback holds; a pin installed once is not installed again.
    let cases: [(&str, &str, &str, u8); 4] = [
        ("forward", "failed_restored", "suppressed", 3),
        ("forward", "failed", "suppressed", 3),
        ("rollback", "installed", "held_by_rollback", 2),
        ("forward", "installed", "attempt_exists", 2),
    ];
    for (kind, outcome, code, want) in cases {
        let mut w = W::engine();
        let commit = if kind == "rollback" {
            ec(0)
        } else {
            pin.clone()
        };
        let id = w.eclosed(kind, &commit, &ec(0), outcome);
        let (v, exit) = tick(&mut w);
        limited(&w, &v, exit, code, want, &id);
        // A Lead's request has none of them.
        w.settle();
        let (v, exit) = w.run();
        assert_eq!(
            (end(&v), exit, v["target"].clone()),
            (("installed", ""), 0, json!(ENGINE)),
            "{v}"
        );
    }
}

// spec: specs/ap/deliver.md#R38
#[test]
fn e_dead_engine_attempt_is_closed_by_a_read() {
    // An attempt of the engine's former repository (a call that died before this rule) is read and,
    // at neither, rolled back by this repository's installer (R68).
    let dead = |w: &mut W| {
        let id = oid("install", "act-dead-ont");
        w.installs.push(json!({"id": id, "target": etarget(), "kind": "forward", "repository": "o/engine",
            "commit": ec(2), "attempt": 1, "from": ec(0), "from_sha256": sha(&engine_binary(&ec(0))),
            "by": "dead", "status": "running", "started_at": STARTED, "running_in": etarget()}));
        id
    };
    // At its commit: installed, and the call goes on to the pair.
    let mut w = W::at_pin();
    let id = dead(&mut w);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["closed"], json!({"install": id, "outcome": "installed"}));
    // At its from: not_started with dead_call; the call goes on and installs the engine.
    let mut w = W::engine();
    let id = dead(&mut w);
    let (v, _) = w.run();
    assert_eq!(
        v["closed"],
        json!({"install": id, "outcome": "not_started"})
    );
    let closed = w.installs.iter().find(|i| i["id"] == id).unwrap();
    assert_eq!(closed["code"], "dead_call");
    assert_eq!(
        (v["target"].clone(), v["outcome"].clone()),
        (json!(ENGINE), json!("installed"))
    );
    // At neither: the engine's rollback once; back at from the call goes on, else it ends failed.
    for (back, want) in [(Some(ec(0)), "failed_restored"), (None, "failed")] {
        let mut w = W::engine();
        let id = dead(&mut w);
        w.ont = "f".repeat(40);
        w.ont_rollback = (back, 0);
        let script = w.p("state/r/engine/scripts/install-ont.sh");
        std::fs::create_dir_all(w.p("state/r/engine/scripts")).unwrap();
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let (v, exit) = w.run();
        let row = w.installs.iter().find(|i| i["id"] == id).unwrap();
        assert_eq!(row["outcome"], want, "{v}");
        let launch = w.calls.iter().find(|(p, _, _)| p == "bash").unwrap();
        assert_eq!(launch.1, args(&[&script, "rollback"]));
        assert!(!w.engine_clone_touched());
        if want == "failed" {
            assert_eq!(
                (end(&v), exit, v["target"].clone()),
                (("failed", ""), 4, json!(ENGINE))
            );
            assert_eq!(w.launched(), ["ont-rollback"]);
        } else {
            assert_eq!(w.launched()[0], "ont-rollback");
            assert_eq!(v["closed"], json!({"install": id, "outcome": want}));
        }
        let close = &w.applies("close_install")[0]["parameters"];
        assert!(
            close
                .get("duration_seconds")
                .and_then(Value::as_i64)
                .is_some_and(|n| n >= 0),
            "engine_dead rollback must emit duration_seconds: {close}"
        );
        assert!(
            close
                .get("build_seconds")
                .and_then(Value::as_i64)
                .is_some_and(|n| n >= 0),
            "engine_dead rollback must emit build_seconds: {close}"
        );
    }
    // A clone without its installer cannot repair it: attempt_running.
    let mut w = W::engine();
    let id = dead(&mut w);
    w.ont = "f".repeat(40);
    let (v, exit) = w.run();
    refused(&w, &v, exit, "attempt_running");
    assert_eq!(v["detail"], json!({ "install": id }));
}

// spec: specs/ap/deliver.md#R42
// spec: specs/ap/deliver.md#R44
// spec: specs/ap/deliver.md#R46
#[test]
fn e_schema_higher_is_backed_up_then_installed_and_the_pair_follows() {
    let mut w = W::at_pin();
    w.tip_schema = 9;
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].clone()),
        (("installed", ""), 0, json!(TARGET)),
        "{v}"
    );
    let backup = w.p("ont-state/ont/v2/backup/work-20261117T000000Z.sqlite");
    assert_eq!(
        v["schema"],
        json!({
            "from": 8,
            "to": 9,
            "backup": backup,
            "backup_manifest": null,
            "backup_sha256": null,
            "backup_error": null,
            "migrate": "none",
            "breaking": false,
            "plan_sha256": w.schema_plan_sha256,
            "accepted_by": null,
        })
    );
    assert_eq!(w.schema, 9);
    assert_eq!(w.schema_accepted_by, [None]);
    let (p, b, i) = (
        w.at_schema_plan().unwrap(),
        w.at("backup").unwrap(),
        w.at_schema_install().unwrap(),
    );
    assert!(
        p < b && b < i && i < w.at("start_install").unwrap(),
        "{:#?}",
        w.calls
    );
    assert_eq!(w.marker_at_install, [None]);
    assert_eq!(
        rows(&v),
        [
            row("ap-backup", 0, None),
            row("content-backup", 0, None),
            row("content", 0, None),
            row("ap", 0, None),
        ]
    );
    // No `install` object stands for the schema.
    assert_eq!(w.applies("start_install").len(), 1);
    // Fallback single-file `result.path` backup shape is also accepted.
    let mut w = W::at_pin();
    w.tip_schema = 9;
    w.legacy_backup_shape = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        v["schema"]["backup"],
        w.p("ont-state/ont/v2/backup/work-20261117T000000Z.sqlite")
    );
}

// spec: specs/ap/deliver.md#R40
#[test]
fn e_schema_equal_goes_on_and_lower_is_refused() {
    let mut w = W::at_pin();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["schema"].clone()),
        (("installed", ""), 0, Value::Null)
    );
    assert!(w.at("backup").is_none() && w.at("schema").is_none());
    let mut w = W::at_pin();
    w.tip_schema = 7;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "schema_differs");
    assert_eq!(v["detail"], json!({"tip": 7, "installed": 8}));
    assert!(w.at("backup").is_none());
    // A higher version waits for the engine: the call that installs the engine ends there.
    let mut w = W::engine();
    w.tip_schema = 9;
    let (v, _) = w.run();
    assert_eq!((v["target"].clone(), w.schema), (json!(ENGINE), 8));
    assert!(w.at("backup").is_none());
}

// spec: specs/ap/deliver.md#R44
// spec: specs/ap/deliver.md#R46
#[test]
fn e_schema_install_failed_installs_nothing_else() {
    let setups: [fn(&mut W); 3] = [
        |w| w.schema_install_fails = true,
        |w| w.schema_noop = true,
        |w| w.backup_fails = true,
    ];
    for (n, setup) in setups.into_iter().enumerate() {
        let mut w = W::at_pin();
        w.tip_schema = 9;
        setup(&mut w);
        let (v, exit) = w.run();
        assert_eq!(
            (end(&v), exit),
            (("failed", "schema_install_failed"), 4),
            "{v}"
        );
        assert_eq!(v["outcome"], Value::Null);
        assert!(w.launched().is_empty() && w.applies("start_install").is_empty());
        assert_eq!(v["detail"]["from"], 8);
        assert_eq!(w.at_schema_install().is_some(), n < 2, "{v}");
    }
}

// spec: specs/ap/deliver.md#R44
#[test]
fn e_migrate_present_runs_after_the_install_and_clears_the_marker() {
    let mut w = W::at_pin();
    (w.tip_schema, w.migrate_mode) = (9, Some("100755"));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["schema"]["migrate"], "ok");
    // The marker is there before the install and while the migration runs; it is gone after.
    let marker = Some(json!({"from": 8, "to": 9}).to_string());
    assert_eq!(w.marker_at_install, std::slice::from_ref(&marker));
    let store = w.p("ont-state/ont/v2");
    assert_eq!(w.migrates, [(args(&[&store, "8", "9"]), marker)]);
    assert_eq!(w.marker(), None);
    assert_eq!(
        w.launched(),
        ["migrate", "ap-backup", "content-backup", "content", "ap"]
    );
    assert!(w.at("/ontology/migrate").unwrap() > w.at("schema").unwrap());
    // A file that is not executable is no migration.
    let mut w = W::at_pin();
    (w.tip_schema, w.migrate_mode) = (9, Some("100644"));
    let (v, _) = w.run();
    assert_eq!(
        (v["schema"]["migrate"].clone(), w.marker_at_install.clone()),
        (json!("none"), vec![None])
    );
    assert!(w.migrates.is_empty());
}

// spec: specs/ap/deliver.md#R44
// spec: specs/ap/deliver.md#R46
#[test]
fn e_migrate_failing_leaves_the_marker_and_the_next_call_retries_first() {
    let mut w = W::at_pin();
    (w.tip_schema, w.migrate_mode, w.migrate_exit) = (9, Some("100755"), 1);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("failed", "migrate_failed"), 4), "{v}");
    assert_eq!(v["detail"], json!({"from": 8, "to": 9, "store": 9}));
    assert_eq!(v["schema"]["migrate"], "failed");
    assert_eq!(rows(&v), [row("migrate", 1, Some("migrate_exit_1"))]);
    assert_eq!(w.schema, 9, "the schema stays installed");
    assert_eq!(w.marker(), Some(json!({"from": 8, "to": 9})));
    assert!(w.applies("start_install").is_empty());
    // The next call, with the engine moved on as well: the migration first, then the engine.
    (w.calls, w.migrate_exit, w.pin) = (vec![], 0, ec(2));
    w.ont = ec(0);
    w.settle();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].clone()),
        (("installed", ""), 0, json!(ENGINE)),
        "{v}"
    );
    assert_eq!(w.launched(), ["migrate", "ont"]);
    assert_eq!(w.marker(), None);
    assert!(w.at("/ontology/migrate").unwrap() < w.at("start_install").unwrap());
    // And the one after it installs the pair, with nothing owed.
    w.calls.clear();
    w.settle();
    let (v, _) = w.run();
    assert_eq!(
        (v["target"].clone(), w.launched()),
        (
            json!(TARGET),
            vec![
                "ap-backup".to_owned(),
                "content-backup".to_owned(),
                "content".to_owned(),
                "ap".to_owned(),
            ]
        )
    );
}

// spec: specs/ap/deliver.md#R45
#[test]
fn e_marker_with_the_store_at_to_is_migrated_first() {
    // A call killed between the schema install and the migration: the marker, the store at `to`.
    let mut w = W::at_pin();
    (w.schema, w.tip_schema, w.migrate_mode) = (9, 9, Some("100755"));
    w.set_marker(8, 9);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let store = w.p("ont-state/ont/v2");
    assert_eq!(w.migrates[0].0, args(&[&store, "8", "9"]));
    assert_eq!(
        w.launched(),
        ["migrate", "ap-backup", "content-backup", "content", "ap"]
    );
    assert_eq!(
        v["schema"],
        json!({"from": 8, "to": 9, "backup": null, "migrate": "ok"})
    );
    assert_eq!(w.marker(), None);
    assert!(w.at("backup").is_none());
}

// spec: specs/ap/deliver.md#R45
#[test]
fn e_marker_with_the_store_at_from_is_removed_and_the_schema_step_runs() {
    let mut w = W::at_pin();
    (w.tip_schema, w.migrate_mode) = (9, Some("100755"));
    w.set_marker(8, 9);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    // Written again before the install, by the schema step, then cleared by its migration.
    assert_eq!(
        w.marker_at_install,
        [Some(json!({"from": 8, "to": 9}).to_string())]
    );
    assert_eq!(w.migrates.len(), 1);
    assert_eq!(w.marker(), None);
    // Without a migration at the tip the marker goes and none is written.
    let mut w = W::at_pin();
    w.tip_schema = 9;
    w.set_marker(8, 9);
    let (v, _) = w.run();
    assert_eq!(
        (v["outcome"].clone(), w.marker_at_install.clone()),
        (json!("installed"), vec![None])
    );
    assert_eq!(w.marker(), None);
}

// spec: specs/ap/deliver.md#R45
#[test]
fn e_marker_that_cannot_be_acted_on_is_migrate_failed() {
    // The tip holds no `ontology/migrate`; the store at a third version; a marker unreadable.
    let cases: [(u64, Option<&'static str>, Value); 3] = [
        (9, None, json!({"from": 8, "to": 9, "store": 9})),
        (10, Some("100755"), json!({"from": 8, "to": 9, "store": 10})),
        (
            9,
            Some("100755"),
            json!({"from": null, "to": null, "store": 9}),
        ),
    ];
    for (n, (store, mode, detail)) in cases.into_iter().enumerate() {
        let mut w = W::at_pin();
        (w.schema, w.tip_schema, w.migrate_mode) = (store, store, mode);
        w.set_marker(8, 9);
        if n == 2 {
            std::fs::write(w.p("state/migrate.pending"), "{").unwrap();
        }
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("failed", "migrate_failed"), 4), "{v}");
        assert_eq!(v["detail"], detail);
        assert!(w.launched().is_empty() && w.applies("start_install").is_empty());
        assert!(w.marker_present());
    }
}

// spec: specs/ap/deliver.md#R45
#[test]
fn e_marker_waits_for_the_refusals_before_an_effect() {
    type Setup = fn(&mut W) -> Value;
    let cases: [(&str, Setup); 4] = [
        ("not_accepted", |w| {
            w.chain[2].tree = tree(5);
            w.request()
        }),
        ("suppressed", |w| {
            w.closed("forward", &c(2), &c(0), "failed", "timer:1");
            w.timer()
        }),
        ("disk_low", |w| {
            w.free = 1;
            w.request()
        }),
        ("build_busy", |w| {
            w.build_busy = true;
            w.request()
        }),
    ];
    for (code, setup) in cases {
        let mut w = W::at_pin();
        (w.schema, w.tip_schema, w.migrate_mode) = (9, 9, Some("100755"));
        w.set_marker(8, 9);
        let r = setup(&mut w);
        let (v, _) = w.run_with(&r);
        assert_eq!(end(&v), ("refused", code), "{v}");
        assert!(w.migrates.is_empty() && w.marker_present(), "{code}");
    }
}

// spec: specs/ap/deliver.md#R39
#[test]
fn e_marker_with_the_pair_at_the_tip_is_acted_on_before_current() {
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    (w.schema, w.tip_schema, w.migrate_mode) = (9, 9, Some("100755"));
    w.set_marker(8, 9);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(
        (w.launched(), w.marker()),
        (vec!["migrate".to_owned()], None)
    );
    // A failing migration does not end current.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    (w.schema, w.tip_schema, w.migrate_mode, w.migrate_exit) = (9, 9, Some("100755"), 3);
    w.set_marker(8, 9);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("failed", "migrate_failed"), 4), "{v}");
    // The timer's limits that are about T do not stop it; those that are not, and the room, do.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    (w.schema, w.tip_schema, w.migrate_mode) = (9, 9, Some("100755"));
    w.closed("forward", &c(2), &c(0), "installed", "timer:1");
    w.set_marker(8, 9);
    let (v, _) = tick(&mut w);
    assert_eq!(end(&v), ("current", ""), "{v}");
    assert_eq!(w.migrates.len(), 1);
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    (w.schema, w.tip_schema, w.migrate_mode, w.build_busy) = (9, 9, Some("100755"), true);
    w.set_marker(8, 9);
    let (v, _) = w.run();
    assert_eq!(end(&v), ("refused", "build_busy"), "{v}");
    assert!(w.migrates.is_empty());
    // Without a marker the pair at T ends current at once, as without `engine`.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let (v, _) = w.run();
    assert_eq!(end(&v), ("current", ""));
    assert!(!w.calls.iter().any(|(p, _, _)| p == "df"));
}

// spec: specs/ap/deliver.md#R45
#[test]
fn e_rollback_request_is_not_subject_to_the_marker() {
    let mut w = W::at_pin();
    let a = installed_by_a(&mut w);
    let _ = a;
    (w.schema, w.tip_schema, w.migrate_mode) = (9, 9, Some("100755"));
    w.set_marker(8, 9);
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert!(w.migrates.is_empty() && w.marker_present());
}

// spec: specs/ap/deliver.md#R14
// spec: specs/ap/deliver.md#R45
// spec: specs/ap/deliver.md#R46
// spec: specs/ap/deliver.md#R59
#[test]
fn e_with_or_without_engine_the_marker_is_read_and_the_record_is_the_same() {
    // The member `engine` changes nothing: the marker is acted on and the record has `schema` and `roles`
    // in both forms.
    for with_engine in [false, true] {
        let mut w = W::new();
        w.engine = with_engine;
        (w.schema, w.tip_schema, w.migrate_mode) = (8, 8, Some("100755"));
        w.set_marker(7, 8);
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
        assert_eq!(w.migrates.len(), 1, "{v}");
        assert!(!w.marker_present());
        assert_eq!(members(&v), sorted_with_ci_gate());
        assert_eq!(w.last(), Some(v));
    }
}

// spec: specs/ap/deliver.md#R8
// spec: specs/ap/deliver.md#R14
#[test]
fn e_engine_member_is_accepted_and_ignored() {
    let w = W::new();
    // Not an object: refused, in `ap deliver` and in `ap deliver check` alike.
    for e in [json!("o/engine"), json!(null), json!([]), json!(1)] {
        let mut r = w.request();
        r["engine"] = e.clone();
        let (v, exit) = execute(&mut W::new(), &r);
        assert_eq!((end(&v), exit), (("refused", "invalid_input"), 2), "{e}");
        assert_eq!(v["detail"], json!({"field": "engine"}), "{e}");
        // The same record but `at`: each call stamps its own second, which two calls may straddle.
        let (checked, checked_exit) = check_request(&r);
        assert!(checked["at"].is_string() && v["at"].is_string(), "{e}");
        assert_eq!(
            (without_at(checked), checked_exit),
            (without_at(v), 2),
            "{e}"
        );
    }
    // Any object, naming any repository with or without a URL, is accepted by the check.
    for e in [
        json!({"repository": "o/engine", "url": EURL}),
        json!({"repository": "park-kyungchan/ontology-platform", "url": "https://github.com/park-kyungchan/ontology-platform.git"}),
        json!({"repository": "o/engine"}),
        json!({"repository": "o/r", "url": "-x"}),
        json!({"repository": "o/migrate.pending"}),
        json!({}),
    ] {
        let mut r = w.request();
        r["engine"] = e.clone();
        assert_eq!(check_request(&r), (json!({"status": "ok"}), 0), "{e}");
    }
    // The call with it is the call without it: the same programs and actions, the same record but `at`.
    let mut plain = W::engine();
    plain.engine = false;
    let (a, _) = plain.run();
    let mut with = W::engine();
    let (b, _) = with.run();
    let strip = |v: &Value, w: &W| {
        let mut v = v.clone();
        v["at"] = Value::Null;
        v.to_string().replace(&w.p(""), "<root>/")
    };
    assert_eq!(strip(&a, &plain), strip(&b, &with));
    assert_eq!(plain.launched(), with.launched());
    assert_eq!(plain.applies("start_install").len(), 1);
    assert_eq!(
        plain.applies("start_install")[0]["parameters"],
        with.applies("start_install")[0]["parameters"]
    );
    assert!(!with.engine_clone_touched());
    // The repository's name `migrate.pending` is refused on every call.
    for with_engine in [false, true] {
        let mut w = W::new();
        w.engine = with_engine;
        let mut r = w.request();
        r["repository"] = json!("o/migrate.pending");
        let (v, _) = execute(&mut W::new(), &r);
        assert_eq!(v["detail"], json!({"field": "repository"}));
    }
}

// spec: specs/ap/deliver.md#R44
#[test]
fn e_schema_with_an_unreadable_migrate_entry_installs_nothing() {
    // Whether the tip owes a migration cannot be read: no backup, no install, no marker; the next
    // call, which can read it, installs the schema under the marker and migrates.
    let mut w = W::at_pin();
    (w.tip_schema, w.migrate_mode, w.ls_tree_fails) = (9, Some("100755"), true);
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(v["detail"], json!({"from": 8, "to": 9, "store": 8}));
    assert_eq!(w.schema, 8);
    assert!(w.at("backup").is_none() && w.at("schema").is_none());
    assert!(w.launched().is_empty() && w.applies("start_install").is_empty());
    assert_eq!(w.marker(), None);
    w.ls_tree_fails = false;
    w.settle();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!((w.schema, v["schema"]["migrate"].clone()), (9, json!("ok")));
    assert_eq!(w.migrates.len(), 1);
    assert_eq!(w.marker(), None);
}

// spec: specs/ap/deliver.md#R44
// spec: specs/ap/deliver.md#R46
#[test]
fn r44_breaking_schema_passes_accepted_by_from_lead_approved_unit() {
    // Timer request (no explicit `by`): two schema-changing merges on from..tip, each backed by
    // an accepting packet review naming a Lead-approved unit (`approved_by == "lead"`,
    // `approved_head == commit second parent`). Passes `--accepted-by <newest review native_key>`.
    let mut w = W::at_pin();
    w.tip_schema = 9;
    w.schema_breaking = true;
    // Newest first, as `git rev-list --first-parent from..tip -- ontology/work.schema.json` returns.
    w.schema_commits = vec![c(2), c(1)];
    let u1 = oid("unit", "u-schema-1");
    let u2 = oid("unit", "u-schema-2");
    w.units_store.push(json!({
        "id": u1,
        "approved_by": "lead",
        "approved_head": h(1),
    }));
    w.units_store.push(json!({
        "id": u2,
        "approved_by": "lead",
        "approved_head": h(2),
    }));
    let mut newest_review_key = String::new();
    for r in &mut w.reviews {
        if r["repository"] == "o/r" && r["verdict"] == "accept" && r["status"] == "closed" {
            if r["head"] == h(1) {
                r["unit"] = u1.clone();
            } else if r["head"] == h(2) {
                r["unit"] = u2.clone();
                newest_review_key = r["id"]["native_key"].as_str().unwrap().to_owned();
            }
        }
    }
    assert!(!newest_review_key.is_empty());
    let req = w.timer();
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(w.schema, 9);
    assert_eq!(w.schema_accepted_by, [Some(newest_review_key.clone())]);
    assert_eq!(
        v["schema"],
        json!({
            "from": 8,
            "to": 9,
            "backup": w.p("ont-state/ont/v2/backup/work-20261117T000000Z.sqlite"),
            "backup_manifest": null,
            "backup_sha256": null,
            "backup_error": null,
            "migrate": "none",
            "breaking": true,
            "plan_sha256": w.schema_plan_sha256,
            "accepted_by": newest_review_key,
        })
    );
    let (p, b, i) = (
        w.at_schema_plan().unwrap(),
        w.at("backup").unwrap(),
        w.at_schema_install().unwrap(),
    );
    assert!(p < b && b < i, "{:#?}", w.calls);

    // Explicit Lead request `by`: accepted even without a unit on the accepting review.
    let mut w = W::at_pin();
    w.tip_schema = 9;
    w.schema_breaking = true;
    let mut req = w.timer();
    req["by"] = json!("lead-session-42");
    req["reason"] = json!("install breaking schema");
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(w.schema, 9);
    assert_eq!(w.schema_accepted_by, [Some("lead-session-42".into())]);
    assert_eq!(v["schema"]["breaking"], true);
    assert_eq!(v["schema"]["plan_sha256"], w.schema_plan_sha256);
    assert_eq!(v["schema"]["accepted_by"], "lead-session-42");
}

// spec: specs/ap/deliver.md#R44
// spec: specs/ap/deliver.md#R46
#[test]
fn r44_breaking_schema_without_lead_approval_refuses_before_backup() {
    // 1. Policy-approved unit on schema-changing commit -> plan_not_accepted before backup/marker.
    let mut w = W::at_pin();
    (w.tip_schema, w.schema_breaking, w.migrate_mode) = (9, true, Some("100755"));
    w.schema_commits = vec![c(2)];
    let u2 = oid("unit", "u-policy");
    w.units_store.push(json!({
        "id": u2,
        "approved_by": "policy",
        "approved_head": h(2),
    }));
    for r in &mut w.reviews {
        if r["repository"] == "o/r" && r["verdict"] == "accept" && r["head"] == h(2) {
            r["unit"] = u2.clone();
        }
    }
    let req = w.timer();
    let (v, exit) = w.run_with(&req);
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(
        v["detail"],
        json!({
            "from": 8,
            "to": 9,
            "store": 8,
            "plan_sha256": w.schema_plan_sha256,
            "why": "plan_not_accepted",
        })
    );
    assert_eq!(v["schema"]["breaking"], true);
    assert_eq!(v["schema"]["plan_sha256"], w.schema_plan_sha256);
    assert_eq!(v["schema"]["accepted_by"], Value::Null);
    assert!(w.at("backup").is_none());
    assert!(w.at_schema_install().is_none());
    assert_eq!(w.marker(), None);
    assert_eq!(w.schema, 8);

    // 2. Unit-less accepting review without explicit `by` -> plan_not_accepted before backup/marker.
    let mut w = W::at_pin();
    (w.tip_schema, w.schema_breaking, w.migrate_mode) = (9, true, Some("100755"));
    w.schema_commits = vec![c(2)];
    let req = w.timer();
    let (v, exit) = w.run_with(&req);
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(v["detail"]["why"], "plan_not_accepted");
    assert!(w.at("backup").is_none() && w.at_schema_install().is_none() && w.marker().is_none());

    // 3. Multi-commit where newest commit is Lead-approved, but older schema commit is policy-approved.
    let mut w = W::at_pin();
    (w.tip_schema, w.schema_breaking, w.migrate_mode) = (9, true, Some("100755"));
    w.schema_commits = vec![c(2), c(1)];
    let u1 = oid("unit", "u-old-policy");
    let u2 = oid("unit", "u-new-lead");
    w.units_store
        .push(json!({"id": u1, "approved_by": "policy", "approved_head": h(1)}));
    w.units_store
        .push(json!({"id": u2, "approved_by": "lead", "approved_head": h(2)}));
    for r in &mut w.reviews {
        if r["repository"] == "o/r" && r["verdict"] == "accept" {
            if r["head"] == h(1) {
                r["unit"] = u1.clone();
            } else if r["head"] == h(2) {
                r["unit"] = u2.clone();
            }
        }
    }
    let req = w.timer();
    let (v, exit) = w.run_with(&req);
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(v["detail"]["why"], "plan_not_accepted");
    assert!(w.at("backup").is_none() && w.at_schema_install().is_none() && w.marker().is_none());

    // 4. Lead-approved unit with mismatched approved_head -> plan_not_accepted before backup/marker.
    let mut w = W::at_pin();
    (w.tip_schema, w.schema_breaking, w.migrate_mode) = (9, true, Some("100755"));
    w.schema_commits = vec![c(2)];
    let u2 = oid("unit", "u-wrong-head");
    w.units_store
        .push(json!({"id": u2, "approved_by": "lead", "approved_head": h(1)}));
    for r in &mut w.reviews {
        if r["repository"] == "o/r" && r["verdict"] == "accept" && r["head"] == h(2) {
            r["unit"] = u2.clone();
        }
    }
    let req = w.timer();
    let (v, exit) = w.run_with(&req);
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(v["detail"]["why"], "plan_not_accepted");
    assert!(w.at("backup").is_none() && w.at_schema_install().is_none() && w.marker().is_none());

    // 5. No schema-changing commit found -> plan_not_accepted before backup/marker.
    let mut w = W::at_pin();
    (w.tip_schema, w.schema_breaking, w.migrate_mode) = (9, true, Some("100755"));
    let req = w.timer();
    let (v, exit) = w.run_with(&req);
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(v["detail"]["why"], "plan_not_accepted");
    assert!(w.at("backup").is_none() && w.at_schema_install().is_none() && w.marker().is_none());

    // 6. Breaking plan with uncovered changes -> schema_install_failed with uncovered before backup/marker,
    // even with explicit Lead `by`.
    let mut w = W::at_pin();
    (w.tip_schema, w.schema_breaking, w.migrate_mode) = (9, true, Some("100755"));
    w.schema_uncovered = vec!["/object_types/retired_thing".into()];
    let mut req = w.timer();
    req["by"] = json!("lead-session-42");
    req["reason"] = json!("try breaking with uncovered");
    let (v, exit) = w.run_with(&req);
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(
        v["detail"],
        json!({
            "from": 8,
            "to": 9,
            "store": 8,
            "plan_sha256": w.schema_plan_sha256,
            "uncovered": ["/object_types/retired_thing"],
        })
    );
    assert_eq!(v["schema"]["breaking"], true);
    assert_eq!(v["schema"]["plan_sha256"], w.schema_plan_sha256);
    assert_eq!(v["schema"]["accepted_by"], Value::Null);
    assert!(w.at("backup").is_none() && w.at_schema_install().is_none() && w.marker().is_none());

    // 7. Failed `ont schema plan` -> schema_install_failed before backup/marker, plan fields null.
    let mut w = W::at_pin();
    (w.tip_schema, w.schema_plan_fails, w.migrate_mode) = (9, true, Some("100755"));
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed", "schema_install_failed"), 4),
        "{v}"
    );
    assert_eq!(v["detail"], json!({"from": 8, "to": 9, "store": 8}));
    assert_eq!(v["schema"]["breaking"], Value::Null);
    assert_eq!(v["schema"]["plan_sha256"], Value::Null);
    assert_eq!(v["schema"]["accepted_by"], Value::Null);
    assert!(w.at("backup").is_none() && w.at_schema_install().is_none() && w.marker().is_none());
}

// ---- D2 `checkouts`: the fast-forward of the host's main checkouts ----------------------------------

/// One checkout as the fake models it. `fails` names the commands that exit non-zero (`toplevel`,
/// `branch`, `status`, `fetch`, `head`, `tip`, `merge-base`, `merge`, `after`: the read after the
/// merge); `after` is what that read prints once a merge was called.
#[derive(Clone)]
struct Co {
    path: String,
    top: String,
    branch: String,
    dirty: bool,
    head: String,
    tip: String,
    after: String,
    fails: Vec<&'static str>,
    merged: bool,
}
impl Co {
    /// A checkout that fast-forwards from c(10) to c(11).
    fn new(path: String) -> Self {
        Self {
            top: path.clone(),
            path,
            branch: "main".into(),
            dirty: false,
            head: c(10),
            tip: c(11),
            after: c(11),
            fails: vec![],
            merged: false,
        }
    }
    fn failing(mut self, what: &'static str) -> Self {
        self.fails.push(what);
        self
    }
}
const TOP: &str = "rev-parse --show-toplevel";
const BRANCH: &str = "symbolic-ref --short -q HEAD";
const STATUS: &str = "status --porcelain --untracked-files=no";
const HEAD: &str = "rev-parse --verify HEAD^{commit}";
const TIP: &str = "rev-parse --verify refs/remotes/origin/main^{commit}";
fn fetch_words() -> String {
    format!("fetch --quiet --no-tags origin {MAIN}")
}
fn ancestor_words(co: &Co) -> String {
    format!("merge-base --is-ancestor {} {}", co.head, co.tip)
}
fn merge_words(co: &Co) -> String {
    format!("merge --ff-only --quiet {}", co.tip)
}
fn real_checkout(a: &[String]) -> Answer {
    let out = output_locked(
        marked("git")
            .args(a)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0"),
    )
    .unwrap();
    Ok(Reply {
        success: out.status.success(),
        exit: None,
        bytes: out.stdout.clone(),
        stdout: out.stdout,
    })
}
impl W {
    /// A checkout command: the fixed prefix, the bound of its step, and the model's answer.
    fn checkout(&mut self, a: &[String], ms: u64) -> Answer {
        assert_eq!(a[..2], args(&["--no-optional-locks", "-C"]));
        let prefix = [
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ];
        assert_eq!(a[3..9], args(&prefix));
        let words: Vec<&str> = a[9..].iter().map(String::as_str).collect();
        let bound = match words[0] {
            "fetch" => 60_000,
            "merge" => 600_000,
            _ => 30_000,
        };
        assert_eq!(ms, bound, "{words:?}");
        if self.real_git {
            return real_checkout(a);
        }
        let i = self.cos.iter().position(|co| co.path == a[2]);
        let co = &mut self.cos[i.expect("a checkout the test does not model")];
        let joined = words.join(" ");
        let (name, out) = match joined.as_str() {
            TOP => ("toplevel", format!("{}\n", co.top)),
            BRANCH => ("branch", format!("{}\n", co.branch)),
            STATUS => ("status", if co.dirty { " M f\n" } else { "" }.to_owned()),
            HEAD if co.merged => ("after", format!("{}\n", co.after)),
            HEAD => ("head", format!("{}\n", co.head)),
            TIP => ("tip", format!("{}\n", co.tip)),
            _ if joined == fetch_words() => ("fetch", String::new()),
            _ if joined == ancestor_words(co) => ("merge-base", String::new()),
            _ if joined == merge_words(co) => {
                co.merged = true;
                ("merge", String::new())
            }
            _ => panic!("unexpected checkout command {joined}"),
        };
        Self::text(!co.fails.contains(&name), &out)
    }
    /// The commands run on checkouts, in order: (path, words).
    fn at_checkouts(&self) -> Vec<(String, String)> {
        let git = self
            .calls
            .iter()
            .filter(|(p, a, _)| p == "git" && a[0] == "--no-optional-locks");
        git.map(|(_, a, _)| (a[2].clone(), a[9..].join(" ")))
            .collect()
    }
    fn co_path(&self, name: &str) -> String {
        self.p(&format!("co/{name}"))
    }
    /// A request with `checkouts` naming the paths of `cos`, which the fake then models.
    fn with_checkouts(&mut self, cos: Vec<Co>) -> Value {
        let mut r = self.request();
        r["checkouts"] = json!(cos.iter().map(|co| co.path.clone()).collect::<Vec<_>>());
        self.cos = cos;
        r
    }
}
/// The commands of one checkout up to and including the step `upto` of the plain run.
fn steps_of(co: &Co, upto: usize) -> Vec<(String, String)> {
    let all = [
        TOP.to_owned(),
        BRANCH.to_owned(),
        STATUS.to_owned(),
        fetch_words(),
        HEAD.to_owned(),
        TIP.to_owned(),
        ancestor_words(co),
        merge_words(co),
        HEAD.to_owned(),
    ];
    all[..upto]
        .iter()
        .map(|w| (co.path.clone(), w.clone()))
        .collect()
}
/// Runs one checkout of `co` in a call that installs and returns the world and the one row.
fn one(co: impl FnOnce(String) -> Co) -> (W, Co, Value) {
    let mut w = W::new();
    let co = co(w.co_path("a"));
    let r = w.with_checkouts(vec![co.clone()]);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(w.last().as_ref(), Some(&v));
    let row = v["checkouts"][0].clone();
    (w, co, row)
}
fn row_is(row: &Value, co: &Co, from: Option<&str>, to: Option<&str>, result: &str) {
    assert_eq!(
        *row,
        json!({"path": co.path, "from": from, "to": to, "result": result})
    );
}

#[test]
fn co_absent_member_runs_no_checkout_command() {
    // spec: specs/ap/deliver.md#R7
    let mut w = W::new();
    w.cos = vec![Co::new(w.co_path("a"))];
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(members(&v), sorted_with_ci_gate());
    assert!(w.at_checkouts().is_empty());
    let path = w.co_path("a");
    assert!(w.calls.iter().all(|(_, a, _)| !a.contains(&path)));
    // The same for a call that ends `current`.
    let mut w = W::new();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let (v, _) = w.run();
    assert_eq!(end(&v), ("current", ""));
    assert_eq!(members(&v), sorted());
    assert!(w.at_checkouts().is_empty());
}

#[test]
fn co_the_record_has_the_member_only_with_the_request_member() {
    // spec: specs/ap/deliver.md#R6
    let mut w = W::new();
    let r = w.with_checkouts(vec![Co::new(w.co_path("a"))]);
    let (v, _) = w.run_with(&r);
    let mut want = sorted_with_ci_gate();
    want.push("checkouts".into());
    want.sort();
    assert_eq!(members(&v), want);
    assert_eq!(w.last(), Some(v));
}

#[test]
fn co_a_current_call_runs_the_steps() {
    // spec: specs/ap/deliver.md#R2
    let mut w = W::new();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let co = Co::new(w.co_path("a"));
    let r = w.with_checkouts(vec![co.clone()]);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["checkouts"][0]["result"], "forwarded");
    assert_eq!(w.at_checkouts(), steps_of(&co, 9));
}

#[test]
fn co_a_refused_call_moves_no_checkout() {
    // spec: specs/ap/deliver.md#R2
    type Setup = fn(&mut W);
    let setups: [(&str, Setup); 4] = [
        ("fetch_failed", |w| w.fetch_fails = true),
        ("build_busy", |w| w.build_busy = true),
        ("engine_differs", |w| w.ont_version_bad = true),
        ("not_accepted", |w| w.reviews.clear()),
    ];
    for (code, setup) in setups {
        let mut w = W::new();
        setup(&mut w);
        let r = w.with_checkouts(vec![Co::new(w.co_path("a"))]);
        let (v, exit) = w.run_with(&r);
        assert_eq!((end(&v), exit), (("refused", code), 2), "{v}");
        assert_eq!(v["checkouts"], Value::Null, "{code}");
        assert!(w.at_checkouts().is_empty(), "{code}");
        assert_eq!(w.last().as_ref(), Some(&v));
    }
}

#[test]
fn co_a_failed_call_moves_no_checkout() {
    // spec: specs/ap/deliver.md#R2
    let mut w = W::new();
    let tarball = w.tarball();
    let content = w.inst.get_mut("content").unwrap();
    (content.tree, content.exit, content.out) = (None, 1, String::new());
    content.err = format!("install_failed_restored@/x: back; kept copy {tarball}\n");
    let r = w.with_checkouts(vec![Co::new(w.co_path("a"))]);
    let (v, exit) = w.run_with(&r);
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "content_failed_restored"), 3)
    );
    assert_eq!(v["checkouts"], Value::Null);
    assert!(w.at_checkouts().is_empty());
}

#[test]
fn co_a_rollback_call_carrying_checkouts_moves_none() {
    // spec: specs/ap/deliver.md#R2
    let mut w = W::new();
    installed_by_a(&mut w);
    let mut r = w.rollback();
    r["checkouts"] = json!([w.co_path("a")]);
    w.cos = vec![Co::new(w.co_path("a"))];
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["checkouts"], Value::Null);
    assert!(w.at_checkouts().is_empty());
    assert_eq!(w.last().as_ref(), Some(&v));
}

#[test]
fn co_forwarded() {
    // spec: specs/ap/deliver.md#R3
    let (w, co, row) = one(Co::new);
    row_is(&row, &co, Some(&c(10)), Some(&c(11)), "forwarded");
    assert_eq!(w.at_checkouts(), steps_of(&co, 9));
}

#[test]
fn co_the_merge_is_given_the_tip_digits() {
    // spec: specs/ap/deliver.md#R3
    let (w, co, _) = one(Co::new);
    let merge = &w.at_checkouts()[7].1;
    assert_eq!(*merge, format!("merge --ff-only --quiet {}", co.tip));
    assert!(merge.rsplit(' ').next().unwrap().len() == 40);
}

#[test]
fn co_the_read_after_the_merge_decides() {
    // spec: specs/ap/deliver.md#R4
    // A merge that exits non-zero but leaves HEAD at the tip is forwarded.
    let (_, co, row) = one(|p| Co::new(p).failing("merge"));
    row_is(&row, &co, Some(&c(10)), Some(&c(11)), "forwarded");
    // A refused merge: git_failed with HEAD where it was.
    let (_, co, row) = one(|p| {
        let mut co = Co::new(p).failing("merge");
        co.after = c(10);
        co
    });
    row_is(&row, &co, Some(&c(10)), Some(&c(10)), "git_failed");
    // A merge that exits 0 and leaves another head.
    let (_, co, row) = one(|p| {
        let mut co = Co::new(p);
        co.after = c(12);
        co
    });
    row_is(&row, &co, Some(&c(10)), Some(&c(12)), "git_failed");
    // A failed read after the merge.
    let (w, co, row) = one(|p| Co::new(p).failing("after"));
    row_is(&row, &co, Some(&c(10)), None, "git_failed");
    assert_eq!(w.at_checkouts(), steps_of(&co, 9));
}

#[test]
fn co_current() {
    // spec: specs/ap/deliver.md#R4
    let (w, co, row) = one(|p| {
        let mut co = Co::new(p);
        co.tip = co.head.clone();
        co
    });
    row_is(&row, &co, Some(&c(10)), Some(&c(10)), "current");
    assert_eq!(w.at_checkouts(), steps_of(&co, 6));
}

#[test]
fn co_not_a_checkout() {
    // spec: specs/ap/deliver.md#R4
    // Another top level, and a failed command: nothing after step 1.
    let (w, co, row) = one(|p| {
        let mut co = Co::new(p);
        co.top = "/elsewhere".into();
        co
    });
    row_is(&row, &co, None, None, "not_a_checkout");
    assert_eq!(w.at_checkouts(), steps_of(&co, 1));
    let (w, co, row) = one(|p| Co::new(p).failing("toplevel"));
    row_is(&row, &co, None, None, "not_a_checkout");
    assert_eq!(w.at_checkouts(), steps_of(&co, 1));
}

#[test]
fn co_not_on_main() {
    // spec: specs/ap/deliver.md#R4
    let (w, co, row) = one(|p| {
        let mut co = Co::new(p);
        co.branch = "topic".into();
        co
    });
    row_is(&row, &co, None, None, "not_on_main");
    assert_eq!(w.at_checkouts(), steps_of(&co, 2));
    // A detached HEAD: `symbolic-ref -q` exits 1.
    let (w, co, row) = one(|p| Co::new(p).failing("branch"));
    row_is(&row, &co, None, None, "not_on_main");
    assert_eq!(w.at_checkouts(), steps_of(&co, 2));
}

#[test]
fn co_dirty() {
    // spec: specs/ap/deliver.md#R4
    let (w, co, row) = one(|p| {
        let mut co = Co::new(p);
        co.dirty = true;
        co
    });
    row_is(&row, &co, None, None, "dirty");
    assert_eq!(w.at_checkouts(), steps_of(&co, 3));
}

#[test]
fn co_a_failed_status_is_git_failed_with_no_fetch_and_no_merge() {
    // spec: specs/ap/deliver.md#R4
    let (w, co, row) = one(|p| Co::new(p).failing("status"));
    row_is(&row, &co, None, None, "git_failed");
    assert_eq!(w.at_checkouts(), steps_of(&co, 3));
}

#[test]
fn co_fetch_failed() {
    // spec: specs/ap/deliver.md#R4
    let (w, co, row) = one(|p| Co::new(p).failing("fetch"));
    row_is(&row, &co, None, None, "fetch_failed");
    assert_eq!(w.at_checkouts(), steps_of(&co, 4));
}

#[test]
fn co_diverged() {
    // spec: specs/ap/deliver.md#R4
    let (w, co, row) = one(|p| Co::new(p).failing("merge-base"));
    row_is(&row, &co, Some(&c(10)), None, "diverged");
    assert_eq!(w.at_checkouts(), steps_of(&co, 7));
}

#[test]
fn co_a_failed_read_of_step_five_is_git_failed() {
    // spec: specs/ap/deliver.md#R4
    let (w, co, row) = one(|p| Co::new(p).failing("head"));
    row_is(&row, &co, None, None, "git_failed");
    assert_eq!(w.at_checkouts(), steps_of(&co, 5));
    let (w, co, row) = one(|p| Co::new(p).failing("tip"));
    row_is(&row, &co, Some(&c(10)), None, "git_failed");
    assert_eq!(w.at_checkouts(), steps_of(&co, 6));
    // A read that prints no commit.
    let (_, co, row) = one(|p| {
        let mut co = Co::new(p);
        co.tip = "main".into();
        co
    });
    row_is(&row, &co, Some(&c(10)), None, "git_failed");
}

#[test]
fn co_the_next_checkout_is_taken_after_a_result_that_stops_one() {
    // spec: specs/ap/deliver.md#R4
    let mut w = W::new();
    let mut first = Co::new(w.co_path("a"));
    first.dirty = true;
    let second = Co::new(w.co_path("b"));
    let r = w.with_checkouts(vec![first.clone(), second.clone()]);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let rows = v["checkouts"].as_array().unwrap();
    row_is(&rows[0], &first, None, None, "dirty");
    row_is(&rows[1], &second, Some(&c(10)), Some(&c(11)), "forwarded");
    let want: Vec<_> = [steps_of(&first, 3), steps_of(&second, 9)].concat();
    assert_eq!(w.at_checkouts(), want);
}

#[test]
fn co_checkouts_are_valid_or_refused() {
    // spec: specs/ap/deliver.md#R1
    let long = format!("/{}", "a".repeat(4096));
    let many: Vec<String> = (0..21).map(|n| format!("/co/{n}")).collect();
    let bad = [
        json!([]),
        json!("/a"),
        json!(null),
        json!({"a": 1}),
        json!([1]),
        json!([null]),
        json!(many),
        json!(["a/b"]),
        json!([""]),
        json!(["/a/../b"]),
        json!(["/a/.."]),
        json!(["/a/./b"]),
        json!(["/."]),
        json!(["/a/"]),
        json!(["/"]),
        json!(["/a\nb"]),
        json!(["/a\u{0}b"]),
        json!(["/a\u{7f}b"]),
        json!(["/a", "/b", "/a"]),
        json!([long]),
    ];
    for b in bad {
        let mut w = W::new();
        let mut r = w.request();
        r["checkouts"] = b.clone();
        let (v, exit) = w.run_with(&r);
        assert_eq!((end(&v), exit), (("refused", "invalid_input"), 2), "{b}");
        assert_eq!(v["detail"], json!({"field": "checkouts"}), "{b}");
        assert!(v.get("checkouts").is_none(), "{b}");
        assert!(w.last().is_none() && w.calls.is_empty(), "{b}");
    }
    // 20 distinct paths, one of exactly 4,096 bytes, are admitted, in the request's order.
    let mut w = W::new();
    let mut cos: Vec<Co> = (0..19)
        .map(|n| Co::new(w.co_path(&n.to_string())))
        .collect();
    cos.push(Co::new(format!("/{}", "a".repeat(4095))));
    let paths: Vec<String> = cos.iter().map(|co| co.path.clone()).collect();
    let r = w.with_checkouts(cos);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let got: Vec<&str> = v["checkouts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap())
        .collect();
    assert_eq!(got, paths);
    // Every other request member is still checked, and the timer's form admits the member.
    let mut w = W::new();
    let mut r = w.timer();
    r["checkouts"] = json!([w.co_path("a")]);
    w.cos = vec![Co::new(w.co_path("a"))];
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["checkouts"][0]["result"], "forwarded");
}

// ---- the real `git` on a scratch bare origin ------------------------------------------------------

/// `git <words>` in `dir` with an identity of its own and no configuration of the host; its output.
fn plain(dir: &str, words: &[&str]) -> String {
    let out = output_locked(
        marked("git")
            .args([
                "-C",
                dir,
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
            ])
            .args([
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(words)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1"),
    )
    .unwrap();
    assert!(out.status.success(), "git {words:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
/// A bare origin, a seed that pushes to it and a clone of it, all under `W.t`; the origin then
/// holds one commit more than the clone.
struct Scratch {
    origin: String,
    seed: String,
    clone: String,
}
fn scratch(w: &W) -> Scratch {
    let root = std::fs::canonicalize(&w.t).unwrap();
    let at = |n: &str| root.join(n).to_str().unwrap().to_owned();
    let s = Scratch {
        origin: at("origin.git"),
        seed: at("seed"),
        clone: at("co/clone"),
    };
    std::fs::create_dir_all(&s.seed).unwrap();
    std::fs::create_dir_all(&s.origin).unwrap();
    plain(&s.origin, &["init", "--quiet", "--bare", "-b", "main"]);
    plain(&s.seed, &["init", "--quiet", "-b", "main"]);
    std::fs::write(format!("{}/f.txt", s.seed), "one\n").unwrap();
    plain(&s.seed, &["add", "f.txt"]);
    plain(&s.seed, &["commit", "--quiet", "-m", "one"]);
    plain(&s.seed, &["remote", "add", "origin", &s.origin]);
    plain(&s.seed, &["push", "--quiet", "origin", "main"]);
    plain(&at("."), &["clone", "--quiet", &s.origin, &s.clone]);
    advance(&s);
    s
}
/// One more commit on the origin's `main`, in the seed.
fn advance(s: &Scratch) {
    std::fs::write(format!("{}/g.txt", s.seed), "two\n").unwrap();
    plain(&s.seed, &["add", "g.txt"]);
    plain(&s.seed, &["commit", "--quiet", "-m", "two"]);
    plain(&s.seed, &["push", "--quiet", "origin", "main"]);
}
fn real_call(w: &mut W, s: &Scratch) -> Value {
    w.real_git = true;
    let mut r = w.request();
    r["checkouts"] = json!([s.clone]);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    v["checkouts"][0].clone()
}
fn rev(dir: &str, name: &str) -> String {
    plain(dir, &["rev-parse", "--verify", name])
}

#[test]
fn co_real_git_forwards_to_the_origin() {
    // spec: specs/ap/deliver.md#R3
    let mut w = W::new();
    let s = scratch(&w);
    let before = rev(&s.clone, "HEAD");
    let row = real_call(&mut w, &s);
    let tip = rev(&s.origin, "refs/heads/main");
    assert_eq!(
        row,
        json!({"path": s.clone, "from": before, "to": tip, "result": "forwarded"})
    );
    assert_eq!(rev(&s.clone, "HEAD"), tip);
    assert_eq!(
        std::fs::read(format!("{}/g.txt", s.clone)).unwrap(),
        b"two\n"
    );
    assert_eq!(
        plain(&s.clone, &["symbolic-ref", "--short", "HEAD"]),
        "main"
    );
    // The next run reads it current.
    let row = real_call(&mut W::new(), &s);
    assert_eq!(row["result"], "current");
}

#[test]
fn co_real_git_leaves_a_dirty_checkout_byte_equal() {
    // spec: specs/ap/deliver.md#R5
    let mut w = W::new();
    let s = scratch(&w);
    let file = format!("{}/f.txt", s.clone);
    std::fs::write(&file, "edited\n").unwrap();
    let (head, remote) = (
        rev(&s.clone, "HEAD"),
        rev(&s.clone, "refs/remotes/origin/main"),
    );
    let row = real_call(&mut w, &s);
    assert_eq!(row["result"], "dirty");
    assert_eq!((&row["from"], &row["to"]), (&Value::Null, &Value::Null));
    assert_eq!(std::fs::read(&file).unwrap(), b"edited\n");
    assert_eq!(rev(&s.clone, "HEAD"), head);
    // No fetch ran: step 4 comes after step 3.
    assert_eq!(rev(&s.clone, "refs/remotes/origin/main"), remote);
    assert_eq!(plain(&s.clone, &["status", "--porcelain"]), "M f.txt");
}

#[test]
fn co_real_git_keeps_a_local_commit_when_diverged() {
    // spec: specs/ap/deliver.md#R5
    let mut w = W::new();
    let s = scratch(&w);
    std::fs::write(format!("{}/h.txt", s.clone), "local\n").unwrap();
    plain(&s.clone, &["add", "h.txt"]);
    plain(&s.clone, &["commit", "--quiet", "-m", "local"]);
    let local = rev(&s.clone, "HEAD");
    let row = real_call(&mut w, &s);
    assert_eq!(
        row,
        json!({"path": s.clone, "from": local, "to": null, "result": "diverged"})
    );
    assert_eq!(rev(&s.clone, "HEAD"), local);
    assert_eq!(rev(&s.clone, "refs/heads/main"), local);
    assert!(std::fs::metadata(format!("{}/g.txt", s.clone)).is_err());
    // The fetch of step 4 ran: the remote-tracking ref is the origin's.
    assert_eq!(
        rev(&s.clone, "refs/remotes/origin/main"),
        rev(&s.origin, "refs/heads/main")
    );
}

#[test]
fn co_real_git_leaves_a_detached_head_and_a_blocked_merge_alone() {
    // spec: specs/ap/deliver.md#R5
    let mut w = W::new();
    let s = scratch(&w);
    let head = rev(&s.clone, "HEAD");
    plain(&s.clone, &["checkout", "--quiet", "--detach"]);
    let row = real_call(&mut w, &s);
    assert_eq!(row["result"], "not_on_main");
    assert_eq!(rev(&s.clone, "HEAD"), head);
    assert_eq!(
        plain(&s.clone, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "HEAD"
    );
    plain(&s.clone, &["checkout", "--quiet", "main"]);
    // An untracked file the fast-forward would overwrite: the merge refuses, nothing is written.
    let blocking = format!("{}/g.txt", s.clone);
    std::fs::write(&blocking, "mine\n").unwrap();
    let row = real_call(&mut W::new(), &s);
    assert_eq!(row["result"], "git_failed");
    assert_eq!((&row["from"], &row["to"]), (&json!(head), &json!(head)));
    assert_eq!(std::fs::read(&blocking).unwrap(), b"mine\n");
    assert_eq!(rev(&s.clone, "HEAD"), head);
    // A lock file of the index: the merge cannot start, and the lock is not removed.
    std::fs::remove_file(&blocking).unwrap();
    let lock = format!("{}/.git/index.lock", s.clone);
    std::fs::write(&lock, "").unwrap();
    let row = real_call(&mut W::new(), &s);
    assert_eq!(row["result"], "git_failed");
    assert_eq!(rev(&s.clone, "HEAD"), head);
    assert!(std::fs::metadata(&lock).is_ok());
    assert!(std::fs::metadata(format!("{}/g.txt", s.clone)).is_err());
}

fn without_at(mut v: Value) -> Value {
    v.as_object_mut().unwrap().remove("at");
    v
}

// spec: specs/ap/deliver.md#R8
// spec: specs/ap/deliver.md#R9
#[test]
fn r8_check_passes_today_s_request_and_is_refused_as_deliver_refuses() {
    for timer in [false, true] {
        let w = W::new();
        let r = if timer { w.timer() } else { w.request() };
        assert_eq!(check_request(&r), (json!({"status": "ok"}), 0));
        assert!(!w.t.join("state").exists());
        assert!(w.calls.is_empty());
    }
    // Each refusal is the record `execute` prints for the request, but for `at`.
    let w = W::new();
    let mut unknown = w.request();
    unknown["extra"] = json!(1);
    let mut missing = w.request();
    missing.as_object_mut().unwrap().remove("url");
    for r in [unknown, missing, json!([1]), Value::Null] {
        let (checked, exit) = check_request(&r);
        let mut fresh = W::new();
        let (ran, ran_exit) = fresh.run_with(&r);
        assert_eq!((exit, ran_exit), (2, 2), "{r}");
        assert_eq!(without_at(checked.clone()), without_at(ran), "{r}");
        assert_eq!(
            (end(&checked), checked["detail"].is_object()),
            (("refused", "invalid_input"), true)
        );
        assert!(fresh.calls.is_empty());
    }
    assert!(!w.t.join("state").exists());
}

fn ap_deliver(args: &[&str], stdin: &[u8], lock: &str) -> std::process::Output {
    use std::io::Write;
    let mut child = spawn_locked(
        marked(env!("CARGO_BIN_EXE_ap"))
            .arg("deliver")
            .args(args)
            .env("AP_DELIVER_LOCK", lock)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

// spec: specs/ap/deliver.md#R8
// spec: specs/ap/deliver.md#R9
// spec: specs/ap/deliver.md#R10
#[test]
fn r8_the_command_checks_makes_nothing_and_leaves_the_other_forms_alone() {
    let w = W::new();
    let lock = w.p("check.lock");
    let r = w.request();
    let body = r.to_string();
    let out = ap_deliver(&["check"], body.as_bytes(), &lock);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "{\"status\":\"ok\"}\n"
    );
    // Nothing is made: no state directory (so no `last.json`), no lock file.
    assert!(!w.t.join("state").exists());
    assert!(!std::path::Path::new(&lock).exists());
    // A refused request: exit 2 and the record of `ap deliver` for it.
    let mut bad = r.clone();
    bad["extra"] = json!(1);
    let body = bad.to_string();
    let checked = ap_deliver(&["check"], body.as_bytes(), &lock);
    let plain = ap_deliver(&[], body.as_bytes(), &lock);
    assert_eq!(
        (checked.status.code(), plain.status.code()),
        (Some(2), Some(2))
    );
    let (a, b): (Value, Value) = (
        serde_json::from_slice(&checked.stdout).unwrap(),
        serde_json::from_slice(&plain.stdout).unwrap(),
    );
    assert_eq!(without_at(a.clone()), without_at(b));
    assert_eq!(
        (a["code"].as_str(), a["detail"].clone()),
        (Some("invalid_input"), json!({"field": "extra"}))
    );
    // Standard input that is not JSON is refused as `stdin`; another argument as `args`.
    let out = ap_deliver(&["check"], b"{", &lock);
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (out.status.code(), v["detail"].clone()),
        (Some(2), json!({"field": "stdin"}))
    );
    for args in [&["check", "x"][..], &["x"], &["check", "check"]] {
        let out = ap_deliver(args, body.as_bytes(), &lock);
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(v["detail"], json!({"field": "args"}), "{args:?}");
    }
    assert!(!w.t.join("state").exists());
    assert!(!std::path::Path::new(&lock).exists());
}

// ---- The request and the service (specs/ap/deliver.md) ------------------------------------------

// spec: specs/ap/deliver.md#R13
// spec: specs/ap/deliver.md#R92
#[test]
fn deliver_r13_the_clone_may_not_take_a_name_of_the_state_directory() {
    for name in [
        ".",
        "..",
        "target",
        "last.json",
        "etc.tip",
        "observatory-page.restart-pending",
    ] {
        let mut w = W::new();
        let mut r = w.request();
        r["repository"] = json!(format!("o/{name}"));
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (v["code"].as_str(), exit, v["detail"].clone()),
            (Some("invalid_input"), 2, json!({"field": "repository"})),
            "{name}"
        );
        assert!(w.calls.is_empty(), "{name}");
    }
}

// spec: specs/ap/deliver.md#R36
// spec: specs/ap/deliver.md#R84
#[test]
fn deliver_r84_the_service_delivers_twice_and_a_refusal_does_not_stop_the_second_run() {
    let unit = include_str!("../../../deploy/ap-deliver.service");
    let lines = |key: &str| -> Vec<&str> { unit.lines().filter(|l| l.starts_with(key)).collect() };
    assert_eq!(lines("Type="), ["Type=oneshot"]);
    assert_eq!(lines("Exec"), ["ExecStart=/usr/local/bin/ap deliver"; 2]);
    assert_eq!(lines("SuccessExitStatus="), ["SuccessExitStatus=2"]);
}

// spec: specs/ap/deliver.md#R84
#[test]
fn deliver_r84_the_second_run_leaves_the_record_that_says_more() {
    // The first run installs c(2), and its unit files fail or not; `change` comes before the second.
    // How the second run ended, and whether `last.json` still holds the first run's record.
    let installs = |w: &mut W, n: u32| {
        w.inst.get_mut("ap").unwrap().file = Some(Some(c(n)));
        w.inst.get_mut("content").unwrap().tree = Some(Some(c(n)));
    };
    let second = |invocation: Option<&str>, units_fail: bool, change: fn(&mut W, Commit)| {
        let mut w = W::with(3);
        let landing = w.chain.pop().unwrap();
        installs(&mut w, 2);
        w.own_etc = true;
        w.xruns = vec![(0, String::new()); 6];
        w.invocation = invocation.map(str::to_owned);
        w.units_fail = units_fail;
        let (first, _) = tick(&mut w);
        let code = if units_fail { "units_failed" } else { "" };
        assert_eq!(end(&first), ("installed", code), "{first}");
        w.units_fail = false;
        installs(&mut w, 3);
        change(&mut w, landing);
        w.settle();
        let (v, _) = tick(&mut w);
        let last = w.last().unwrap();
        assert!(last == first || last == v, "{last}");
        (v["end"].as_str().unwrap().to_owned(), last == first)
    };
    let ended = |end: &str, kept: bool| (end.to_owned(), kept);
    let inv = Some("inv-1");
    // Nothing to do: the record of the run that installed stays.
    assert_eq!(second(inv, false, |_, _| ()), ended("current", true));
    // So does a unit file that failed, whatever the second run does short of failing itself.
    assert_eq!(second(inv, true, |_, _| ()), ended("current", true));
    let refused = |w: &mut W, _: Commit| w.fetch_fails = true;
    assert_eq!(second(inv, true, refused), ended("refused", true));
    let lands = |w: &mut W, landing: Commit| w.chain.push(landing);
    assert_eq!(second(inv, true, lands), ended("installed", true));
    let fails = |w: &mut W, landing: Commit| {
        w.chain.push(landing);
        w.close_fails = true;
    };
    assert_eq!(second(inv, true, fails), ended("unrecorded", false));
    // After a clean install the second run's own news replaces the record.
    assert_eq!(second(inv, false, refused), ended("refused", false));
    assert_eq!(second(inv, false, lands), ended("installed", false));
    let etc_fails = |w: &mut W, _: Commit| {
        w.rhead = Some(c(1));
        w.rcheckout_fails = true;
    };
    assert_eq!(second(inv, false, etc_fails), ended("current", false));
    // Another invocation, or a call outside systemd, always writes its record.
    let next = |w: &mut W, _: Commit| w.invocation = Some("inv-2".into());
    assert_eq!(second(inv, true, next), ended("current", false));
    assert_eq!(second(None, true, |_, _| ()), ended("current", false));
}

// ---- U the clone's tree and the unit files (specs/ap/deliver.md R47 to R52) ---------------------

/// The positions in `calls` of the clone's `git checkout`s.
fn checkouts(w: &W, clone: &str) -> Vec<(usize, String)> {
    w.calls
        .iter()
        .enumerate()
        .filter(|(_, (p, a, _))| p == "git" && a[0] == "-C" && a[1] == clone && a[2] == "checkout")
        .map(|(n, (_, a, _))| (n, a.last().unwrap().clone()))
        .collect()
}
/// The record's rows of `units`: (name, result, enabled).
fn unit_rows(v: &Value) -> Vec<(String, String, Value)> {
    v["units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let keys: Vec<&String> = r.as_object().unwrap().keys().collect();
            assert_eq!(
                keys,
                ["after", "before", "enabled", "name", "result"],
                "{r}"
            );
            (
                r["name"].as_str().unwrap().to_owned(),
                r["result"].as_str().unwrap().to_owned(),
                r["enabled"].clone(),
            )
        })
        .collect()
}
fn urow(name: &str, result: &str, enabled: Value) -> (String, String, Value) {
    (name.into(), result.into(), enabled)
}
/// The names under `AP_UNIT_DIR`, sorted.
fn host_names(w: &W) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(w.p("units"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

// spec: specs/ap/deliver.md#R47
#[test]
fn u1_a_refusal_of_steps_3_to_7_makes_no_checkout() {
    let setups: [fn(&mut W); 6] = [
        |w| w.reviews.retain(|r| r["head"] != h(2)),
        |w| w.ont_version_bad = true,
        |w| w.tip_schema = 7,
        |w| w.free = 10,
        |w| w.build_busy = true,
        |w| {
            w.closed("forward", &c(2), &c(0), "installed", "timer:1");
        },
    ];
    for (n, setup) in setups.iter().enumerate() {
        let mut w = W::new();
        setup(&mut w);
        let r = if n == 5 { w.timer() } else { w.request() };
        let (v, _) = w.run_with(&r);
        assert_eq!(v["end"], "refused", "{n} {v}");
        assert_eq!(checkouts(&w, &w.p("state/r")), [], "{n} {v}");
        assert_eq!(v["units"], Value::Null, "{n}");
    }
}

// spec: specs/ap/deliver.md#R47
// spec: specs/ap/deliver.md#R28
#[test]
fn u1_the_tip_is_checked_out_after_its_chain_and_before_the_first_script() {
    let mut w = W::new();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let co = checkouts(&w, &w.p("state/r"));
    assert_eq!(co.len(), 1);
    assert_eq!(co[0].1, c(2));
    let last_review = w
        .calls
        .iter()
        .rposition(|(p, a, b)| p == "ont" && a[0] == "search" && b["object_type"] == "review")
        .unwrap();
    let first_launch = w.calls.iter().position(|(p, _, _)| p == "bash").unwrap();
    let flock = w.calls.iter().position(|(p, _, _)| p == "flock").unwrap();
    assert!(last_review < co[0].0 && flock < co[0].0 && co[0].0 < first_launch);
    assert!(co[0].0 < w.at("start_install").unwrap());
    // The handle's `rollback-check` runs from that tree too.
    assert!(!w.checks_at.is_empty() && w.checks_at.iter().all(|n| *n > co[0].0));
    // A checkout that fails is `fetch_failed`, before any attempt.
    let mut w = W::new();
    w.checkout_fails = true;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "fetch_failed");
    assert!(w.applies("start_install").is_empty());
}

// spec: specs/ap/deliver.md#R47
// spec: specs/ap/deliver.md#R33
#[test]
fn u1_a_rollback_checks_c_out_before_rollback_check() {
    let mut w = W::new();
    installed_by_a(&mut w);
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let co = checkouts(&w, &w.p("state/r"));
    assert_eq!(co.iter().map(|x| x.1.clone()).collect::<Vec<_>>(), [c(2)]);
    assert!(!w.checks_at.is_empty() && w.checks_at.iter().all(|n| *n > co[0].0));
    let first_launch = w.calls.iter().position(|(p, _, _)| p == "bash").unwrap();
    assert!(co[0].0 < first_launch);
    // A checkout that fails: `fetch_failed`, no attempt.
    let mut w = W::new();
    installed_by_a(&mut w);
    w.checkout_fails = true;
    let (v, exit) = rolls(&mut w);
    refused(&w, &v, exit, "fetch_failed");
    assert!(w.checks.is_empty());
}

// spec: specs/ap/deliver.md#R47
// spec: specs/ap/deliver.md#R21
#[test]
fn u1_a_dead_call_is_read_and_repaired_from_its_commit() {
    // At its commit: the close's `rollback-check` runs from the tree of that commit.
    let mut w = W::new();
    w.dead_attempt(&c(2), &c(0), &sha(&binary(&c(0))));
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    tarball_at(&w, "100500Z-3", Some(0));
    let (v, _) = w.run();
    assert_eq!(v["closed"]["outcome"], "installed", "{v}");
    let co = checkouts(&w, &w.p("state/r"));
    assert_eq!(co[0].1, c(2));
    assert!(!w.checks_at.is_empty() && co[0].0 < w.checks_at[0]);
    // At neither: the repair checks the attempt's commit out before its first script.
    let mut w = W::new();
    dead_forward(&mut w, Some(2), Some(0));
    let (v, _) = w.run();
    let co = checkouts(&w, &w.p("state/r"));
    let first_launch = w.calls.iter().position(|(p, _, _)| p == "bash").unwrap();
    assert_eq!(co[0].1, c(2), "{v}");
    assert!(co[0].0 < first_launch);
    // A checkout that fails there: `attempt_running` with the attempt.
    let mut w = W::new();
    let id = dead_forward(&mut w, Some(2), Some(0));
    w.checkout_fails = true;
    let (v, _) = w.run();
    assert_eq!(end(&v), ("refused", "attempt_running"), "{v}");
    assert_eq!(v["detail"], json!({"install": id}));
    assert!(w.launched().is_empty());
}

// spec: specs/ap/deliver.md#R47
// spec: specs/ap/deliver.md#R67
#[test]
fn u1_the_engine_is_installed_from_the_clone_checked_out_at_t() {
    let mut w = W::engine();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["target"], ENGINE);
    // No clone of another repository is made or checked out.
    assert_eq!(checkouts(&w, &w.p("state/engine")), []);
    assert!(!w.engine_clone_touched());
    // The clone of the repository is at T, accepted, before the engine's installer (R42).
    let own = checkouts(&w, &w.p("state/r"));
    assert_eq!(own.iter().map(|x| x.1.clone()).collect::<Vec<_>>(), [c(2)]);
    let last_review = w
        .calls
        .iter()
        .rposition(|(p, a, b)| p == "ont" && a[0] == "search" && b["object_type"] == "review")
        .unwrap();
    let launch = w.calls.iter().position(|(p, _, _)| p == "bash").unwrap();
    assert!(last_review < own[0].0 && own[0].0 < launch);
}

/// Three merges, the pair at c(1): the unit step goes from c(1) to c(3), and c(0) is older than its
/// base on the first-parent chain.
fn from_one() -> W {
    let mut w = W::with(3);
    (w.file, w.tree, w.bytes) = (Some(c(1)), Some(c(1)), binary(&c(1)));
    w
}

// spec: specs/ap/deliver.md#R48
// spec: specs/ap/deliver.md#R49
// spec: specs/ap/deliver.md#R51
#[test]
fn u2_each_result_of_one_file() {
    let mut w = from_one();
    w.unit(2..=3, "a.timer", "A new\n");
    w.unit(0..=3, "b.service", "B\n");
    w.unit(0..=1, "c.service", "C base\n");
    w.unit(2..=3, "c.service", "C new\n");
    w.unit([0], "d.service", "D old\n");
    w.unit([1], "d.service", "D base\n");
    w.unit(2..=3, "d.service", "D new\n");
    w.unit(0..=1, "e.service", "E\n");
    w.unit(2..=3, "e.service", "E new\n");
    w.unit(0..=3, "f.timer", "F\n");
    w.unit(0..=3, "g.timer", "G\n");
    // Entries that are no unit files: a link, a directory, other files, a name out of the set.
    let tip = w.deploy.get_mut(&c(3)).unwrap();
    tip.insert("h.timer".into(), ("120000", "blob", b"a.timer".to_vec()));
    tip.insert("i.timer".into(), ("040000", "tree", vec![]));
    tip.insert(
        "README.md".into(),
        ("100644", "blob", b"# deploy\n".to_vec()),
    );
    tip.insert("deliver.json".into(), ("100644", "blob", b"{}\n".to_vec()));
    tip.insert("j k.service".into(), ("100644", "blob", b"J\n".to_vec()));
    tip.insert("l.timer.d".into(), ("100644", "blob", b"L\n".to_vec()));
    std::fs::write(w.host("b.service"), "B\n").unwrap();
    std::fs::write(w.host("c.service"), "C base\n").unwrap();
    std::fs::write(w.host("d.service"), "D old\n").unwrap();
    std::fs::write(w.host("e.service"), "E by hand\n").unwrap();
    std::os::unix::fs::symlink(w.host("b.service"), w.host("f.timer")).unwrap();
    std::fs::create_dir(w.host("g.timer")).unwrap();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("installed", "units_host_differs"), 0),
        "{v}"
    );
    assert_eq!(
        (v["outcome"].clone(), v["to"].clone()),
        (json!("installed"), json!(c(3)))
    );
    let close = &w.applies("close_install")[0]["parameters"];
    assert_eq!(close["code"], "units_host_differs");
    assert_eq!(close["outcome"], "installed");
    let t = json!(true);
    assert_eq!(
        unit_rows(&v),
        [
            urow("a.timer", "written", t),
            urow("b.service", "same", Value::Null),
            urow("c.service", "written", Value::Null),
            urow("d.service", "written", Value::Null),
            urow("e.service", "host_differs", Value::Null),
            urow("f.timer", "host_differs", Value::Null),
            urow("g.timer", "host_differs", Value::Null),
        ]
    );
    let read = |n: &str| std::fs::read_to_string(w.host(n)).unwrap();
    assert_eq!(
        [
            read("a.timer"),
            read("c.service"),
            read("d.service"),
            read("e.service")
        ],
        ["A new\n", "C new\n", "D new\n", "E by hand\n"]
    );
    let mode = std::fs::metadata(w.host("a.timer")).unwrap();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode.permissions()) & 0o777,
        0o644
    );
    assert!(
        std::fs::symlink_metadata(w.host("f.timer"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(std::fs::metadata(w.host("g.timer")).unwrap().is_dir());
    // Nothing else is made: no temporary name stays, no entry that is no unit file.
    assert_eq!(
        host_names(&w),
        [
            "a.timer",
            "b.service",
            "c.service",
            "d.service",
            "e.service",
            "f.timer",
            "g.timer"
        ]
    );
    let units = v["units"].as_array().unwrap();
    let digest = |s: &str| json!(sha(s.as_bytes()));
    assert_eq!(
        (&units[0]["before"], &units[0]["after"]),
        (&Value::Null, &digest("A new\n"))
    );
    assert_eq!(
        (&units[2]["before"], &units[2]["after"]),
        (&digest("C base\n"), &digest("C new\n"))
    );
    assert_eq!(
        (&units[4]["before"], &units[4]["after"]),
        (&digest("E by hand\n"), &digest("E by hand\n"))
    );
    assert_eq!(
        (&units[5]["before"], &units[6]["after"]),
        (&Value::Null, &Value::Null)
    );
    assert_eq!(
        w.systemctl(),
        [
            "daemon-reload",
            "enable --now a.timer",
            "is-enabled a.timer"
        ]
    );
    assert_eq!(w.last().as_ref(), Some(&v));
}

// spec: specs/ap/deliver.md#R49
#[test]
fn u2_a_file_whose_history_the_clone_cannot_answer_is_failed() {
    let mut w = W::new();
    w.unit(1..=2, "a.service", "A\n");
    std::fs::write(w.host("a.service"), "A by hand\n").unwrap();
    // The bytes of the tip cannot be read: failed, the host's copy untouched.
    w.deploy
        .get_mut(&c(2))
        .unwrap()
        .get_mut("a.service")
        .unwrap()
        .1 = "commit";
    w.deploy
        .get_mut(&c(2))
        .unwrap()
        .get_mut("a.service")
        .unwrap()
        .0 = "160000";
    let (v, exit) = w.run();
    // A gitlink is no unit file: no row at all.
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(unit_rows(&v), []);
    // `git show` of the tip's file fails.
    let mut w = W::new();
    w.unit(0..=2, "a.service", "A\n");
    w.unit([2], "a.service", "A new\n");
    w.lost_units = vec!["a.service".into()];
    std::fs::write(w.host("a.service"), "A\n").unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", "units_failed"), 0), "{v}");
    assert_eq!(unit_rows(&v), [urow("a.service", "failed", Value::Null)]);
    assert_eq!(std::fs::read_to_string(w.host("a.service")).unwrap(), "A\n");
    assert_eq!(w.systemctl(), Vec::<String>::new());
}

/// Forward timer retirement: a timer+service pair present at `base` (commit 1) and removed at
/// `tip` (commit 2) is disabled (`systemctl disable --now`) and removed on forward install,
/// followed by `daemon-reload`.
// spec: specs/ap/deliver.md#R48
// spec: specs/ap/deliver.md#R50
#[test]
fn forward_install_retires_removed_timer_and_restarts_ont_serve() {
    let mut w = W::new();
    w.unit(0..=1, "old.service", "[Unit]\nDescription=old\n");
    w.unit(0..=1, "old.timer", "[Timer]\nOnCalendar=hourly\n");
    w.unit(
        0..=2,
        "ont-serve.service",
        "[Unit]\nDescription=ont\n[Install]\nWantedBy=multi-user.target\n",
    );
    std::fs::write(w.host("old.service"), "[Unit]\nDescription=old\n").unwrap();
    std::fs::write(w.host("old.timer"), "[Timer]\nOnCalendar=hourly\n").unwrap();
    std::fs::write(
        w.host("ont-serve.service"),
        "[Unit]\nDescription=ont-old\n[Install]\nWantedBy=multi-user.target\n",
    )
    .unwrap();
    w.unit(
        0..=1,
        "ont-serve.service",
        "[Unit]\nDescription=ont-old\n[Install]\nWantedBy=multi-user.target\n",
    );
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        unit_rows(&v),
        [
            urow("old.service", "removed", Value::Null),
            urow("old.timer", "removed", Value::Null),
            urow("ont-serve.service", "written", Value::Null),
        ]
    );
    assert!(!std::path::Path::new(&w.host("old.service")).exists());
    assert!(!std::path::Path::new(&w.host("old.timer")).exists());
    assert_eq!(
        w.systemctl(),
        [
            "disable --now old.timer",
            "daemon-reload",
            "try-restart ont-serve.service"
        ]
    );
}

// spec: specs/ap/deliver.md#R50
#[test]
fn u3_the_calls_of_the_service_manager_and_their_order() {
    // A timer new to the host; a changed timer; a changed service alone; nothing to write.
    let cases: [Case; 4] = [
        (
            |w| w.unit(1..=2, "n.timer", "N\n"),
            &[
                "daemon-reload",
                "enable --now n.timer",
                "is-enabled n.timer",
            ],
        ),
        (
            |w| {
                w.unit([0], "t.timer", "T0\n");
                w.unit(1..=2, "t.timer", "T2\n");
                std::fs::write(w.host("t.timer"), "T0\n").unwrap();
            },
            // spec: specs/ap/deliver.md#R50 (changed active timers reload via daemon-reload only, never try-restart)
            &["daemon-reload", "is-enabled t.timer"],
        ),
        (
            |w| {
                w.unit([0], "s.service", "S0\n");
                w.unit(1..=2, "s.service", "S2\n");
                std::fs::write(w.host("s.service"), "S0\n").unwrap();
            },
            &["daemon-reload"],
        ),
        (
            |w| {
                w.unit(0..=2, "t.timer", "T\n");
                w.unit(0..=2, "s.service", "S\n");
                std::fs::write(w.host("t.timer"), "T\n").unwrap();
                std::fs::write(w.host("s.service"), "S\n").unwrap();
            },
            &[],
        ),
    ];
    for (n, (setup, want)) in cases.iter().enumerate() {
        let mut w = W::new();
        setup(&mut w);
        let before = host_names(&w);
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{n} {v}");
        assert_eq!(w.systemctl(), *want, "{n}");
        // The service manager is called after the files are written.
        if let Some(reload) = w.calls.iter().position(|(p, _, _)| p == "systemctl") {
            assert!(
                w.calls
                    .iter()
                    .skip(reload)
                    .all(|(p, a, _)| p != "git" || a[2] != "show")
            );
        }
        if want.is_empty() {
            assert_eq!(host_names(&w), before);
            let same = unit_rows(&v).iter().all(|r| r.1 == "same");
            assert!(same, "{v}");
        }
    }
}

// spec: specs/ap/deliver.md#R51
// spec: specs/ap/deliver.md#R30
// spec: specs/ap/deliver.md#R34
// spec: specs/ap/deliver.md#R36
#[test]
fn u4_the_codes_change_neither_the_end_nor_the_exit() {
    let failing: [fn(&mut W); 4] = [
        |w| w.systemctl_fails = vec!["daemon-reload".into()],
        |w| w.not_enabled = vec!["n.timer".into()],
        |w| w.units_fail = true,
        |w| std::fs::remove_dir(w.p("units")).unwrap(),
    ];
    for (n, setup) in failing.iter().enumerate() {
        let mut w = W::new();
        w.unit(1..=2, "n.timer", "N\n");
        setup(&mut w);
        let (v, exit) = w.run();
        assert_eq!(
            (end(&v), exit),
            (("installed", "units_failed"), 0),
            "{n} {v}"
        );
        assert_eq!(v["outcome"], "installed");
        assert_eq!(
            w.applies("close_install")[0]["parameters"]["code"],
            "units_failed"
        );
        let rows = unit_rows(&v);
        match n {
            0 => {
                assert_eq!(rows, [urow("n.timer", "written", Value::Null)]);
                assert_eq!(w.systemctl(), ["daemon-reload"]);
            }
            1 => assert_eq!(rows, [urow("n.timer", "written", json!(false))]),
            2 => {
                assert_eq!(rows, []);
                assert_eq!(w.systemctl(), Vec::<String>::new());
            }
            _ => {
                assert_eq!(rows, [urow("n.timer", "failed", Value::Null)]);
                assert_eq!(v["units"][0]["after"], Value::Null);
                assert_eq!(w.systemctl(), Vec::<String>::new());
                assert!(!w.t.join("units").exists());
            }
        }
    }
    // An installer's code comes first (content exits 2 before binary swap -> failed_restored).
    let mut w = W::new();
    w.same_content = true;
    let content = w.inst.get_mut("content").unwrap();
    (content.tree, content.exit, content.out) = (None, 2, String::new());
    w.unit(1..=2, "n.timer", "N\n");
    w.not_enabled = vec!["n.timer".into()];
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed_restored", "content_refused"), 3),
        "{v}"
    );
    assert_eq!(v["units"], Value::Null);
    // No step at another end: `failed_restored`, `current`, a refusal, a dead call's close.
    let others: [fn(&mut W); 3] = [
        |w| w.inst.get_mut("content").unwrap().tree = None,
        |w| (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2))),
        |w| {
            w.dead_attempt(&c(2), &c(0), &sha(&binary(&c(0))));
            (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        },
    ];
    for (n, setup) in others.iter().enumerate() {
        let mut w = W::new();
        w.unit(1..=2, "n.timer", "N\n");
        setup(&mut w);
        let (v, _) = w.run();
        assert_ne!(v["end"], "installed", "{n} {v}");
        assert_eq!(v["units"], Value::Null, "{n}");
        assert_eq!(w.systemctl(), Vec::<String>::new());
        assert_eq!(host_names(&w), Vec::<String>::new());
    }
}

// spec: specs/ap/deliver.md#R48
// spec: specs/ap/deliver.md#R49
// spec: specs/ap/deliver.md#R50
#[test]
fn u5_a_rollback_restores_and_removes() {
    let setup = |w: &mut W| {
        installed_by_a(w);
        w.unit([0], "x.timer", "X0\n");
        w.unit(1..=2, "x.timer", "X2\n");
        w.unit(0..=2, "y.service", "Y\n");
        w.unit(1..=2, "z.timer", "Z\n");
        w.unit([2], "v.service", "V\n");
        w.unit([2], "w.timer", "W\n");
        for (n, b) in [
            ("x.timer", "X2\n"),
            ("y.service", "Y\n"),
            ("z.timer", "Z\n"),
            ("w.timer", "W by hand\n"),
        ] {
            std::fs::write(w.host(n), b).unwrap();
        }
    };
    let mut w = W::new();
    setup(&mut w);
    let (v, exit) = rolls(&mut w);
    assert_eq!(
        (end(&v), exit),
        (("installed", "units_host_differs"), 0),
        "{v}"
    );
    assert_eq!(v["to"], c(0));
    assert_eq!(
        unit_rows(&v),
        [
            urow("v.service", "same", Value::Null),
            urow("w.timer", "host_differs", Value::Null),
            // spec: specs/ap/deliver.md#R50 — is-enabled readback recorded after daemon-reload
            urow("x.timer", "written", json!(true)),
            urow("y.service", "same", Value::Null),
            urow("z.timer", "removed", Value::Null),
        ]
    );
    assert_eq!(
        w.systemctl(),
        [
            "disable --now z.timer",
            "daemon-reload",
            // spec: specs/ap/deliver.md#R50 (changed active timers never trigger try-restart)
            "is-enabled x.timer"
        ]
    );
    assert_eq!(std::fs::read_to_string(w.host("x.timer")).unwrap(), "X0\n");
    assert_eq!(host_names(&w), ["w.timer", "x.timer", "y.service"]);
    assert_eq!(v["units"][4]["after"], Value::Null);
    // A timer whose `disable --now` fails keeps its file.
    let mut w = W::new();
    setup(&mut w);
    w.systemctl_fails = vec!["disable --now z.timer".into()];
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", "units_failed"), 0), "{v}");
    assert_eq!(unit_rows(&v)[4], urow("z.timer", "failed", Value::Null));
    assert_eq!(
        host_names(&w),
        ["w.timer", "x.timer", "y.service", "z.timer"]
    );
    assert_eq!(
        w.systemctl(),
        [
            "disable --now z.timer",
            "daemon-reload",
            "is-enabled x.timer"
        ]
    );
}

/// The lines every service of `deploy/` carries in `[Service]` (R52).
const CONFINEMENT: [&str; 10] = [
    "NoNewPrivileges=yes",
    "ProtectKernelModules=yes",
    "ProtectKernelLogs=yes",
    "ProtectKernelTunables=yes",
    "ProtectControlGroups=yes",
    "ProtectHostname=yes",
    "LockPersonality=yes",
    "RestrictRealtime=yes",
    "RestrictSUIDSGID=yes",
    "SystemCallArchitectures=native",
];

// spec: specs/ap/deliver.md#R52
#[test]
fn u6_every_service_of_deploy_is_confined() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    let mut seen = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if !name.ends_with(".service") {
            continue;
        }
        seen += 1;
        let text = std::fs::read_to_string(&path).unwrap();
        let mut section = "";
        let mut service = vec![];
        for l in text.lines() {
            if l.starts_with('[') {
                section = l;
            } else if section == "[Service]" {
                service.push(l);
            }
        }
        let count = |line: &str| text.lines().filter(|l| *l == line).count();
        for line in CONFINEMENT {
            assert_eq!(count(line), 1, "{name}: {line}");
            assert!(service.contains(&line), "{name}: {line} outside [Service]");
        }
        if name == "ap-deliver.service" {
            assert_eq!(count("ProtectSystem=full"), 0, "{name}");
            assert_eq!(count("ProtectSystem=strict"), 0, "{name}");
            assert!(!text.lines().any(|l| l.starts_with("ProtectSystem=")));
        } else {
            let full = count("ProtectSystem=full");
            let strict = count("ProtectSystem=strict");
            assert_eq!(full + strict, 1, "{name}");
            if full == 1 {
                assert!(service.contains(&"ProtectSystem=full"), "{name}");
            } else {
                assert!(service.contains(&"ProtectSystem=strict"), "{name}");
            }
            assert!(!text.lines().any(|l| {
                l.starts_with("ProtectSystem=")
                    && l != "ProtectSystem=full"
                    && l != "ProtectSystem=strict"
            }));
        }
    }
    assert!(seen >= 5);
}

// ---- X the configuration files (specs/ap/deliver.md R53 to R57, R71 to R74) ---------------------

const XURL: &str = "https://example.invalid/other/r.git";

impl W {
    /// `host/scripts/install-etc.sh`: the next of `xruns`, run from the clone's tree, which must be
    /// at the commit it is given.
    fn launch_etc(&mut self, argv: &[String], files: [std::fs::File; 3]) -> std::io::Result<Child> {
        assert_eq!(argv[0], "bash");
        assert_eq!(argv.len(), 4, "{argv:?}");
        assert!(["check", "install"].contains(&argv[2].as_str()), "{argv:?}");
        assert_eq!(
            argv[1],
            self.p(&format!("state/{}/host/scripts/install-etc.sh", self.name))
        );
        assert_eq!(
            self.rhead.as_deref(),
            Some(argv[3].as_str()),
            "a program ran off T"
        );
        let (exit, err) = self.xruns.remove(0);
        let [stdin, stdout, stderr] = files;
        marked("sh")
            .args(["-c", "printf '%s' \"$1\" >&2; exit \"$2\"", "sh"])
            .args([&err, &exit.to_string()])
            .env_clear()
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn_marked()
    }
}
fn etc_rows(v: &Value) -> Vec<(String, Value, Value)> {
    rows(v)
        .into_iter()
        .filter(|(n, _, _)| n.starts_with("etc"))
        .collect()
}

// spec: specs/ap/deliver.md#R53
// spec: specs/ap/deliver.md#R57
#[test]
fn x_without_etc_the_record_and_the_calls_are_as_before() {
    for (is_current, setup) in [
        (false, (|_: &mut W| {}) as fn(&mut W)),
        (true, |w: &mut W| {
            (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        }),
    ] {
        let mut w = W::new();
        setup(&mut w);
        let (v, exit) = w.run();
        assert_eq!(exit, 0, "{v}");
        let want_keys = if is_current {
            sorted()
        } else {
            sorted_with_ci_gate()
        };
        assert_eq!(members(&v), want_keys);
        assert!(w.calls.iter().all(|(p, a, _)| {
            !p.contains("install-etc.sh") && !a.iter().any(|x| x.contains("install-etc.sh"))
        }));
        assert!(etc_rows(&v).is_empty());
    }
    // With `etc` the record has the one member more, on stdout and in `last.json`.
    let mut w = W::own();
    let (v, _) = w.run();
    let mut want = sorted_with_ci_gate();
    want.push("etc".into());
    want.sort();
    assert_eq!(members(&v), want);
    assert_eq!(w.last(), Some(v));
}

// spec: specs/ap/deliver.md#R53
// spec: specs/ap/deliver.md#R71
#[test]
fn x_etc_is_checked() {
    let bad = [
        json!("o/r"),
        json!({"repository": "o/r"}),
        json!({"url": XURL}),
        json!({"repository": "o/r", "url": XURL, "x": 1}),
        json!({"repository": "r", "url": XURL}),
        json!({"repository": "o/o ps", "url": XURL}),
        json!({"repository": "o/r", "url": "-uhttps://x"}),
        json!({"repository": "o/r", "url": ""}),
        json!({"repository": "o/r", "url": 1}),
        // Any repository other than the delivered repository itself is refused (R53, R71).
        json!({"repository": "o/ops", "url": XURL}),
        json!({"repository": "x/r", "url": XURL}),
        json!({"repository": "x/engine", "url": XURL}),
        json!({"repository": "o/migrate.pending", "url": XURL}),
        json!({"repository": "o/etc.tip", "url": XURL}),
        json!({"repository": "o/.", "url": XURL}),
        json!({"repository": "o/..", "url": XURL}),
        json!({"repository": "o/target", "url": XURL}),
        json!({"repository": "o/release", "url": XURL}),
        json!({"repository": "o/last.json", "url": XURL}),
        json!(null),
    ];
    for etc in bad {
        let mut w = W::new();
        w.engine = true;
        let mut r = w.request();
        r["etc"] = etc.clone();
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (v["code"].as_str(), exit, v["detail"].clone()),
            (Some("invalid_input"), 2, json!({"field": "etc"})),
            "{etc}"
        );
        assert!(v.get("etc").is_none(), "{etc}");
        assert!(w.calls.is_empty() && !w.t.join("state").exists(), "{etc}");
        // Each refusal stamps its own second; all other fields must agree.
        let (checked, checked_exit) = check_request(&r);
        assert!(checked["at"].is_string() && v["at"].is_string(), "{etc}");
        assert_eq!(
            (without_at(checked), checked_exit),
            (without_at(v), 2),
            "{etc}"
        );
    }
    // Each form takes `etc` naming the delivered repository itself.
    let w = W::own();
    for r in [w.request(), w.timer(), w.rollback()] {
        assert_eq!(check_request(&r), (json!({"status": "ok"}), 0), "{r}");
    }
}

// spec: specs/ap/deliver.md#R54
#[test]
fn x_the_step_runs_only_after_current_or_installed_and_never_in_a_rollback() {
    type Setup = fn(&mut W);
    let ends: [(&str, Setup); 7] = [
        ("refused", |w| w.build_busy = true),
        ("refused", |w| w.reviews.retain(|r| r["head"] != h(2))),
        ("refused", |w| w.fetch_fails = true),
        ("failed_restored", |w| {
            w.inst.get_mut("content").unwrap().exit = 1;
            w.inst.get_mut("content").unwrap().tree = None;
        }),
        ("not_started", |w| {
            w.inst.insert(
                "ap-backup",
                installer(None, None, 2, "", "install_busy@install-ap.sh:40\n"),
            );
        }),
        ("failed", |w| {
            let content = w.inst.get_mut("content").unwrap();
            (content.tree, content.exit, content.out) = (Some(None), 1, String::new());
            w.inst.insert(
                "content-rollback",
                installer(None, None, 2, "", "refuse: tarball missing\n"),
            );
        }),
        ("unrecorded", |w| w.close_fails = true),
    ];
    for (want, setup) in ends {
        let mut w = W::own();
        setup(&mut w);
        let (v, _) = w.run();
        assert_eq!(v["end"], want, "{v}");
        assert_eq!(v["etc"], Value::Null, "{want}");
        assert!(etc_rows(&v).is_empty(), "{want}: {v}");
        assert!(w.own_tip().is_none(), "{want}");
    }
    // A Lead's rollback that ends `installed` runs no step either.
    let mut w = W::own();
    installed_by_a(&mut w);
    let r = w.rollback();
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["etc"], Value::Null);
    assert!(etc_rows(&v).is_empty());
}

// spec: specs/ap/deliver.md#R56
// spec: specs/ap/deliver.md#R57
#[test]
fn x_a_hand_edit_differs() {
    let tip = c(2);
    // The tip has not moved: the installer refuses to overwrite the edit.
    let mut w = W::own();
    std::fs::create_dir_all(w.p("state")).unwrap();
    std::fs::write(w.p("state/etc.tip"), format!("{tip}\n")).unwrap();
    w.xruns = vec![
        (1, String::new()),
        (
            2,
            "reading the record\nnot_forward 0000700 is the record\n".into(),
        ),
        (1, String::new()),
    ];
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        v["etc"],
        json!({"repository": "o/r", "from": tip, "tip": tip, "result": "differs",
            "code": "not_forward", "detail": null})
    );
    assert_eq!(
        etc_rows(&v),
        [
            row("etc-check", 1, None),
            row("etc", 2, Some("not_forward")),
            row("etc-check", 1, None)
        ]
    );
    // The tip moved: `target_changed`; the record holds the code and nothing else of the output.
    let mut w = W::own();
    w.xruns = vec![
        (1, String::new()),
        (
            2,
            "target_changed /etc/agent-platform/policy.json SECRET\n".into(),
        ),
        (1, "differs SECRET\n".into()),
    ];
    let (v, _) = w.run();
    assert_eq!(v["etc"]["result"], "differs");
    assert_eq!(v["etc"]["code"], "target_changed");
    assert!(!v.to_string().contains("SECRET"));
}

// spec: specs/ap/deliver.md#R56
// spec: specs/ap/deliver.md#R57
#[test]
fn x_the_last_check_decides_never_the_install() {
    let mut w = W::own();
    w.xruns = vec![
        (1, String::new()),
        (1, "verify_failed x\n".into()),
        (0, String::new()),
    ];
    let (v, _) = w.run();
    assert_eq!(v["etc"]["result"], "same");
    assert_eq!(v["etc"]["code"], "verify_failed");
    // A first check that refuses ends the programs; an unreadable last word is `etc_exit_<n>`.
    let mut w = W::own();
    w.xruns = vec![(2, "busy /var/lib/agent-platform/etc/lock\n".into())];
    let (v, _) = w.run();
    assert_eq!(v["etc"]["result"], "failed");
    assert_eq!(etc_rows(&v), [row("etc-check", 2, Some("busy"))]);
    let mut w = W::own();
    w.xruns = vec![
        (1, String::new()),
        (0, String::new()),
        (3, "usage: check\n".into()),
    ];
    let (v, _) = w.run();
    assert_eq!(v["etc"]["result"], "failed");
    assert_eq!(v["etc"]["code"], "etc_exit_3");
    // An install that exited 0 while the last check differs is `differs`.
    let mut w = W::own();
    w.xruns = vec![(1, String::new()), (0, String::new()), (1, String::new())];
    let (v, _) = w.run();
    assert_eq!(
        (v["etc"]["result"].clone(), v["etc"]["code"].clone()),
        (json!("differs"), Value::Null)
    );
    // First call when the installer's record already names T: `same` with `not_forward`.
    let mut w = W::own();
    w.xruns = vec![
        (0, String::new()),
        (2, "not_forward a3f 88d\n".into()),
        (0, String::new()),
    ];
    let (v, _) = w.run();
    assert_eq!(
        v["etc"],
        json!({"repository": "o/r", "from": null, "tip": c(2), "result": "same",
            "code": "not_forward", "detail": null})
    );
}

// spec: specs/ap/deliver.md#R56
#[test]
fn x_each_program_inherits_the_lock_with_the_environment_unchanged() {
    let mut w = W::own();
    let (v, _) = w.run();
    assert_eq!(
        w.launched(),
        [
            "ap-backup",
            "content-backup",
            "content",
            "ap",
            "etc-check",
            "etc",
            "etc-check",
        ],
        "{v}"
    );
    assert_eq!(w.lock_inherited, [true; 7]);
    let env: serde_json::Map<String, Value> = w
        .environment()
        .into_iter()
        .map(|(k, v)| (k, json!(v)))
        .collect();
    let script = format!("{}/host/scripts/install-etc.sh", w.p("state/r"));
    let launches: Vec<&Value> = w
        .calls
        .iter()
        .filter(|(p, a, _)| p == "bash" && a[0] == script)
        .map(|(_, _, b)| b)
        .collect();
    assert_eq!(launches.len(), 3);
    for b in launches {
        assert_eq!(b["cwd"], json!(w.p("state/r")));
        assert_eq!(b["env"], json!(env));
    }
}

// spec: specs/ap/deliver.md#R54
#[test]
fn x_the_step_runs_after_current_and_before_the_checkouts() {
    let mut w = W::own();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let co = Co::new(w.co_path("a"));
    let mut r = w.with_checkouts(vec![co]);
    r["etc"] = json!({"repository": "o/r", "url": XURL});
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["etc"]["result"], "installed");
    let last_etc = w
        .calls
        .iter()
        .rposition(|(p, a, _)| p == "bash" && a[0].ends_with("host/scripts/install-etc.sh"))
        .unwrap();
    let first_co = w
        .calls
        .iter()
        .position(|(_, a, _)| a.first().is_some_and(|x| x == "--no-optional-locks"));
    assert!(first_co.is_some_and(|n| n > last_etc));
    assert!(w.applies("start_install").is_empty() && w.applies("close_install").is_empty());
}

/// The roles file the engine reads, in the directory of the scratch store's path.
fn roles_path(w: &W) -> PathBuf {
    w.t.join("ont-state/ont/v2/roles.json")
}
const ROLES_NEW: &str = "{\"principals\":{\"uid:0\":[\"lead\"]}}\n";
const ROLES_TS: &str =
    "{\"principals\":{\"ts:park-kyungchan@github\":[\"lead\"],\"uid:0\":[\"lead\"]}}\n";
const ROLES_OLD: &str = "{\"principals\":{\"uid:0\":[]}}\n";
fn no_store_write(w: &W) -> bool {
    !w.calls.iter().any(|c| {
        c.0 == "ont"
            && matches!(
                c.1.first().map(String::as_str),
                Some("backup" | "schema" | "action")
            )
    })
}

// spec: specs/ap/deliver.md#R58
// spec: specs/ap/deliver.md#R59
#[test]
fn r58_roles_file_equal_is_same_and_the_record_names_both_digests() {
    let mut w = W::at_pin();
    w.roles_blob = Some(ROLES_NEW);
    std::fs::write(roles_path(&w), ROLES_NEW).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let d = sha(ROLES_NEW.as_bytes());
    assert_eq!(
        v["roles"],
        json!({"before": d, "after": d, "result": "same"})
    );
    assert_eq!(std::fs::read_to_string(roles_path(&w)).unwrap(), ROLES_NEW);
    assert_eq!(w.last(), Some(v));
}

// spec: specs/ap/deliver.md#R58
// spec: specs/ap/deliver.md#R59
#[test]
fn r58_roles_file_that_differs_is_kept_and_written_through_a_temporary_name() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = W::at_pin();
    w.roles_blob = Some(ROLES_NEW);
    std::fs::write(roles_path(&w), ROLES_OLD).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let old = sha(ROLES_OLD.as_bytes());
    assert_eq!(
        v["roles"],
        json!({"before": old, "after": sha(ROLES_NEW.as_bytes()), "result": "written"})
    );
    assert_eq!(std::fs::read_to_string(roles_path(&w)).unwrap(), ROLES_NEW);
    let kept =
        w.t.join(format!("ont-state/ont/v2/roles.json.before-{}", &old[..12]));
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), ROLES_OLD);
    for p in [kept, roles_path(&w)] {
        assert_eq!(
            std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }
    let names: Vec<String> = std::fs::read_dir(w.t.join("ont-state/ont/v2"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    // No host file: written, nothing kept.
    let mut w = W::at_pin();
    w.roles_blob = Some(ROLES_NEW);
    let (v, _) = w.run();
    assert_eq!(
        v["roles"],
        json!({"before": null, "after": sha(ROLES_NEW.as_bytes()), "result": "written"})
    );
    assert_eq!(
        std::fs::read_dir(w.t.join("ont-state/ont/v2"))
            .unwrap()
            .count(),
        1
    );
}

// spec: specs/ap/deliver.md#R58
// spec: specs/ap/deliver.md#R59
#[test]
fn r58_no_blob_at_the_tip_is_absent_and_writes_nothing() {
    let mut w = W::at_pin();
    std::fs::write(roles_path(&w), ROLES_OLD).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let d = sha(ROLES_OLD.as_bytes());
    assert_eq!(
        v["roles"],
        json!({"before": d, "after": d, "result": "absent"})
    );
    assert_eq!(std::fs::read_to_string(roles_path(&w)).unwrap(), ROLES_OLD);
    assert_eq!(
        std::fs::read_dir(w.t.join("ont-state/ont/v2"))
            .unwrap()
            .count(),
        1
    );
}

// spec: specs/ap/deliver.md#R42
// spec: specs/ap/deliver.md#R58
// spec: specs/ap/deliver.md#R59
#[test]
fn r42_engine_moves_before_roles_step_so_forward_only_roles_wait_for_the_new_engine() {
    // Call 1 installs the engine only (`roles` is null and host `roles.json` stays untouched, even
    // when it differs or is absent), so an older engine never reads forward-only `roles.json` bytes
    // before the new engine is installed; Call 2 installs `roles.json` and the pair.
    let mut w = W::engine();
    w.roles_blob = Some(ROLES_TS);
    std::fs::write(roles_path(&w), ROLES_OLD).unwrap();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].clone(), v["roles"].clone()),
        (("installed", ""), 0, json!(ENGINE), Value::Null),
        "{v}"
    );
    assert_eq!(std::fs::read_to_string(roles_path(&w)).unwrap(), ROLES_OLD);
    assert_eq!(
        std::fs::read_dir(w.t.join("ont-state/ont/v2"))
            .unwrap()
            .count(),
        1
    );
    w.settle();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].clone()),
        (("installed", ""), 0, json!(TARGET)),
        "{v}"
    );
    let old = sha(ROLES_OLD.as_bytes());
    assert_eq!(
        v["roles"],
        json!({"before": old, "after": sha(ROLES_TS.as_bytes()), "result": "written"})
    );
    assert_eq!(std::fs::read_to_string(roles_path(&w)).unwrap(), ROLES_TS);

    // Absent host `roles.json` stays absent on Call 1 when the engine moves.
    let mut w = W::engine();
    w.roles_blob = Some(ROLES_TS);
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].clone(), v["roles"].clone()),
        (("installed", ""), 0, json!(ENGINE), Value::Null),
        "{v}"
    );
    assert!(!roles_path(&w).exists());
}

// spec: specs/ap/deliver.md#R58
// spec: specs/ap/deliver.md#R59
#[test]
fn r58_a_host_entry_that_is_no_regular_file_fails_before_the_schema_and_the_pair() {
    for kind in ["directory", "link"] {
        // The engine is at the pin and the schema is higher: neither schema nor pair may happen.
        let mut w = W::at_pin();
        (w.schema, w.tip_schema) = (8, 9);
        w.roles_blob = Some(ROLES_NEW);
        let path = roles_path(&w);
        match kind {
            "directory" => std::fs::create_dir(&path).unwrap(),
            _ => {
                let target = w.t.join("elsewhere");
                std::fs::write(&target, ROLES_OLD).unwrap();
                std::os::unix::fs::symlink(&target, &path).unwrap();
            }
        }
        let (v, exit) = w.run();
        assert_eq!(
            (end(&v), exit, &v["outcome"]),
            (("failed", "roles_install_failed"), 4, &Value::Null),
            "{kind}: {v}"
        );
        assert_eq!(v["detail"], json!({"path": path.to_string_lossy()}));
        assert_eq!(v["roles"]["result"], "failed");
        assert!(w.launched().is_empty() && no_store_write(&w), "{kind}: {v}");
        // The entry is as it was.
        match kind {
            "directory" => assert!(std::fs::symlink_metadata(&path).unwrap().is_dir()),
            _ => {
                assert!(
                    std::fs::symlink_metadata(&path)
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
                assert_eq!(
                    std::fs::read_to_string(w.t.join("elsewhere")).unwrap(),
                    ROLES_OLD
                );
            }
        }
        assert_eq!(w.last(), Some(v));
    }
    // A directory at the path is `failed` also when T has no blob: the host entry is judged first.
    let mut w = W::at_pin();
    std::fs::create_dir(roles_path(&w)).unwrap();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed", "roles_install_failed"), 4),
        "{v}"
    );
    assert!(w.launched().is_empty() && no_store_write(&w));
    // A clone that cannot answer is no "absent" either.
    let mut w = W::at_pin();
    (w.roles_blob, w.roles_git_fails) = (Some(ROLES_NEW), true);
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit),
        (("failed", "roles_install_failed"), 4),
        "{v}"
    );
    assert!(w.launched().is_empty() && no_store_write(&w));
}

// spec: specs/ap/deliver.md#R14
// spec: specs/ap/deliver.md#R59
#[test]
fn r59_every_call_reads_the_roles_file_and_records_it() {
    // With or without the member `engine`: a directory at the path fails the call.
    for with_engine in [false, true] {
        let mut w = W::new();
        w.engine = with_engine;
        w.roles_blob = Some(ROLES_NEW);
        std::fs::create_dir_all(w.t.join("ont-state/ont/v2/roles.json")).unwrap();
        let (v, exit) = w.run();
        assert_eq!(
            (end(&v), exit),
            (("failed", "roles_install_failed"), 4),
            "{v}"
        );
        assert_eq!(v["roles"]["result"], "failed");
        assert!(w.launched().is_empty());
    }
    // The step did not run on a refusal before it, nor on an end `current`: the member is null.
    let mut w = W::at_pin();
    w.build_busy = true;
    let (v, _) = w.run();
    assert_eq!(v["end"], "refused");
    assert_eq!(v["roles"], Value::Null);
}

// ---- PC push (specs/ap/deliver.md R60 to R64) --------------------------------------------------

fn fake_ont_script(commit: &str) -> Vec<u8> {
    format!("#!/bin/sh\nif [ \"${{1:-}}\" = --version ]; then printf 'ont 0.1.0 {commit}\\n'; fi\n")
        .into_bytes()
}

fn pc_target(w: &W) -> Value {
    json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": w.p("pc-bin/ont")})
}

fn plant_local_ont_installed(w: &mut W, commit: &str, rev_idx: u32) -> Value {
    let rev = w.accepting(rev_idx);
    let id = oid("install", &format!("act-local-ont-{}", w.installs.len()));
    w.installs.push(json!({
        "id": id,
        "target": etarget(),
        "host": oid("host", "local"),
        "kind": "forward",
        "repository": "o/r",
        "commit": commit,
        "attempt": 1,
        "from": ec(0),
        "from_sha256": sha(&engine_binary(&ec(0))),
        "by": "timer:1",
        "head": h(rev_idx),
        "review": rev,
        "reviews": [rev],
        "status": "closed",
        "outcome": "installed",
        "to": commit,
        "started_at": "2026-11-14T08:00:00Z",
        "closed_at": "2026-11-14T08:01:00Z"
    }));
    id
}

fn plant_pc_install(
    w: &mut W,
    host: &str,
    commit: &str,
    from: &str,
    from_sha: Option<&str>,
    outcome: Option<&str>,
    attempt: usize,
) -> Value {
    let n = w.installs.len();
    let id = oid("install", &format!("act-pc-{host}-{n}"));
    let status = if outcome.is_some() {
        "closed"
    } else {
        "running"
    };
    let mut row = json!({
        "id": id,
        "target": etarget(),
        "host": oid("host", host),
        "kind": "forward",
        "repository": "o/engine",
        "commit": commit,
        "attempt": attempt,
        "from": from,
        "by": "timer:1",
        "status": status,
        "started_at": format!("2026-11-14T09:{n:02}:00Z"),
    });
    if let Some(sha) = from_sha {
        row["from_sha256"] = json!(sha);
    }
    if let Some(out) = outcome {
        row["outcome"] = json!(out);
        row["closed_at"] = json!(format!("2026-11-14T09:{n:02}:30Z"));
    } else {
        row["running_in"] = etarget();
    }
    w.installs.push(row);
    id
}

// spec: specs/ap/deliver.md#R60
#[test]
fn r60_pc_request_validation_and_omission_on_invalid_input() {
    let w = W::new();
    let mut ok_req = w.request();
    ok_req["pc"] =
        json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "/home/apcheck/.cargo/bin/ont"});
    let (v, exit) = check_request(&ok_req);
    assert_eq!((v, exit), (json!({"status": "ok"}), 0));

    let bad_cases: Vec<(Value, &str)> = vec![
        (json!(null), "pc"),
        (json!("pc"), "pc"),
        (
            json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "/a/b", "extra": 1}),
            "pc.extra",
        ),
        (
            json!({"ssh": "apcheck@ap-checks", "bin": "/a/b"}),
            "pc.host",
        ),
        (
            json!({"host": "local", "ssh": "apcheck@ap-checks", "bin": "/a/b"}),
            "pc.host",
        ),
        (
            json!({"host": "-bad", "ssh": "apcheck@ap-checks", "bin": "/a/b"}),
            "pc.host",
        ),
        (
            json!({"host": "PC", "ssh": "apcheck@ap-checks", "bin": "/a/b"}),
            "pc.host",
        ),
        (
            json!({"host": "a".repeat(60), "ssh": "apcheck@ap-checks", "bin": "/a/b"}),
            "pc.host",
        ),
        (
            json!({"host": "pc", "ssh": "root@ap-checks", "bin": "/a/b"}),
            "pc.ssh",
        ),
        (
            json!({"host": "pc", "ssh": "user@ap-checks", "bin": "/a/b"}),
            "pc.ssh",
        ),
        (
            json!({"host": "pc", "ssh": "apcheck@", "bin": "/a/b"}),
            "pc.ssh",
        ),
        (
            json!({"host": "pc", "ssh": "apcheck@-bad", "bin": "/a/b"}),
            "pc.ssh",
        ),
        (
            json!({"host": "pc", "ssh": format!("apcheck@{}", "a".repeat(129)), "bin": "/a/b"}),
            "pc.ssh",
        ),
        (
            json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "rel/ont"}),
            "pc.bin",
        ),
        (
            json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "/"}),
            "pc.bin",
        ),
        (
            json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "/home/apcheck/bad path"}),
            "pc.bin",
        ),
        (
            json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "/home/apcheck/../ont"}),
            "pc.bin",
        ),
        (
            json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": format!("/{}", "a".repeat(400))}),
            "pc.bin",
        ),
    ];
    for (pc_val, want_field) in bad_cases {
        let mut w = W::new();
        let mut r = w.request();
        r["pc"] = pc_val.clone();
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (end(&v), exit),
            (("refused", "invalid_input"), 2),
            "{pc_val}: {v}"
        );
        assert_eq!(v["detail"], json!({"field": want_field}), "{pc_val}: {v}");
        assert!(
            v.get("pc").is_none(),
            "pc must be omitted from invalid_input: {v}"
        );
        assert!(w.calls.is_empty() && !w.t.join("state").exists());
    }
}

// spec: specs/ap/deliver.md#R61
#[test]
fn r61_pc_attempts_are_isolated_from_local_and_pc_dead_clears_running_attempts() {
    // 1. A failed PC attempt on /usr/local/bin/ont never suppresses local VPS engine delivery
    //    and never increments local attempt numbering.
    let mut w = W::engine();
    plant_pc_install(&mut w, "pc", &ec(2), &ec(0), None, Some("failed"), 1);
    let r = w.timer();
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["target"], ENGINE);
    assert_eq!(v["attempt"], 1);
    let started = &w.applies("start_install")[0];
    assert_eq!(started["parameters"]["host"], oid("host", "local"));

    // 2. A running PC attempt on /usr/local/bin/ont without `pc` in request: `pc_dead` closes
    //    it `failed` (dead_call, to: neither) BEFORE `engine_dead` and local `engine_install`.
    let mut w = W::engine();
    let dead_id = plant_pc_install(&mut w, "pc", &ec(2), &ec(0), None, None, 1);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let closes = w.applies("close_install");
    assert_eq!(closes.len(), 2, "{closes:?}");
    assert_eq!(closes[0]["request_id"], format!("pc.pc.{}.1.close", ec(2)));
    assert_eq!(
        close_without_timings(&closes[0]["parameters"], false),
        json!({"install": dead_id, "outcome": "failed", "code": "dead_call", "to": "neither"})
    );
    assert!(w.launched().iter().all(|l| l != "ont-rollback"));

    // 3. `pc_dead` with `pc` in request: remote matches commit -> closed `installed`.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    let bin_bytes = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &bin_bytes).unwrap();
    let pc_bin = w.p("pc-bin/ont");
    std::fs::create_dir_all(w.t.join("pc-bin")).unwrap();
    std::fs::write(&pc_bin, &bin_bytes).unwrap();
    std::fs::set_permissions(&pc_bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let dead_id = plant_pc_install(&mut w, "pc", &ec(2), &ec(0), None, None, 1);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    let closes = w.applies("close_install");
    assert_eq!(closes.len(), 1);
    assert_eq!(
        close_without_timings(&closes[0]["parameters"], false),
        json!({"install": dead_id, "outcome": "installed", "to": ec(2)})
    );
    assert_eq!(v["pc"]["result"], "same");

    // 4. `pc_dead` with `pc` in request: remote matches `from` -> closed `not_started` (dead_call).
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    let old_bytes = fake_ont_script(&ec(0));
    let new_bytes = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &new_bytes).unwrap();
    let pc_bin = w.p("pc-bin/ont");
    std::fs::create_dir_all(w.t.join("pc-bin")).unwrap();
    std::fs::write(&pc_bin, &old_bytes).unwrap();
    std::fs::set_permissions(&pc_bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let dead_id = plant_pc_install(
        &mut w,
        "pc",
        &ec(2),
        &ec(0),
        Some(&sha(&old_bytes)),
        None,
        1,
    );
    plant_local_ont_installed(&mut w, &ec(2), 2);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    let closes = w.applies("close_install");
    assert_eq!(closes.len(), 2, "{closes:?}");
    assert_eq!(
        close_without_timings(&closes[0]["parameters"], false),
        json!({"install": dead_id, "outcome": "not_started", "code": "dead_call", "to": ec(0)})
    );
    assert_eq!(v["pc"]["result"], "installed");
}

// spec: specs/ap/deliver.md#R62
#[test]
fn r62_pc_push_sql_check_host_hold_gate() {
    // (a) `pc` hold skips both `pc` and `pc_stage` (`result: "held"`, `code: "pc_held"`)
    //     while unheld `cloud` still probes normally.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    w.host_holds.insert("pc".into(), Ok(1));
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([(255, String::new())]));
    let mut req = w.request();
    req["pc_stage"] = stage_target(&w);
    req["cloud"] = json!({
        "host": "cloud",
        "ssh": "apcheck@ap-cloud",
        "bin": w.p("cloud-bin/ont")
    });
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(
        v["pc"],
        json!({
            "host": "pc",
            "target": w.p("pc-bin/ont"),
            "from": null,
            "to": null,
            "sha256": null,
            "install": null,
            "result": "held",
            "code": "pc_held"
        })
    );
    assert_eq!(v["pc_stage"]["result"], "held");
    assert_eq!(v["pc_stage"]["code"], "pc_held");
    assert_eq!(v["cloud"]["result"], "unreachable");
    assert_eq!(v["cloud"]["code"], "cloud_unreachable");
    let ts_targets: Vec<&str> = w
        .calls
        .iter()
        .filter(|(p, _, _)| p == "tailscale")
        .map(|(_, a, _)| a[1].as_str())
        .collect();
    assert_eq!(
        ts_targets,
        vec!["apcheck@ap-cloud"],
        "only unheld cloud should invoke tailscale ssh"
    );

    // (b) `cloud` hold skips `cloud` while unheld `pc` still probes normally.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    w.host_holds.insert("cloud".into(), Ok(1));
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([(255, String::new())]));
    let mut req = w.request();
    req["cloud"] = json!({
        "host": "cloud",
        "ssh": "apcheck@ap-cloud",
        "bin": w.p("cloud-bin/ont")
    });
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["cloud"]["result"], "held");
    assert_eq!(v["cloud"]["code"], "pc_held");
    assert_eq!(v["pc"]["result"], "unreachable");
    assert_eq!(v["pc"]["code"], "pc_unreachable");
    let ts_targets: Vec<&str> = w
        .calls
        .iter()
        .filter(|(p, _, _)| p == "tailscale")
        .map(|(_, a, _)| a[1].as_str())
        .collect();
    assert_eq!(ts_targets, vec!["apcheck@ap-checks"]);

    // (c) `sql_check_host` refusal/error fails open and proceeds to probe/push.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    w.host_holds.insert("pc".into(), Err("unavailable".into()));
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([(255, String::new())]));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "unreachable");
    assert_eq!(v["pc"]["code"], "pc_unreachable");
    assert!(w.calls.iter().any(|(p, _, _)| p == "tailscale"));
}

#[test]
fn r80_pass_line_held_spoke_records_skipped() {
    const CASE: &str = "AP_TEST_R80_HELD_SPOKE";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        w.pc = Some(pc_target(&w));
        w.host_holds.insert("pc".into(), Ok(1));
        w.invocation = Some("inv-held-789".into());
        let mut req = w.request();
        req["pc_stage"] = stage_target(&w);
        let (v, exit) = w.run_with(&req);
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        assert_eq!(v["pc"]["result"], "held", "{v}");
        assert_eq!(v["pc_stage"]["result"], "held", "{v}");
        return;
    }
    let err = run_pass_case("r80_pass_line_held_spoke_records_skipped", CASE, "1");
    let p = parse_one_pass_line(&err);
    assert_eq!(p["invocation"], "inv-held-789", "{p}");
    assert_eq!(pass_member(&p, "deliver")["member_result"], "ok", "{p}");
    let pc = pass_member(&p, "spoke:pc");
    assert_eq!(pc["member_result"], "skipped", "{p}");
    assert_eq!(pc["reason_code"], "pc_held", "{p}");
    let stage = pass_member(&p, "spoke:pc_stage");
    assert_eq!(stage["member_result"], "skipped", "{p}");
    assert_eq!(stage["reason_code"], "pc_held", "{p}");
}

#[test]
fn r62_pc_push_guards_unreachable_timeout_same_suppression_and_tailscale_env() {
    // 1. Without `pc`, `pc` is omitted completely from record.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0));
    assert!(v.get("pc").is_none());

    // 2. Refusal or rollback leaves `pc: null` and never launches `tailscale`.
    let mut w = W::at_pin();
    w.pc = Some(pc_target(&w));
    w.build_busy = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("refused", "build_busy"), 2));
    assert_eq!(v["pc"], Value::Null);
    assert!(!w.calls.iter().any(|(p, _, _)| p == "tailscale"));

    // 3. Unreachable PC (and timeout) records `unreachable` / `pc_unreachable` and keeps VPS exit 0;
    //    `tailscale` receives ONLY `TAILSCALE_ENV` and no bare `--`.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    w.extra_env = vec![
        ("HOME".into(), "/root".into()),
        ("USER".into(), "root".into()),
        ("LOGNAME".into(), "root".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("LC_ALL".into(), "en_US.UTF-8".into()),
        ("SSH_AUTH_SOCK".into(), "/tmp/agent.sock".into()),
    ];
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([(255, String::new())]));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(
        v["pc"],
        json!({
            "host": "pc",
            "target": w.p("pc-bin/ont"),
            "from": null,
            "to": null,
            "sha256": null,
            "install": null,
            "result": "unreachable",
            "code": "pc_unreachable"
        })
    );
    let ts_call = w.calls.iter().find(|(p, _, _)| p == "tailscale").unwrap();
    assert_eq!(ts_call.1[0], "ssh");
    assert_eq!(ts_call.1[1], "apcheck@ap-checks");
    assert_eq!(ts_call.1.len(), 3);
    let env_obj = ts_call.2["env"].as_object().unwrap();
    let mut keys: Vec<&str> = env_obj.keys().map(String::as_str).collect();
    keys.sort();
    assert_eq!(keys, ["HOME", "LOGNAME", "PATH", "USER"]);

    // 4. Probe timeout (> 15 s) also ends `unreachable` without failing VPS delivery.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    w.pc_ssh = PcSsh::Hang;
    w.advance_on_pause = std::time::Duration::from_secs(20);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "unreachable");
    assert_eq!(v["pc"]["code"], "pc_unreachable");

    // 5. Local `ont` unreadable -> `failed` / `engine_unreadable`, VPS exit unchanged.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    w.ont_unreadable = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "failed");
    assert_eq!(v["pc"]["code"], "engine_unreadable");

    // 6. Timer suppression (`suppressed`, `attempt_exists`, `attempts_exhausted`) vs Lead bypass.
    for (setup, want_code) in [
        ("failed", "suppressed"),
        ("installed", "attempt_exists"),
        ("three_not_started", "attempts_exhausted"),
    ] {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        w.pc = Some(pc_target(&w));
        std::fs::write(w.p("ont-bin/ont"), fake_ont_script(&ec(2))).unwrap();
        match setup {
            "failed" => {
                plant_pc_install(&mut w, "pc", &ec(1), &ec(0), None, Some("failed"), 1);
            }
            "installed" => {
                plant_pc_install(&mut w, "pc", &ec(2), &ec(0), None, Some("installed"), 1);
            }
            _ => {
                for n in 1..=3 {
                    plant_pc_install(&mut w, "pc", &ec(2), &ec(0), None, Some("not_started"), n);
                }
            }
        }
        let r = w.timer();
        let (v, exit) = w.run_with(&r);
        assert_eq!((end(&v), exit), (("current", ""), 0), "{setup}: {v}");
        assert_eq!(v["pc"]["result"], "suppressed", "{setup}: {v}");
        assert_eq!(v["pc"]["code"], want_code, "{setup}: {v}");
        assert!(w.applies("start_install").is_empty(), "{setup}");
    }

    // Lead call (`by` present) bypasses timer suppression.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    std::fs::write(w.p("ont-bin/ont"), fake_ont_script(&ec(2))).unwrap();
    plant_pc_install(&mut w, "pc", &ec(2), &ec(0), None, Some("failed"), 1);
    plant_local_ont_installed(&mut w, &ec(2), 2);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "installed");
    assert_eq!(
        w.applies("start_install")[0]["request_id"],
        format!("pc.pc.{}.2", ec(2))
    );
}

// spec: specs/ap/deliver.md#R63
#[test]
fn r63_pc_push_installs_backs_up_rolls_back_and_resolves_review() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Fresh install: the review is that of the local installed attempt at the id (R69).
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    let v2 = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "installed", "{v}");
    assert_eq!(v["pc"]["to"], ec(2));
    assert_eq!(v["pc"]["sha256"], sha(&v2));
    assert_eq!(v["pc"]["code"], Value::Null);
    let pc_bin = w.p("pc-bin/ont");
    assert_eq!(std::fs::read(&pc_bin).unwrap(), v2);
    assert_eq!(
        std::fs::metadata(&pc_bin).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let start = &w.applies("start_install")[0];
    assert_eq!(start["request_id"], format!("pc.pc.{}.1", ec(2)));
    assert_eq!(start["parameters"]["host"], oid("host", "pc"));
    assert_eq!(start["parameters"]["from"], "0".repeat(40));
    assert_eq!(start["parameters"]["head"], h(2));
    assert_eq!(start["parameters"]["repository"], "o/r");

    // 2. Upgrade existing binary: backs up to `.before-<sha12>` and passes `rollback_binary`.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    let old = fake_ont_script(&ec(0));
    let new = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &new).unwrap();
    std::fs::create_dir_all(w.t.join("pc-bin")).unwrap();
    std::fs::write(w.p("pc-bin/ont"), &old).unwrap();
    std::fs::set_permissions(w.p("pc-bin/ont"), std::fs::Permissions::from_mode(0o755)).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "installed");
    assert_eq!(v["pc"]["from"], ec(0));
    let backup = format!("{}.before-{}", w.p("pc-bin/ont"), &sha(&old)[..12]);
    assert_eq!(std::fs::read(&backup).unwrap(), old);
    assert_eq!(
        w.applies("close_install")[0]["parameters"]["rollback_binary"],
        backup
    );

    // 3. Failed readback after rename: remote script restores `.before-<sha12>` atomically and
    //    records `failed_restored` while leaving VPS exit 0.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    let old = fake_ont_script(&ec(0));
    let broken_new = fake_ont_script(&ec(1)); // prints ec(1) instead of expected ec(2)
    std::fs::write(w.p("ont-bin/ont"), &broken_new).unwrap();
    std::fs::create_dir_all(w.t.join("pc-bin")).unwrap();
    std::fs::write(w.p("pc-bin/ont"), &old).unwrap();
    std::fs::set_permissions(w.p("pc-bin/ont"), std::fs::Permissions::from_mode(0o755)).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "failed_restored", "{v}");
    assert_eq!(v["pc"]["code"], "readback_failed");
    assert_eq!(std::fs::read(w.p("pc-bin/ont")).unwrap(), old);
    assert_eq!(
        w.applies("close_install")[0]["parameters"]["outcome"],
        "failed_restored"
    );

    // 4. No accepting review -> `not_accepted`, nothing pushed.
    let mut w = W::new();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.pc = Some(pc_target(&w));
    std::fs::create_dir_all(w.t.join("ont-bin")).unwrap();
    std::fs::write(w.p("ont-bin/ont"), fake_ont_script(&"e".repeat(40))).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "not_accepted", "{v}");
    assert!(w.applies("start_install").is_empty());
}

// spec: specs/ap/deliver.md#R14
// spec: specs/ap/deliver.md#R60
// spec: specs/ap/deliver.md#R64
#[test]
fn r64_deliver_json_and_pc_pull_script_present() {
    use std::os::unix::fs::PermissionsExt;
    let request: Value =
        serde_json::from_str(include_str!("../../../deploy/deliver.json")).unwrap();
    let (v, exit) = check_request(&request);
    assert_eq!((v, exit), (json!({"status": "ok"}), 0));
    // The head's request has no member `engine`; the host's older form, which still names the engine's
    // former repository, is accepted as well (R14).
    assert!(request.get("engine").is_none());
    let mut host = request.clone();
    host["engine"] = json!({"repository": "park-kyungchan/ontology-platform",
        "url": "https://github.com/park-kyungchan/ontology-platform.git"});
    assert_eq!(check_request(&host), (json!({"status": "ok"}), 0));
    assert_eq!(
        request["checkouts"],
        json!([
            "/root/workspace/platforms/lifecycle-platform",
            "/root/workspace/platforms/academy-platform",
            "/root/workspace/external/reference-docs"
        ])
    );
    // The policy's `hosts.pc.ssh` names the worker; the request does not repeat it (R60).
    assert!(request.get("pc").is_none());
    let pull = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/pc-pull.sh");
    let meta = std::fs::metadata(&pull).unwrap();
    assert!(meta.is_file() && meta.permissions().mode() & 0o111 != 0);
}

// ---- The engine of `engine/` at the tip (`specs/ap/deliver.md` R66 to R69) ----------------------

/// The Git tree id of `engine/` at the tip, under the tree rule.
fn etree() -> String {
    format!("{:040}", 777)
}
impl W {
    /// A tip whose `engine/` has the id `etree()`; the engine at ec(0), an engine of an older tree.
    fn engine_tree() -> Self {
        let mut w = W::engine();
        w.pin = etree();
        w.ont_install = (Some(etree()), 0);
        w
    }
    /// Whether any program touched a clone of the engine's former repository.
    fn engine_clone_touched(&self) -> bool {
        let eclone = self.p("state/engine");
        self.calls.iter().any(|(_, a, b)| {
            a.iter().any(|x| x.starts_with(&eclone)) || b["cwd"].as_str() == Some(eclone.as_str())
        })
    }
    fn git_words(&self, word: &str) -> usize {
        self.calls
            .iter()
            .filter(|(p, a, _)| p == "git" && a.iter().any(|x| x == word))
            .count()
    }
}

// spec: specs/ap/deliver.md#R37
// spec: specs/ap/deliver.md#R42
// spec: specs/ap/deliver.md#R66
// spec: specs/ap/deliver.md#R67
#[test]
fn r67_engine_tree_the_engine_of_t_is_built_from_its_engine_and_the_call_ends() {
    let mut w = W::engine_tree();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let (id, from) = (etree(), ec(0));
    let want = json!({"target": ENGINE, "tip": c(2), "from": from, "to": id, "outcome": "installed",
        "install": oid("install", &format!("act-ont.{id}.1")), "attempt": 1, "rollback_binary": ekept(&w),
        "rollback_content": null, "index": {"before": "ok", "after": "ok"}, "schema": null});
    for (k, value) in want.as_object().unwrap() {
        assert_eq!(&v[k], value, "{k}");
    }
    assert_eq!(rows(&v), [row("ont", 0, None)]);
    // The attempt names this repository and the tree id; its review is that of T's chain.
    let start = &w.applies("start_install")[0];
    assert_eq!(start["request_id"], format!("ont.{id}.1"));
    assert_eq!(
        start["parameters"],
        json!({"target": etarget(), "kind": "forward", "repository": "o/r", "commit": id,
            "attempt": 1, "from": from, "from_sha256": sha(&engine_binary(&from)), "by": "session-1",
            "reason": "after a merge", "head": h(2), "review": w.accepting(2),
            "reviews": [w.accepting(1), w.accepting(2)], "host": oid("host", "local")})
    );
    // The installer: engine/scripts/install-ont.sh of this repository's clone, checked out at T
    // before, `install <T>`, with the command's environment.
    let clone = w.p("state/r");
    let launch = w.calls.iter().find(|(p, _, _)| p == "bash").unwrap();
    assert_eq!(
        launch.1,
        args(&[
            &format!("{clone}/engine/scripts/install-ont.sh"),
            "install",
            &c(2)
        ])
    );
    let env: serde_json::Map<String, Value> = w
        .environment()
        .into_iter()
        .map(|(k, v)| (k, json!(v)))
        .collect();
    assert_eq!(launch.2, json!({"cwd": clone, "env": env}));
    let checkout = w.calls.iter().position(|(p, a, _)| {
        p == "git" && a.iter().any(|x| x == "checkout") && a.last() == Some(&c(2))
    });
    assert!(checkout.unwrap() < w.at("start_install").unwrap());
    // No engine clone, no fetch of another repository, no ancestor test of a pin.
    assert!(!w.engine_clone_touched(), "{:?}", w.calls);
    assert_eq!(w.git_words("--is-ancestor"), 0);
    assert_eq!(w.git_words("fetch"), 1);
    // The next call finds the engine at the tree id and installs the pair from the same commit.
    w.settle();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].clone()),
        (("installed", ""), 0, json!(TARGET)),
        "{v}"
    );
    assert_eq!(
        rows(&v),
        [
            row("ap-backup", 0, None),
            row("content-backup", 0, None),
            row("content", 0, None),
            row("ap", 0, None),
        ]
    );
    assert!(!w.engine_clone_touched());
    // A failed build leaves the engine where it was: failed_restored, the rollback not needed.
    let mut w = W::engine_tree();
    w.ont_install = (None, 2);
    let (v, exit) = w.run();
    assert_eq!(
        (v["outcome"].clone(), exit),
        (json!("failed_restored"), 3),
        "{v}"
    );
    assert_eq!(rows(&v), [row("ont", 2, Some("engine_refused"))]);
}

// spec: specs/ap/deliver.md#R66
#[test]
fn r66_engine_tree_the_id_is_compared_and_a_tree_without_engine_is_refused() {
    // With or without the member `engine`: the installed engine against the tree id; at it, the pair
    // with no engine attempt; another id, the engine of the tip.
    for with_engine in [false, true] {
        let mut w = W::engine_tree();
        w.engine = with_engine;
        w.ont = etree();
        let (v, exit) = w.run();
        assert_eq!(
            (end(&v), exit, v["target"].clone()),
            (("installed", ""), 0, json!(TARGET)),
            "{v}"
        );
        assert!(!w.engine_clone_touched());
        let mut w = W::engine_tree();
        w.engine = with_engine;
        let (v, exit) = w.run();
        assert_eq!(
            (end(&v), exit, v["target"].clone(), v["to"].clone()),
            (("installed", ""), 0, json!(ENGINE), json!(etree())),
            "{v}"
        );
    }
    // No engine/: engine_missing before any attempt, with or without `engine`.
    for with_engine in [false, true] {
        let mut w = if with_engine { W::engine() } else { W::new() };
        w.neither = true;
        let (v, exit) = w.run();
        refused(&w, &v, exit, "engine_missing");
        assert_eq!(v["detail"], json!({"tip": c(2), "why": "no engine/"}));
        assert!(w.applies("start_install").is_empty());
        assert!(!w.engine_clone_touched());
    }
    // A tip that still holds the file of the retired pin (an older branch, a rollback target) is read by
    // the tree rule: only `git ls-tree <T> -- engine` is asked, and no file of `ontology/` is shown.
    let old_pin = concat!("ontology/ENGINE", "-PIN");
    let mut w = W::engine_tree();
    w.ont = etree();
    let (v, _) = w.run();
    assert_eq!(end(&v), ("installed", ""), "{v}");
    let reads: Vec<&Vec<String>> = w
        .calls
        .iter()
        .filter(|(p, a, _)| p == "git" && a.iter().any(|x| x == "engine" || x.ends_with(old_pin)))
        .map(|(_, a, _)| a)
        .collect();
    assert_eq!(
        reads,
        [&args(&[
            "-C",
            &w.p("state/r"),
            "ls-tree",
            &c(2),
            "--",
            "engine"
        ])]
    );
}

// spec: specs/ap/deliver.md#R38
// spec: specs/ap/deliver.md#R68
#[test]
fn r68_engine_tree_a_dead_engine_attempt_reaches_no_checkout_and_no_rev_list() {
    let dead = |w: &mut W| {
        let id = oid("install", "act-dead-ont");
        w.installs.push(json!({"id": id, "target": etarget(), "kind": "forward", "repository": "o/r",
            "commit": etree(), "attempt": 1, "from": ec(0), "from_sha256": sha(&engine_binary(&ec(0))),
            "by": "dead", "status": "running", "started_at": STARTED, "running_in": etarget()}));
        id
    };
    // Before the dead attempt is closed, no program checks out or walks a chain.
    let quiet_until_close = |w: &W| {
        let close = w.at("close_install").unwrap();
        w.calls[..close]
            .iter()
            .all(|(p, a, _)| p != "git" || !a.iter().any(|x| x == "checkout" || x == "rev-list"))
    };
    // At its commit: installed, and the call goes on to the pair.
    let mut w = W::engine_tree();
    w.ont = etree();
    let id = dead(&mut w);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["closed"], json!({"install": id, "outcome": "installed"}));
    assert!(quiet_until_close(&w));
    // At its from: not_started; the call goes on and installs the engine of the tree.
    let mut w = W::engine_tree();
    let id = dead(&mut w);
    let (v, _) = w.run();
    assert_eq!(
        v["closed"],
        json!({"install": id, "outcome": "not_started"})
    );
    assert!(quiet_until_close(&w));
    assert_eq!(
        (v["target"].clone(), v["to"].clone()),
        (json!(ENGINE), json!(etree()))
    );
    // At neither: this repository's installer rolls back once, from the clone as it stands.
    for (back, want) in [(Some(ec(0)), "failed_restored"), (None, "failed")] {
        let mut w = W::engine_tree();
        let id = dead(&mut w);
        w.ont = "f".repeat(40);
        w.ont_rollback = (back, 0);
        let script = w.p("state/r/engine/scripts/install-ont.sh");
        std::fs::create_dir_all(w.p("state/r/engine/scripts")).unwrap();
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        let (v, _) = w.run();
        let row = w.installs.iter().find(|i| i["id"] == id).unwrap();
        assert_eq!(row["outcome"], want, "{v}");
        let launch = w.calls.iter().find(|(p, _, _)| p == "bash").unwrap();
        assert_eq!(launch.1, args(&[&script, "rollback"]));
        assert_eq!(launch.2["cwd"], json!(w.p("state/r")));
        assert!(quiet_until_close(&w));
        assert!(!w.engine_clone_touched());
    }
    // Without this repository's installer in the clone: attempt_running.
    let mut w = W::engine_tree();
    let id = dead(&mut w);
    w.ont = "f".repeat(40);
    let (v, exit) = w.run();
    refused(&w, &v, exit, "attempt_running");
    assert_eq!(v["detail"], json!({ "install": id }));
}

// spec: specs/ap/deliver.md#R63
// spec: specs/ap/deliver.md#R69
#[test]
fn r69_engine_tree_the_pc_push_depends_only_on_the_local_installed_attempt() {
    let setup = || {
        let mut w = W::engine_tree();
        w.ont = etree();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        w.pc = Some(pc_target(&w));
        std::fs::write(w.p("ont-bin/ont"), fake_ont_script(&etree())).unwrap();
        w
    };
    // No local installed attempt at the tree id: not_accepted with no_local_installed_attempt,
    // and no rev-list of an engine clone.
    let mut w = setup();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "not_accepted", "{v}");
    assert_eq!(v["pc"]["code"], "no_local_installed_attempt", "{v}");
    assert!(w.applies("start_install").is_empty());
    assert!(!w.engine_clone_touched());
    assert_eq!(w.git_words("rev-list"), 0);
    // A hand-recorded closed installed local attempt at the tree id without head/review:
    // not_accepted with local_attempt_missing_review so the missing constraint is explicit.
    let mut w = setup();
    w.installs.push(
        json!({"id": oid("install", "act-local-manual"), "target": etarget(),
        "host": oid("host", "local"), "kind": "forward", "repository": "o/r", "commit": etree(),
        "attempt": 1, "from": ec(0), "from_sha256": sha(&engine_binary(&ec(0))), "by": "lead",
        "status": "closed", "outcome": "installed", "to": etree(),
        "started_at": "2026-11-14T08:00:00Z", "closed_at": "2026-11-14T08:01:00Z"}),
    );
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "not_accepted", "{v}");
    assert_eq!(v["pc"]["code"], "local_attempt_missing_review", "{v}");
    assert!(w.applies("start_install").is_empty());
    assert!(!w.engine_clone_touched());
    assert_eq!(w.git_words("rev-list"), 0);
    // The local attempt at the tree id carries the review: the PC attempt names this repository.
    let mut w = setup();
    let review = w.accepting(2);
    w.installs.push(json!({"id": oid("install", "act-local-tree"), "target": etarget(),
        "host": oid("host", "local"), "kind": "forward", "repository": "o/r", "commit": etree(),
        "attempt": 1, "from": ec(0), "from_sha256": sha(&engine_binary(&ec(0))), "by": "timer:1",
        "head": h(2), "review": review, "reviews": [review], "status": "closed", "outcome": "installed",
        "to": etree(), "started_at": "2026-11-14T08:00:00Z", "closed_at": "2026-11-14T08:01:00Z"}));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["pc"]["result"], "installed", "{v}");
    assert_eq!(v["pc"]["to"], etree());
    let start = &w.applies("start_install")[0];
    assert_eq!(start["request_id"], format!("pc.pc.{}.1", etree()));
    assert_eq!(start["parameters"]["repository"], "o/r");
    assert_eq!(start["parameters"]["commit"], etree());
    assert_eq!(start["parameters"]["head"], h(2));
    assert!(!w.engine_clone_touched());
}

impl W {
    /// A request whose `etc` names the delivered repository itself (R71): the pair goes from c(0) to
    /// c(2); each run of `host/scripts/install-etc.sh` exits 0.
    fn own() -> Self {
        let mut w = W::new();
        w.own_etc = true;
        w.xruns = vec![(0, String::new()); 3];
        w
    }
    /// The runs of `host/scripts/install-etc.sh`, as `etc-check <E>` or `etc <E>`, and the calls of
    /// `git` on the repository's clone that read its `HEAD` or check it out, from the call `from` on.
    fn own_calls(&self, from: usize) -> Vec<String> {
        let clone = self.p("state/r");
        self.calls[from..]
            .iter()
            .filter_map(|(p, a, body)| {
                if p == "bash" && a[0] == format!("{clone}/host/scripts/install-etc.sh") {
                    assert_eq!(body["cwd"], json!(clone));
                    let name = if a[1] == "check" { "etc-check" } else { "etc" };
                    return Some(format!("{name} {}", a[2..].join(" ")));
                }
                (p == "git" && a.len() > 2 && a[1] == clone && a[2] != "fetch")
                    .then(|| a[2..].join(" "))
            })
            .filter(|w| w.starts_with("etc") || w.starts_with("checkout") || w.contains("HEAD"))
            .collect()
    }
    fn own_tip(&self) -> Option<String> {
        std::fs::read_to_string(self.p("state/etc.tip")).ok()
    }
}
fn own_record(from: Option<&str>, tip: Option<&str>, result: &str) -> Value {
    json!({"repository": "o/r", "from": from, "tip": tip, "result": result, "code": null, "detail": null})
}

// spec: specs/ap/deliver.md#R53
// spec: specs/ap/deliver.md#R71
// spec: specs/ap/deliver.md#R72
// spec: specs/ap/deliver.md#R73
// spec: specs/ap/deliver.md#R74
#[test]
fn etc_same_repository() {
    // The request: the request's own `owner/name` is accepted whatever its URL, in each form; the same
    // name under another owner stays refused.
    let w = W::own();
    for r in [w.request(), w.timer(), w.rollback()] {
        assert_eq!(check_request(&r), (json!({"status": "ok"}), 0), "{r}");
    }
    let mut r = w.request();
    r["etc"] = json!({"repository": "x/r", "url": XURL});
    let (v, exit) = check_request(&r);
    assert_eq!((v["detail"].clone(), exit), (json!({"field": "etc"}), 2));

    // A first call: the pair moves to T = c(2), then the configuration step at T with F null (no call
    // recorded one): `check`, `install` and `check` of `host/scripts/install-etc.sh` of the clone.
    let mut w = W::own();
    let tip = c(2);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["etc"], own_record(None, Some(&tip), "installed"));
    let names: Vec<String> = rows(&v).into_iter().map(|r| r.0).collect();
    assert_eq!(
        names,
        [
            "ap-backup",
            "content-backup",
            "content",
            "ap",
            "etc-check",
            "etc",
            "etc-check"
        ]
    );
    assert_eq!(
        w.own_calls(w.at("close_install").unwrap()),
        [
            "rev-parse --verify HEAD^{commit}".to_owned(),
            format!("etc-check {tip}"),
            format!("etc {tip}"),
            format!("etc-check {tip}"),
        ]
    );
    // No second clone and no second fetch: nothing reaches another directory of `<state>`, the URL of
    // `etc` is never read, and the one fetch is the pair's.
    assert!(w.calls.iter().all(|(_, a, _)| {
        !a.iter()
            .any(|x| x.contains("/state/ops") || x.contains("other/r.git"))
    }));
    let fetches = w
        .calls
        .iter()
        .filter(|(p, a, _)| p == "git" && a.get(2).is_some_and(|x| x == "fetch"))
        .count();
    assert_eq!(fetches, 1);
    // The program's environment is the command's, unchanged; its record is F's file.
    let program = w
        .calls
        .iter()
        .find(|(_, a, _)| {
            a.first()
                .is_some_and(|x| x.ends_with("host/scripts/install-etc.sh"))
        })
        .unwrap();
    assert!(program.2["env"].get("CARGO_TARGET_DIR").is_none());
    assert_eq!(w.own_tip(), Some(format!("{tip}\n")));
    assert_eq!(w.last(), Some(v));

    // The next call ends `current`: F is the recorded tip, E the same T, one `check` that answers the
    // host at T, `same`.
    w.xruns = vec![(0, String::new())];
    w.settle();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["etc"], own_record(Some(&tip), Some(&tip), "same"));
    assert_eq!(rows(&v).len(), 1, "{v}");

    // A call whose record has `etc` null (a refusal) keeps F.
    w.fetch_fails = true;
    w.settle();
    let (v, _) = w.run();
    assert_eq!(
        (v["code"].clone(), v["etc"].clone()),
        (json!("fetch_failed"), Value::Null)
    );
    assert_eq!(w.own_tip(), Some(format!("{tip}\n")));
    w.fetch_fails = false;

    // The clone's `HEAD` is not T: it is checked out at T (a kind of R47) before the first program; a
    // host that differs at the same T is installed again and checked.
    w.rhead = Some(c(1));
    w.xruns = vec![(1, String::new()), (0, String::new()), (0, String::new())];
    let start = w.calls.len();
    w.settle();
    let (v, _) = w.run();
    assert_eq!(
        v["etc"],
        own_record(Some(&tip), Some(&tip), "installed"),
        "{v}"
    );
    assert_eq!(
        w.own_calls(start),
        [
            "rev-parse --verify HEAD^{commit}".to_owned(),
            format!("checkout --quiet --force --detach {tip}"),
            format!("etc-check {tip}"),
            format!("etc {tip}"),
            format!("etc-check {tip}"),
        ]
    );
    // A checkout that fails runs no program: `fetch_failed` with the tip.
    w.rhead = Some(c(1));
    w.rcheckout_fails = true;
    w.xruns = vec![];
    w.settle();
    let (v, _) = w.run();
    assert_eq!(end(&v), ("current", ""), "{v}");
    assert_eq!(v["etc"], own_record(Some(&tip), Some(&tip), "fetch_failed"));
    assert!(etc_rows(&v).is_empty());
    w.rcheckout_fails = false;

    // F's file lost (or never written): a check that answers the host at T still installs, so that
    // the installer's own record follows T.
    std::fs::remove_file(w.p("state/etc.tip")).unwrap();
    w.xruns = vec![(0, String::new()); 3];
    w.settle();
    let (v, _) = w.run();
    assert_eq!(v["etc"], own_record(None, Some(&tip), "installed"));
    // A rollback runs no step and leaves F.
    let mut w = W::own();
    w.run();
    installed_by_a(&mut w);
    w.settle();
    let (v, _) = w.run_with(&w.rollback());
    assert_eq!(v["etc"], Value::Null, "{v}");
    assert_eq!(w.own_tip(), Some(format!("{tip}\n")));
}

// spec: specs/ap/deliver.md#R25
// spec: specs/ap/deliver.md#R27
// spec: specs/ap/policy.md#R30
#[test]
fn old_name_review_accepts() {
    const OLD: &str = "park-kyungchan/agent-platform";
    const NEW: &str = "park-kyungchan/lifecycle-platform";
    let renamed = |w: &mut W, to: &str| {
        for r in w.reviews.iter_mut().filter(|r| r["repository"] == "o/r") {
            r["repository"] = json!(to);
        }
    };
    let request = |w: &mut W| {
        w.name = "lifecycle-platform";
        w.gh_ci = Some(GhCiMock::OkJson(hf2_live_rust_fixture()));
        let mut r = w.request();
        r["repository"] = json!(NEW);
        r["url"] = json!("https://example.invalid/park-kyungchan/lifecycle-platform.git");
        r
    };
    // Every review of the chain is stored under the old name: they accept a merge of the new one, and
    // the attempt names the review's own repository, which the store's start_install compares.
    let mut w = W::new();
    renamed(&mut w, OLD);
    let r = request(&mut w);
    let (v, exit) = w.run_with(&r);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let start = &w.applies("start_install")[0]["parameters"];
    assert_eq!(start["repository"], OLD, "{start}");
    assert_eq!(start["head"], h(2));
    // A review stored under the new name: the attempt names the new name.
    let mut w = W::new();
    renamed(&mut w, NEW);
    let r = request(&mut w);
    let (v, _) = w.run_with(&r);
    assert_eq!(end(&v), ("installed", ""), "{v}");
    assert_eq!(
        w.applies("start_install")[0]["parameters"]["repository"],
        NEW
    );
    // A review of another renamed repository accepts nothing here.
    let mut w = W::new();
    renamed(&mut w, "park-kyungchan/education-platform");
    let r = request(&mut w);
    let (v, exit) = w.run_with(&r);
    refused(&w, &v, exit, "not_accepted");
    assert_eq!(
        v["detail"],
        json!({"commit": c(1), "why": "no_accepting_review"})
    );
}

// spec: specs/ap/deliver.md#R60
// spec: specs/ap/deliver.md#R61
// spec: specs/ap/deliver.md#R62
// spec: specs/ap/deliver.md#R63
// spec: specs/ap/deliver.md#R69
#[test]
fn r60_r63_cloud_engine_push_validates_pushes_when_up_and_never_starts_when_stopped() {
    // 1. deploy/deliver.json omits `cloud` (timer leaves on-demand cloud to ap check's sync) and passes `check_request`.
    let live: Value = serde_json::from_str(include_str!("../../../deploy/deliver.json")).unwrap();
    assert_eq!(check_request(&live), (json!({"status": "ok"}), 0));
    assert!(live.get("cloud").is_none(), "{live}");

    // 2. Request validation for `cloud` (bad member, duplicate host with `pc`).
    let w = W::new();
    let mut bad = w.request();
    bad["cloud"] = json!({"host": "cloud", "ssh": "root@gce-checks", "bin": "/a/b"});
    let (v, exit) = check_request(&bad);
    assert_eq!(
        (exit, &v["code"], &v["detail"]["field"]),
        (2, &json!("invalid_input"), &json!("cloud.ssh"))
    );
    assert!(v.get("cloud").is_none());

    let mut dup = w.request();
    dup["pc"] = json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "/a/b"});
    dup["cloud"] = json!({"host": "pc", "ssh": "apcheck@gce-checks", "bin": "/a/b"});
    let (v, exit) = check_request(&dup);
    assert_eq!(
        (exit, &v["code"], &v["detail"]["field"]),
        (2, &json!("invalid_input"), &json!("cloud.host"))
    );

    // 3. Stopped cloud VM -> `unreachable` / `cloud_unreachable`, zero gcloud calls, VPS exit 0.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let v2 = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([(255, String::new())]));
    let mut req = w.request();
    req["cloud"] =
        json!({"host": "cloud", "ssh": "apcheck@gce-checks", "bin": w.p("cloud-bin/ont")});
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    assert_eq!(v["cloud"]["host"], "cloud", "{v}");
    assert_eq!(v["cloud"]["result"], "unreachable", "{v}");
    assert_eq!(v["cloud"]["code"], "cloud_unreachable", "{v}");
    assert!(
        !w.calls.iter().any(|(p, _, _)| p == "gcloud"),
        "deliver must never start a stopped cloud instance"
    );

    // 4. Running cloud VM -> gated push installs binary and records host `cloud`.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let v2 = fake_ont_script(&ec(2));
    let expected_sha = sha(&v2);
    std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    w.pc_ssh = PcSsh::Local;
    let mut req = w.request();
    req["cloud"] =
        json!({"host": "cloud", "ssh": "apcheck@gce-checks", "bin": w.p("cloud-bin/ont")});
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    assert_eq!(v["cloud"]["host"], "cloud", "{v}");
    assert_eq!(v["cloud"]["result"], "installed", "{v}");
    assert_eq!(v["cloud"]["to"], ec(2), "{v}");
    assert_eq!(v["cloud"]["sha256"], expected_sha, "{v}");
    let starts = w.applies("start_install");
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0]["parameters"]["host"], oid("host", "cloud"));
    assert_eq!(starts[0]["request_id"], format!("pc.cloud.{}.1", ec(2)));

    // 5. Dead running `cloud` install attempt reconciled in step 2 (R61).
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let v2 = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    let dead_id = plant_pc_install(&mut w, "cloud", &ec(2), &"0".repeat(40), None, None, 1);
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([
        (255, String::new()), // dead check probe -> unreachable -> closed failed/dead_call
        (255, String::new()), // cloud push probe -> unreachable
    ]));
    let mut req = w.request();
    req["cloud"] =
        json!({"host": "cloud", "ssh": "apcheck@gce-checks", "bin": w.p("cloud-bin/ont")});
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    let closes = w.applies("close_install");
    assert!(
        closes.iter().any(
            |c| c["parameters"]["install"] == dead_id && c["parameters"]["code"] == "dead_call"
        ),
        "{closes:?}"
    );
}

fn stage_target(w: &W) -> Value {
    json!({"host": "pc-stage", "ssh": "apstage@ap-stages", "bin": w.p("stage-bin/ont")})
}

// spec: specs/ap/deliver.md#R60
// spec: specs/ap/deliver.md#R61
// spec: specs/ap/deliver.md#R62
// spec: specs/ap/deliver.md#R63
#[test]
fn r62_the_pc_push_installs_the_engine_for_both_accounts() {
    // 1. deploy/deliver.json carries the stage account's target and passes the check.
    let live: Value = serde_json::from_str(include_str!("../../../deploy/deliver.json")).unwrap();
    assert_eq!(check_request(&live), (json!({"status": "ok"}), 0));
    assert_eq!(
        live["pc_stage"],
        json!({
            "host": "pc-stage",
            "ssh": "apstage@ap-stages",
            "bin": "/home/apstage/.cargo/bin/ont"
        })
    );

    let setup = |w: &mut W| -> String {
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        let v2 = fake_ont_script(&ec(2));
        std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
        plant_local_ont_installed(w, &ec(2), 2);
        w.pc = Some(pc_target(w));
        sha(&v2)
    };

    // 2. A Lead's call and a timer's call each push the same bytes to both accounts, pc first,
    //    each with its own attempt, request id, record and readback.
    for timer in [false, true] {
        let mut w = W::at_pin();
        let expected_sha = setup(&mut w);
        w.pc_ssh = PcSsh::Local;
        let mut req = if timer { w.timer() } else { w.request() };
        req["pc_stage"] = stage_target(&w);
        let (v, exit) = w.run_with(&req);
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        for (member, host, bin) in [
            ("pc", "pc", "pc-bin/ont"),
            ("pc_stage", "pc-stage", "stage-bin/ont"),
        ] {
            assert_eq!(v[member]["host"], host, "{v}");
            assert_eq!(v[member]["target"], w.p(bin), "{v}");
            assert_eq!(v[member]["result"], "installed", "{v}");
            assert_eq!(v[member]["to"], ec(2), "{v}");
            assert_eq!(v[member]["sha256"], expected_sha, "{v}");
            assert_eq!(sha(&std::fs::read(w.p(bin)).unwrap()), expected_sha);
        }
        assert_ne!(v["pc"]["install"], v["pc_stage"]["install"], "{v}");
        let starts = w.applies("start_install");
        let got: Vec<(Value, Value)> = starts
            .iter()
            .map(|s| (s["request_id"].clone(), s["parameters"]["host"].clone()))
            .collect();
        assert_eq!(
            got,
            [
                (json!(format!("pc.pc.{}.1", ec(2))), oid("host", "pc")),
                (
                    json!(format!("pc.pc-stage.{}.1", ec(2))),
                    oid("host", "pc-stage")
                ),
            ],
            "timer {timer}"
        );
        let logins: Vec<&str> = w
            .calls
            .iter()
            .filter(|(p, _, _)| p == "tailscale")
            .map(|(_, a, _)| a[1].as_str())
            .collect();
        assert!(logins.contains(&"apcheck@ap-checks"), "{logins:?}");
        assert!(logins.contains(&"apstage@ap-stages"), "{logins:?}");
        let first_stage = logins
            .iter()
            .position(|l| *l == "apstage@ap-stages")
            .unwrap();
        assert!(
            logins[first_stage..]
                .iter()
                .all(|l| *l == "apstage@ap-stages"),
            "{logins:?}"
        );
    }

    // 3. A stage account that does not answer is `unreachable` alone: `pc` is installed and the
    //    VPS's end and exit are unchanged.
    let mut w = W::at_pin();
    let expected_sha = setup(&mut w);
    w.pc_ssh = PcSsh::LocalExcept("apstage@ap-stages".into());
    let mut req = w.request();
    req["pc_stage"] = stage_target(&w);
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    assert_eq!(v["pc"]["result"], "installed", "{v}");
    assert_eq!(v["pc"]["sha256"], expected_sha, "{v}");
    assert_eq!(
        (
            &v["pc_stage"]["host"],
            &v["pc_stage"]["result"],
            &v["pc_stage"]["code"]
        ),
        (
            &json!("pc-stage"),
            &json!("unreachable"),
            &json!("pc_unreachable")
        ),
        "{v}"
    );
    assert!(!std::path::Path::new(&w.p("stage-bin/ont")).exists());

    // 4. And a PC checks account that does not answer leaves the stage account's push whole.
    let mut w = W::at_pin();
    let expected_sha = setup(&mut w);
    w.pc_ssh = PcSsh::LocalExcept("apcheck@ap-checks".into());
    let mut req = w.request();
    req["pc_stage"] = stage_target(&w);
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    assert_eq!(v["pc"]["result"], "unreachable", "{v}");
    assert_eq!(v["pc_stage"]["result"], "installed", "{v}");
    assert_eq!(v["pc_stage"]["sha256"], expected_sha, "{v}");

    // 5. Without `pc_stage` the record omits it.
    let mut w = W::at_pin();
    setup(&mut w);
    let (v, _) = w.run();
    assert!(v.get("pc_stage").is_none(), "{v}");
}

// spec: specs/ap/deliver.md#R60
#[test]
fn r60_an_ssh_user_other_than_apcheck_or_apstage_is_refused() {
    let w = W::new();
    // Either account is admitted in either member.
    for member in ["pc", "pc_stage"] {
        for login in ["apcheck@node-1", "apstage@node-1"] {
            let mut r = w.request();
            r[member] = json!({"host": "h", "ssh": login, "bin": "/a/b"});
            assert_eq!(
                check_request(&r),
                (json!({"status": "ok"}), 0),
                "{member} {login}"
            );
        }
    }
    // Any other user, root among them, is refused before any effect.
    for member in ["pc", "pc_stage"] {
        for login in [
            "root@ap-stages",
            "user@ap-stages",
            "apstagex@ap-stages",
            "xapstage@ap-stages",
            "apcheckx@ap-checks",
            "apstage@",
            "apstage@-x",
            "ap-stages",
        ] {
            let mut r = w.request();
            r[member] = json!({"host": "h", "ssh": login, "bin": "/a/b"});
            let (v, exit) = check_request(&r);
            assert_eq!(
                (exit, &v["code"], &v["detail"]["field"]),
                (2, &json!("invalid_input"), &json!(format!("{member}.ssh"))),
                "{member} {login}: {v}"
            );
            assert!(v.get(member).is_none(), "{v}");
            let mut w = W::new();
            let (v, exit) = w.run_with(&r);
            assert_eq!((exit, &v["code"]), (2, &json!("invalid_input")), "{v}");
            assert!(!w.calls.iter().any(|(p, _, _)| p == "tailscale"), "{login}");
        }
    }
    // The stage account's host differs from the PC checks account's.
    let mut r = w.request();
    r["pc"] = json!({"host": "pc", "ssh": "apcheck@ap-checks", "bin": "/a/b"});
    r["pc_stage"] = json!({"host": "pc", "ssh": "apstage@ap-stages", "bin": "/a/c"});
    let (v, exit) = check_request(&r);
    assert_eq!(
        (exit, &v["code"], &v["detail"]["field"]),
        (2, &json!("invalid_input"), &json!("pc_stage.host"))
    );
}

// spec: specs/ap/deliver.md#R60
// spec: specs/ap/deliver.md#R62
#[test]
fn r60_r62_timer_request_inherits_pc_from_policy_without_cloud_or_spoke_state() {
    let policy_json = json!({
        "hosts": {
            "pc": {
                "ssh": "apcheck@ap-checks",
                "work": "/home/apcheck/work/ap-checks",
                "busy_load": 1.0
            },
            "cloud": {
                "ssh": "apcheck@gce-checks",
                "work": "/home/apcheck/work/ap-checks",
                "busy_load": 1.0,
                "start": {
                    "project": "p-1",
                    "zone": "asia-northeast3-a",
                    "instance": "gce-checks"
                }
            }
        }
    });

    // 1. Timer request without `pc` and `cloud` + policy with both hosts: derives `pc` only, does
    // not probe `cloud` (left to `ap check` on wake), and writes no `spoke-state.json`.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let policy_path = w.t.join("policy.json");
    std::fs::write(&policy_path, policy_json.to_string()).unwrap();
    w.policy = Some(policy_path);
    let v2 = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([(255, String::new())]));
    let req = w.timer();
    assert!(req.get("pc").is_none() && req.get("cloud").is_none());
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    assert_eq!(v["pc"]["host"], "pc", "{v}");
    assert_eq!(v["pc"]["target"], "/home/apcheck/.cargo/bin/ont", "{v}");
    assert_eq!(v["pc"]["code"], "pc_unreachable", "{v}");
    assert!(v.get("cloud").is_none(), "{v}");
    assert!(!w.t.join("state/spoke-state.json").exists());
    assert!(!w.calls.iter().any(|(p, _, _)| p == "gcloud"));

    // 2. Same timer request when `pc` answers -> pushes to `hosts.pc.ssh` only.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let policy_path = w.t.join("policy.json");
    std::fs::write(&policy_path, policy_json.to_string()).unwrap();
    w.policy = Some(policy_path);
    let v2 = fake_ont_script(&ec(2));
    std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
    plant_local_ont_installed(&mut w, &ec(2), 2);
    w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([
        (0, "ABSENT\n".into()),
        (0, "RESULT installed ok\n".into()),
    ]));
    let req = w.timer();
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    assert_eq!(v["pc"]["result"], "installed", "{v}");
    assert!(v.get("cloud").is_none(), "{v}");
    let ssh_targets: Vec<&str> = w
        .calls
        .iter()
        .filter(|(p, _, _)| p == "tailscale")
        .filter_map(|(_, a, _)| a.get(1).map(String::as_str))
        .collect();
    assert_eq!(ssh_targets, vec!["apcheck@ap-checks", "apcheck@ap-checks"]);

    // 3. Lead request without the members does NOT implicitly add them from policy.
    let mut w = W::at_pin();
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let policy_path = w.t.join("policy.json");
    std::fs::write(&policy_path, policy_json.to_string()).unwrap();
    w.policy = Some(policy_path);
    let req = w.request();
    let (v, exit) = w.run_with(&req);
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
    assert!(v.get("pc").is_none() && v.get("cloud").is_none(), "{v}");
}

// ---- R75: the pinned tree test, `ap deliver accepts`, and the checked merge ---------------------

fn r75_git(dir: &str, args: &[&str]) -> Output {
    let mut cmd = marked("git");
    cmd.arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid");
    output_locked(&mut cmd).unwrap()
}

fn r75_git_ok(dir: &str, args: &[&str]) -> String {
    let out = r75_git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Runs `ap deliver <extra...>` with an open stdin pipe that is NEVER closed until the child
/// exits, proving `ap deliver accepts` reads no standard input (decision 3) and takes no lock.
fn r75_ap_deliver_no_stdin(extra: &[&str], lock: &str) -> (Value, i32) {
    let mut cmd = marked(env!("CARGO_BIN_EXE_ap"));
    cmd.arg("deliver")
        .args(extra)
        .env("AP_DELIVER_LOCK", lock)
        .env("AP_POLICY_FILE", "/nonexistent/policy.json")
        .env_remove("AP_STORE_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_locked(&mut cmd).unwrap();
    // Hold the write end of stdin open while waiting for the child to exit; if the child tried to
    // read stdin it would block forever.
    let _open_stdin = child.stdin.take().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "ap deliver {extra:?} blocked waiting on stdin"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    drop(_open_stdin);
    let mut stdout = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take().unwrap(), &mut stdout).unwrap();
    let v: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("non-JSON stdout for {extra:?}: {stdout:?} ({e})"));
    (v, status.code().unwrap())
}

// spec: specs/ap/deliver.md#R10
// spec: specs/ap/deliver.md#R75
#[test]
fn r75_tree_function_and_accepts_cli_on_real_scratch_repo() {
    let w = W::new();
    let repo = w.p("r75-repo");
    std::fs::create_dir_all(&repo).unwrap();
    r75_git_ok(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(format!("{repo}/base.txt"), "base\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "root"]);
    let root = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // 1. Regular 1-parent commit -> not_a_merge.
    std::fs::write(format!("{repo}/base.txt"), "base1\n").unwrap();
    r75_git_ok(&repo, &["commit", "-q", "-am", "one-parent"]);
    let one_parent = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // 2. Up-to-date merge (first parent is ancestor of second, tree == second's) -> second_parent.
    r75_git_ok(&repo, &["checkout", "-q", "-b", "up-to-date", "main"]);
    std::fs::write(format!("{repo}/feature.txt"), "f1\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "feature"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge up-to-date",
            "up-to-date",
        ],
    );
    let m_up_to_date = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // 3. Hand-edited up-to-date merge -> differs.
    r75_git_ok(&repo, &["checkout", "-q", "-b", "hand-edit", "main"]);
    std::fs::write(format!("{repo}/feature.txt"), "f2\n").unwrap();
    r75_git_ok(&repo, &["commit", "-q", "-am", "feature2"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(
        &repo,
        &["merge", "-q", "--no-ff", "--no-commit", "hand-edit"],
    );
    std::fs::write(format!("{repo}/sneaky.txt"), "extra\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "merge hand-edit"]);
    let m_hand_edit = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // 4. Machine merge of a moved base -> machine_merge.
    r75_git_ok(&repo, &["checkout", "-q", "-b", "moved-pr", &m_up_to_date]);
    std::fs::write(format!("{repo}/moved-pr.txt"), "pr-side\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "moved pr"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(
        &repo,
        &["merge", "-q", "--no-ff", "-m", "machine merge", "moved-pr"],
    );
    let m_machine = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // 5. Commit whose tree equals its second parent's while first parent is NOT an ancestor of
    // second (decision 2):
    // 5a. Both sides make the exact same edit -> merge-tree gives that tree -> machine_merge.
    let before_same = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(
        &repo,
        &["checkout", "-q", "-b", "same-edit-pr", &before_same],
    );
    std::fs::write(format!("{repo}/same.txt"), "identical\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "same edit pr"]);
    let same_pr = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    std::fs::write(format!("{repo}/same.txt"), "identical\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "same edit main"]);
    r75_git_ok(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge same edit",
            "same-edit-pr",
        ],
    );
    let m_same_tree_clean = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        r75_git_ok(
            &repo,
            &["rev-parse", &format!("{m_same_tree_clean}^{{tree}}")]
        ),
        r75_git_ok(&repo, &["rev-parse", &format!("{same_pr}^{{tree}}")])
    );

    // 5b. Tree equals second parent's by dropping main's change (`-s theirs` simulated via
    // commit-tree) while first parent is NOT an ancestor of second -> differs.
    let before_theirs = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(
        &repo,
        &["checkout", "-q", "-b", "theirs-pr", &before_theirs],
    );
    std::fs::write(format!("{repo}/theirs.txt"), "theirs\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "theirs pr"]);
    let theirs_pr = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    let theirs_tree = r75_git_ok(&repo, &["rev-parse", &format!("{theirs_pr}^{{tree}}")]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    std::fs::write(format!("{repo}/main-only.txt"), "must-keep\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "main only"]);
    let main_only = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    let m_theirs_dropped = r75_git_ok(
        &repo,
        &[
            "commit-tree",
            &theirs_tree,
            "-p",
            &main_only,
            "-p",
            &theirs_pr,
            "-m",
            "dropped first parent",
        ],
    );

    // 6. Conflict resolved by hand -> differs.
    let before_conflict = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(
        &repo,
        &["checkout", "-q", "-b", "conflict-pr", &before_conflict],
    );
    std::fs::write(format!("{repo}/conflict.txt"), "branch\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "conflict branch"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    std::fs::write(format!("{repo}/conflict.txt"), "main\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "conflict main"]);
    let _ = r75_git(&repo, &["merge", "-q", "--no-ff", "conflict-pr"]);
    std::fs::write(format!("{repo}/conflict.txt"), "resolved\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "conflict resolved by hand"]);
    let m_conflict = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // 7. Merge of unrelated histories (no merge base -> decision 4) -> differs.
    r75_git_ok(&repo, &["checkout", "-q", "--orphan", "unrelated"]);
    r75_git_ok(&repo, &["rm", "-rf", "-q", "."]);
    std::fs::write(format!("{repo}/orphan.txt"), "orphan\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "orphan commit"]);
    let orphan = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "--allow-unrelated-histories",
            "-m",
            "merge unrelated",
            &orphan,
        ],
    );
    let m_unrelated = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // 8. Octopus merge (3 parents) -> not_a_merge.
    let base_oct = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(&repo, &["checkout", "-q", "-b", "oct-a", &base_oct]);
    std::fs::write(format!("{repo}/oct-a.txt"), "a\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "oct a"]);
    r75_git_ok(&repo, &["checkout", "-q", "-b", "oct-b", &base_oct]);
    std::fs::write(format!("{repo}/oct-b.txt"), "b\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "oct b"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(
        &repo,
        &["merge", "-q", "--no-ff", "-m", "octopus", "oct-a", "oct-b"],
    );
    let m_octopus = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    assert_eq!(
        r75_git_ok(&repo, &["rev-list", "--parents", "-n", "1", &m_octopus])
            .split_whitespace()
            .count(),
        4
    );

    let blob_id = r75_git_ok(&repo, &["rev-parse", "HEAD:base.txt"]);
    let tree_id = r75_git_ok(&repo, &["rev-parse", "HEAD^{tree}"]);
    let missing = "0".repeat(40);

    // Hold the deliver lock exclusively while testing the CLI: `accepts` takes no lock.
    let lock = w.p("accepts.lock");
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock)
        .unwrap();
    rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::LockExclusive).unwrap();

    let cases: &[(&str, &str, ap::accept::Tree, i32)] = &[
        (&repo, &m_up_to_date, ap::accept::Tree::SecondParent, 0),
        (&repo, &m_machine, ap::accept::Tree::MachineMerge, 0),
        (&repo, &m_same_tree_clean, ap::accept::Tree::MachineMerge, 0),
        (&repo, &m_theirs_dropped, ap::accept::Tree::Differs, 1),
        (&repo, &m_hand_edit, ap::accept::Tree::Differs, 1),
        (&repo, &m_conflict, ap::accept::Tree::Differs, 1),
        (&repo, &m_unrelated, ap::accept::Tree::Differs, 1),
        (&repo, &root, ap::accept::Tree::NotAMerge, 1),
        (&repo, &one_parent, ap::accept::Tree::NotAMerge, 1),
        (&repo, &m_octopus, ap::accept::Tree::NotAMerge, 1),
        (&repo, &missing, ap::accept::Tree::Unreadable, 2),
        (&repo, &blob_id, ap::accept::Tree::Unreadable, 2),
        (&repo, &tree_id, ap::accept::Tree::Unreadable, 2),
        (
            "/no/such/clone/r75",
            &m_up_to_date,
            ap::accept::Tree::Unreadable,
            2,
        ),
    ];
    for &(dir, commit, want_tree, want_exit) in cases {
        assert_eq!(
            ap::accept::tree(&mut LockedHost, dir, commit),
            want_tree,
            "accept::tree({dir}, {commit})"
        );
        let (v, exit) = accepts_request(&mut LockedHost, dir, commit);
        assert_eq!(
            (v, exit),
            (
                json!({"commit": commit, "tree": want_tree.as_str()}),
                want_exit as u8
            ),
            "accepts_request({dir}, {commit})"
        );
        let (cli_v, cli_exit) =
            r75_ap_deliver_no_stdin(&["accepts", "--clone", dir, commit], &lock);
        assert_eq!(
            (cli_v, cli_exit),
            (
                json!({"commit": commit, "tree": want_tree.as_str()}),
                want_exit
            ),
            "CLI ap deliver accepts({dir}, {commit})"
        );
    }

    // Ref resolution (`HEAD` is m_octopus -> resolved 40-hex commit, not_a_merge, exit 1).
    let (v, exit) = r75_ap_deliver_no_stdin(&["accepts", "--clone", &repo, "HEAD"], &lock);
    assert_eq!(
        (v, exit),
        (json!({"commit": m_octopus, "tree": "not_a_merge"}), 1)
    );

    // Malformed `accepts` CLI arguments: exit 2, invalid_input field `args`, no stdin read.
    for bad in [
        &["accepts"][..],
        &["accepts", "--clone", &repo][..],
        &["accepts", "--clone", &repo, &m_up_to_date, "extra"][..],
        &["accepts", "--dir", &repo, &m_up_to_date][..],
    ] {
        let (v, exit) = r75_ap_deliver_no_stdin(bad, &lock);
        assert_eq!(exit, 2, "{bad:?}");
        assert_eq!(v["code"], "invalid_input", "{bad:?}: {v}");
        assert_eq!(v["detail"], json!({"field": "args"}), "{bad:?}: {v}");
    }
    drop(lock_file);
}

// spec: specs/ap/deliver.md#R75
#[test]
fn r75_local_git_config_and_replace_objects_cannot_change_merge_tree() {
    let w = W::new();
    let repo = w.p("r75-config");
    std::fs::create_dir_all(&repo).unwrap();
    r75_git_ok(&repo, &["init", "-q", "-b", "main"]);
    // Several files with enough lines for Git rename detection so merge.renames=false or
    // merge.renameLimit=1 changes an unpinned merge-tree outcome.
    for i in 0..4 {
        let mut body = String::new();
        for line in 0..20 {
            body.push_str(&format!("file {i} line {line} content\n"));
        }
        std::fs::write(format!("{repo}/f{i}.txt"), body).unwrap();
    }
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "base"]);
    let base = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Branch renames all 4 files (exceeding renameLimit=1).
    r75_git_ok(&repo, &["checkout", "-q", "-b", "rename-pr", &base]);
    for i in 0..4 {
        r75_git_ok(&repo, &["mv", &format!("f{i}.txt"), &format!("g{i}.txt")]);
    }
    r75_git_ok(&repo, &["commit", "-q", "-m", "rename files"]);
    let pr = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Main edits f0.txt and f3.txt.
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    let mut edited = std::fs::read_to_string(format!("{repo}/f0.txt")).unwrap();
    edited.push_str("added on main\n");
    std::fs::write(format!("{repo}/f0.txt"), edited).unwrap();
    r75_git_ok(&repo, &["commit", "-q", "-am", "edit f0 on main"]);
    let main_tip = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Build the clean machine merge in the clone before poisoning local config; verify
    // `accept::merge_tree` computes the same tree id without writing into the clone's objects.
    r75_git_ok(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge pull request #1 from o/rename-pr",
            "rename-pr",
        ],
    );
    let merge_commit = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    let merge_tree_id = r75_git_ok(&repo, &["rev-parse", &format!("{merge_commit}^{{tree}}")]);
    assert_eq!(
        ap::accept::merge_tree(&mut LockedHost, &repo, &main_tip, &pr),
        ap::accept::MergeTree::Tree(merge_tree_id)
    );

    // Poison local clone configuration with every conflicting setting.
    for (k, v) in [
        ("merge.renames", "false"),
        ("merge.renameLimit", "1"),
        ("diff.renameLimit", "1"),
        ("merge.directoryRenames", "true"),
        ("merge.renormalize", "true"),
        ("core.autocrlf", "true"),
        ("diff.algorithm", "patience"),
    ] {
        r75_git_ok(&repo, &["config", k, v]);
    }

    // Add a replace ref for `merge_commit` pointing at `base` to prove `--no-replace-objects`.
    r75_git_ok(&repo, &["replace", &merge_commit, &base]);

    // Recording wrapper over Host to assert `/usr/bin/env -i`, `GIT_DIR=<temp>`, `-C <temp>`,
    // `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_SYSTEM=/dev/null`, `GIT_CONFIG_NOSYSTEM=1`,
    // `GIT_ATTR_NOSYSTEM=1`, `--no-replace-objects`, all 9 pinned `-c` flags on `merge-tree`,
    // and cleanup of the temporary bare repository on return.
    struct EnvCheck {
        seen_calls: Vec<(String, Vec<String>)>,
        temp_dirs: Vec<String>,
    }
    impl System for EnvCheck {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            self.seen_calls.push((program.to_owned(), args.to_vec()));
            if let Some(dir) = args.iter().find_map(|a| a.strip_prefix("GIT_DIR="))
                && !self.temp_dirs.iter().any(|d| d == dir)
            {
                self.temp_dirs.push(dir.to_owned());
            }
            call_locked(program, args, input)
        }
    }
    let mut env_check = EnvCheck {
        seen_calls: vec![],
        temp_dirs: vec![],
    };
    assert_eq!(
        ap::accept::tree(&mut env_check, &repo, &merge_commit),
        ap::accept::Tree::MachineMerge
    );
    assert!(
        env_check.seen_calls.len() >= 5,
        "{:?}",
        env_check.seen_calls
    );
    assert_eq!(env_check.temp_dirs.len(), 1, "{:?}", env_check.temp_dirs);
    for dir in &env_check.temp_dirs {
        assert!(
            !std::path::Path::new(dir).exists(),
            "temporary bare repo was not removed: {dir}"
        );
    }
    for (program, argv) in &env_check.seen_calls {
        assert_eq!(program, "/usr/bin/env", "{argv:?}");
        assert_eq!(argv.first().map(String::as_str), Some("-i"), "{argv:?}");
        assert!(
            argv.iter().any(|a| a == "--no-replace-objects"),
            "missing --no-replace-objects in {argv:?}"
        );
        for required in [
            "GIT_CONFIG_GLOBAL=/dev/null",
            "GIT_CONFIG_SYSTEM=/dev/null",
            "GIT_CONFIG_NOSYSTEM=1",
            "GIT_ATTR_NOSYSTEM=1",
        ] {
            assert!(
                argv.iter().any(|a| a == required),
                "missing {required} in {argv:?}"
            );
        }
    }
    let mt_argv = env_check
        .seen_calls
        .iter()
        .find(|(_, argv)| argv.iter().any(|a| a == "merge-tree"))
        .map(|(_, argv)| argv)
        .expect("expected a merge-tree call");
    let temp = &env_check.temp_dirs[0];
    assert!(
        mt_argv.iter().any(|a| a == &format!("GIT_DIR={temp}")),
        "missing GIT_DIR=<temp> in {mt_argv:?}"
    );
    assert!(
        mt_argv.windows(2).any(|w| w[0] == "-C" && w[1] == *temp),
        "missing -C <temp> in {mt_argv:?}"
    );
    for setting in [
        "merge.renames=true",
        "merge.renameLimit=0",
        "diff.renameLimit=0",
        "merge.directoryRenames=false",
        "merge.renormalize=false",
        "core.autocrlf=false",
        "diff.algorithm=myers",
        "merge.default=text",
        "core.attributesFile=/dev/null",
    ] {
        assert!(
            mt_argv.windows(2).any(|w| w[0] == "-c" && w[1] == setting),
            "missing -c {setting} in {mt_argv:?}"
        );
    }
}

/// Recursively lists every path under `<repo>/.git/objects` (relative, sorted), to prove
/// `accept::tree` never writes into the caller clone's object directory.
fn r75_list_objects(repo: &str) -> Vec<String> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.push(rel);
            if path.is_dir() {
                walk(root, &path, out);
            }
        }
    }
    let root = PathBuf::from(repo).join(".git/objects");
    let mut out = vec![];
    walk(&root, &root, &mut out);
    out.sort();
    out
}

// spec: specs/ap/deliver.md#R75
#[test]
fn r75_decision7_isolation_temp_bare_repo_and_positive_control() {
    // Repository of look 2: base `seq 1 30`; main edits lines 1 and 30; side edits line 15;
    // side2 edits line 30; M1 = `git merge --no-ff side` (clean machine merge); M2 = conflicting
    // merge of side2 resolved by hand to the union result (line 30 -> `X\nB`).
    let w = W::new();
    let repo = w.p("r75-look2");
    std::fs::create_dir_all(&repo).unwrap();
    r75_git_ok(&repo, &["init", "-q", "-b", "main"]);
    let base_lines: Vec<String> = (1..=30).map(|i| i.to_string()).collect();
    let write_lines = |lines: &[String]| {
        let mut s = lines.join("\n");
        s.push('\n');
        std::fs::write(format!("{repo}/f.txt"), s).unwrap();
    };
    write_lines(&base_lines);
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "base"]);
    let base = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // `side`: edits line 15.
    r75_git_ok(&repo, &["checkout", "-q", "-b", "side", &base]);
    let mut side_lines = base_lines.clone();
    side_lines[14] = "SIDE".into();
    write_lines(&side_lines);
    r75_git_ok(&repo, &["commit", "-q", "-am", "side"]);

    // `side2`: edits line 30 to B.
    r75_git_ok(&repo, &["checkout", "-q", "-b", "side2", &base]);
    let mut side2_lines = base_lines.clone();
    side2_lines[29] = "B".into();
    write_lines(&side2_lines);
    r75_git_ok(&repo, &["commit", "-q", "-am", "side2"]);
    let side2 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // `main`: edits lines 1 (A) and 30 (X), then M1 = clean merge of `side`.
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    let mut main_lines = base_lines.clone();
    main_lines[0] = "A".into();
    main_lines[29] = "X".into();
    write_lines(&main_lines);
    r75_git_ok(&repo, &["commit", "-q", "-am", "main"]);
    r75_git_ok(&repo, &["merge", "-q", "--no-ff", "-m", "M1", "side"]);
    let m1 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // M2: conflicting merge of `side2` onto `M1`, resolved by hand to the union result (`X\nB`).
    let conflict_out = r75_git(&repo, &["merge", "-q", "--no-ff", "side2"]);
    assert!(!conflict_out.status.success(), "expected conflict on M2");
    let mut m2_lines = base_lines.clone();
    m2_lines[0] = "A".into();
    m2_lines[14] = "SIDE".into();
    m2_lines[29] = "X\nB".into();
    write_lines(&m2_lines);
    r75_git_ok(&repo, &["add", "f.txt"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "M2 resolved by hand"]);
    let m2 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    let m2_tree = r75_git_ok(&repo, &["rev-parse", &format!("{m2}^{{tree}}")]);

    let union_attrs = w.p("union.attrs");
    std::fs::write(&union_attrs, "* merge=union\n").unwrap();

    // Positive control: outside `accept.rs`, passing `* merge=union` via `core.attributesFile`
    // (or `merge.default=union`) makes `git merge-tree --write-tree` exit 0 with M2's exact tree,
    // proving the setup leaks when not isolated.
    for extra in [
        vec![
            "-c".to_owned(),
            format!("core.attributesFile={union_attrs}"),
        ],
        vec!["-c".to_owned(), "merge.default=union".to_owned()],
    ] {
        let mut cmd = marked("git");
        cmd.arg("-C")
            .arg(&repo)
            .args(&extra)
            .args(["merge-tree", "--write-tree", &m1, &side2]);
        let out = output_locked(&mut cmd).unwrap();
        assert!(
            out.status.success(),
            "positive control {extra:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let got_tree = String::from_utf8(out.stdout).unwrap().trim().to_owned();
        assert_eq!(
            got_tree, m2_tree,
            "positive control {extra:?} should reproduce M2's union tree"
        );
    }

    // Wrapper recording every temp bare repo created by `accept::tree` to verify cleanup.
    struct TempRecorder {
        temps: Vec<String>,
    }
    impl System for TempRecorder {
        fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
            if let Some(dir) = args.iter().find_map(|a| a.strip_prefix("GIT_DIR="))
                && !self.temps.iter().any(|d| d == dir)
            {
                self.temps.push(dir.to_owned());
            }
            call_locked(program, args, input)
        }
    }
    let assert_m1_m2 = |label: &str| {
        let before = r75_list_objects(&repo);
        let mut rec = TempRecorder { temps: vec![] };
        assert_eq!(
            ap::accept::tree(&mut rec, &repo, &m1),
            ap::accept::Tree::MachineMerge,
            "{label}: M1"
        );
        assert_eq!(
            ap::accept::tree(&mut rec, &repo, &m2),
            ap::accept::Tree::Differs,
            "{label}: M2"
        );
        assert_eq!(rec.temps.len(), 2, "{label}: expected 2 temp repos");
        for dir in &rec.temps {
            assert!(
                !std::path::Path::new(dir).exists(),
                "{label}: temp bare repo leaked: {dir}"
            );
        }
        assert_eq!(
            r75_list_objects(&repo),
            before,
            "{label}: clone object directory changed"
        );
    };

    // 1. Clean clone.
    assert_m1_m2("clean");

    // 2. Local config: merge.default=union (plus merge.text.driver=true).
    r75_git_ok(&repo, &["config", "merge.default", "union"]);
    r75_git_ok(&repo, &["config", "merge.text.driver", "true"]);
    assert_m1_m2("local merge.default=union + merge.text.driver=true");
    r75_git_ok(&repo, &["config", "--unset", "merge.text.driver"]);

    // 3. Local config: merge.default=binary.
    r75_git_ok(&repo, &["config", "merge.default", "binary"]);
    assert_m1_m2("local merge.default=binary");
    r75_git_ok(&repo, &["config", "--unset", "merge.default"]);

    // 4. Local config: core.attributesFile -> `* merge=union`.
    r75_git_ok(&repo, &["config", "core.attributesFile", &union_attrs]);
    assert_m1_m2("local core.attributesFile=* merge=union");
    r75_git_ok(&repo, &["config", "--unset", "core.attributesFile"]);

    // 5. `.git/info/attributes` holding `* merge=binary`, then `* merge=union`.
    let info_attrs = format!("{repo}/.git/info/attributes");
    std::fs::write(&info_attrs, "* merge=binary\n").unwrap();
    assert_m1_m2("info/attributes=* merge=binary");
    std::fs::write(&info_attrs, "* merge=union\n").unwrap();
    assert_m1_m2("info/attributes=* merge=union");
    std::fs::remove_file(&info_attrs).unwrap();

    // 6. Call made from INSIDE the clone's working tree holding `.gitattributes` of
    // `* merge=union`, with poisoned caller `GIT_*` environment variables.
    std::fs::write(format!("{repo}/.gitattributes"), "* merge=union\n").unwrap();
    let before = r75_list_objects(&repo);
    for (commit, want_tree, want_exit) in [(&m2, "differs", 1), (&m1, "machine_merge", 0)] {
        let mut cmd = marked(env!("CARGO_BIN_EXE_ap"));
        cmd.current_dir(&repo)
            .args(["deliver", "accepts", "--clone", &repo, commit])
            .env("GIT_DIR", "/nonexistent/poison-git-dir")
            .env("GIT_WORK_TREE", &repo)
            .env("GIT_CONFIG_PARAMETERS", "'merge.default=union'")
            .env("GIT_CONFIG_GLOBAL", &union_attrs)
            .env("GIT_ATTR_NOSYSTEM", "0");
        let out = output_locked(&mut cmd).unwrap();
        assert_eq!(
            out.status.code(),
            Some(want_exit),
            "cwd-inside-repo {commit}: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v, json!({"commit": commit, "tree": want_tree}));
    }
    assert_eq!(
        r75_list_objects(&repo),
        before,
        "cwd-inside-repo: clone object directory changed"
    );
}

// spec: specs/ap/deliver.md#R75
#[test]
fn r75_fake_git_decision4_exits_1_and_128() {
    // 1. `merge-base` exit 1 (no output: unrelated histories) -> Differs (accepts exit 1,
    //    `ap deliver` records `tree_differs`).
    let mut w = W::new();
    let clone = w.p("state/r");
    w.merge_base_reply.insert((c(0), h(1)), (1, String::new()));
    assert_eq!(
        ap::accept::tree(&mut w, &clone, &c(1)),
        ap::accept::Tree::Differs
    );
    assert_eq!(
        accepts_request(&mut w, &clone, &c(1)),
        (json!({"commit": c(1), "tree": "differs"}), 1)
    );
    not_accepted(&mut w, &c(1), "tree_differs");

    // 2. `merge-base` exit 128 (missing object) -> Unreadable (accepts exit 2,
    //    `ap deliver` records `tree_differs`).
    let mut w = W::new();
    let clone = w.p("state/r");
    w.merge_base_reply
        .insert((c(0), h(1)), (128, String::new()));
    assert_eq!(
        ap::accept::tree(&mut w, &clone, &c(1)),
        ap::accept::Tree::Unreadable
    );
    assert_eq!(
        accepts_request(&mut w, &clone, &c(1)),
        (json!({"commit": c(1), "tree": "unreadable"}), 2)
    );
    not_accepted(&mut w, &c(1), "tree_differs");

    // 3. `merge-base` returns an older base commit -> `merge-tree` runs:
    //    - exit 1 (conflict) -> Differs (exit 1, deliver `tree_differs`)
    //    - exit 128 (missing object) -> Unreadable (exit 2, deliver `tree_differs`)
    //    - exit 0 matching `c(1)`'s tree -> MachineMerge (exit 0)
    let older_base = other();
    for (mt_exit, mt_out, want_tree, want_accepts_exit) in [
        (1, String::new(), ap::accept::Tree::Differs, 1u8),
        (128, String::new(), ap::accept::Tree::Unreadable, 2u8),
        (
            0,
            format!("{}\n", tree(1)),
            ap::accept::Tree::MachineMerge,
            0u8,
        ),
    ] {
        let mut w = W::new();
        let clone = w.p("state/r");
        w.merge_base_reply
            .insert((c(0), h(1)), (0, format!("{older_base}\n")));
        w.merge_tree_reply.insert((c(0), h(1)), (mt_exit, mt_out));
        assert_eq!(ap::accept::tree(&mut w, &clone, &c(1)), want_tree);
        assert_eq!(
            accepts_request(&mut w, &clone, &c(1)),
            (
                json!({"commit": c(1), "tree": want_tree.as_str()}),
                want_accepts_exit
            )
        );
        if want_tree != ap::accept::Tree::MachineMerge {
            not_accepted(&mut w, &c(1), "tree_differs");
        }
    }
}

// spec: specs/ap/deliver.md#R25
// spec: specs/ap/deliver.md#R75
#[test]
fn r75_deliver_accepts_machine_merge_only_with_checked_merge_and_review() {
    // Build a real scratch repository with:
    //   c0 (base) -> m1 (up-to-date merge) -> m2 (machine merge of moved base) -> m3 (up-to-date merge)
    // and separate branches for a hand-edited merge and a conflict-resolved merge.
    let scratch = W::new();
    let repo = scratch.p("real-deliver-repo");
    std::fs::create_dir_all(&repo).unwrap();
    r75_git_ok(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(format!("{repo}/a.txt"), "base\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "c0"]);
    let c0 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Branch pr2 from c0 before main moves.
    r75_git_ok(&repo, &["checkout", "-q", "-b", "pr2", &c0]);
    std::fs::write(format!("{repo}/pr2.txt"), "pr2\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "pr2"]);
    let h2 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Main advances with m1 (up-to-date merge).
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(&repo, &["checkout", "-q", "-b", "pr1", "main"]);
    std::fs::write(format!("{repo}/pr1.txt"), "pr1\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "pr1"]);
    let h1 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(&repo, &["merge", "-q", "--no-ff", "-m", "merge pr1", "pr1"]);
    let m1 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Machine merge m2 of pr2 onto moved main m1.
    r75_git_ok(&repo, &["merge", "-q", "--no-ff", "-m", "merge pr2", "pr2"]);
    let m2 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Later accepted up-to-date merge m3 on top of m2.
    r75_git_ok(&repo, &["checkout", "-q", "-b", "pr3", "main"]);
    std::fs::write(format!("{repo}/pr3.txt"), "pr3\n").unwrap();
    r75_git_ok(&repo, &["add", "-A"]);
    r75_git_ok(&repo, &["commit", "-q", "-m", "pr3"]);
    let h3 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);
    r75_git_ok(&repo, &["checkout", "-q", "main"]);
    r75_git_ok(&repo, &["merge", "-q", "--no-ff", "-m", "merge pr3", "pr3"]);
    let m3 = r75_git_ok(&repo, &["rev-parse", "HEAD"]);

    // Helper: construct a W wired to the real scratch repo up to `chain_commits`.
    let make_world = |commits: &[(&str, Vec<&str>)], heads_list: &[(&str, &str)]| -> W {
        let mut w = W::new();
        w.chain = commits
            .iter()
            .map(|(id, ps)| Commit {
                id: (*id).to_owned(),
                parents: ps.iter().map(|p| (*p).to_owned()).collect(),
                tree: r75_git_ok(&repo, &["rev-parse", &format!("{id}^{{tree}}")]),
            })
            .collect();
        w.heads.clear();
        for (hid, _) in heads_list {
            w.heads.insert(
                (*hid).to_owned(),
                r75_git_ok(&repo, &["rev-parse", &format!("{hid}^{{tree}}")]),
            );
        }
        let installed = commits[0].0.to_owned();
        let tip = commits.last().unwrap().0.to_owned();
        w.file = Some(installed.clone());
        w.tree = Some(installed.clone());
        w.bytes = binary(&installed);
        w.reviews.clear();
        for (idx, (hid, repo_name)) in heads_list.iter().enumerate() {
            let key = format!("rv-r75-{idx}");
            let report = w.p(&format!("reports/{key}.md"));
            let bytes = format!("Verdict: accept\n{hid}\n");
            std::fs::write(&report, &bytes).unwrap();
            w.reviews.push(json!({
                "id": oid("review", &key),
                "kind": "packet",
                "head": hid,
                "status": "closed",
                "verdict": "accept",
                "repository": repo_name,
                "report": report,
                "report_sha256": sha(bytes.as_bytes()),
                "closed_at": format!("2026-11-13T00:00:{idx:02}Z"),
            }));
        }
        let tarball = w.tarball();
        w.inst = BTreeMap::from([
            ("ap", installer(Some(&tip), None, 0, "", "")),
            (
                "content",
                installer(
                    None,
                    Some(&tip),
                    0,
                    &format!("installed {tip} files=2 paths=2 backup={tarball}\n"),
                    "",
                ),
            ),
        ]);
        let clone_path = w.p("state/r");
        w.real_accept.insert(clone_path, repo.clone());
        w
    };

    // 1. Up-to-date merge m1 alone: accepted WITHOUT querying `merge` objects in step 6 (R75);
    // only R76's post-install landed-merge scan queries `merge`.
    let mut w = make_world(&[(&c0, vec![]), (&m1, vec![&c0, &h1])], &[(&h1, "o/r")]);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert!(
        w.searches().iter().all(|q| q["object_type"] != "merge"
            || !q["where"]["all"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["eq"][0] == "merged_commit")),
        "up-to-date merge must not query checked_merge in step 6: {:?}",
        w.searches()
    );

    // 2. Machine merge m2 WITHOUT checked merge object -> refused `no_checked_merge`.
    let mut w = make_world(
        &[(&c0, vec![]), (&m1, vec![&c0, &h1]), (&m2, vec![&m1, &h2])],
        &[(&h1, "o/r"), (&h2, "o/r")],
    );
    let (v, exit) = w.run();
    refused(&w, &v, exit, "not_accepted");
    assert_eq!(
        v["detail"],
        json!({"commit": m2, "why": "no_checked_merge"})
    );

    // 3. Machine merge m2 WITH non-qualifying merge objects -> still `no_checked_merge`.
    w.merge_row("started", "landed", &m2, "success", "o/r");
    w.merge_row("closed", "landed", &m2, "failure", "o/r");
    w.merge_row("closed", "check_failed", &m2, "success", "o/r");
    w.merge_row("closed", "landed", &m2, "success", "other/repo");
    let (v, exit) = w.run();
    refused(&w, &v, exit, "not_accepted");
    assert_eq!(
        v["detail"],
        json!({"commit": m2, "why": "no_checked_merge"})
    );

    // 4. Break-glass machine merge m2 at the tip is NEVER exempted by `past` (R25, R75).
    let mut req = w.request();
    req["past"] = json!([m2]);
    let (v, exit) = w.run_with(&req);
    refused(&w, &v, exit, "not_accepted");
    assert_eq!(
        v["detail"],
        json!({"commit": m2, "why": "no_checked_merge"})
    );

    // 5. Machine merge m2 WITHOUT accepting review (even with checked merge object) ->
    // `no_accepting_review`.
    let mut w = make_world(
        &[(&c0, vec![]), (&m1, vec![&c0, &h1]), (&m2, vec![&m1, &h2])],
        &[(&h1, "o/r")],
    );
    w.merge_row("closed", "landed", &m2, "success", "o/r");
    let (v, exit) = w.run();
    refused(&w, &v, exit, "not_accepted");
    assert_eq!(
        v["detail"],
        json!({"commit": m2, "why": "no_accepting_review"})
    );

    // 6. Machine merge m2 WITH review AND valid checked merge object -> installed, and the CI gate
    // passes on the same record without a call of GitHub (R83).
    let mut w = make_world(
        &[(&c0, vec![]), (&m1, vec![&c0, &h1]), (&m2, vec![&m1, &h2])],
        &[(&h1, "o/r"), (&h2, "o/r")],
    );
    w.merge_row("closed", "landed", &m2, "success", "o/r");
    let mut req = w.request();
    req["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["ci_gate"]["source"], "merge", "{v}");
    assert!(w.gh_calls.is_empty());

    // 7. Once a later accepted merge m3 is the tip, `past` steps over an un-checked machine merge
    // m2 (design record 2.4).
    let mut w = make_world(
        &[
            (&c0, vec![]),
            (&m1, vec![&c0, &h1]),
            (&m2, vec![&m1, &h2]),
            (&m3, vec![&m2, &h3]),
        ],
        &[(&h1, "o/r"), (&h2, "o/r"), (&h3, "o/r")],
    );
    let mut req = w.request();
    req["past"] = json!([m2]);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");

    // 8. Unreadable tree in `ap deliver` records `tree_differs` (decision 4).
    let mut w = W::new();
    w.unreadable_accept = Some(c(1));
    not_accepted(&mut w, &c(1), "tree_differs");
}

// spec: specs/ap/deliver.md#R35
// spec: specs/ap/deliver.md#R76
#[test]
fn r76_marks_landed_merges_on_installed_and_current_and_counts_unrecorded() {
    let wall = std::time::UNIX_EPOCH
        + std::time::Duration::from_secs(ap::run::parse_rfc3339("2026-11-14T12:10:00Z").unwrap());

    // 1. Pair install c(0) -> c(3): c(1) has no merge object (unrecorded), c(2) and c(3) are
    // unmarked landed merges, and another landed merge at other() is not on the chain.
    let mut w = W::with(3);
    w.wall_override = Some(wall);
    let m2 = w.merge_row("closed", "landed", &c(2), "reused", "o/r");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:05:00Z"); // 300s ago
    let m3 = w.merge_row("closed", "landed", &c(3), "success", "o/r");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:08:00Z"); // 120s ago
    let m_other = w.merge_row("closed", "landed", &other(), "reused", "o/r");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:09:00Z");

    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        v["merges"],
        json!({"marked": 2, "already": 0, "unrecorded": 1, "failed": 0, "error": null})
    );
    let marks = w.applies("mark_merge_installed");
    assert_eq!(marks.len(), 2, "{marks:?}");
    let inst_id = oid("install", &format!("act-ap.{}.1", c(3)));
    // Marked oldest-first (m2 then m3), both naming the closed pair install object.
    assert_eq!(marks[0]["parameters"]["merge"], m2);
    assert_eq!(marks[0]["parameters"]["install"], inst_id);
    assert_eq!(marks[0]["parameters"]["install_seconds"], 300);
    assert_eq!(marks[1]["parameters"]["merge"], m3);
    assert_eq!(marks[1]["parameters"]["install"], inst_id);
    assert_eq!(marks[1]["parameters"]["install_seconds"], 120);
    // Uninstalled merge at other() was NOT marked.
    let other_row = w.merges.iter().find(|m| m["id"] == m_other).unwrap();
    assert!(other_row["installed_at"].is_null());

    // 2. `current` run at c(3) with an unmarked older merge at c(1), c(2) unrecorded (no merge object),
    // and c(3) already marked: walks ONLY from oldest unmarked merge c(1) to c(3), marks c(1) WITHOUT
    // an install object, and counts c(2) as unrecorded (1).
    let mut w = W::with(3);
    w.wall_override = Some(wall);
    (w.file, w.tree, w.bytes) = (Some(c(3)), Some(c(3)), binary(&c(3)));
    let m1 = w.merge_row("closed", "landed", &c(1), "reused", "o/r");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:00:00Z"); // 600s ago
    let _m3_done = w.merge_row("closed", "landed", &c(3), "success", "o/r");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:08:00Z");
    w.merges.last_mut().unwrap()["installed_at"] = json!("2026-11-14T12:09:00Z");

    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(
        v["merges"],
        json!({"marked": 1, "already": 0, "unrecorded": 1, "failed": 0, "error": null})
    );
    let marks = w.applies("mark_merge_installed");
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["parameters"]["merge"], m1);
    assert!(marks[0]["parameters"].get("install").is_none());
    assert_eq!(marks[0]["parameters"]["install_seconds"], 600);

    // 3. `merge_not_landed` refusal (marked meanwhile) counts in `already`, NOT `failed`.
    let mut w = W::with(2);
    w.wall_override = Some(wall);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.merge_row("closed", "landed", &c(2), "reused", "o/r");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:09:00Z");
    w.mark_merge_reply = Some(json!({
        "status": "refused",
        "code": "submission_criteria",
        "failed": ["merge_not_landed"]
    }));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(
        v["merges"],
        json!({"marked": 0, "already": 1, "unrecorded": 0, "failed": 0, "error": null})
    );

    // 4. Other refusal/failure reports in `merges.failed` + `merges.error` and changes NO end/code/exit.
    let mut w = W::with(2);
    w.wall_override = Some(wall);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    w.merge_row("closed", "landed", &c(2), "reused", "o/r");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:09:00Z");
    w.mark_merge_reply = Some(json!({
        "status": "refused",
        "code": "submission_criteria",
        "failed": ["install_not_closed"]
    }));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(
        v["merges"],
        json!({"marked": 0, "already": 0, "unrecorded": 0, "failed": 1, "error": "install_not_closed"})
    );

    // 5. Refused run leaves `merges` null and calls no `mark_merge_installed`.
    let mut w = W::new();
    w.build_busy = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("refused", "build_busy"), 2));
    assert!(v["merges"].is_null());
    assert!(w.applies("mark_merge_installed").is_empty());
}

// spec: specs/ap/deliver.md#R76
#[test]
fn r76_marks_checkout_repository_merges_without_install_object() {
    let wall = std::time::UNIX_EPOCH
        + std::time::Duration::from_secs(ap::run::parse_rfc3339("2026-11-14T12:10:00Z").unwrap());
    let mut w = W::new();
    w.wall_override = Some(wall);
    w.real_git = true;
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));

    // Build a real bare remote + checkout for `o/other` with 3 commits: b0 -> b1 (unrecorded) -> b2 (landed merge),
    // with checkout starting at b0 so `ap deliver` fast-forwards it to b2.
    let remote = w.p("remotes/o/other.git");
    std::fs::create_dir_all(&remote).unwrap();
    r75_git_ok(&remote, &["init", "-q", "--bare", "-b", "main"]);
    let work = w.p("work-other");
    std::fs::create_dir_all(&work).unwrap();
    r75_git_ok(&work, &["init", "-q", "-b", "main"]);
    r75_git_ok(&work, &["remote", "add", "origin", &remote]);
    std::fs::write(format!("{work}/f.txt"), "0\n").unwrap();
    r75_git_ok(&work, &["add", "-A"]);
    r75_git_ok(&work, &["commit", "-q", "-m", "b0"]);
    let b0 = r75_git_ok(&work, &["rev-parse", "HEAD"]);
    r75_git_ok(&work, &["push", "-q", "origin", "main"]);

    // Checkout cloned at b0.
    let co_dir = w.p("checkouts/other");
    r75_git_ok(&w.p(""), &["clone", "-q", &remote, &co_dir]);
    assert_eq!(r75_git_ok(&co_dir, &["rev-parse", "HEAD"]), b0);

    // Advance remote with b1 (unrecorded) and b2 (landed merge).
    std::fs::write(format!("{work}/f.txt"), "1\n").unwrap();
    r75_git_ok(&work, &["add", "-A"]);
    r75_git_ok(&work, &["commit", "-q", "-m", "b1"]);
    std::fs::write(format!("{work}/f.txt"), "2\n").unwrap();
    r75_git_ok(&work, &["add", "-A"]);
    r75_git_ok(&work, &["commit", "-q", "-m", "b2"]);
    let b2 = r75_git_ok(&work, &["rev-parse", "HEAD"]);
    r75_git_ok(&work, &["push", "-q", "origin", "main"]);

    // Register unmarked landed merge for `o/other` at b2.
    let m_other = w.merge_row("closed", "landed", &b2, "success", "o/other");
    w.merges.last_mut().unwrap()["closed_at"] = json!("2026-11-14T12:07:00Z"); // 180s ago

    let mut req = w.request();
    req["checkouts"] = json!([co_dir]);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(v["checkouts"][0]["result"], "forwarded", "{v}");
    assert_eq!(
        v["merges"],
        json!({"marked": 1, "already": 0, "unrecorded": 1, "failed": 0, "error": null}),
        "{v}"
    );
    let marks = w.applies("mark_merge_installed");
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["parameters"]["merge"], m_other);
    assert!(
        marks[0]["parameters"].get("install").is_none(),
        "checkout repo marks without install object"
    );
    assert_eq!(marks[0]["parameters"]["install_seconds"], 180);
}

/// The host's copy of a runner, under `AP_INSTALL_DIR`.
fn runner(w: &W, name: &str) -> String {
    w.p(&format!("bin/{name}"))
}
/// A host copy of a runner with `bytes` and `mode`.
fn host_runner(w: &W, name: &str, bytes: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(w.p("bin")).unwrap();
    std::fs::write(runner(w, name), bytes).unwrap();
    std::fs::set_permissions(runner(w, name), std::fs::Permissions::from_mode(mode)).unwrap();
}
/// The mode of a host copy.
fn runner_mode(w: &W, name: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(runner(w, name))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}
/// The record's rows of `scripts`: (name, result), each of exactly the four members.
fn script_rows(v: &Value) -> Vec<(String, String)> {
    v["scripts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let keys: Vec<&String> = r.as_object().unwrap().keys().collect();
            assert_eq!(keys, ["after", "before", "name", "result"], "{r}");
            (
                r["name"].as_str().unwrap().to_owned(),
                r["result"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}
fn srow(name: &str, result: &str) -> (String, String) {
    (name.into(), result.into())
}
/// All three runners at c(0) to c(1) with their old bytes and at c(2) with new ones.
fn runners(w: &mut W) {
    w.script(0..=1, "ap-adhoc-run", "100755", "adhoc old\n");
    w.script(0..=1, "ap-batch-claude", "100755", "claude old\n");
    w.script(0..=1, "ap-batch-vertex", "100755", "vertex old\n");
    w.script([2], "ap-adhoc-run", "100755", "adhoc new\n");
    w.script([2], "ap-batch-claude", "100755", "claude new\n");
    w.script([2], "ap-batch-vertex", "100755", "vertex new\n");
}

// spec: specs/ap/deliver.md#R77
// spec: specs/ap/deliver.md#R78
// spec: specs/ap/deliver.md#R35
// spec: specs/ap/deliver.md#R79
#[test]
fn scripts_are_installed_from_the_delivered_commit() {
    // A forward install: a copy of a past blob and an absent one are written, with mode 0755, and
    // the rows read back; the step sets no code.
    let mut w = W::new();
    runners(&mut w);
    host_runner(&w, "ap-batch-claude", "claude old\n", 0o755);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "written"),
            srow("ap-batch-claude", "written"),
            srow("ap-batch-vertex", "written"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    let digest = |s: &str| json!(sha(s.as_bytes()));
    let rows = v["scripts"].as_array().unwrap();
    assert_eq!(
        (&rows[0]["before"], &rows[0]["after"]),
        (&Value::Null, &digest("adhoc new\n"))
    );
    assert_eq!(
        (&rows[1]["before"], &rows[1]["after"]),
        (&digest("claude old\n"), &digest("claude new\n"))
    );
    assert_eq!(
        (&rows[2]["before"], &rows[2]["after"]),
        (&Value::Null, &digest("vertex new\n"))
    );
    for (name, bytes) in [
        ("ap-adhoc-run", "adhoc new\n"),
        ("ap-batch-claude", "claude new\n"),
        ("ap-batch-vertex", "vertex new\n"),
    ] {
        assert_eq!(std::fs::read_to_string(runner(&w, name)).unwrap(), bytes);
        assert_eq!(runner_mode(&w, name), 0o755);
    }
    assert_eq!(
        w.applies("close_install")[0]["parameters"].get("code"),
        None
    );
    // The step comes after the close, before the merges, and leaves no temporary name.
    let names: Vec<String> = std::fs::read_dir(w.p("bin"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.starts_with("ap-batch") || n.starts_with("ap-adhoc") || n.contains("tmp"))
        .collect();
    assert_eq!(names.len(), 3, "{names:?}");
    assert_eq!(w.last().as_ref(), Some(&v));
    // A second call that ends `current` reads them as `same`, and `scripts` is not null.
    let mut w = W::new();
    runners(&mut w);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    host_runner(&w, "ap-adhoc-run", "adhoc new\n", 0o755);
    host_runner(&w, "ap-batch-claude", "claude new\n", 0o755);
    host_runner(&w, "ap-batch-vertex", "vertex new\n", 0o755);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "same"),
            srow("ap-batch-claude", "same"),
            srow("ap-batch-vertex", "same"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    // The copies of the day the delivery was first made (blobs of the history of T) are written on
    // `current` (`base` is T), and a copy with the bytes of T and another mode is rewritten.
    let mut w = W::new();
    runners(&mut w);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    host_runner(&w, "ap-adhoc-run", "adhoc old\n", 0o755);
    host_runner(&w, "ap-batch-claude", "claude old\n", 0o755);
    host_runner(&w, "ap-batch-vertex", "vertex new\n", 0o644);
    let (v, _) = w.run();
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "written"),
            srow("ap-batch-claude", "written"),
            srow("ap-batch-vertex", "written"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    assert_eq!(runner_mode(&w, "ap-batch-vertex"), 0o755);
    assert_eq!(
        std::fs::read_to_string(runner(&w, "ap-batch-claude")).unwrap(),
        "claude new\n"
    );
    assert_eq!(
        std::fs::read_to_string(runner(&w, "ap-adhoc-run")).unwrap(),
        "adhoc new\n"
    );
    // A rollback installs the runners of A's `from` by the same rule: the host has those of C.
    let mut w = W::new();
    runners(&mut w);
    installed_by_a(&mut w);
    host_runner(&w, "ap-adhoc-run", "adhoc new\n", 0o755);
    host_runner(&w, "ap-batch-claude", "claude new\n", 0o755);
    host_runner(&w, "ap-batch-vertex", "vertex new\n", 0o755);
    let (v, exit) = rolls(&mut w);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "written"),
            srow("ap-batch-claude", "written"),
            srow("ap-batch-vertex", "written"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    assert_eq!(
        std::fs::read_to_string(runner(&w, "ap-batch-vertex")).unwrap(),
        "vertex old\n"
    );
    assert_eq!(
        std::fs::read_to_string(runner(&w, "ap-adhoc-run")).unwrap(),
        "adhoc old\n"
    );
    // No other end runs it: a refusal, a failed install, an engine attempt.
    let mut w = W::new();
    runners(&mut w);
    w.free = 1;
    let (v, _) = w.run();
    assert_eq!(v["end"], "refused", "{v}");
    assert_eq!(v["scripts"], Value::Null);
    let mut w = W::new();
    runners(&mut w);
    w.inst.get_mut("content").unwrap().tree = None;
    let (v, _) = w.run();
    assert_ne!(v["end"], "installed", "{v}");
    assert_eq!(v["scripts"], Value::Null);
    assert!(!std::path::Path::new(&runner(&w, "ap-batch-vertex")).exists());
}

// spec: specs/ap/deliver.md#R77
// spec: specs/ap/deliver.md#R78
#[test]
fn scripts_host_differs_is_not_touched() {
    let mut w = W::new();
    runners(&mut w);
    host_runner(&w, "ap-adhoc-run", "adhoc new\n", 0o755);
    host_runner(&w, "ap-batch-claude", "by hand\n", 0o755);
    std::os::unix::fs::symlink(w.p("elsewhere"), runner(&w, "ap-batch-vertex")).unwrap();
    let (v, exit) = w.run();
    // The result shows only in its rows: no code, the end is the install's.
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "same"),
            srow("ap-batch-claude", "host_differs"),
            srow("ap-batch-vertex", "host_differs"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    assert_eq!(
        std::fs::read_to_string(runner(&w, "ap-batch-claude")).unwrap(),
        "by hand\n"
    );
    assert!(
        std::fs::symlink_metadata(runner(&w, "ap-batch-vertex"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    let rows = v["scripts"].as_array().unwrap();
    assert_eq!(rows[1]["before"], rows[1]["after"]);
    assert_eq!(rows[2]["before"], Value::Null);
    // A script that is no 100755 blob of the delivered commit is `absent`, nothing is written.
    let mut w = W::new();
    w.script(0..=1, "ap-batch-claude", "100755", "claude old\n");
    w.script([2], "ap-batch-claude", "100644", "claude new\n");
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "absent"),
            srow("ap-batch-claude", "absent"),
            srow("ap-batch-vertex", "absent"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    assert!(!std::path::Path::new(&runner(&w, "ap-batch-claude")).exists());
    // The clone cannot answer: `failed`, nothing written, the install stands.
    let mut w = W::new();
    runners(&mut w);
    w.scripts_fail = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "failed"),
            srow("ap-batch-claude", "failed"),
            srow("ap-batch-vertex", "failed"),
            srow("ap-dashboard-feed", "failed"),
            srow("ap-observatory-page", "failed"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    // A script that is no blob (a tree) is `absent`, and the host's copy stays.
    let mut w = W::new();
    runners(&mut w);
    host_runner(&w, "ap-batch-claude", "claude old\n", 0o755);
    w.scripts
        .get_mut(&c(2))
        .unwrap()
        .get_mut("ap-batch-claude")
        .unwrap()
        .1 = "tree";
    let (v, _) = w.run();
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "written"),
            srow("ap-batch-claude", "absent"),
            srow("ap-batch-vertex", "written"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
    assert_eq!(
        std::fs::read_to_string(runner(&w, "ap-batch-claude")).unwrap(),
        "claude old\n"
    );
}

// spec: specs/ap/deliver.md#R77
#[test]
fn scripts_busy_lock_writes_nothing_and_sets_no_code() {
    let mut w = W::new();
    runners(&mut w);
    host_runner(&w, "ap-batch-claude", "claude old\n", 0o755);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(w.p("install.lock"))
        .unwrap();
    rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "busy"),
            srow("ap-batch-claude", "busy"),
            srow("ap-batch-vertex", "busy"),
            srow("ap-dashboard-feed", "busy"),
            srow("ap-observatory-page", "busy"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "busy")
        ]
    );
    assert_eq!(
        std::fs::read_to_string(runner(&w, "ap-batch-claude")).unwrap(),
        "claude old\n"
    );
    assert!(!std::path::Path::new(&runner(&w, "ap-batch-vertex")).exists());
    // The next call retries once the lock is free.
    drop(held);
    let mut w2 = W::new();
    runners(&mut w2);
    (w2.file, w2.tree, w2.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let (v, _) = w2.run();
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "written"),
            srow("ap-batch-claude", "written"),
            srow("ap-batch-vertex", "written"),
            srow("ap-dashboard-feed", "absent"),
            srow("ap-observatory-page", "absent"),
            srow("lifecycle-arch-snapshot-v1.schema.json", "absent")
        ]
    );
}

// ---- R80 AP_PASS stderr contract ---------------------------------------------------------------

fn run_pass_case(test_name: &str, env_key: &str, case: &str) -> String {
    let out = output_locked(
        marked(std::env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env(env_key, case),
    )
    .unwrap();
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stderr).unwrap()
}

fn parse_one_pass_line(stderr: &str) -> Value {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("AP_PASS "))
        .collect();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly 1 AP_PASS line in: {stderr}"
    );
    let line = lines[0];
    assert!(
        line.len() < 32 * 1024,
        "AP_PASS line exceeds 32 KiB: {} bytes",
        line.len() + 1
    );
    let v: Value = serde_json::from_str(&line["AP_PASS ".len()..]).unwrap();
    assert_eq!(v["schema"], 1, "{v}");
    assert_eq!(v["service"], "ap-deliver.service", "{v}");
    v
}

fn pass_member<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["member"] == name)
        .unwrap_or_else(|| panic!("missing member {name} in {v}"))
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_omitted_when_invocation_id_unset() {
    const CASE: &str = "AP_TEST_R80_UNSET";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        w.invocation = None;
        let (v, exit) = w.run();
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        return;
    }
    let err = run_pass_case("r80_pass_line_omitted_when_invocation_id_unset", CASE, "1");
    assert!(
        !err.contains("AP_PASS "),
        "unexpected AP_PASS when INVOCATION_ID unset: {err}"
    );
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_busy_records_skipped() {
    const CASE: &str = "AP_TEST_R80_BUSY";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        w.invocation = Some("inv-busy-123".into());
        w.pc = Some(pc_target(&w));
        let held = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&w.lock)
            .unwrap();
        rustix::fs::flock(&held, rustix::fs::FlockOperation::LockExclusive).unwrap();
        let mut req = w.timer();
        req["checkouts"] = json!([w.co_path("a")]);
        let (v, exit) = w.run_with(&req);
        assert_eq!((exit, end(&v)), (2, ("refused", "busy")), "{v}");
        drop(held);
        return;
    }
    let err = run_pass_case("r80_pass_line_busy_records_skipped", CASE, "1");
    let p = parse_one_pass_line(&err);
    assert_eq!(p["invocation"], "inv-busy-123", "{p}");
    for name in ["deliver", "checkouts", "spoke:pc"] {
        let m = pass_member(&p, name);
        assert_eq!(m["member_result"], "skipped", "{name}: {p}");
        assert_eq!(m["reason_code"], "busy", "{name}: {p}");
    }
    assert!(
        p["members"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["member_result"] != "failed"),
        "{p}"
    );
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_failed_spoke_followed_by_ok_spoke() {
    const CASE: &str = "AP_TEST_R80_SPOKES";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        let v2 = fake_ont_script(&ec(2));
        std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
        plant_local_ont_installed(&mut w, &ec(2), 2);
        w.pc = Some(pc_target(&w));
        w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([
            (0, "ABSENT\n".into()),
            (1, String::new()),
            (0, "ABSENT\n".into()),
            (0, "RESULT installed ok\n".into()),
        ]));
        w.invocation = Some("inv-spokes-456".into());
        let mut req = w.request();
        req["pc_stage"] = stage_target(&w);
        let (v, exit) = w.run_with(&req);
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        assert_eq!(v["pc"]["result"], "failed", "{v}");
        assert_eq!(v["pc"]["code"], "pc_push_failed", "{v}");
        assert_eq!(v["pc_stage"]["result"], "installed", "{v}");
        assert!(!w.t.join("state/spoke-state.json").exists());
        return;
    }
    let err = run_pass_case("r80_pass_line_failed_spoke_followed_by_ok_spoke", CASE, "1");
    let p = parse_one_pass_line(&err);
    assert_eq!(p["invocation"], "inv-spokes-456", "{p}");
    assert_eq!(pass_member(&p, "deliver")["member_result"], "ok", "{p}");
    let pc = pass_member(&p, "spoke:pc");
    assert_eq!(pc["member_result"], "failed", "{p}");
    assert_eq!(pc["reason_code"], "pc_push_failed", "{p}");
    assert_eq!(pc["detail"], "", "{p}");
    let stage = pass_member(&p, "spoke:pc_stage");
    assert_eq!(stage["member_result"], "ok", "{p}");
    assert_eq!(stage["reason_code"], "installed", "{p}");
    assert_eq!(stage["detail"], "", "{p}");
    assert!(!err.contains("pc-stage"), "hostname leaked: {err}");
    assert!(!err.contains("apcheck"), "ssh user leaked: {err}");
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_twenty_long_checkouts_stay_bounded() {
    const CASE: &str = "AP_TEST_R80_CHECKOUTS";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        w.invocation = Some("inv-20-checkouts".into());
        let mut cos = Vec::new();
        for i in 0..20 {
            let suffix = format!("/repo-{i:02}");
            let pad_len = 4096 - 1 - suffix.len();
            let path = format!("/{}{}", "a".repeat(pad_len), suffix);
            assert_eq!(path.len(), 4096);
            let co = if i % 2 == 0 {
                Co::new(path)
            } else {
                Co::new(path).failing("fetch")
            };
            cos.push(co);
        }
        let req = w.with_checkouts(cos);
        let (v, exit) = w.run_with(&req);
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        assert_eq!(v["checkouts"].as_array().unwrap().len(), 20);
        return;
    }
    let err = run_pass_case(
        "r80_pass_line_twenty_long_checkouts_stay_bounded",
        CASE,
        "1",
    );
    let p = parse_one_pass_line(&err);
    assert_eq!(p["invocation"], "inv-20-checkouts", "{p}");
    let members = p["members"].as_array().unwrap();
    let checkouts: Vec<&Value> = members
        .iter()
        .filter(|m| m["member"].as_str().unwrap().starts_with("checkout:"))
        .collect();
    assert_eq!(checkouts.len(), 20, "{p}");
    let unique: std::collections::HashSet<&str> = checkouts
        .iter()
        .map(|m| m["member"].as_str().unwrap())
        .collect();
    assert_eq!(unique.len(), 20, "checkout member names must be unique");
    for (i, m) in checkouts.iter().enumerate() {
        let name = m["member"].as_str().unwrap();
        assert_eq!(name.len(), "checkout:".len() + 12, "{name}");
        assert_eq!(m["detail"], "", "{m}");
        if i % 2 == 0 {
            assert_eq!(m["member_result"], "ok", "{m}");
            assert_eq!(m["reason_code"], "forwarded", "{m}");
        } else {
            assert_eq!(m["member_result"], "failed", "{m}");
            assert_eq!(m["reason_code"], "fetch_failed", "{m}");
        }
    }
    assert!(!err.contains("/repo-"), "raw checkout path leaked: {err}");
    assert_eq!(pass_member(&p, "deliver")["member_result"], "ok", "{p}");
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_invalid_input_emits_once() {
    const CASE: &str = "AP_TEST_R80_INVALID";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        w.invocation = Some("inv-invalid-789".into());
        let (v, exit) = w.run_with(&json!({"secret_key_name": 1}));
        assert_eq!(
            (exit, v["code"].as_str()),
            (2, Some("invalid_input")),
            "{v}"
        );
        return;
    }
    let err = run_pass_case("r80_pass_line_invalid_input_emits_once", CASE, "1");
    let p = parse_one_pass_line(&err);
    assert_eq!(p["invocation"], "inv-invalid-789", "{p}");
    let d = pass_member(&p, "deliver");
    assert_eq!(d["member_result"], "failed", "{p}");
    assert_eq!(d["reason_code"], "invalid_input", "{p}");
    assert_eq!(d["detail"], "field_invalid", "{p}");
    assert!(!err.contains("secret_key_name"), "raw field leaked: {err}");
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_records_installer_failure_when_end_installed() {
    const CASE: &str = "AP_TEST_R80_INST_FAIL";
    if std::env::var(CASE).is_ok() {
        let mut w = W::new();
        w.invocation = Some("inv-inst-fail".into());
        w.same_content = true;
        let ap = w.inst.get_mut("ap").unwrap();
        (ap.exit, ap.err) = (1, "restore_failed@install-ap.sh:250\n".into());
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", "restore_failed"), 0), "{v}");
        return;
    }
    let err = run_pass_case(
        "r80_pass_line_records_installer_failure_when_end_installed",
        CASE,
        "1",
    );
    let p = parse_one_pass_line(&err);
    assert_eq!(p["invocation"], "inv-inst-fail", "{p}");
    assert_eq!(pass_member(&p, "deliver")["member_result"], "ok", "{p}");
    assert_eq!(
        pass_member(&p, "installer:content")["member_result"],
        "ok",
        "{p}"
    );
    let ap = pass_member(&p, "installer:ap");
    assert_eq!(ap["member_result"], "failed", "{p}");
    assert_eq!(ap["reason_code"], "restore_failed", "{p}");
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_check_never_emits_on_stdin_failure() {
    use std::io::Write;
    let exe = env!("CARGO_BIN_EXE_ap");
    let oversized = vec![b'x'; 2 * 1024 * 1024];
    let mut child = marked(exe)
        .args(["deliver", "check"])
        .env("INVOCATION_ID", "inv-readonly-sub")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let _ = child.stdin.take().unwrap().write_all(&oversized);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        !err.contains("AP_PASS "),
        "read-only subcommand `deliver check` emitted AP_PASS: {err}"
    );
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_passes_sanitized_installer_codes_without_allowlist() {
    const CASE: &str = "AP_TEST_R80_CODE_PASS";
    if let Ok(case) = std::env::var(CASE) {
        let mut w = W::own();
        w.invocation = Some("inv-code-pass".into());
        let stderr = if case == "lower" {
            "custom_check_code extra context\n"
        } else {
            "UPPERWORD extra context\n"
        };
        w.xruns = vec![(2, stderr.into())];
        let (v, exit) = w.run();
        assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
        assert_eq!(v["etc"]["result"], "failed", "{v}");
        return;
    }
    for (case, want) in [("lower", "custom_check_code"), ("upper", "etc_exit_2")] {
        let err = run_pass_case(
            "r80_pass_line_passes_sanitized_installer_codes_without_allowlist",
            CASE,
            case,
        );
        let p = parse_one_pass_line(&err);
        assert_eq!(p["invocation"], "inv-code-pass", "{p}");
        assert!(!err.contains("UPPERWORD"), "free-form stderr leaked: {err}");
        let ic = pass_member(&p, "installer:etc-check");
        assert_eq!(ic["member_result"], "failed", "{p}");
        assert_eq!(ic["reason_code"], want, "{p}");
        let etc = pass_member(&p, "etc");
        assert_eq!(etc["member_result"], "failed", "{p}");
        assert_eq!(etc["reason_code"], want, "{p}");
    }
}

#[test]
fn spoke_cloud_unreachable_emits_expected_offline_in_ap_pass() {
    const CASE: &str = "AP_TEST_CLOUD_EXPECTED_OFFLINE";
    if let Ok(case) = std::env::var(CASE) {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        let v2 = fake_ont_script(&ec(2));
        std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
        plant_local_ont_installed(&mut w, &ec(2), 2);
        w.invocation = Some("inv-cloud-pass".into());
        let mut req = w.request();
        req["cloud"] =
            json!({"host": "cloud", "ssh": "apcheck@gce-checks", "bin": w.p("cloud-bin/ont")});
        if case == "unreachable" {
            w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([(255, String::new())]));
            let (v, exit) = w.run_with(&req);
            assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
            assert_eq!(v["cloud"]["result"], "unreachable", "{v}");
            assert_eq!(v["cloud"]["code"], "cloud_unreachable", "{v}");
        } else {
            // Probe sees absent/different binary, push fails -> still `failed` in AP_PASS.
            w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([
                (0, "ABSENT\n".into()),
                (1, String::new()),
            ]));
            let (v, exit) = w.run_with(&req);
            assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
            assert_eq!(v["cloud"]["result"], "failed", "{v}");
            assert_eq!(v["cloud"]["code"], "cloud_push_failed", "{v}");
            let close = &w.applies("close_install")[0]["parameters"];
            assert!(
                close.get("build_seconds").is_none(),
                "remote push without RESULT must omit build_seconds: {close}"
            );
            assert!(
                close
                    .get("duration_seconds")
                    .and_then(Value::as_i64)
                    .is_some_and(|n| n >= 0),
                "remote push close should keep duration_seconds: {close}"
            );
        }
        return;
    }
    let err_off = run_pass_case(
        "spoke_cloud_unreachable_emits_expected_offline_in_ap_pass",
        CASE,
        "unreachable",
    );
    let p_off = parse_one_pass_line(&err_off);
    let m_off = pass_member(&p_off, "spoke:cloud");
    assert_eq!(m_off["member_result"], "expected_offline", "{p_off}");
    assert_eq!(m_off["reason_code"], "cloud_unreachable", "{p_off}");

    let err_fail = run_pass_case(
        "spoke_cloud_unreachable_emits_expected_offline_in_ap_pass",
        CASE,
        "push_failed",
    );
    let p_fail = parse_one_pass_line(&err_fail);
    let m_fail = pass_member(&p_fail, "spoke:cloud");
    assert_eq!(m_fail["member_result"], "failed", "{p_fail}");
    assert_eq!(m_fail["reason_code"], "cloud_push_failed", "{p_fail}");
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_unreachable_pc_and_pc_stage_emit_expected_offline() {
    const CASE: &str = "AP_TEST_R80_PC_UNREACHABLE";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        let v2 = fake_ont_script(&ec(2));
        std::fs::write(w.p("ont-bin/ont"), &v2).unwrap();
        plant_local_ont_installed(&mut w, &ec(2), 2);
        w.pc = Some(pc_target(&w));
        w.pc_ssh = PcSsh::Script(std::collections::VecDeque::from([
            (255, String::new()),
            (255, String::new()),
        ]));
        w.invocation = Some("inv-pc-offline".into());
        let mut req = w.request();
        req["pc_stage"] = stage_target(&w);
        let (v, exit) = w.run_with(&req);
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        assert_eq!(v["pc"]["result"], "unreachable", "{v}");
        assert_eq!(v["pc"]["code"], "pc_unreachable", "{v}");
        assert_eq!(v["pc_stage"]["result"], "unreachable", "{v}");
        assert_eq!(v["pc_stage"]["code"], "pc_unreachable", "{v}");
        assert!(!w.t.join("state/spoke-state.json").exists());
        return;
    }
    let err = run_pass_case(
        "r80_pass_line_unreachable_pc_and_pc_stage_emit_expected_offline",
        CASE,
        "1",
    );
    let p = parse_one_pass_line(&err);
    assert_eq!(p["invocation"], "inv-pc-offline", "{p}");
    assert_eq!(pass_member(&p, "deliver")["member_result"], "ok", "{p}");
    for member in ["spoke:pc", "spoke:pc_stage"] {
        let m = pass_member(&p, member);
        assert_eq!(m["member_result"], "expected_offline", "{member}: {p}");
        assert_eq!(m["reason_code"], "pc_unreachable", "{member}: {p}");
        assert_eq!(m["detail"], "", "{member}: {p}");
    }
}

#[test]
fn backup_script_is_delivered_with_readback_and_respects_hand_edits() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = W::new();
    w.script(0..=1, "backup-store.sh", "100755", "#!/bin/sh\necho old\n");
    w.script([2], "backup-store.sh", "100755", "#!/bin/sh\necho new\n");
    let (v, exit) = w.run();
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert_eq!(v["backup_script"]["result"], "written", "{v}");
    let dst = std::path::PathBuf::from(w.p("lib")).join("backup-store.sh");
    assert_eq!(
        std::fs::read_to_string(&dst).unwrap(),
        "#!/bin/sh\necho new\n"
    );
    assert_eq!(
        std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777,
        0o755
    );

    // Same bytes and mode on a second (current) run -> `same`.
    let (v2, exit2) = w.run();
    assert_eq!((exit2, end(&v2)), (0, ("current", "")), "{v2}");
    assert_eq!(v2["backup_script"]["result"], "same", "{v2}");

    // Hand-edited host copy -> `host_differs`, preserved untouched.
    std::fs::write(&dst, "#!/bin/sh\necho hand\n").unwrap();
    let (v3, exit3) = w.run();
    assert_eq!((exit3, end(&v3)), (0, ("current", "")), "{v3}");
    assert_eq!(v3["backup_script"]["result"], "host_differs", "{v3}");
    assert_eq!(
        std::fs::read_to_string(&dst).unwrap(),
        "#!/bin/sh\necho hand\n"
    );
}

#[test]
fn ont_pg_corpus_install_same_busy_and_failed() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = W::new();
    w.pg_corpus_present = true;
    w.pg_corpus_mode = Some("install");
    let bin_dir = w.p("ont-bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let target = std::path::PathBuf::from(&bin_dir).join("ont-pg-corpus");
    std::fs::write(&target, b"old-binary").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old_sha = sha(b"old-binary");

    // 1. Installed with 0600 rollback copy, marker file, and 0755 readback.
    let (v1, exit1) = w.run();
    assert_eq!((exit1, end(&v1)), (0, ("installed", "")), "{v1}");
    assert_eq!(v1["ont_pg_corpus"]["result"], "installed", "{v1}");
    assert_eq!(v1["ont_pg_corpus"]["code"], Value::Null, "{v1}");
    let rb = v1["ont_pg_corpus"]["rollback_binary"].as_str().unwrap();
    assert!(rb.ends_with(&format!("ont-pg-corpus.before-{}", &old_sha[..12])));
    assert_eq!(
        std::fs::metadata(rb).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o755
    );

    // 2. Marker matches + mode 0755 -> `same` without invoking bash build.
    let before_calls = w.calls.len();
    let (v2, exit2) = w.run();
    assert_eq!((exit2, end(&v2)), (0, ("current", "")), "{v2}");
    assert_eq!(v2["ont_pg_corpus"]["result"], "same", "{v2}");
    assert!(
        !w.calls[before_calls..].iter().any(|(p, a, _)| p == "bash"
            && a.get(2).map(String::as_str) == Some("ap-deliver-ont-pg-corpus"))
    );

    // 3. Stale marker + held AP_INSTALL_LOCK -> `busy` (non-blocking).
    std::fs::write(format!("{}/ont-pg-corpus.tree", w.p("state")), "stale\n").unwrap();
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(w.p("install.lock"))
        .unwrap();
    rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let (v3, exit3) = w.run();
    assert_eq!((exit3, end(&v3)), (0, ("current", "")), "{v3}");
    assert_eq!(v3["ont_pg_corpus"]["result"], "busy", "{v3}");
    assert_eq!(v3["ont_pg_corpus"]["code"], "busy", "{v3}");
    drop(lock_file);

    // 4. Build failure -> `failed` with code `ont_pg_corpus_install_failed`, exit still 0.
    w.pg_corpus_mode = Some("fail");
    let (v4, exit4) = w.run();
    assert_eq!((exit4, end(&v4)), (0, ("current", "")), "{v4}");
    assert_eq!(v4["ont_pg_corpus"]["result"], "failed", "{v4}");
    assert_eq!(
        v4["ont_pg_corpus"]["code"], "ont_pg_corpus_install_failed",
        "{v4}"
    );
}

#[test]
fn ap_pass_emits_backup_script_and_ont_pg_corpus_members() {
    const CASE: &str = "AP_TEST_BACKUP_AND_PG_CORPUS_PASS";
    if let Ok(case) = std::env::var(CASE) {
        let mut w = W::new();
        w.invocation = Some("inv-pgc-pass".into());
        w.script(0..=2, "backup-store.sh", "100755", "#!/bin/sh\necho ok\n");
        w.pg_corpus_present = true;
        w.pg_corpus_mode = Some(if case == "ok" { "install" } else { "fail" });
        let (v, exit) = w.run();
        assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
        if case == "fail" {
            assert_eq!(v["ont_pg_corpus"]["result"], "failed", "{v}");
        }
        return;
    }
    let err_ok = run_pass_case(
        "ap_pass_emits_backup_script_and_ont_pg_corpus_members",
        CASE,
        "ok",
    );
    let p_ok = parse_one_pass_line(&err_ok);
    assert_eq!(
        pass_member(&p_ok, "backup_script")["member_result"],
        "ok",
        "{p_ok}"
    );
    assert_eq!(
        pass_member(&p_ok, "ont_pg_corpus")["member_result"],
        "ok",
        "{p_ok}"
    );

    let err_fail = run_pass_case(
        "ap_pass_emits_backup_script_and_ont_pg_corpus_members",
        CASE,
        "fail",
    );
    let p_fail = parse_one_pass_line(&err_fail);
    assert_eq!(
        pass_member(&p_fail, "ont_pg_corpus")["member_result"],
        "failed",
        "{p_fail}"
    );
    assert_eq!(
        pass_member(&p_fail, "ont_pg_corpus")["reason_code"],
        "ont_pg_corpus_install_failed",
        "{p_fail}"
    );
}

fn hf2_live_rust_fixture() -> Value {
    // E-11: exact redacted live `gh api` response from 2026-12-20T09:18Z.
    serde_json::from_str(
        r#"{"check_runs":[{"app":{"id":15368,"slug":"github-actions"},"conclusion":"success","id":156152395392,"name":"rust","status":"completed"}],"total_count":1}"#,
    )
    .unwrap()
}

fn hf2_set_repo(w: &mut W, repo: &str) {
    for r in &mut w.reviews {
        if r["repository"] == "o/r" {
            r["repository"] = json!(repo);
        }
    }
    for i in &mut w.installs {
        if i["repository"] == "o/r" {
            i["repository"] = json!(repo);
        }
    }
    for m in &mut w.merges {
        if m["repository"] == "o/r" {
            m["repository"] = json!(repo);
        }
    }
}

// spec: specs/ap/deliver.md#R82
// spec: specs/ap/deliver.md#R83
#[test]
fn r82_r83_ci_gate_passed_live_fixture_and_unconfigured() {
    // Legacy "o/r" without ci_gate -> unconfigured, 0 gh calls.
    let mut w = W::new();
    let (v, exit) = w.run();
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert_eq!(v["ci_gate"], json!({"state": "unconfigured"}), "{v}");
    assert!(w.gh_calls.is_empty());

    // Explicit ci_gate on "o/r" with exact live E-11 fixture.
    let mut w = W::new();
    w.gh_ci = Some(GhCiMock::OkJson(hf2_live_rust_fixture()));
    let mut r = w.request();
    r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
    let (v, exit) = w.run_with(&r);
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert_eq!(v["ci_gate"]["state"], "passed", "{v}");
    assert_eq!(v["ci_gate"]["source"], "github", "{v}");
    assert_eq!(v["ci_gate"]["check_run_id"], 156152395392u64);
    assert_eq!(v["ci_gate"]["app_id"], 15368);
    // The run of the tip, then its job: a stage token reads both in a private repository.
    let runs = format!(
        "repos/o/r/actions/runs?head_sha={}&per_page=30&page=1",
        c(2)
    );
    let jobs = "repos/o/r/actions/runs/1/jobs?filter=latest&per_page=30&page=1";
    assert_eq!(w.gh_calls, [args(&["api", &runs]), args(&["api", jobs])]);

    // E-2: default repo matched case-insensitively with NO explicit ci_gate.
    let mut w = W::new();
    let repo = "Park-Kyungchan/Lifecycle-Platform";
    w.name = "Lifecycle-Platform";
    hf2_set_repo(&mut w, repo);
    w.gh_ci = Some(GhCiMock::OkJson(hf2_live_rust_fixture()));
    let mut r = w.request();
    r["repository"] = json!(repo);
    let (v, exit) = w.run_with(&r);
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert_eq!(v["ci_gate"]["state"], "passed", "{v}");
    assert_eq!(w.gh_calls.len(), 2);
}

// spec: specs/ap/gate.md#R11
/// The tip's run is at its second attempt: the green job of the first one passes no delivery.
#[test]
fn a_former_attempt_of_the_tips_run_does_not_pass_the_gate() {
    for (attempt, state) in [(1, "pending"), (2, "passed")] {
        let mut w = W::new();
        let mut checks = hf2_live_rust_fixture();
        for c in checks["check_runs"].as_array_mut().unwrap() {
            c["run_attempt"] = json!(attempt);
        }
        w.gh_ci = Some(GhCiMock::OkJson(checks));
        let mut r = w.request();
        r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        let (v, _) = w.run_with(&r);
        if state == "passed" {
            assert_eq!(v["ci_gate"]["state"], state, "{v}");
        } else {
            assert_eq!(end(&v), ("refused", "deliver_ci_pending"), "{v}");
        }
    }
}

// spec: specs/ap/deliver.md#R83
#[test]
fn r83_the_landing_record_of_the_tip_passes_the_gate_without_github() {
    let gated = |w: &W, check: &str| {
        let mut r = w.request();
        r["ci_gate"] = json!({"required_check": check, "app_id": 15368});
        r
    };
    // The record of the tip passes: GitHub is not asked.
    let mut w = W::new();
    w.gh_ci = Some(GhCiMock::SpawnError);
    w.merge_row("closed", "landed", &c(2), "success", "o/r");
    let r = gated(&w, "rust");
    let (v, exit) = w.run_with(&r);
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    let want = json!({"state": "passed", "source": "merge", "conclusion": "success", "required_check": "rust", "app_id": 15368});
    assert_eq!(v["ci_gate"], want, "{v}");
    assert!(w.gh_calls.is_empty());

    // No record, one that is not such a landing, or a gate on another check than the train's:
    // GitHub is asked, and its answer decides.
    let (tip, older) = (c(2), c(1));
    for (check, row) in [
        ("rust", None),
        ("rust", Some(("started", "landed", &tip, "success", "o/r"))),
        ("rust", Some(("closed", "landed", &tip, "failure", "o/r"))),
        (
            "rust",
            Some(("closed", "check_failed", &tip, "success", "o/r")),
        ),
        ("rust", Some(("closed", "landed", &older, "success", "o/r"))),
        (
            "rust",
            Some(("closed", "landed", &tip, "success", "o/other")),
        ),
        ("other", Some(("closed", "landed", &tip, "success", "o/r"))),
    ] {
        let mut w = W::new();
        w.gh_ci = Some(GhCiMock::OkJson(
            json!({"total_count": 0, "check_runs": []}),
        ));
        if let Some((status, outcome, commit, conclusion, repository)) = row {
            w.merge_row(status, outcome, commit, conclusion, repository);
        }
        let r = gated(&w, check);
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (exit, end(&v)),
            (2, ("refused", "deliver_ci_pending")),
            "{check} {row:?}: {v}"
        );
        assert_eq!(w.gh_calls.len(), 1, "{check} {row:?}");
        // The train's own check is read from the Actions API, another one from the check runs.
        let path = if check == "rust" {
            "/actions/runs?"
        } else {
            "/check-runs?"
        };
        assert!(w.gh_calls[0][1].contains(path), "{:?}", w.gh_calls);
        assert!(w.applies("start_install").is_empty(), "{check} {row:?}");
    }
}

// spec: specs/ap/deliver.md#R82
#[test]
fn r82_ci_gate_check_rejects_weakening_and_bad_policy() {
    let w = W::new();
    // E-2: explicit weakening of default repo policy refused.
    for repo in [
        "park-kyungchan/lifecycle-platform",
        "Park-Kyungchan/Lifecycle-Platform",
    ] {
        let mut r = w.request();
        r["repository"] = json!(repo);
        r["ci_gate"] = json!({"required_check": "other", "app_id": 15368});
        let (v, exit) = check_request(&r);
        assert_eq!((exit, end(&v)), (2, ("refused", "invalid_input")), "{v}");
        assert_eq!(v["detail"]["field"], "ci_gate", "{v}");

        r["ci_gate"] = json!({"required_check": "rust", "app_id": 99999});
        let (v, exit) = check_request(&r);
        assert_eq!((exit, end(&v)), (2, ("refused", "invalid_input")), "{v}");
        assert_eq!(v["detail"]["field"], "ci_gate", "{v}");

        // Exact match is accepted.
        r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        let (v, exit) = check_request(&r);
        assert_eq!(exit, 0, "{v}");
    }

    // E-9: strict required_check char set and app_id > 0.
    for bad in [
        json!({"required_check": "", "app_id": 15368}),
        json!({"required_check": "a b", "app_id": 15368}),
        json!({"required_check": "a&b", "app_id": 15368}),
        json!({"required_check": "a?b", "app_id": 15368}),
        json!({"required_check": "a/b", "app_id": 15368}),
        json!({"required_check": "rust", "app_id": 0}),
        json!({"required_check": "rust", "app_id": 15368, "extra": true}),
    ] {
        let mut r = w.request();
        r["ci_gate"] = bad.clone();
        let (v, exit) = check_request(&r);
        assert_eq!(
            (exit, end(&v)),
            (2, ("refused", "invalid_input")),
            "{bad}: {v}"
        );
        assert_eq!(v["detail"]["field"], "ci_gate", "{bad}: {v}");
    }
}

// spec: specs/ap/deliver.md#R82
// spec: specs/ap/deliver.md#R83
#[test]
fn r83_ci_gate_pending_and_cancelled_refuse_without_side_effects() {
    for payload in [
        json!({"total_count": 0, "check_runs": []}),
        json!({"total_count": 1, "check_runs": [{"id": 1, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]}),
        // E-3: cancelled -> deliver_ci_pending.
        json!({"total_count": 1, "check_runs": [{"id": 2, "name": "rust", "status": "completed", "conclusion": "cancelled", "app": {"id": 15368}}]}),
    ] {
        let mut w = W::own();
        w.pg_corpus_present = true;
        w.gh_ci = Some(GhCiMock::OkJson(payload.clone()));
        let mut r = w.request();
        r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        r["checkouts"] = json!([w.co_path("a")]);
        r["pc"] = json!({"host": "pc", "ssh": "apcheck@pc", "bin": "/usr/local/bin/ont"});
        r["pc_stage"] =
            json!({"host": "pc-stage", "ssh": "apstage@pc-s", "bin": "/usr/local/bin/ont"});
        r["cloud"] = json!({"host": "cloud", "ssh": "apcheck@cloud", "bin": "/usr/local/bin/ont"});
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (exit, end(&v)),
            (2, ("refused", "deliver_ci_pending")),
            "{payload}: {v}"
        );
        assert!(w.applies("start_install").is_empty(), "{payload}");
        assert!(etc_rows(&v).is_empty(), "{payload}");
        assert!(w.at_checkouts().is_empty(), "{payload}");
        assert!(w.applies("mark_merge_installed").is_empty(), "{payload}");
        assert!(
            w.calls.iter().all(|(p, a, _)| {
                p != "tailscale"
                    && !(p == "bash"
                        && a.get(2).map(String::as_str) == Some("ap-deliver-ont-pg-corpus"))
            }),
            "{payload}"
        );
        for spoke in ["etc", "checkouts", "merges", "pc", "pc_stage", "cloud"] {
            assert!(v[spoke].is_null(), "spoke {spoke} should be null: {v}");
        }
        assert!(v.get("ont_pg_corpus").is_none_or(Value::is_null), "{v}");
    }
}

// spec: specs/ap/deliver.md#R83
#[test]
fn r83_ci_gate_failed_conclusions_refuse_with_deliver_ci_failed() {
    for conclusion in [
        json!("failure"),
        json!("timed_out"),
        json!("action_required"),
        json!("startup_failure"),
        json!("stale"),
        json!("neutral"),
        json!("skipped"),
        Value::Null,
    ] {
        let mut w = W::new();
        w.gh_ci = Some(GhCiMock::OkJson(json!({
            "total_count": 1,
            "check_runs": [{"id": 10, "name": "rust", "status": "completed", "conclusion": conclusion, "app": {"id": 15368}}]
        })));
        let mut r = w.request();
        r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (exit, end(&v)),
            (2, ("refused", "deliver_ci_failed")),
            "{conclusion}: {v}"
        );
        assert!(w.applies("start_install").is_empty());
    }
}

// spec: specs/ap/deliver.md#R83
#[test]
fn r83_ci_gate_unverified_errors_and_truncation() {
    for mock in [
        GhCiMock::SpawnError,
        GhCiMock::Raw {
            success: false,
            exit: Some(1),
            stdout: "bad auth".into(),
        },
        GhCiMock::Raw {
            success: true,
            exit: Some(0),
            stdout: "{not json".into(),
        },
        GhCiMock::OkJson(json!({"total_count": 1})),
        GhCiMock::OkJson(json!({
            "total_count": 2,
            "check_runs": [{"id": 1, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}]
        })),
        // Missing / nonnumeric / zero check-run IDs (including beside an older success)
        // must fail closed as unverified.
        GhCiMock::OkJson(json!({
            "total_count": 2,
            "check_runs": [
                {"id": 100, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}},
                {"name": "rust", "status": "completed", "conclusion": "failure", "app": {"id": 15368}}
            ]
        })),
        GhCiMock::OkJson(json!({
            "total_count": 2,
            "check_runs": [
                {"id": 100, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}},
                {"id": "abc", "name": "rust", "status": "completed", "conclusion": "failure", "app": {"id": 15368}}
            ]
        })),
        GhCiMock::OkJson(json!({
            "total_count": 2,
            "check_runs": [
                {"id": 100, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}},
                {"id": 0, "name": "rust", "status": "completed", "conclusion": "failure", "app": {"id": 15368}}
            ]
        })),
    ] {
        let mut w = W::new();
        w.gh_ci = Some(mock);
        let mut r = w.request();
        r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (exit, end(&v)),
            (2, ("refused", "deliver_ci_unverified")),
            "{v}"
        );
        assert!(w.applies("start_install").is_empty());
    }
}

// spec: specs/ap/deliver.md#R83
#[test]
fn r83_a_refused_reading_of_the_tip_says_what_github_said() {
    let mut w = W::new();
    w.gh_ci = Some(GhCiMock::Raw {
        success: false,
        exit: Some(1),
        stdout: r#"{"message":"Resource not accessible by personal access token"}"#.into(),
    });
    let mut r = w.request();
    r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
    let (v, exit) = w.run_with(&r);
    let refused = (2, ("refused", "deliver_ci_unverified"));
    assert_eq!((exit, end(&v)), refused, "{v}");
    assert_eq!(v["detail"]["why"], "actions_unreadable", "{v}");
    let said = "Resource not accessible by personal access token";
    assert_eq!(v["detail"]["said"], said, "{v}");
    assert_eq!(w.gh_calls.len(), 1, "no other credential, no retry");
}

// spec: specs/ap/deliver.md#R83
#[test]
fn r83_ci_gate_wrong_app_id_and_rerun_selection() {
    // A job `rust` of another workflow file is no evidence -> deliver_ci_pending.
    let mut w = W::new();
    w.gh_ci = Some(GhCiMock::OkJson(json!({
        "total_count": 1,
        "check_runs": [{"id": 50, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 99999}}]
    })));
    let mut r = w.request();
    r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
    let (v, exit) = w.run_with(&r);
    assert_eq!(
        (exit, end(&v)),
        (2, ("refused", "deliver_ci_pending")),
        "{v}"
    );

    // Rerun: older failure (id: 100) + newer success (id: 200) -> passed with id 200.
    let mut w = W::new();
    w.gh_ci = Some(GhCiMock::OkJson(json!({
        "total_count": 2,
        "check_runs": [
            {"id": 100, "name": "rust", "status": "completed", "conclusion": "failure", "app": {"id": 15368}},
            {"id": 200, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}
        ]
    })));
    let mut r = w.request();
    r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
    let (v, exit) = w.run_with(&r);
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert_eq!(v["ci_gate"]["check_run_id"], 200);

    // E-4: older success (id: 100) must NOT mask a newer pending or failed run (reversed order too).
    for (runs, want_code) in [
        (
            json!([
                {"id": 201, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}},
                {"id": 100, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}
            ]),
            "deliver_ci_pending",
        ),
        (
            json!([
                {"id": 202, "name": "rust", "status": "completed", "conclusion": "failure", "app": {"id": 15368}},
                {"id": 100, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}
            ]),
            "deliver_ci_failed",
        ),
    ] {
        let mut w = W::new();
        w.gh_ci = Some(GhCiMock::OkJson(json!({
            "total_count": 2,
            "check_runs": runs
        })));
        let mut r = w.request();
        r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        let (v, exit) = w.run_with(&r);
        assert_eq!((exit, end(&v)), (2, ("refused", want_code)), "{v}");
    }
}

// spec: specs/ap/deliver.md#R13
// spec: specs/ap/deliver.md#R85
#[test]
fn r85_ci_override_is_refused_as_unknown_member() {
    let w = W::new();
    for with_gate in [false, true] {
        let mut r = w.request();
        if with_gate {
            r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        }
        r["ci_override"] = json!("ow-1");
        let (v, exit) = check_request(&r);
        assert_eq!((exit, end(&v)), (2, ("refused", "invalid_input")), "{v}");
        assert_eq!(v["detail"]["field"], "ci_override", "{v}");
    }
}

// spec: specs/ap/deliver.md#R85
#[test]
fn r85_rollback_skips_gh_and_all_post_deliver_spokes() {
    // E-6: rollback makes 0 gh calls and leaves etc/ont_pg_corpus/checkouts/merges/pc/pc_stage/cloud untouched.
    let mut w = W::own();
    let repo = "park-kyungchan/lifecycle-platform";
    w.name = "lifecycle-platform";
    w.pg_corpus_present = true;
    installed_by_a(&mut w);
    hf2_set_repo(&mut w, repo);
    w.gh_ci = Some(GhCiMock::Panic);
    let mut r = w.rollback();
    r["repository"] = json!(repo);
    r["etc"] = json!({"repository": repo, "url": XURL});
    r["checkouts"] = json!([w.co_path("a")]);
    r["pc"] = json!({"host": "pc", "ssh": "apcheck@pc", "bin": "/usr/local/bin/ont"});
    r["pc_stage"] = json!({"host": "pc-stage", "ssh": "apstage@pc-s", "bin": "/usr/local/bin/ont"});
    r["cloud"] = json!({"host": "cloud", "ssh": "apcheck@cloud", "bin": "/usr/local/bin/ont"});
    let (v, exit) = w.run_with(&r);
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert!(w.gh_calls.is_empty());
    assert!(etc_rows(&v).is_empty());
    assert!(w.at_checkouts().is_empty());
    assert!(w.applies("mark_merge_installed").is_empty());
    assert!(w.calls.iter().all(|(p, a, _)| {
        p != "tailscale"
            && !(p == "bash" && a.get(2).map(String::as_str) == Some("ap-deliver-ont-pg-corpus"))
    }));
    for spoke in ["etc", "checkouts", "merges", "pc", "pc_stage", "cloud"] {
        assert!(v[spoke].is_null(), "spoke {spoke} should be untouched: {v}");
    }
    assert!(v.get("ont_pg_corpus").is_none_or(Value::is_null), "{v}");
}

// spec: specs/ap/deliver.md#R80
// spec: specs/ap/deliver.md#R83
#[test]
fn r83_ap_pass_reports_ci_refusal_code() {
    const CASE: &str = "AP_TEST_HF2_CI_PASS";
    if std::env::var(CASE).is_ok() {
        let mut w = W::new();
        w.invocation = Some("inv-hf2-ci-pending".into());
        w.gh_ci = Some(GhCiMock::OkJson(
            json!({"total_count": 0, "check_runs": []}),
        ));
        let mut r = w.request();
        r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
        let (v, exit) = w.run_with(&r);
        assert_eq!(
            (exit, end(&v)),
            (2, ("refused", "deliver_ci_pending")),
            "{v}"
        );
        return;
    }
    let err = run_pass_case("r83_ap_pass_reports_ci_refusal_code", CASE, "pending");
    let pass = parse_one_pass_line(&err);
    assert_eq!(
        pass_member(&pass, "deliver")["member_result"],
        "failed",
        "{pass}"
    );
    assert_eq!(
        pass_member(&pass, "deliver")["reason_code"],
        "deliver_ci_pending",
        "{pass}"
    );
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_pg_ddl_ok_distinct_from_deliver() {
    const CASE: &str = "AP_TEST_R80_PG_DDL_OK";
    if let Ok(mode) = std::env::var(CASE) {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        let store = w.t.join("pg-store");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("backend.json"), r#"{"backend":"postgresql"}"#).unwrap();
        w.extra_env
            .push(("ONT_STORE_DIR".into(), store.to_string_lossy().into_owned()));
        w.invocation = Some("inv-pg-ddl-ok".into());
        w.pg_ddl_mock = Some(match mode.as_str() {
            "held_legacy" => PgDdlMock::HeldLegacy,
            _ => PgDdlMock::CurrentOk,
        });
        let (v, exit) = w.run();
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        return;
    }

    let err_cur = run_pass_case(
        "r80_pass_line_pg_ddl_ok_distinct_from_deliver",
        CASE,
        "current",
    );
    let p_cur = parse_one_pass_line(&err_cur);
    assert_eq!(
        pass_member(&p_cur, "deliver")["member_result"],
        "ok",
        "{p_cur}"
    );
    let pg_cur = pass_member(&p_cur, "pg_ddl");
    assert_eq!(pg_cur["member_result"], "ok", "{p_cur}");
    assert_eq!(pg_cur["reason_code"], "current", "{p_cur}");
    assert_eq!(pg_cur["detail"], "domains=1", "{p_cur}");

    let err_leg = run_pass_case(
        "r80_pass_line_pg_ddl_ok_distinct_from_deliver",
        CASE,
        "held_legacy",
    );
    let p_leg = parse_one_pass_line(&err_leg);
    assert_eq!(
        pass_member(&p_leg, "deliver")["member_result"],
        "ok",
        "{p_leg}"
    );
    let pg_leg = pass_member(&p_leg, "pg_ddl");
    assert_eq!(pg_leg["member_result"], "ok", "{p_leg}");
    assert_eq!(pg_leg["reason_code"], "held_legacy", "{p_leg}");
    assert_eq!(pg_leg["detail"], "mode=engine_lacks_pg", "{p_leg}");
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_pg_ddl_failed_emits_pg_ddl_failed() {
    const CASE: &str = "AP_TEST_R80_PG_DDL_FAIL";
    if let Ok(mode) = std::env::var(CASE) {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        let store = w.t.join("pg-store");
        std::fs::create_dir_all(&store).unwrap();
        let backend = match mode.as_str() {
            "unknown_backend" => r#"{"backend":"mystery"}"#,
            _ => r#"{"backend":"postgresql"}"#,
        };
        std::fs::write(store.join("backend.json"), backend).unwrap();
        w.extra_env
            .push(("ONT_STORE_DIR".into(), store.to_string_lossy().into_owned()));
        w.invocation = Some("inv-pg-ddl-fail".into());
        w.pg_ddl_mock = Some(PgDdlMock::CheckDdlFailed);
        let (v, exit) = w.run();
        assert_eq!((exit, end(&v)), (2, ("refused", "pg_ddl_failed")), "{v}");
        return;
    }

    let err_chk = run_pass_case(
        "r80_pass_line_pg_ddl_failed_emits_pg_ddl_failed",
        CASE,
        "check_ddl",
    );
    let p_chk = parse_one_pass_line(&err_chk);
    let d_chk = pass_member(&p_chk, "deliver");
    assert_eq!(d_chk["member_result"], "failed", "{p_chk}");
    assert_eq!(d_chk["reason_code"], "pg_ddl_failed", "{p_chk}");
    let pg_chk = pass_member(&p_chk, "pg_ddl");
    assert_eq!(pg_chk["member_result"], "failed", "{p_chk}");
    assert_eq!(pg_chk["reason_code"], "pg_ddl_failed", "{p_chk}");
    assert_eq!(pg_chk["detail"], "step=check-ddl,domain=work", "{p_chk}");

    let err_unk = run_pass_case(
        "r80_pass_line_pg_ddl_failed_emits_pg_ddl_failed",
        CASE,
        "unknown_backend",
    );
    let p_unk = parse_one_pass_line(&err_unk);
    let pg_unk = pass_member(&p_unk, "pg_ddl");
    assert_eq!(pg_unk["member_result"], "failed", "{p_unk}");
    assert_eq!(pg_unk["reason_code"], "pg_ddl_failed", "{p_unk}");
    assert_eq!(pg_unk["detail"], "why=unknown_backend", "{p_unk}");
}

// spec: specs/ap/deliver.md#R80
#[test]
fn r80_pass_line_pg_ddl_absent_on_sqlite() {
    const CASE: &str = "AP_TEST_R80_PG_DDL_ABSENT";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        w.invocation = Some("inv-pg-ddl-absent".into());
        let (v, exit) = w.run();
        assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");
        return;
    }

    let err = run_pass_case("r80_pass_line_pg_ddl_absent_on_sqlite", CASE, "1");
    let p = parse_one_pass_line(&err);
    assert_eq!(pass_member(&p, "deliver")["member_result"], "ok", "{p}");
    assert!(
        p["members"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["member"] != "pg_ddl"),
        "unexpected pg_ddl member on sqlite backend: {p}"
    );
}

// spec: specs/ap/deliver.md#R82
// spec: specs/ap/deliver.md#R83
#[test]
fn r82_ci_gate_uses_stage_tokens_and_fails_closed_on_bad_token() {
    // Valid stage token injects GH_TOKEN via call_gh.
    let mut w = W::new();
    let tok_path = w.t.join("stage.tok");
    let synthetic_tok = format!("{}{}", "github_pat_", "deliverTestToken0123456789");
    std::fs::write(&tok_path, format!("{synthetic_tok}\n")).unwrap();
    let pol_path = w.t.join("policy.json");
    std::fs::write(
        &pol_path,
        json!({"units": {"github": {"stage_tokens": {"o/r": tok_path.to_str().unwrap()}}}})
            .to_string(),
    )
    .unwrap();
    w.policy = Some(pol_path.clone());
    w.gh_ci = Some(GhCiMock::OkJson(hf2_live_rust_fixture()));
    let mut r = w.request();
    r["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
    let (v, exit) = w.run_with(&r);
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert_eq!(w.gh_calls.len(), 2);
    assert_eq!(w.gh_env_keys, vec![vec!["GH_TOKEN".to_owned()]; 2]);

    // Malformed stage token fails closed as deliver_ci_unverified without invoking gh.
    let mut w2 = W::new();
    let bad_tok = w2.t.join("bad.tok");
    std::fs::write(&bad_tok, "invalid-token-format\n").unwrap();
    let bad_pol = w2.t.join("policy.json");
    std::fs::write(
        &bad_pol,
        json!({"units": {"github": {"stage_tokens": {"o/r": bad_tok.to_str().unwrap()}}}})
            .to_string(),
    )
    .unwrap();
    w2.policy = Some(bad_pol);
    w2.gh_ci = Some(GhCiMock::Panic);
    let mut r2 = w2.request();
    r2["ci_gate"] = json!({"required_check": "rust", "app_id": 15368});
    let (v2, exit2) = w2.run_with(&r2);
    assert_eq!(
        (exit2, end(&v2)),
        (2, ("refused", "deliver_ci_unverified")),
        "{v2}"
    );
    assert!(w2.gh_calls.is_empty());
}

// spec: specs/ap/deliver.md#R15
// spec: specs/ap/deliver.md#R18
#[test]
fn r15_commit_without_sha256sums_install_drift_missing_and_space_path() {
    let space = "runtime-references/note with space.md".to_owned();

    // Forward install from a commit with SHA256SUMS to a commit without SHA256SUMS, including a path with a space.
    let mut w = W::new();
    w.extra_content = vec![space.clone()];
    w.no_sums.insert(c(2));
    std::fs::write(w.tarball(), tar_files(Some(&c(0)), &w.extra_content)).unwrap();
    let (v, exit) = w.run();
    assert_eq!((exit, end(&v)), (0, ("installed", "")), "{v}");
    assert_eq!(v["to"], json!(c(2)));
    assert_eq!(v["rollback_content"], json!(w.tarball()));

    // A commit without SHA256SUMS already installed ends `current`.
    let mut cur = W::new();
    cur.extra_content = vec![space.clone()];
    cur.no_sums.insert(c(2));
    (cur.file, cur.tree, cur.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    let (v, exit) = cur.run();
    assert_eq!((exit, end(&v)), (0, ("current", "")), "{v}");

    // A changed installed file (drift) under a commit without SHA256SUMS is refused `pair_differs`.
    let mut drifted = W::new();
    drifted.extra_content = vec![space.clone()];
    drifted.no_sums.insert(c(2));
    (drifted.file, drifted.tree, drifted.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    drifted
        .tree_overrides
        .insert(space.clone(), Some(b"drifted bytes\n".to_vec()));
    let (v, exit) = drifted.run();
    assert_eq!((exit, end(&v)), (2, ("refused", "pair_differs")), "{v}");

    // A missing installed file under a commit without SHA256SUMS is refused `pair_differs`.
    let mut missing = W::new();
    missing.extra_content = vec![space.clone()];
    missing.no_sums.insert(c(2));
    (missing.file, missing.tree, missing.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    missing.tree_overrides.insert(space, None);
    let (v, exit) = missing.run();
    assert_eq!((exit, end(&v)), (2, ("refused", "pair_differs")), "{v}");
}

// spec: specs/ap/deliver.md#R15
// spec: specs/ap/deliver.md#R33
#[test]
fn r33_rollback_between_commits_with_and_without_sha256sums() {
    let space = "runtime-references/note with space.md".to_owned();
    let write_tarball = |w: &W, commit: &str| {
        let tarball = w.tarball();
        let tb_bytes = tar_files(Some(commit), &w.extra_content);
        std::fs::write(&tarball, &tb_bytes).unwrap();
        let tb_name = std::path::Path::new(&tarball)
            .file_name()
            .unwrap()
            .to_string_lossy();
        std::fs::write(
            format!("{tarball}.sha256"),
            format!("{}  {tb_name}\n", sha(&tb_bytes)),
        )
        .unwrap();
        std::fs::write(
            format!("{tarball}.paths"),
            "AGENTS.md\nruntime-references\nskills/a\n",
        )
        .unwrap();
        tarball
    };

    // Direction 1: rollback from a commit without SHA256SUMS (c(2)) to one with SHA256SUMS (c(0)),
    // with changed content and a path with a space.
    let mut w1 = W::new();
    w1.extra_content = vec![space.clone()];
    w1.no_sums.insert(c(2));
    installed_by_a(&mut w1);
    write_tarball(&w1, &c(0));
    let (v1, exit1) = rolls(&mut w1);
    assert_eq!((exit1, end(&v1)), (0, ("installed", "")), "{v1}");
    assert_eq!(v1["from"], json!(c(2)));
    assert_eq!(v1["to"], json!(c(0)));

    // Direction 2: rollback from a commit with SHA256SUMS (c(2)) to one without SHA256SUMS (c(0)),
    // with changed content and a path with a space.
    let mut w2 = W::new();
    w2.extra_content = vec![space.clone()];
    w2.no_sums.insert(c(0));
    installed_by_a(&mut w2);
    write_tarball(&w2, &c(0));
    let (v2, exit2) = rolls(&mut w2);
    assert_eq!((exit2, end(&v2)), (0, ("installed", "")), "{v2}");
    assert_eq!(v2["from"], json!(c(2)));
    assert_eq!(v2["to"], json!(c(0)));

    // Unchanged content across the boundary (no-sums -> with-sums) has byte-equal manifests,
    // so rollback succeeds without needing a content tarball handle.
    let mut w3 = W::new();
    w3.extra_content = vec![space];
    w3.same_content = true;
    w3.no_sums.insert(c(2));
    installed_by_a(&mut w3);
    w3.installs.last_mut().unwrap()["rollback_content"] = Value::Null;
    let (v3, exit3) = rolls(&mut w3);
    assert_eq!((exit3, end(&v3)), (0, ("installed", "")), "{v3}");
    assert_eq!(v3["to"], json!(c(0)));
}

// ---- The release of a train landing (R87 to R89) ------------------------------------------------

/// What GitHub says about the run of the train that tested the tip, and the archive it sends. A case changes one
/// thing of the right answer.
#[derive(Clone)]
struct Hub {
    down: bool,
    expected_workflow: &'static str,
    expected_branch: &'static str,
    appear_after: usize,
    complete_after: usize,
    run_reads: usize,
    run: Value,
    runs_total: Option<Value>,
    artifacts: Vec<Value>,
    artifacts_total: Option<Value>,
    /// The entries of the archive: name, Unix mode, bytes.
    files: Vec<(String, u32, Vec<u8>)>,
    archive: Vec<u8>,
    download_exit: i32,
}
impl Hub {
    fn for_run(workflow: &'static str, branch: &'static str, tip: &str, engine: &str) -> Self {
        let home = json!({"id": 1, "full_name": "o/r"});
        let mut hub = Self {
            down: false,
            expected_workflow: workflow,
            expected_branch: branch,
            appear_after: 0,
            complete_after: 0,
            run_reads: 0,
            run: json!({"id": 7001, "path": workflow, "event": "push", "status": "completed",
                "conclusion": "success", "head_branch": branch, "head_sha": tip,
                "repository": home, "head_repository": home}),
            runs_total: None,
            artifacts: vec![json!({"id": 9001, "name": "release", "expired": false,
                "workflow_run": {"id": 7001, "head_branch": branch, "head_sha": tip,
                    "repository_id": 1, "head_repository_id": 1}})],
            artifacts_total: None,
            files: vec![],
            archive: vec![],
            download_exit: 0,
        };
        for (name, text) in [
            ("ap", format!("ap 0.1.0 {tip}\n")),
            ("ont", format!("ont 0.1.0 {engine}\n")),
            ("ont-pg-corpus", "corpus\n".to_owned()),
        ] {
            hub.files.push((name.into(), 0o100_644, text.into_bytes()));
        }
        hub.files.push(("manifest.json".into(), 0o100_644, vec![]));
        hub.manifest(json!({"schema": 1, "commit": tip, "engine_tree": engine, "run_id": 7001}));
        hub
    }
    fn right(tip: &str, engine: &str) -> Self {
        Self::for_run(".github/workflows/rust.yml", "train/mg-1", tip, engine)
    }
    fn main_release(tip: &str, engine: &str) -> Self {
        Self::for_run(".github/workflows/release.yml", "main", tip, engine)
    }
    /// The manifest with these members and the digests of the files as they are; then the archive.
    fn manifest(&mut self, mut with: Value) {
        for (name, _, bytes) in &self.files[..3] {
            with["files"][name] = json!(sha(bytes));
        }
        self.files[3].2 = with.to_string().into_bytes();
        self.pack();
    }
    /// Other bytes of one file, which the manifest names.
    fn file(&mut self, n: usize, text: &str) {
        self.files[n].2 = text.as_bytes().to_vec();
        let old: Value = serde_json::from_slice(&self.files[3].2).unwrap();
        self.manifest(old);
    }
    /// The archive of the files, with the digest and the size GitHub states of it.
    fn pack(&mut self) {
        self.archive = zip(&self.files);
        self.artifacts[0]["digest"] = json!(format!("sha256:{}", sha(&self.archive)));
        self.artifacts[0]["size_in_bytes"] = json!(self.archive.len());
    }
}
/// A ZIP file whose entries are stored without compression, as the workflow uploads them.
fn zip(files: &[(String, u32, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut directory) = (vec![], vec![]);
    let two = |n: usize| u16::try_from(n).unwrap().to_le_bytes();
    let four = |n: usize| u32::try_from(n).unwrap().to_le_bytes();
    for (name, mode, bytes) in files {
        let at = out.len();
        out.extend(b"PK\x03\x04");
        out.extend([0; 22]);
        out.extend(two(name.len()));
        out.extend(two(0));
        out.extend(name.as_bytes());
        out.extend(bytes);
        directory.extend(b"PK\x01\x02");
        directory.extend([0; 16]);
        directory.extend(four(bytes.len()));
        directory.extend(four(bytes.len()));
        directory.extend(two(name.len()));
        directory.extend([0; 8]);
        directory.extend((mode << 16).to_le_bytes());
        directory.extend(four(at));
        directory.extend(name.as_bytes());
    }
    let at = out.len();
    let size = directory.len();
    out.extend(directory);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(two(files.len()));
    out.extend(two(files.len()));
    out.extend(four(size));
    out.extend(four(at));
    out.extend(two(0));
    out
}
/// A binary of the release as the fake runs it: its bytes are the line of its `--version`, then `broken` when it
/// does nothing else; `crash` does not run at all.
fn released(program: &str, a: &[String], body: &Value) -> Answer {
    let text = std::fs::read_to_string(program).unwrap();
    let (dir, name) = program.rsplit_once('/').unwrap();
    if text.starts_with("crash") {
        return W::reply(127, "");
    }
    if a == ["--version"] {
        return W::text(true, text.lines().next().unwrap());
    }
    match name {
        "ap" => assert!(a == ["deliver", "check"] && body["repository"] == "o/r"),
        "ont" => {
            assert_eq!(
                a,
                args(&["schema", "gen", &format!("{dir}/work.schema.json")])
            );
            assert!(std::fs::read_to_string(&a[2]).unwrap().contains("version"));
        }
        other => assert_eq!((other, a), ("ont-pg-corpus", &args(&["help"])[..])),
    }
    W::text(!text.contains("broken"), "ok\n")
}
impl W {
    fn dies(&self) {
        assert!(
            self.kill_at != Some(self.calls.len()),
            "the call is killed here"
        );
    }
    fn launch_download(
        &mut self,
        argv: &[String],
        [stdin, mut stdout, stderr]: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        let hub = self.hub.clone().unwrap();
        assert_eq!(
            argv,
            args(&[
                "prlimit",
                "--fsize=134217728",
                "timeout",
                "--kill-after=5",
                "120",
                "gh",
                "api",
                "repos/o/r/actions/artifacts/9001/zip"
            ])
        );
        std::io::Write::write_all(&mut stdout, &hub.archive)?;
        marked("sh")
            .args(["-c", "exit \"$1\"", "sh", &hub.download_exit.to_string()])
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn_marked()
    }
    /// The policy's switch is on, and the store's record of the tip's landing names a run of the train.
    fn train(mut self) -> Self {
        let policy = self.t.join("policy.json");
        std::fs::write(
            &policy,
            json!({"deliver": {"train_release": true}}).to_string(),
        )
        .unwrap();
        self.policy = Some(policy);
        let tip = self.tip();
        self.merge_row("closed", "landed", &tip, "success", "o/r");
        self.merges[0]["mode"] = json!("machine_merge");
        self.hub = Some(Hub::right(&tip, &self.pin));
        self
    }
    /// The policy's switch is on, and the store's record of the tip's landing is an up-to-date merge on main.
    fn up_to_date(self) -> Self {
        let mut w = self.train();
        w.merges[0]["mode"] = json!("up_to_date");
        let tip = w.tip();
        w.hub = Some(Hub::main_release(&tip, &w.pin));
        w
    }
    /// The words of each `install` of the script `name` (`install-ap.sh`, `install-ont.sh`).
    fn installs_of(&self, name: &str) -> Vec<Vec<String>> {
        let runs = self
            .calls
            .iter()
            .filter(|(p, a, _)| p == "bash" && a[0].ends_with(name) && a[1] == "install");
        runs.map(|(_, a, _)| a[1..].to_vec()).collect()
    }
    /// The words that hand an installer the file `n` of the release.
    fn release_words(&self, n: usize) -> Vec<String> {
        let (name, _, bytes) = &self.hub.as_ref().unwrap().files[n];
        args(&[
            "install",
            &self.tip(),
            "--file",
            &self.p(&format!("state/release/{name}")),
            &sha(bytes),
        ])
    }
}

// spec: specs/ap/deliver.md#R87
// spec: specs/ap/deliver.md#R89
#[test]
fn r87_a_train_landing_installs_the_release_and_builds_nothing() {
    let mut w = W::new().train();
    // No room for a build, and another build holds the lock: neither is asked for.
    (w.free, w.build_busy) = (2_000, true);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let digest = w.hub.as_ref().unwrap().artifacts[0]["digest"].clone();
    assert_eq!(
        v["release"],
        json!({"source": "train", "why": null, "run": 7001, "artifact": 9001, "digest": digest})
    );
    assert_eq!(w.installs_of("install-ap.sh"), [w.release_words(0)]);
    assert!(
        !w.calls.iter().any(|(p, _, _)| p == "flock"),
        "{:?}",
        w.calls
    );
    // It was tried out before the attempt began, and nothing of it is left.
    assert!(w.at("state/release/ap").unwrap() < w.at("start_install").unwrap());
    assert!(!w.t.join("state/release").exists());
    // The copies still need room.
    let mut w = W::new().train();
    w.free = 1_000;
    let (v, exit) = w.run();
    refused(&w, &v, exit, "disk_low");
    assert!(!w.t.join("state/release").exists());
}

// spec: specs/ap/deliver.md#R89
#[test]
fn r89_the_engine_and_the_corpus_program_come_from_the_release_of_the_same_commit() {
    let mut w = W::engine_tree().train();
    w.pg_corpus_present = true;
    w.pg_corpus_mode = Some("install");
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        (v["target"].as_str(), v["to"].as_str()),
        (Some(ENGINE), Some(etree().as_str()))
    );
    assert_eq!(w.installs_of("install-ont.sh"), [w.release_words(1)]);
    assert_eq!(v["ont_pg_corpus"]["result"], "installed", "{v}");
    let step = w
        .calls
        .iter()
        .find(|(p, a, _)| p == "bash" && a[0] == "-c")
        .unwrap();
    let words = step.1.clone();
    assert_eq!(words[11..], w.release_words(2)[3..]);
    // The next call installs the pair from the same run.
    w.settle();
    let (v, exit) = w.run();
    assert_eq!(
        (end(&v), exit, v["target"].as_str()),
        (("installed", ""), 0, Some(TARGET)),
        "{v}"
    );
    assert_eq!(w.installs_of("install-ap.sh"), [w.release_words(0)]);
    // The step itself, run: it copies the file and asks neither Git nor Cargo (the clone is no repository).
    let (file, target) = (PathBuf::from(&words[11]), w.t.join("ont-bin/ont-pg-corpus"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"corpus\n").unwrap();
    let ran = call_locked("bash", &words, &Value::Null).unwrap();
    let said = String::from_utf8(ran.stdout).unwrap();
    assert!(
        ran.success && said.starts_with(&format!("OK {} ", sha(b"corpus\n"))),
        "{said}"
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"corpus\n");
    // A file that is another than its digest says is taken back.
    std::fs::write(&file, b"other\n").unwrap();
    assert!(!call_locked("bash", &words, &Value::Null).unwrap().success);
    assert_eq!(std::fs::read(&target).unwrap(), b"corpus\n");
}

// spec: specs/ap/deliver.md#R88
#[test]
fn r88_a_release_that_is_another_than_it_must_be_is_refused() {
    type Case = (&'static str, &'static str, fn(&mut Hub));
    let cases: [Case; 31] = [
        ("another repository", "run", |h| {
            h.run["repository"]["full_name"] = json!("x/r")
        }),
        ("a fork's run", "run", |h| {
            h.run["head_repository"]["full_name"] = json!("x/r")
        }),
        ("a run without an id", "run", |h| {
            h.run["id"] = Value::Null;
            h.artifacts[0]["workflow_run"]["id"] = Value::Null;
            h.manifest(
                json!({"commit": c(2), "engine_tree": "e".repeat(40), "run_id": Value::Null}),
            );
        }),
        ("a run with a string id", "run", |h| {
            h.run["id"] = json!("7001/../other")
        }),
        ("a run with a zero id", "run", |h| h.run["id"] = json!(0)),
        ("a run without a repository id", "run", |h| {
            h.run["repository"] = json!({"full_name": "o/r"});
            h.run["head_repository"] = json!({"full_name": "o/r"});
            h.artifacts[0]["workflow_run"]["repository_id"] = Value::Null;
            h.artifacts[0]["workflow_run"]["head_repository_id"] = Value::Null;
        }),
        ("a run whose head repository id differs", "run", |h| {
            h.run["head_repository"]["id"] = json!(2)
        }),
        ("another workflow", "run", |h| {
            h.run["path"] = json!(".github/workflows/other.yml")
        }),
        ("a pull request's run", "run", |h| {
            h.run["event"] = json!("pull_request")
        }),
        ("another branch", "run", |h| {
            h.run["head_branch"] = json!("train/mg-2")
        }),
        ("another commit", "run", |h| h.run["head_sha"] = json!(c(1))),
        ("an artifact without an id", "artifact", |h| {
            h.artifacts[0]["id"] = Value::Null
        }),
        ("an artifact with a string id", "artifact", |h| {
            h.artifacts[0]["id"] = json!("9001/../other")
        }),
        ("an artifact with a zero id", "artifact", |h| {
            h.artifacts[0]["id"] = json!(0)
        }),
        ("another run's artifact", "artifact", |h| {
            h.artifacts[0]["workflow_run"]["id"] = json!(7000)
        }),
        ("an artifact of another commit", "artifact", |h| {
            h.artifacts[0]["workflow_run"]["head_sha"] = json!(c(1))
        }),
        ("an artifact of another branch", "artifact", |h| {
            h.artifacts[0]["workflow_run"]["head_branch"] = json!("main")
        }),
        ("a fork's artifact", "artifact", |h| {
            h.artifacts[0]["workflow_run"]["head_repository_id"] = json!(2)
        }),
        ("other bytes than GitHub states", "digest", |h| {
            h.archive[40] ^= 1
        }),
        ("a path out of the directory", "archive", |h| {
            h.files[0].0 = "../ap".into();
            h.pack();
        }),
        ("a link", "archive", |h| {
            h.files[0].1 = 0o120_777;
            h.pack();
        }),
        ("a file nobody expects", "archive", |h| {
            h.files.push(("extra".into(), 0o100_644, vec![]));
            h.pack();
        }),
        ("a file twice", "archive", |h| {
            h.files.push(h.files[0].clone());
            h.pack();
        }),
        ("a file missing", "archive", |h| {
            h.files.remove(2);
            h.pack();
        }),
        ("a manifest of another commit", "manifest", |h| {
            h.manifest(json!({"commit": c(1), "engine_tree": "e".repeat(40), "run_id": 7001}));
        }),
        ("a manifest of another engine", "manifest", |h| {
            h.manifest(json!({"commit": c(2), "engine_tree": "d".repeat(40), "run_id": 7001}));
        }),
        ("a manifest of another run", "manifest", |h| {
            h.manifest(json!({"commit": c(2), "engine_tree": "e".repeat(40), "run_id": 7000}));
        }),
        ("a manifest without a run id", "manifest", |h| {
            h.manifest(
                json!({"commit": c(2), "engine_tree": "e".repeat(40), "run_id": Value::Null}),
            );
        }),
        ("a file the manifest does not name", "manifest", |h| {
            h.files[1].2 = b"ont 0.1.0 other\n".to_vec();
            h.pack();
        }),
        ("an ap of another commit", "version", |h| {
            h.file(0, &format!("ap 0.1.0 {}\n", c(1)))
        }),
        ("an engine of another tree", "version", |h| {
            h.file(1, &format!("ont 0.1.0 {}\n", c(1)))
        }),
    ];
    for (name, why, change) in cases {
        let mut w = W::new().train();
        change(w.hub.as_mut().unwrap());
        let (v, exit) = w.run();
        refused(&w, &v, exit, "release_differs");
        assert_eq!(
            (v["detail"]["why"].as_str(), &v["release"]),
            (Some(why), &v["detail"]),
            "{name}: {v}"
        );
        assert!(!w.t.join("state/release").exists(), "{name}");
        assert!(!w.t.join("state/ap").exists(), "{name}");
        // A tip whose own policy has the switch off is built here, whatever the host's policy still says.
        w.settle();
        w.tip_switch = false;
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{name}: {v}");
    }
}

// spec: specs/ap/deliver.md#R88
#[test]
fn r88_without_a_release_this_host_builds_and_the_record_says_why() {
    type Case = (&'static str, fn(&mut W));
    fn hub(w: &mut W) -> &mut Hub {
        w.hub.as_mut().unwrap()
    }
    let cases: [Case; 22] = [
        ("no_train_run", |w| w.merges[0]["mode"] = json!("other")),
        ("no_train_run", |w| w.merges.clear()),
        ("no_train_run", |w| {
            w.merges[0]["id"]["native_key"] = json!("")
        }),
        ("github_unreadable", |w| hub(w).down = true),
        ("github_unreadable", |w| hub(w).runs_total = Some(json!(2))),
        ("github_unreadable", |w| {
            hub(w).runs_total = Some(Value::Null)
        }),
        ("github_unreadable", |w| {
            hub(w).artifacts_total = Some(json!(2))
        }),
        ("github_unreadable", |w| {
            hub(w).artifacts_total = Some(Value::Null)
        }),
        ("no_run", |w| hub(w).run = Value::Null),
        ("run_not_completed", |w| {
            hub(w).run["status"] = json!("in_progress")
        }),
        ("run_not_successful", |w| {
            hub(w).run["conclusion"] = json!("failure")
        }),
        ("no_artifact", |w| hub(w).artifacts.clear()),
        ("no_artifact", |w| {
            hub(w).artifacts[0]["name"] = json!("logs")
        }),
        ("artifact_expired", |w| {
            hub(w).artifacts[0]["expired"] = json!(true)
        }),
        ("artifact_too_large", |w| {
            hub(w).artifacts[0]["size_in_bytes"] = json!(134_217_729)
        }),
        ("artifact_without_digest", |w| {
            hub(w).artifacts[0]["digest"] = Value::Null
        }),
        ("download_failed", |w| hub(w).download_exit = 153),
        ("archive_unreadable", |w| {
            hub(w).archive = b"no archive".to_vec();
            hub(w).artifacts[0]["digest"] = json!(format!("sha256:{}", sha(b"no archive")));
        }),
        ("not_written", |w| {
            std::fs::create_dir_all(w.p("state")).unwrap();
            std::fs::write(w.p("state/release"), "a file").unwrap();
        }),
        ("does_not_run", |w| hub(w).file(1, "crash\n")),
        ("self_test_failed", |w| {
            hub(w).file(0, &format!("ap 0.1.0 {}\nbroken\n", c(2)))
        }),
        ("self_test_failed", |w| hub(w).file(2, "corpus\nbroken\n")),
    ];
    for (why, change) in cases {
        let mut w = W::new().train();
        w.advance_on_pause = std::time::Duration::from_secs(5);
        change(&mut w);
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{why}: {v}");
        assert_eq!(
            (&v["release"]["source"], &v["release"]["why"]),
            (&json!("build"), &json!(why)),
            "{v}"
        );
        assert_eq!(
            w.installs_of("install-ap.sh"),
            [args(&["install", &c(2)])],
            "{why}"
        );
        assert!(
            w.at("flock").is_some(),
            "{why}: a build asks for the build lock"
        );
        assert!(!w.t.join("state/release/ap").exists(), "{why}");
    }
    // Without the switch GitHub is not asked, and the record has no word of a release.
    let mut w = W::new().train();
    w.policy = None;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert!(v.get("release").is_none() && w.gh_calls.is_empty(), "{v}");
}

/// A call that dies at any one of its programs leaves the pair at one commit or the other. The calls after it
/// install the tip, still without a build, whatever the dead one left in the directory of the release.
// spec: specs/ap/deliver.md#R89
#[test]
fn r89_a_call_killed_at_any_step_is_made_up_by_the_next_ones() {
    let mut whole = W::new().train();
    whole.run();
    for n in 1..=whole.calls.len() {
        let mut w = W::new().train();
        w.kill_at = Some(n);
        let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.run()));
        assert!(died.is_err(), "program {n}");
        w.kill_at = None;
        w.settle();
        let (left, outside) = (w.t.join("state/release"), w.t.join("outside"));
        std::fs::create_dir_all(&left).unwrap();
        std::fs::write(&outside, "kept").unwrap();
        std::os::unix::fs::symlink(&outside, left.join("ap")).unwrap();
        let ended = (0..3).any(|_| {
            let (v, _) = w.run();
            w.settle();
            matches!(v["end"].as_str(), Some("installed" | "current"))
        });
        assert!(
            ended && w.file == Some(c(2)) && w.tree == Some(c(2)),
            "program {n}: {:?}",
            w.last()
        );
        assert!(
            w.installs_of("install-ap.sh")
                .iter()
                .all(|a| *a == w.release_words(0)),
            "program {n}"
        );
        assert_eq!(std::fs::read(&outside).unwrap(), b"kept", "program {n}");
    }
}

// spec: specs/ap/deliver.md#R87
// spec: specs/ap/deliver.md#R88
// spec: specs/ap/deliver.md#R89
#[test]
fn r87_an_up_to_date_landing_installs_the_main_release_and_builds_nothing() {
    // Waits while the main release run appears and completes, then installs with no local build.
    let mut w = W::new().up_to_date();
    (w.free, w.build_busy) = (2_000, true);
    w.advance_on_pause = std::time::Duration::from_secs(10);
    w.hub.as_mut().unwrap().appear_after = 1;
    w.hub.as_mut().unwrap().complete_after = 2;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let digest = w.hub.as_ref().unwrap().artifacts[0]["digest"].clone();
    assert_eq!(
        v["release"],
        json!({"source": "main", "why": null, "run": 7001, "artifact": 9001, "digest": digest})
    );
    assert_eq!(w.installs_of("install-ap.sh"), [w.release_words(0)]);
    assert!(
        !w.calls.iter().any(|(p, _, _)| p == "flock"),
        "{:?}",
        w.calls
    );
    assert!(!w.t.join("state/release").exists());
    assert_eq!(w.hub.as_ref().unwrap().run_reads, 4);

    // A foreign branch, wrong workflow, or altered archive is refused and installs nothing.
    for (name, why, change) in [
        (
            "a foreign branch",
            "run",
            (|h: &mut Hub| h.run["head_branch"] = json!("feature/x")) as fn(&mut Hub),
        ),
        ("another workflow", "run", |h| {
            h.run["path"] = json!(".github/workflows/rust.yml")
        }),
        ("a fork run", "run", |h| {
            h.run["head_repository"]["id"] = json!(2)
        }),
        ("a digest mismatch", "digest", |h| h.archive[40] ^= 1),
    ] {
        let mut w = W::new().up_to_date();
        change(w.hub.as_mut().unwrap());
        let (v, exit) = w.run();
        refused(&w, &v, exit, "release_differs");
        assert_eq!(v["detail"]["why"].as_str(), Some(why), "{name}: {v}");
        assert!(!w.t.join("state/release").exists(), "{name}");
    }

    // Without a landed merge record for tip, delivery never asks GitHub for a release.
    let mut w = W::new().up_to_date();
    w.merges.clear();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        (&v["release"]["source"], &v["release"]["why"]),
        (&json!("build"), &json!("no_train_run")),
        "{v}"
    );
    assert!(w.gh_calls.is_empty(), "{:?}", w.gh_calls);

    // If the main release run never appears, delivery falls back to a local build after 4 polls.
    let mut w = W::new().up_to_date();
    w.advance_on_pause = std::time::Duration::from_secs(10);
    w.hub.as_mut().unwrap().appear_after = 10;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        (&v["release"]["source"], &v["release"]["why"]),
        (&json!("build"), &json!("no_run")),
        "{v}"
    );
    assert_eq!(w.hub.as_ref().unwrap().run_reads, 4);
    assert!(w.at("flock").is_some());
}

#[derive(Clone)]
enum ProbeReply {
    Exit(i32, String),
    Timeout,
}

impl W {
    fn probe_kind(&self, program: &str, args: &[String]) -> Option<(&'static str, &'static str)> {
        let which = if program == self.p("bin/ap") || program == self.p("ont-bin/ont") {
            "installed"
        } else if program == self.p("state/release/ap") || program == self.p("state/release/ont") {
            "staged"
        } else {
            return None;
        };
        let is_ap = program.ends_with("/ap");
        let name = if is_ap {
            if args == ["status", "--brief"] {
                "status"
            } else if args == ["deliver", "check"] {
                "deliver_check"
            } else if args.first().map(String::as_str) == Some("check") {
                "check_here"
            } else {
                return None;
            }
        } else if args == ["search"] {
            "ont_search"
        } else if args.first().map(String::as_str) == Some("action")
            && args.get(1).map(String::as_str) == Some("validate")
        {
            "ont_validate"
        } else {
            return None;
        };
        Some((which, name))
    }
    fn probe_reply(&mut self, which: &str, name: &str, ms: u64) -> Answer {
        let reply = self
            .probe_mock
            .get_mut(&(which.to_owned(), name.to_owned()))
            .and_then(|q| {
                if q.len() > 1 {
                    q.pop_front()
                } else {
                    q.front().cloned()
                }
            });
        match reply {
            Some(ProbeReply::Timeout) => Err(Failure {
                code: "process_failed",
                field: name.to_owned(),
                detail: json!({"cause": "timeout", "ms": ms, "bound_ms": ms}),
            }),
            Some(ProbeReply::Exit(code, out)) => W::reply(code, &out),
            None => match name {
                "status" => W::text(true, "first rules:\nok\n"),
                "deliver_check" => W::text(true, "{\"status\":\"ok\"}\n"),
                "check_here" => W::text(true, ""),
                "ont_search" => W::text(true, "{\"status\":\"ok\",\"objects\":[]}\n"),
                "ont_validate" => {
                    W::text(true, "{\"status\":\"ok\",\"result\":{\"valid\":true}}\n")
                }
                _ => W::text(true, ""),
            },
        }
    }
    fn set_probe(&mut self, which: &str, name: &str, replies: Vec<ProbeReply>) {
        self.probe_mock
            .insert((which.to_owned(), name.to_owned()), replies.into());
    }
    fn train_with_probes(mut self) -> Self {
        let policy = self.t.join("policy.json");
        std::fs::write(
            &policy,
            json!({"deliver": {"train_release": true}}).to_string(),
        )
        .unwrap();
        self.policy = Some(policy);
        let tip = self.tip();
        self.merge_row("closed", "landed", &tip, "success", "o/r");
        self.merges[0]["mode"] = json!("machine_merge");
        self.hub = Some(Hub::right(&tip, &self.pin));
        self
    }
}

fn probe_row<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["probes"]["probes"]
        .as_array()
        .expect("probes array")
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("missing probe row {name}: {v}"))
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_ap_probes_detect_panic_refusal_missing_word_and_timeout() {
    for (probe, bad, want_why) in [
        (
            "status",
            ProbeReply::Exit(101, "SECRET_PANIC".into()),
            "exit_nonzero",
        ),
        (
            "status",
            ProbeReply::Exit(2, "SECRET_REFUSAL".into()),
            "exit_nonzero",
        ),
        (
            "status",
            ProbeReply::Exit(0, "SECRET_NO_HEADER".into()),
            "missing_word",
        ),
        (
            "deliver_check",
            ProbeReply::Exit(101, "SECRET_PANIC".into()),
            "exit_nonzero",
        ),
        (
            "deliver_check",
            ProbeReply::Exit(2, "SECRET_REFUSAL".into()),
            "exit_nonzero",
        ),
        (
            "check_here",
            ProbeReply::Exit(101, "SECRET_PANIC".into()),
            "exit_nonzero",
        ),
        (
            "check_here",
            ProbeReply::Exit(2, "SECRET_REFUSAL".into()),
            "exit_nonzero",
        ),
    ] {
        // Probes only record: difference is recorded and the install ends as before.
        let mut w = W::new().train_with_probes();
        w.set_probe("staged", probe, vec![bad.clone(), bad]);
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{probe}: {v}");
        assert!(v["probes"].get("mode").is_none(), "{probe}: {v}");
        assert!(v["probes"].get("bypassed").is_none(), "{probe}: {v}");
        assert_eq!(v["probes"]["result"], "differs", "{probe}: {v}");
        assert_eq!(v["probes"]["difference"]["probe"], probe, "{probe}: {v}");
        assert_eq!(
            v["probes"]["difference"]["installed_exit"], 0,
            "{probe}: {v}"
        );
        let row = probe_row(&v, probe);
        assert_eq!(row["result"], "differs", "{probe}: {v}");
        assert_eq!(row["why"], want_why, "{probe}: {v}");
        let text = v.to_string();
        assert!(!text.contains("SECRET_"), "probe output leaked: {text}");
    }

    // Timeout and exit 124 on check_here are no_answer, never differs.
    for (probe, timeout_reply) in [
        ("status", ProbeReply::Timeout),
        ("deliver_check", ProbeReply::Timeout),
        ("check_here", ProbeReply::Timeout),
        ("check_here", ProbeReply::Exit(124, "timed out".into())),
    ] {
        let mut w = W::new().train_with_probes();
        let req = w.timer();
        w.set_probe("staged", probe, vec![timeout_reply]);
        let (v, exit) = w.run_with(&req);
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{probe}: {v}");
        assert_eq!(v["probes"]["result"], "no_answer", "{probe}: {v}");
        assert_eq!(probe_row(&v, probe)["result"], "no_answer", "{probe}: {v}");
        assert_eq!(v["probes"]["difference"], Value::Null, "{probe}: {v}");
    }

    // Staged fails once and passes on retry: ok, not differs.
    let mut w = W::new().train_with_probes();
    let req = w.timer();
    w.set_probe(
        "staged",
        "status",
        vec![
            ProbeReply::Exit(101, "transient".into()),
            ProbeReply::Exit(0, "first rules:\nok\n".into()),
        ],
    );
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "ok", "{v}");

    // Verify env isolation for check_here and tip AP_POLICY_FILE for staged ap.
    let check_env = &w
        .probe_envs
        .iter()
        .find(|(wh, n, _)| wh == "staged" && n == "check_here")
        .expect("staged check_here env")
        .2;
    let keys: Vec<&str> = check_env.iter().map(|(k, _)| k.as_str()).collect();
    assert!(keys.contains(&"AP_CHECKS_LOG"), "{keys:?}");
    assert!(keys.contains(&"HOST_CARGO_LOCK"), "{keys:?}");
    assert!(keys.contains(&"AP_POLICY_FILE"), "{keys:?}");
    let inst_check_env = &w
        .probe_envs
        .iter()
        .find(|(wh, n, _)| wh == "installed" && n == "check_here")
        .expect("installed check_here env")
        .2;
    let inst_keys: Vec<&str> = inst_check_env.iter().map(|(k, _)| k.as_str()).collect();
    assert!(inst_keys.contains(&"AP_CHECKS_LOG"), "{inst_keys:?}");
    assert!(inst_keys.contains(&"HOST_CARGO_LOCK"), "{inst_keys:?}");
    assert!(!inst_keys.contains(&"AP_POLICY_FILE"), "{inst_keys:?}");
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_both_failing_reports_no_difference() {
    let mut w = W::new().train_with_probes();
    let req = w.timer();
    w.set_probe(
        "installed",
        "status",
        vec![ProbeReply::Exit(2, "down".into())],
    );
    w.set_probe("staged", "status", vec![ProbeReply::Exit(2, "down".into())]);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "not_compared", "{v}");
    assert_eq!(probe_row(&v, "status")["result"], "no_difference", "{v}");
    assert_eq!(v["probes"]["difference"], Value::Null, "{v}");
}

// spec: specs/ap/deliver.md#R90
#[test]
fn r90_source_build_is_not_probed() {
    let mut w = W::new();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "not_probed", "{v}");
    assert_eq!(v["probes"]["why"], "source_build", "{v}");
    assert!(w.probe_seen.is_empty(), "{:?}", w.probe_seen);
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_ont_probes_validate_with_read_only_env() {
    let mut w = W::engine_tree().train_with_probes();
    let bad = ProbeReply::Exit(101, "boom".into());
    w.set_probe("staged", "ont_search", vec![bad.clone(), bad]);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "differs", "{v}");
    assert_eq!(v["probes"]["difference"]["probe"], "ont_search", "{v}");
    assert_eq!(probe_row(&v, "ont_search")["result"], "differs", "{v}");
    for probe in ["ont_search", "ont_validate"] {
        let env = &w
            .probe_envs
            .iter()
            .find(|(wh, n, _)| wh == "staged" && n == probe)
            .unwrap_or_else(|| panic!("missing staged {probe}"))
            .2;
        assert!(
            env.iter().any(|(k, v)| k == "ONT_FN_READ_ONLY" && v == "1"),
            "{probe}: {env:?}"
        );
    }
    let val_env = &w
        .probe_envs
        .iter()
        .find(|(wh, n, _)| wh == "staged" && n == "ont_validate")
        .unwrap()
        .2;
    assert!(
        val_env
            .iter()
            .any(|(k, v)| k == "ONT_AGENT" && v == "ap-deliver")
    );
    assert!(
        val_env
            .iter()
            .any(|(k, v)| k == "ONT_ROLE" && v == "deliver")
    );

    // Both failing on ont_validate -> no_difference.
    let mut w = W::engine_tree().train_with_probes();
    let req = w.timer();
    w.set_probe(
        "installed",
        "ont_validate",
        vec![ProbeReply::Exit(2, "no".into())],
    );
    w.set_probe(
        "staged",
        "ont_validate",
        vec![ProbeReply::Exit(2, "no".into())],
    );
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        probe_row(&v, "ont_validate")["result"],
        "no_difference",
        "{v}"
    );

    // Hang on staged ont_validate -> no_answer.
    let mut w = W::engine_tree().train_with_probes();
    let req = w.timer();
    w.set_probe("staged", "ont_validate", vec![ProbeReply::Timeout]);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(probe_row(&v, "ont_validate")["result"], "no_answer", "{v}");
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_ont_validate_exit_zero_valid_false_is_differs() {
    let mut w = W::engine_tree().train_with_probes();
    let req = w.timer();
    let bad = ProbeReply::Exit(
        0,
        "{\"status\":\"ok\",\"result\":{\"valid\":false}}\n".into(),
    );
    w.set_probe("staged", "ont_validate", vec![bad.clone(), bad]);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "differs", "{v}");
    assert_eq!(v["probes"]["difference"]["probe"], "ont_validate", "{v}");
    assert_eq!(v["probes"]["difference"]["installed_exit"], 0, "{v}");
    assert_eq!(v["probes"]["difference"]["staged_exit"], 0, "{v}");
    assert_eq!(probe_row(&v, "ont_validate")["result"], "differs", "{v}");
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_total_bound_marks_unasked_as_no_answer() {
    let mut w = W::new().train_with_probes();
    let req = w.timer();
    w.probe_advance = std::time::Duration::from_secs(25);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "no_answer", "{v}");
    let unasked = probe_row(&v, "check_here");
    assert_eq!(unasked["result"], "no_answer", "{v}");
    assert_eq!(unasked["why"], "budget_exhausted", "{v}");
}

// spec: specs/ap/deliver.md#R91
#[test]
fn r91_dead_call_between_start_and_close_recovers_not_started() {
    let mut w = W::new().train_with_probes();
    let req = w.timer();
    let probe_at = {
        let mut scout = W::new().train_with_probes();
        let scout_req = scout.timer();
        let _ = scout.run_with(&scout_req);
        scout
            .calls
            .iter()
            .position(|(p, a, _)| *p == scout.p("bin/ap") && *a == ["status", "--brief"])
            .expect("status probe call")
            + 1
    };
    w.kill_at = Some(probe_at);
    let killed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.run_with(&req)));
    assert!(killed.is_err(), "expected simulated crash during probes");
    assert_eq!(w.installs.len(), 1);
    assert_eq!(w.installs[0]["status"], "running");
    assert!(!w.t.join("state/deploy-state.json").exists());

    w.kill_at = None;
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["closed"]["outcome"], "not_started", "{v}");
    assert_eq!(w.installs[0]["outcome"], "not_started");
    assert_eq!(w.installs[0]["code"], "dead_call");
}

// spec: specs/ap/deliver.md#R91
#[test]
fn r91_policy_rejects_deliver_probes_as_unknown() {
    let dir = std::env::temp_dir().join(format!(
        "ap-policy-probes-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("policy.json");
    let body = json!({
        "models": {"allowed": ["opus"], "never": []},
        "accounts": {"claude": ["/root/.claude"]},
        "deliver": {"probes": "record"},
    });
    std::fs::write(&path, body.to_string()).unwrap();
    let err = ap::policy::check(&Host, Some(&path)).expect_err("deliver.probes must be rejected");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        err.failure.detail,
        json!("deliver.probes is not a member of deliver"),
        "expected unknown member error for deliver.probes, got {err:?}"
    );
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_every_probe_gets_read_only_and_scratch_tmpdir() {
    // ap probes (installed and staged)
    let mut w = W::new().train_with_probes();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "ok", "{v}");
    let outer_tmp = std::env::temp_dir().to_string_lossy().into_owned();
    for which in ["installed", "staged"] {
        for probe in ["status", "deliver_check", "check_here"] {
            let env = &w
                .probe_envs
                .iter()
                .find(|(wh, n, _)| wh == which && n == probe)
                .unwrap_or_else(|| panic!("missing {which} {probe}"))
                .2;
            assert!(
                env.iter().any(|(k, v)| k == "ONT_FN_READ_ONLY" && v == "1"),
                "{which} {probe} missing ONT_FN_READ_ONLY=1: {env:?}"
            );
            let tmpdir = env
                .iter()
                .find(|(k, _)| k == "TMPDIR")
                .map(|(_, v)| v.as_str())
                .unwrap_or_else(|| panic!("{which} {probe} missing TMPDIR: {env:?}"));
            assert!(
                tmpdir.contains("ap-deliver-probes-") && tmpdir != outer_tmp,
                "{which} {probe} bad TMPDIR={tmpdir:?}"
            );
        }
    }

    // ont probes (installed and staged)
    let mut w = W::engine_tree().train_with_probes();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "ok", "{v}");
    for which in ["installed", "staged"] {
        for probe in ["ont_search", "ont_validate"] {
            let env = &w
                .probe_envs
                .iter()
                .find(|(wh, n, _)| wh == which && n == probe)
                .unwrap_or_else(|| panic!("missing {which} {probe}"))
                .2;
            assert!(
                env.iter().any(|(k, v)| k == "ONT_FN_READ_ONLY" && v == "1"),
                "{which} {probe} missing ONT_FN_READ_ONLY=1: {env:?}"
            );
            let tmpdir = env
                .iter()
                .find(|(k, _)| k == "TMPDIR")
                .map(|(_, v)| v.as_str())
                .unwrap_or_else(|| panic!("{which} {probe} missing TMPDIR: {env:?}"));
            assert!(
                tmpdir.contains("ap-deliver-probes-") && tmpdir != outer_tmp,
                "{which} {probe} bad TMPDIR={tmpdir:?}"
            );
        }
    }
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_tip_policy_read_shares_60s_budget_and_fails_as_no_answer() {
    // 1. Timeout reading tip policy -> no_answer with reason, delivery proceeds.
    let mut w = W::new().train_with_probes();
    let req = w.timer();
    w.probe_tip_policy_reply = Some(ProbeReply::Timeout);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "no_answer", "{v}");
    assert_eq!(v["probes"]["why"], "policy_timeout", "{v}");
    assert!(
        w.probe_tip_policy_ms.is_some_and(|ms| ms <= 15_000),
        "tip policy git timeout must be bounded <= 15s, got {:?}",
        w.probe_tip_policy_ms
    );

    // 2. Non-zero exit reading tip policy -> no_answer with reason, delivery proceeds.
    let mut w = W::new().train_with_probes();
    let req = w.timer();
    w.probe_tip_policy_reply = Some(ProbeReply::Exit(128, "fatal".into()));
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "no_answer", "{v}");
    assert_eq!(v["probes"]["why"], "policy_read_failed", "{v}");

    // 3. Slow tip policy read consumes part of the shared 60s budget.
    let mut w = W::new().train_with_probes();
    let req = w.timer();
    w.probe_tip_policy_advance = std::time::Duration::from_secs(50);
    w.probe_advance = std::time::Duration::from_secs(12);
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "no_answer", "{v}");
    assert_eq!(
        probe_row(&v, "status")["why"],
        "budget_exhausted",
        "tip policy read must consume the shared 60s budget: {v}"
    );
}

// spec: specs/ap/deliver.md#R91
#[test]
fn r91_installed_failure_reports_not_compared_for_ont_too() {
    let mut w = W::engine_tree().train_with_probes();
    let req = w.timer();
    w.set_probe(
        "installed",
        "ont_validate",
        vec![ProbeReply::Exit(2, "down".into())],
    );
    w.set_probe(
        "staged",
        "ont_validate",
        vec![ProbeReply::Exit(2, "down".into())],
    );
    let (v, exit) = w.run_with(&req);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(v["probes"]["result"], "not_compared", "{v}");
    assert_eq!(
        probe_row(&v, "ont_validate")["result"],
        "no_difference",
        "{v}"
    );
    assert_eq!(
        probe_row(&v, "ont_validate")["why"],
        "installed_failed",
        "{v}"
    );
}

// spec: specs/ap/deliver.md#R90
// spec: specs/ap/deliver.md#R91
#[test]
fn r90_real_ap_probes_pass_read_only_and_tmpdir_to_ont() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = W::new().train_with_probes();
    let ap_bin = env!("CARGO_BIN_EXE_ap");
    let copied_ap = w.t.join("real-ap");
    std::fs::copy(ap_bin, &copied_ap).unwrap();
    std::fs::set_permissions(&copied_ap, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Fake `ont` on PATH that logs ONT_FN_READ_ONLY and TMPDIR for every call, and answers
    // `status --brief` with a 00. principle so "first rules:" is printed.
    let fake_bin = w.t.join("fake-bin");
    let log_file = w.t.join("ont-env.log");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let ont_script = fake_bin.join("ont");
    let script = format!(
        r#"#!/bin/sh
printf 'ro=%s tmp=%s args=%s\n' "${{ONT_FN_READ_ONLY:-}}" "${{TMPDIR:-}}" "$*" >> "{log}"
body="$(cat)"
case "$1" in
  fn)
    printf '{{"function":"%s","domain":"work","answer":[],"elapsed_ms":1}}\n' "$2"
    ;;
  search)
    case "$body" in
      *'"object_type":"principle"'*)
        printf '%s\n' '{{"status":"ok","now":1766707200,"schema_version":1,"result":{{"basis":{{"qualified":true}},"continuation":null,"objects":[{{"id":{{"native_key":"p00"}},"head":{{"fields":{{"order_key":{{"kind":"value","value":"00.1"}},"statement":{{"kind":"value","value":"rule one"}},"status":{{"kind":"value","value":"current"}}}}}}}}]}}}}'
        ;;
      *)
        printf '%s\n' '{{"status":"ok","now":1766707200,"schema_version":1,"result":{{"basis":{{"qualified":true}},"continuation":null,"objects":[]}}}}'
        ;;
    esac
    ;;
  *)
    printf '%s\n' '{{"status":"ok","result":{{}}}}'
    ;;
esac
"#,
        log = log_file.display()
    );
    std::fs::write(&ont_script, script).unwrap();
    std::fs::set_permissions(&ont_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    w.real_probe_path = Some(path_env);
    w.real_ap_bin = Some(copied_ap.to_string_lossy().into_owned());
    w.real_ap_probes = true;

    let before_entries: std::collections::BTreeSet<String> =
        std::fs::read_dir(std::env::temp_dir())
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("ap-check."))
            .collect();

    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    let log_text = std::fs::read_to_string(&log_file).unwrap_or_default();
    if v["probes"]["result"] != "ok" {
        let diag = std::process::Command::new(&copied_ap)
            .args(["status", "--brief"])
            .env("PATH", w.real_probe_path.as_deref().unwrap_or(""))
            .env("ONT_FN_READ_ONLY", "1")
            .env("AP_DOOR_SERVICE", "")
            .output()
            .map(|o| {
                format!(
                    "exit={:?} out={} err={}",
                    o.status.code(),
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
            })
            .unwrap_or_else(|e| e.to_string());
        panic!("probes not ok: {v}\nont_log:\n{log_text}\ndiag: {diag}");
    }
    let fn_lines: Vec<&str> = log_text
        .lines()
        .filter(|l| l.contains("args=fn sql_front_door"))
        .collect();
    assert!(
        fn_lines.len() >= 2,
        "expected installed and staged status --brief to call ont fn: {log_text}"
    );
    for line in &fn_lines {
        assert!(
            line.contains("ro=1 "),
            "real ap status --brief called ont without ONT_FN_READ_ONLY=1: {line}"
        );
        assert!(
            line.contains("ap-deliver-probes-"),
            "real ap status --brief called ont without scratch TMPDIR: {line}"
        );
    }

    let after_entries: std::collections::BTreeSet<String> = std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("ap-check."))
        .collect();
    let leaked: Vec<&String> = after_entries.difference(&before_entries).collect();
    assert!(
        leaked.is_empty(),
        "ap-check.* leaked into host tmp: {leaked:?}"
    );
}

// spec: specs/ap/deliver.md#R90
#[test]
fn r90_probe_timeout_kills_process_group() {
    let dir = std::env::temp_dir().join(format!(
        "ap-probe-pgkill-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let pid_file = dir.join("child.pid");
    let script = format!("sleep 60 & echo $! > {}; wait", pid_file.display());
    let Err(err) =
        ap::deliver::run_probe_command("/bin/sh", &args(&["-c", &script]), &Value::Null, 300, &[])
    else {
        panic!("timed-out probe must error");
    };
    assert_eq!(err.detail["cause"], "timeout", "{err:?}");
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .expect("grandchild pid file")
        .trim()
        .parse()
        .expect("grandchild pid");
    std::thread::sleep(std::time::Duration::from_millis(100));
    let alive = std::path::Path::new(&format!("/proc/{pid}")).exists()
        && !std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!alive, "grandchild pid {pid} survived probe timeout");
}

// ---- R92 confined service scripts and paired schema sync ----------------------------------------

const DASHBOARD_FEED: &str = "ap-dashboard-feed";
const OBSERVATORY_PAGE: &str = "ap-observatory-page";
const OBSERVATORY_PAGE_UNIT: &str = "ap-observatory-page.service";
const OBSERVATORY_PAGE_MARKER: &str = "observatory-page.restart-pending";
const DASHBOARD_SCHEMA: &str = "lifecycle-arch-snapshot-v1.schema.json";

fn r92_setup_paired(w: &mut W) {
    w.script(0..=1, DASHBOARD_FEED, "100755", "feed old\n");
    w.script([2], DASHBOARD_FEED, "100755", "feed new\n");
    w.schema(0..=1, DASHBOARD_SCHEMA, "100644", "{\"v\":1}\n");
    w.schema([2], DASHBOARD_SCHEMA, "100644", "{\"v\":2}\n");
}

fn r92_share_path(w: &W, name: &str) -> String {
    w.p(&format!("share/{name}"))
}

fn r92_host_schema(w: &W, bytes: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(w.p("share")).unwrap();
    let p = r92_share_path(w, DASHBOARD_SCHEMA);
    std::fs::write(&p, bytes).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn r92_mode(path: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o7777
}

fn r92_row<'a>(v: &'a Value, name: &str) -> &'a Value {
    v["scripts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("missing scripts row {name} in {v}"))
}

fn r92_marker_path(w: &W) -> String {
    w.p(&format!("state/{OBSERVATORY_PAGE_MARKER}"))
}

// spec: specs/ap/deliver.md#R92
// spec: specs/ap/deliver.md#R79
#[test]
fn r92_paired_dashboard_feed_and_schema_install_with_modes() {
    let mut w = W::new();
    r92_setup_paired(&mut w);
    w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
    w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
    std::fs::write(w.host(OBSERVATORY_PAGE_UNIT), "[Unit]\n").unwrap();
    // `AP_SHARE_DIR` does not exist yet: created with explicit 0755.
    assert!(!std::path::Path::new(&w.p("share")).exists());
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(
        script_rows(&v),
        [
            srow("ap-adhoc-run", "absent"),
            srow("ap-batch-claude", "absent"),
            srow("ap-batch-vertex", "absent"),
            srow(DASHBOARD_FEED, "written"),
            srow(OBSERVATORY_PAGE, "written"),
            srow(DASHBOARD_SCHEMA, "written"),
        ]
    );
    assert_eq!(r92_mode(&w.p("share")), 0o755);
    assert_eq!(r92_mode(&r92_share_path(&w, DASHBOARD_SCHEMA)), 0o644);
    assert_eq!(
        std::fs::read_to_string(r92_share_path(&w, DASHBOARD_SCHEMA)).unwrap(),
        "{\"v\":2}\n"
    );
    assert_eq!(r92_mode(&runner(&w, DASHBOARD_FEED)), 0o755);
    assert_eq!(
        std::fs::read_to_string(runner(&w, DASHBOARD_FEED)).unwrap(),
        "feed new\n"
    );
    assert_eq!(r92_mode(&runner(&w, OBSERVATORY_PAGE)), 0o755);
    assert_eq!(
        std::fs::read_to_string(runner(&w, OBSERVATORY_PAGE)).unwrap(),
        "page new\n"
    );
    assert!(
        w.systemctl()
            .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}"))
    );
    assert!(!std::path::Path::new(&r92_marker_path(&w)).exists());
    // No temporary files left in either `AP_INSTALL_DIR` or `AP_SHARE_DIR`.
    for d in [w.p("bin"), w.p("share")] {
        let tmps: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(".tmp"))
            .collect();
        assert!(tmps.is_empty(), "leftover tmp files in {d}: {tmps:?}");
    }
    // Second run at `current` reports `same` and issues no `try-restart`.
    let mut w2 = W::new();
    r92_setup_paired(&mut w2);
    w2.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
    w2.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
    (w2.file, w2.tree, w2.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    host_runner(&w2, DASHBOARD_FEED, "feed new\n", 0o755);
    host_runner(&w2, OBSERVATORY_PAGE, "page new\n", 0o755);
    r92_host_schema(&w2, "{\"v\":2}\n", 0o644);
    std::fs::write(w2.host(OBSERVATORY_PAGE_UNIT), "[Unit]\n").unwrap();
    let (v2, exit2) = w2.run();
    assert_eq!((end(&v2), exit2), (("current", ""), 0), "{v2}");
    assert_eq!(r92_row(&v2, DASHBOARD_FEED)["result"], "same");
    assert_eq!(r92_row(&v2, OBSERVATORY_PAGE)["result"], "same");
    assert_eq!(r92_row(&v2, DASHBOARD_SCHEMA)["result"], "same");
    assert!(
        !w2.systemctl()
            .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}"))
    );
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_paired_sync_blocks_both_on_host_differs_and_absent() {
    // 1) `ap-dashboard-feed` `host_differs` blocks schema creation and writes neither.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    host_runner(&w, DASHBOARD_FEED, "hand edit\n", 0o755);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "host_differs");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "failed");
    assert_eq!(
        r92_row(&v, DASHBOARD_FEED)["before"],
        r92_row(&v, DASHBOARD_FEED)["after"]
    );
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["after"], Value::Null);
    assert!(!std::path::Path::new(&w.p("share")).exists());
    assert_eq!(
        std::fs::read_to_string(runner(&w, DASHBOARD_FEED)).unwrap(),
        "hand edit\n"
    );

    // 2) `schema` `host_differs` blocks `ap-dashboard-feed` and writes neither.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    r92_host_schema(&w, "{\"hand\":true}\n", 0o644);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "host_differs");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "failed");
    assert_eq!(
        r92_row(&v, DASHBOARD_SCHEMA)["before"],
        r92_row(&v, DASHBOARD_SCHEMA)["after"]
    );
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["after"], Value::Null);
    assert!(!std::path::Path::new(&runner(&w, DASHBOARD_FEED)).exists());
    assert_eq!(
        std::fs::read_to_string(r92_share_path(&w, DASHBOARD_SCHEMA)).unwrap(),
        "{\"hand\":true}\n"
    );

    // 3) Schema with wrong git mode (`100755`) is `absent` and blocks `ap-dashboard-feed`.
    let mut w = W::new();
    w.script(0..=1, DASHBOARD_FEED, "100755", "feed old\n");
    w.script([2], DASHBOARD_FEED, "100755", "feed new\n");
    w.schema([2], DASHBOARD_SCHEMA, "100755", "{\"v\":2}\n");
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "absent");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "failed");
    assert!(!std::path::Path::new(&runner(&w, DASHBOARD_FEED)).exists());
    assert!(!std::path::Path::new(&w.p("share")).exists());

    // 4) Schema `ls-tree` failure marks both `failed` and writes neither.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    w.schemas_fail = true;
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "failed");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "failed");
    assert!(!std::path::Path::new(&runner(&w, DASHBOARD_FEED)).exists());
    assert!(!std::path::Path::new(&w.p("share")).exists());
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_share_dir_heals_0700_under_same_and_rejects_symlink() {
    use std::os::unix::fs::PermissionsExt;
    // 1) Even when both files already match (`same`), a `0700` `AP_SHARE_DIR` is healed to `0755`.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    host_runner(&w, DASHBOARD_FEED, "feed new\n", 0o755);
    r92_host_schema(&w, "{\"v\":2}\n", 0o644);
    std::fs::set_permissions(w.p("share"), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(r92_mode(&w.p("share")), 0o700);
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "same");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "same");
    assert_eq!(r92_mode(&w.p("share")), 0o755);

    // 2) `AP_SHARE_DIR` as a symlink fails schema, writes neither, and marks written feed failed.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    let real = w.p("share-real");
    std::fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, w.p("share")).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "failed");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "failed");
    assert!(!std::path::Path::new(&runner(&w, DASHBOARD_FEED)).exists());
    assert!(!std::path::Path::new(&format!("{real}/{DASHBOARD_SCHEMA}")).exists());
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_share_dir_symlink_with_file_and_regular_file_fail_closed() {
    // (a) `AP_SHARE_DIR` is a symlink to a directory containing the schema file while
    // `ap-dashboard-feed` is already installed (`same`): schema bytes are never read through the
    // symlink, `before`/`after` are null, schema reports `failed`, feed keeps `same`, and the
    // target file is untouched.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    host_runner(&w, DASHBOARD_FEED, "feed new\n", 0o755);
    let real = w.p("share-real");
    let target = format!("{real}/{DASHBOARD_SCHEMA}");
    assert!(std::fs::create_dir_all(&real).is_ok());
    assert!(std::fs::write(&target, "{\"hand\":true}\n").is_ok());
    assert!(std::os::unix::fs::symlink(&real, w.p("share")).is_ok());
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["before"], Value::Null);
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["after"], Value::Null);
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "failed");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "same");
    assert_eq!(
        std::fs::read_to_string(&target).ok().as_deref(),
        Some("{\"hand\":true}\n")
    );

    // (b) `AP_SHARE_DIR` is a regular file while `ap-dashboard-feed` is `same`: `ENOTDIR` fails
    // closed (`before`/`after` null, schema `failed`), feed keeps `same`, and the regular file is
    // untouched.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    host_runner(&w, DASHBOARD_FEED, "feed new\n", 0o755);
    let share = w.p("share");
    assert!(std::fs::write(&share, "not a directory\n").is_ok());
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["before"], Value::Null);
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["after"], Value::Null);
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "failed");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "same");
    assert_eq!(
        std::fs::read_to_string(&share).ok().as_deref(),
        Some("not a directory\n")
    );
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_feed_write_failure_restores_previous_or_removes_new_schema() {
    let feed_tmp = |w: &W| {
        w.p(&format!(
            "bin/.{DASHBOARD_FEED}.ap-deliver-{}.tmp",
            std::process::id()
        ))
    };

    // 1) Existing previous schema bytes are restored with mode `0644` when feed write fails.
    let mut w = W::new();
    r92_setup_paired(&mut w);
    host_runner(&w, DASHBOARD_FEED, "feed old\n", 0o755);
    r92_host_schema(&w, "{\"v\":1}\n", 0o644);
    let blocker = feed_tmp(&w);
    std::fs::create_dir_all(&blocker).unwrap();
    let (v, exit) = w.run();
    let _ = std::fs::remove_dir(&blocker);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "failed");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "failed");
    assert_eq!(
        std::fs::read_to_string(r92_share_path(&w, DASHBOARD_SCHEMA)).unwrap(),
        "{\"v\":1}\n"
    );
    assert_eq!(r92_mode(&r92_share_path(&w, DASHBOARD_SCHEMA)), 0o644);
    assert_eq!(
        r92_row(&v, DASHBOARD_SCHEMA)["after"],
        json!(sha(b"{\"v\":1}\n"))
    );
    assert_eq!(
        std::fs::read_to_string(runner(&w, DASHBOARD_FEED)).unwrap(),
        "feed old\n"
    );

    // 2) Newly created schema is removed when feed write fails (`after` is null).
    let mut w = W::new();
    r92_setup_paired(&mut w);
    let blocker = feed_tmp(&w);
    std::fs::create_dir_all(&blocker).unwrap();
    let (v, exit) = w.run();
    let _ = std::fs::remove_dir(&blocker);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, DASHBOARD_FEED)["result"], "failed");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["result"], "failed");
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["before"], Value::Null);
    assert_eq!(r92_row(&v, DASHBOARD_SCHEMA)["after"], Value::Null);
    assert!(!std::path::Path::new(&r92_share_path(&w, DASHBOARD_SCHEMA)).exists());
    assert!(!std::path::Path::new(&runner(&w, DASHBOARD_FEED)).exists());
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_observatory_page_marker_write_failure_leaves_binary_untouched() {
    let mut w = W::new();
    w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
    w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
    host_runner(&w, OBSERVATORY_PAGE, "page old\n", 0o755);
    std::fs::write(w.host(OBSERVATORY_PAGE_UNIT), "[Unit]\n").unwrap();
    // Create a directory at the marker path so atomic rename fails even as root.
    let marker = r92_marker_path(&w);
    std::fs::create_dir_all(&marker).unwrap();
    let (v, exit) = w.run();
    let _ = std::fs::remove_dir(&marker);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, OBSERVATORY_PAGE)["result"], "failed");
    assert_eq!(
        std::fs::read_to_string(runner(&w, OBSERVATORY_PAGE)).unwrap(),
        "page old\n"
    );
    assert!(
        !w.systemctl()
            .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}"))
    );
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_observatory_page_put_failure_clears_new_marker() {
    let page_tmp = |w: &W| {
        w.p(&format!(
            "bin/.{OBSERVATORY_PAGE}.ap-deliver-{}.tmp",
            std::process::id()
        ))
    };

    // 1) When no marker existed beforehand and `put` fails after writing the marker, remove the
    //    newly written marker so the next call does not spuriously restart the old binary.
    let mut w = W::new();
    w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
    w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
    host_runner(&w, OBSERVATORY_PAGE, "page old\n", 0o755);
    std::fs::write(w.host(OBSERVATORY_PAGE_UNIT), "[Unit]\n").unwrap();
    let blocker = page_tmp(&w);
    std::fs::create_dir_all(&blocker).unwrap();
    let (v, exit) = w.run();
    let _ = std::fs::remove_dir(&blocker);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, OBSERVATORY_PAGE)["result"], "failed");
    assert_eq!(
        std::fs::read_to_string(runner(&w, OBSERVATORY_PAGE)).unwrap(),
        "page old\n"
    );
    assert!(
        !w.systemctl()
            .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}"))
    );
    assert!(!std::path::Path::new(&r92_marker_path(&w)).exists());

    // 2) When a marker already existed before `put` failed, do not drop the pre-existing marker.
    let mut w = W::new();
    w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
    w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
    host_runner(&w, OBSERVATORY_PAGE, "page old\n", 0o755);
    std::fs::write(w.host(OBSERVATORY_PAGE_UNIT), "[Unit]\n").unwrap();
    std::fs::create_dir_all(w.p("state")).unwrap();
    std::fs::write(r92_marker_path(&w), c(1)).unwrap();
    w.systemctl_fails
        .push(format!("try-restart {OBSERVATORY_PAGE_UNIT}"));
    let blocker = page_tmp(&w);
    std::fs::create_dir_all(&blocker).unwrap();
    let (v, exit) = w.run();
    let _ = std::fs::remove_dir(&blocker);
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, OBSERVATORY_PAGE)["result"], "failed");
    assert!(
        w.systemctl()
            .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}"))
    );
    assert!(std::path::Path::new(&r92_marker_path(&w)).exists());
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_observatory_page_non_regular_unit_keeps_marker_and_fails() {
    for case in ["symlink", "directory"] {
        let mut w = W::new();
        w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
        w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        host_runner(&w, OBSERVATORY_PAGE, "page new\n", 0o755);
        match case {
            "symlink" => {
                let target = w.p("unit-target.service");
                std::fs::write(&target, "[Unit]\n").unwrap();
                std::os::unix::fs::symlink(&target, w.host(OBSERVATORY_PAGE_UNIT)).unwrap();
            }
            _ => {
                std::fs::create_dir_all(w.host(OBSERVATORY_PAGE_UNIT)).unwrap();
            }
        }
        std::fs::create_dir_all(w.p("state")).unwrap();
        std::fs::write(r92_marker_path(&w), c(2)).unwrap();
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("current", ""), 0), "{case}: {v}");
        assert_eq!(r92_row(&v, OBSERVATORY_PAGE)["result"], "failed", "{case}");
        assert!(
            !w.systemctl()
                .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}")),
            "{case}: must not run try-restart"
        );
        assert!(
            std::path::Path::new(&r92_marker_path(&w)).exists(),
            "{case}: marker must stay"
        );
    }
}

// spec: specs/ap/deliver.md#R92
#[test]
fn r92_observatory_page_pending_marker_retries_and_clears_when_unit_absent() {
    // 1) Failed `try-restart` keeps marker and marks row `failed` without altering overall end/exit.
    let mut w = W::new();
    w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
    w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
    std::fs::write(w.host(OBSERVATORY_PAGE_UNIT), "[Unit]\n").unwrap();
    w.systemctl_fails
        .push(format!("try-restart {OBSERVATORY_PAGE_UNIT}"));
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
    assert_eq!(r92_row(&v, OBSERVATORY_PAGE)["result"], "failed");
    assert_eq!(
        std::fs::read_to_string(runner(&w, OBSERVATORY_PAGE)).unwrap(),
        "page new\n"
    );
    assert!(std::path::Path::new(&r92_marker_path(&w)).exists());

    // 2) Existing pending marker retries `try-restart` under `same`, `host_differs`, and `absent`.
    for (case, host_bytes, tip_bytes, want_result) in [
        ("same", Some("page new\n"), Some("page new\n"), "same"),
        (
            "host_differs",
            Some("hand edit\n"),
            Some("page new\n"),
            "host_differs",
        ),
        ("absent", None, None, "absent"),
    ] {
        let mut w = W::new();
        if let Some(tb) = tip_bytes {
            w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
            w.script([2], OBSERVATORY_PAGE, "100755", tb);
        }
        (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
        if let Some(hb) = host_bytes {
            host_runner(&w, OBSERVATORY_PAGE, hb, 0o755);
        }
        std::fs::write(w.host(OBSERVATORY_PAGE_UNIT), "[Unit]\n").unwrap();
        std::fs::create_dir_all(w.p("state")).unwrap();
        std::fs::write(r92_marker_path(&w), c(2)).unwrap();
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("current", ""), 0), "{case}: {v}");
        assert_eq!(
            r92_row(&v, OBSERVATORY_PAGE)["result"],
            want_result,
            "{case}"
        );
        assert!(
            w.systemctl()
                .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}")),
            "{case}: expected try-restart"
        );
        assert!(
            !std::path::Path::new(&r92_marker_path(&w)).exists(),
            "{case}: marker should be cleared"
        );
    }

    // 3) Unit absent under `AP_UNIT_DIR`: skip `try-restart` and remove marker.
    let mut w = W::new();
    w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
    w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
    (w.file, w.tree, w.bytes) = (Some(c(2)), Some(c(2)), binary(&c(2)));
    host_runner(&w, OBSERVATORY_PAGE, "page new\n", 0o755);
    std::fs::create_dir_all(w.p("state")).unwrap();
    std::fs::write(r92_marker_path(&w), c(2)).unwrap();
    let (v, exit) = w.run();
    assert_eq!((end(&v), exit), (("current", ""), 0), "{v}");
    assert_eq!(r92_row(&v, OBSERVATORY_PAGE)["result"], "same");
    assert!(
        !w.systemctl()
            .contains(&format!("try-restart {OBSERVATORY_PAGE_UNIT}"))
    );
    assert!(!std::path::Path::new(&r92_marker_path(&w)).exists());
}

// spec: specs/ap/deliver.md#R80
// spec: specs/ap/deliver.md#R92
#[test]
fn r92_pass_line_emits_explicit_script_and_schema_members() {
    const CASE: &str = "AP_TEST_R92_PASS";
    if std::env::var(CASE).is_ok() {
        let mut w = W::at_pin();
        r92_setup_paired(&mut w);
        w.script(0..=1, OBSERVATORY_PAGE, "100755", "page old\n");
        w.script([2], OBSERVATORY_PAGE, "100755", "page new\n");
        w.invocation = Some("inv-r92-pass".into());
        let (v, exit) = w.run();
        assert_eq!((end(&v), exit), (("installed", ""), 0), "{v}");
        return;
    }
    let err = run_pass_case(
        "r92_pass_line_emits_explicit_script_and_schema_members",
        CASE,
        "1",
    );
    let pass = parse_one_pass_line(&err);
    assert!(
        !pass["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["member"] == "scripts:unknown"),
        "unexpected scripts:unknown in {pass}"
    );
    for (name, want_res, want_reason) in [
        ("scripts:ap-dashboard-feed", "ok", "written"),
        ("scripts:ap-observatory-page", "ok", "written"),
        (
            "scripts:lifecycle-arch-snapshot-v1.schema.json",
            "ok",
            "written",
        ),
    ] {
        let m = pass_member(&pass, name);
        assert_eq!(m["member_result"], want_res, "{m}");
        assert_eq!(m["reason_code"], want_reason, "{m}");
    }
}
