//! `ap watch` (`specs/ap/watch.md`) against a fake host: the fake answers the store (`ont search`,
//! `ont log` and `ont action apply` of the four finding actions, with the schema's criteria), `stat`,
//! `find`, `sh` (for `sshd -T`), `systemctl`, `df`, `ps` and the files a pass reads. The watch directory
//! is a temporary directory: no test reaches the host's store, units or files.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Failure, Reply, System};
use ap::watch::RUNTIMES;
use ap::watch::checks::{GITHUB_REPOSITORIES, parse_token_expiry};
use ap::watch::detect::{
    APT, BACKUP, CGROUP, CHECKS_LOG, DELIVERY, DOOR_LOG, MEMORY_EVENTS, PROC_STAT, SECOND_BACKUP,
};
use ap::watch::drift::{
    DEFAULT_PC_ONT, DELIVER_CLONE, HOST_TREE, INSTALLED_AP, INSTALLED_ONT, INVENTORY_PATH, UNIT_DIR,
};
use ap::watch::runtimes::flag_on_line;
use ap::watch::storage::STORAGE_CHECK;
use ap::watch::{epoch, execute, family, key, utc};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::ErrorKind,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::PathBuf,
    process::{Child, Command},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static NEXT: AtomicU32 = AtomicU32::new(0);
static UUID_SEQ: AtomicU32 = AtomicU32::new(1);
/// 2026-11-19T00:00:00Z.
const BASE: u64 = 1_795_046_400;
const TOTP: &str = "/invented/root/.totp-secret";
const SOCKET_D: &str = "/etc/systemd/system/ssh.socket.d";
const OVERRIDE: &str = "/etc/systemd/system/ssh.socket.d/override.conf";
const REQUIRES: &str = "/etc/systemd/system/ssh.service.requires";

fn ok(stdout: &str) -> Answer {
    Ok(Reply {
        success: true,
        exit: Some(0),
        stdout: stdout.as_bytes().to_vec(),
        bytes: stdout.as_bytes().to_vec(),
    })
}
fn failed(stderr: &str) -> Answer {
    Ok(Reply {
        success: false,
        exit: Some(1),
        stdout: vec![],
        bytes: stderr.as_bytes().to_vec(),
    })
}
fn exited(code: i32, stdout: &str, stderr: &str) -> Answer {
    Ok(Reply {
        success: code == 0,
        exit: Some(code),
        stdout: stdout.as_bytes().to_vec(),
        bytes: if stdout.is_empty() {
            stderr.as_bytes().to_vec()
        } else {
            stdout.as_bytes().to_vec()
        },
    })
}
fn json_reply(success: bool, v: &Value) -> Answer {
    let bytes = serde_json::to_vec(v).unwrap();
    Ok(Reply {
        success,
        exit: Some(if success { 0 } else { 1 }),
        stdout: bytes.clone(),
        bytes,
    })
}
fn broken(program: &str) -> Answer {
    Err(Failure {
        code: "process_failed",
        field: program.into(),
        detail: Value::Null,
    })
}
fn timed_out(program: &str) -> Answer {
    Err(Failure {
        code: "process_failed",
        field: program.into(),
        detail: json!({"cause": "timeout", "ms": 300_000, "bound_ms": 300_000}),
    })
}
fn spawn_failed(program: &str) -> Answer {
    Err(Failure {
        code: "process_failed",
        field: program.into(),
        detail: json!({"cause": "spawn", "ms": 0, "bound_ms": 30_000}),
    })
}
fn failed_cause(program: &str, cause: &str) -> Answer {
    Err(Failure {
        code: "process_failed",
        field: program.into(),
        detail: json!({"cause": cause, "ms": 12, "bound_ms": 300_000}),
    })
}
fn dup(a: &Answer) -> Answer {
    match a {
        Ok(r) => Ok(Reply {
            success: r.success,
            exit: r.exit,
            bytes: r.bytes.clone(),
            stdout: r.stdout.clone(),
        }),
        Err(f) => Err(Failure {
            code: f.code,
            field: f.field.clone(),
            detail: f.detail.clone(),
        }),
    }
}
fn wrap(fields: &Value) -> Value {
    let o = fields.as_object().unwrap().iter();
    o.map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
        .collect()
}
fn fid(key: &str) -> Value {
    json!({"object_type": "finding", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key})
}
/// A timestamp as `systemctl show` prints it.
fn shown(secs: u64) -> String {
    let t = utc(secs);
    format!("Thu {} {} UTC", &t[..10], &t[11..19])
}

/// The commit the installed `ap` names (R28), K of every source of `drift` (R27 to R29).
fn installed() -> String {
    "b".repeat(40)
}

/// Recorded `(program, args, env_keys)` for `System::call_env` (NEVER values).
type EnvCall = (String, Vec<String>, Vec<String>);

/// The fake host.
struct F {
    dir: PathBuf,
    wall: Cell<u64>,
    /// Files `System::read` answers; an absent one is `NotFound`.
    files: BTreeMap<String, Vec<u8>>,
    /// Paths whose read is refused (`PermissionDenied`).
    unreadable: BTreeSet<String>,
    /// The type `stat -c %F` prints per path; an absent path is not found.
    types: BTreeMap<String, String>,
    /// Paths whose `stat` fails other than by not finding them.
    stat_fails: BTreeSet<String>,
    /// What `stat -c '%a %F'` prints per path (the key file of R31); an absent path is not found.
    modes: BTreeMap<String, String>,
    /// `find` output per directory; a directory in `find_fails` cannot be listed.
    finds: BTreeMap<String, String>,
    find_fails: BTreeSet<String>,
    /// The output of `sh -c 'sshd -T ...'`.
    sshd: String,
    /// `delivery`'s record and its age in seconds by the modification time; None: absent.
    deliver: Option<Value>,
    deliver_age: u64,
    /// The backup's record; its `at` is the pass's time less `backup_age` when `at` is null.
    backup: Option<Value>,
    backup_age: u64,
    /// `systemctl show` properties per unit; `trigger_age` sets a timer's `LastTriggerUSec`.
    units: BTreeMap<String, BTreeMap<String, String>>,
    trigger_age: BTreeMap<String, u64>,
    /// The lines of `systemctl --failed`.
    failed_units: Vec<String>,
    df: String,
    ps: String,
    /// Programs whose calls cannot run.
    dead: BTreeSet<String>,
    /// The store: findings by key; applied action rows of the log.
    findings: BTreeMap<String, Value>,
    log: Vec<Value>,
    /// Actions the store refuses with an error code.
    refuse: BTreeMap<String, String>,
    /// Policy file path (`policy_file()`); None unless set.
    policy: Option<PathBuf>,
    /// `run` objects in the store, keyed by native key.
    runs: BTreeMap<String, Value>,
    /// `gh run list -R <repo>` answers per repository.
    gh_runs: BTreeMap<String, Answer>,
    /// `gh api repos/<repo>/dependabot/alerts...` answers per repository.
    gh_alerts: BTreeMap<String, Answer>,
    /// `gh api repos/<repo>/actions/runs?event=pull_request&status=success&per_page=100` answers.
    gh_actions_runs: BTreeMap<String, Answer>,
    /// `gh api repos/<repo>/actions/runs/<id>/jobs?per_page=100` answers.
    gh_run_jobs: BTreeMap<(String, u64), Answer>,
    /// `gh api --include /rate_limit` answers keyed by the `GH_TOKEN` value (in-memory only).
    gh_rate_limit: BTreeMap<String, Answer>,
    /// `python3 -I -B GITHUB_APPLY --check ...` answer.
    apply_check: Answer,
    /// `settings.json` returned by `System::read` unless overridden in `files` or written on disk.
    settings: Option<Value>,
    /// `<cli> --version` answers by runtime name.
    cli_version: BTreeMap<String, Answer>,
    /// `<cli> --help` answers by `(name, "")`.
    cli_help: BTreeMap<(String, String), Answer>,
    /// `git -C DELIVER_CLONE show <K>:host/deployments/host-artifacts.json` answer.
    git_show: Answer,
    /// `git -C DELIVER_CLONE cat-file -t <K>:host/<dest>` answers by `<K>:host/<dest>`.
    git_cat_file: BTreeMap<String, Answer>,
    /// `/usr/local/bin/ap --version` (R28).
    ap_version: Answer,
    /// `/usr/local/bin/ont --version` (R33).
    ont_version: Answer,
    /// `tailscale ssh` response for R33 (`Ok((exit, stdout))` or `Err(())` to hang/timeout).
    pc_ssh: Result<(i32, String), ()>,
    /// The answer of the PC's stage account (R59).
    stage_ssh: Result<(i32, String), ()>,
    cloud_ssh: Option<Result<(i32, String), ()>>,
    /// Simulated `sql_check_host(host="pc")` response (`None` => `active_holds: 0`).
    pc_active_holds: Option<Result<u64, String>>,
    /// Simulated `journalctl -u <unit>` responses keyed by unit name.
    journalctl_out: BTreeMap<String, Answer>,
    /// Recorded `service_pass` objects keyed by `request_id`.
    service_passes: BTreeMap<String, Value>,
    /// Count of `request_id_reused` refusals observed on `record_service_pass`.
    pass_reused: Cell<u32>,
    /// Count of `already_applied` replays observed on `record_service_pass`.
    pass_replays: Cell<u32>,
    /// Extra environment variables visible via `System::environment()`.
    extra_env: Vec<(String, String)>,
    /// Virtual clock offset for fast timeout tests.
    clock_offset: Cell<Duration>,
    advance_on_pause: Duration,
    /// `deploy/` at the commit the installed `ap` names, in delivery's clone: name, mode, type, bytes.
    deploy: BTreeMap<String, (String, String, Vec<u8>)>,
    /// `host/etc/` at K in delivery's clone, by its path without `host/` (R29).
    etc: BTreeMap<String, (String, String, Vec<u8>)>,
    /// The `git` calls that fail, each a prefix of `<clone> <words>`.
    git_fails: BTreeSet<String>,
    /// `credit_pool` objects in the store, keyed by native key.
    credit_pools: BTreeMap<String, Value>,
    /// `trunk` objects (repository by native key); None: every repository of the policy has one.
    trunks: Option<BTreeMap<String, String>>,
    /// Whether the search of `trunk` fails.
    trunk_search_fails: bool,
    /// Whether the pass's one `run` search (`started_at` since a time) fails.
    run_search_fails: bool,
    /// `review` objects in the store: (native_key, fields).
    reviews: Vec<(String, Value)>,
    /// Whether the `review` search fails.
    review_search_fails: bool,
    /// `hold` objects in the store, keyed by native key.
    holds: BTreeMap<String, Value>,
    /// Optional page size for fake `hold` search replies to exercise `continuation` paging.
    hold_page_size: Option<usize>,
    /// Whether the `hold` search fails.
    hold_search_fails: bool,
    /// `env ... agy usage --json` answer.
    agy_quota: Answer,
    /// `codex app-server` `account/rateLimits/read` `result` object; None closes stdout immediately.
    codex_quota: Option<Value>,
    /// Recorded `ont action batch` request bodies.
    batches: RefCell<Vec<Value>>,
    /// Kept open so fake `codex` writes on `request` do not EPIPE.
    codex_stdin: Option<std::fs::File>,
    calls: RefCell<Vec<(String, Vec<String>, Value)>>,
    /// Calls made through `System::call_env`: records `(program, args, env_keys)` — NEVER values.
    env_keys: RefCell<Vec<EnvCall>>,
    reads: RefCell<Vec<String>>,
    /// The home `System::home` answers (the passwd entry's): a temporary directory, so that no pass
    /// reads the session records of the host.
    home: PathBuf,
}
impl F {
    /// A healthy host: every detector reads and yields nothing once `login.json` is recorded.
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "ap-watch-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = F {
            dir: dir.join("watch"),
            wall: Cell::new(BASE),
            files: BTreeMap::new(),
            unreadable: BTreeSet::new(),
            types: BTreeMap::new(),
            stat_fails: BTreeSet::new(),
            modes: BTreeMap::new(),
            finds: BTreeMap::new(),
            find_fails: BTreeSet::new(),
            sshd: "port 22\npasswordauthentication no\nexit 0\n".into(),
            deliver: Some(
                json!({"at": "2026-11-18T23:59:00Z", "end": "current", "code": null,
                "outcome": null, "tip": "a".repeat(40), "checkouts": []}),
            ),
            deliver_age: 60,
            backup: Some(
                json!({"at": null, "backup": "/invented/backups/b.sqlite", "remote": "copied", "code": null}),
            ),
            backup_age: 600,
            units: BTreeMap::new(),
            trigger_age: BTreeMap::new(),
            failed_units: vec![],
            df: " Avail\n35816M\n".into(),
            ps: "      1 1018769 Sat Nov  7 07:03:38 2026 systemd\n".into(),
            dead: BTreeSet::new(),
            findings: BTreeMap::new(),
            log: vec![],
            refuse: BTreeMap::new(),
            policy: None,
            runs: BTreeMap::new(),
            gh_runs: BTreeMap::new(),
            gh_alerts: BTreeMap::new(),
            gh_actions_runs: BTreeMap::new(),
            gh_run_jobs: BTreeMap::new(),
            gh_rate_limit: BTreeMap::new(),
            apply_check: json_reply(true, &json!({"mode": "check", "repositories": []})),
            settings: Some(json!({
                "read_at": null,
                "exit": 0,
                "cause": null,
                "answer": {"mode": "check", "repositories": []}
            })),
            cli_version: BTreeMap::new(),
            cli_help: BTreeMap::new(),
            git_show: ok("[]"),
            git_cat_file: BTreeMap::new(),
            ap_version: ok(&format!("ap 0.1.0 {}\n", installed())),
            ont_version: ok(&format!("ont 0.1.0 {}\n", installed())),
            pc_ssh: Ok((0, format!("{}\n", sha("ont-binary\n")))),
            stage_ssh: Ok((255, String::new())),
            cloud_ssh: None,
            pc_active_holds: None,
            journalctl_out: BTreeMap::new(),
            service_passes: BTreeMap::new(),
            pass_reused: Cell::new(0),
            pass_replays: Cell::new(0),
            extra_env: vec![],
            clock_offset: Cell::new(Duration::ZERO),
            advance_on_pause: Duration::ZERO,
            deploy: BTreeMap::new(),
            etc: BTreeMap::new(),
            git_fails: BTreeSet::new(),
            credit_pools: BTreeMap::new(),
            trunks: None,
            trunk_search_fails: false,
            run_search_fails: false,
            reviews: vec![],
            review_search_fails: false,
            holds: BTreeMap::new(),
            hold_page_size: None,
            hold_search_fails: false,
            agy_quota: ok("{}"),
            codex_quota: None,
            batches: RefCell::default(),
            codex_stdin: None,
            calls: RefCell::default(),
            env_keys: RefCell::default(),
            reads: RefCell::default(),
            home: dir.join("home"),
        };
        for spec in &RUNTIMES {
            f.cli_version
                .insert(spec.name.into(), ok(&format!("{} 1.0.0\n", spec.name)));
            let help = spec
                .flags
                .iter()
                .map(|fl| format!("  {fl}  flag\n"))
                .collect::<String>();
            f.cli_help
                .insert((spec.name.into(), String::new()), ok(&help));
        }
        f.files.insert(
            GITHUB_REPOSITORIES.into(),
            json!({"rulesets": [], "repositories": []})
                .to_string()
                .into_bytes(),
        );
        f.file("/etc/ssh/sshd_config.d", "directory", None);
        f.finds.insert(
            "/etc/ssh/sshd_config.d".into(),
            "50-cloud-init.conf\tf\t\n".into(),
        );
        f.files.insert(
            "/etc/ssh/sshd_config.d/50-cloud-init.conf".into(),
            b"PasswordAuthentication no\n".to_vec(),
        );
        f.file(
            "/etc/pam.d/sshd",
            "regular file",
            Some("@include common-auth\n"),
        );
        f.file(SOCKET_D, "directory", None);
        f.finds
            .insert(SOCKET_D.into(), "override.conf\tf\t\n".into());
        f.file(OVERRIDE, "regular file", Some("[Socket]\n"));
        f.file("/etc/sudoers", "regular file", Some("root ALL=(ALL) ALL\n"));
        f.file("/etc/sudoers.d", "directory", None);
        f.finds
            .insert("/etc/sudoers.d".into(), "README\tf\t\n".into());
        f.files
            .insert("/etc/sudoers.d/README".into(), b"# readme\n".to_vec());
        f.file(
            "/usr/lib/systemd/system/ssh.service",
            "regular file",
            Some("[Service]\nExecStart=/usr/sbin/sshd -D\n"),
        );
        f.file(
            "/usr/lib/systemd/system/ssh.socket",
            "regular file",
            Some("[Socket]\nListenStream=22\n"),
        );
        f.show(
            "ssh.service",
            &[
                ("FragmentPath", "/usr/lib/systemd/system/ssh.service"),
                ("DropInPaths", ""),
            ],
        );
        f.show(
            "ssh.socket",
            &[
                ("FragmentPath", "/usr/lib/systemd/system/ssh.socket"),
                ("DropInPaths", OVERRIDE),
            ],
        );
        f.types.insert(TOTP.into(), "regular file".into());
        for name in ["ap-deliver", "ap-quota", "ont-backup", "ap-watch"] {
            f.show(
                &format!("{name}.timer"),
                &[("LoadState", "loaded"), ("ActiveState", "active")],
            );
            f.show(
                &format!("{name}.service"),
                &[("LoadState", "loaded"), ("ActiveState", "inactive")],
            );
            f.trigger_age.insert(format!("{name}.timer"), 5);
        }
        // The unit files of the installed commit, each on the host with its bytes (R28).
        for name in ["ap-watch.service", "ap-watch.timer"] {
            let bytes = format!("[Unit]\nDescription={name}\n").into_bytes();
            f.deploy
                .insert(name.into(), ("100644".into(), "blob".into(), bytes.clone()));
            f.files.insert(format!("{UNIT_DIR}/{name}"), bytes);
        }
        f.files
            .insert(INSTALLED_ONT.into(), b"ont-binary\n".to_vec());
        f.files
            .insert("/proc/uptime".into(), b"100000.00 190000.00\n".to_vec());
        f.files
            .insert(MEMORY_EVENTS.into(), b"low 0\nhigh 5\nmax 0\n".to_vec());
        f.files.insert(
            APT.into(),
            b"\nStart-Date: 2026-11-01  08:05:21\nCommandline: apt-get upgrade\nEnd-Date: 2026-11-01  08:06:00\n"
                .to_vec(),
        );
        f
    }
    fn file(&mut self, path: &str, t: &str, bytes: Option<&str>) {
        self.types.insert(path.into(), t.into());
        if let Some(b) = bytes {
            self.files.insert(path.into(), b.as_bytes().to_vec());
        }
    }
    fn show(&mut self, unit: &str, props: &[(&str, &str)]) {
        let u = self.units.entry(unit.into()).or_default();
        for (k, v) in props {
            u.insert((*k).into(), (*v).into());
        }
    }
    fn now(&self) -> u64 {
        self.wall.get()
    }
    /// The clock at `m` minutes after the base.
    fn at(&self, m: u64) {
        self.wall.set(BASE + m * 60);
    }
    fn run(&mut self, words: &[&str]) -> (Value, u8) {
        let argv: Vec<OsString> = words.iter().map(OsString::from).collect();
        let dir = self.dir.clone();
        execute(self, &dir, &argv)
    }
    fn pass(&mut self) -> Value {
        let (v, exit) = self.run(&[]);
        assert_eq!(exit, 0, "{v}");
        v
    }
    fn record(&mut self) {
        let (v, exit) = self.run(&["--record-login", "--totp-file", TOTP]);
        assert_eq!(exit, 0, "{v}");
    }
    /// A host with `login.json` recorded and one quiet pass made (the baseline of `state.json`).
    fn quiet() -> Self {
        let mut f = F::new();
        f.record();
        let v = f.pass();
        assert_eq!(v["opened"], json!([]), "{v}");
        f.reset();
        f
    }
    /// spec: specs/ap/watch.md#R56 — 1st clean pass keeps act/urgent open; 2nd closes.
    fn pass_close2(&mut self) -> Value {
        let v1 = self.pass();
        assert_eq!(
            v1["closed"],
            json!([]),
            "R56: 1st clean pass must not close: {v1}"
        );
        self.pass()
    }
    fn reset(&mut self) {
        self.calls.borrow_mut().clear();
        self.reads.borrow_mut().clear();
    }
    /// The applied or refused actions, as (action, key).
    fn actions(&self) -> Vec<(String, String)> {
        let calls = self.calls.borrow();
        calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1.starts_with(&["action".to_owned(), "apply".to_owned()]))
            .map(|c| {
                let p = &c.2["parameters"]["finding"]["native_key"];
                (
                    c.2["action_type"].as_str().unwrap().to_owned(),
                    p.as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }
    fn bodies(&self) -> Vec<Value> {
        let calls = self.calls.borrow();
        calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1.starts_with(&["action".to_owned(), "apply".to_owned()]))
            .map(|c| c.2.clone())
            .collect()
    }
    fn finding(&self, k: &str) -> &Value {
        self.findings
            .get(k)
            .unwrap_or_else(|| panic!("no finding {k}"))
    }
    fn plant(&mut self, k: &str, fields: Value) {
        self.findings.insert(k.into(), fields);
    }
    fn state(&self) -> Value {
        let b = std::fs::read(self.dir.join("state.json")).unwrap();
        serde_json::from_slice(&b).unwrap()
    }
    /// The alerts of the last pass (R57), which bear that pass's time.
    fn alerts(&self) -> Value {
        let b = std::fs::read(self.dir.join("alerts.json")).unwrap();
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["at"], utc(self.now()));
        v["alerts"].clone()
    }
    fn programs(&self) -> Vec<(String, Vec<String>)> {
        let calls = self.calls.borrow();
        calls.iter().map(|c| (c.0.clone(), c.1.clone())).collect()
    }

    /// `git -C <delivery's clone>` at the installed commit K: `ls-tree` and `show` of `deploy/`, `show`
    /// of the inventory and `cat-file -t` of its rows under `host/`, `ls-tree -r -z` and `show` of
    /// `host/etc/`.
    fn clone_git(&self, args: &[String]) -> Answer {
        let clone = args[1].as_str();
        let joined = format!("{clone} {}", args[2..].join(" "));
        if self
            .git_fails
            .iter()
            .any(|e| joined.starts_with(e.as_str()))
        {
            return failed("fatal: bad object\n");
        }
        let a: Vec<&str> = args[2..].iter().map(String::as_str).collect();
        let entry = |mode: &str, kind: &str, b: &[u8], path: &str| {
            format!(
                "{mode} {kind} {}\t{path}",
                &sha(&String::from_utf8_lossy(b))[..40]
            )
        };
        let bytes = |b: &[u8]| {
            Ok(Reply {
                success: true,
                exit: Some(0),
                stdout: b.to_vec(),
                bytes: b.to_vec(),
            })
        };
        match (clone, a.as_slice()) {
            (DELIVER_CLONE, ["ls-tree", k, "deploy/"]) => {
                assert_eq!(*k, installed());
                let lines: String = self
                    .deploy
                    .iter()
                    .map(|(n, (m, t, b))| entry(m, t, b, &format!("deploy/{n}")) + "\n")
                    .collect();
                ok(&lines)
            }
            (DELIVER_CLONE, ["show", spec]) if spec.ends_with(&format!(":{INVENTORY_PATH}")) => {
                assert_eq!(*spec, format!("{}:{INVENTORY_PATH}", installed()));
                dup(&self.git_show)
            }
            (DELIVER_CLONE, ["cat-file", "-t", spec]) => {
                assert!(
                    spec.starts_with(&format!("{}:{HOST_TREE}", installed())),
                    "{spec}"
                );
                self.git_cat_file
                    .get(*spec)
                    .map_or_else(|| ok("blob\n"), dup)
            }
            (DELIVER_CLONE, ["show", spec]) if spec.contains(":host/etc/") => {
                let path = spec
                    .strip_prefix(&format!("{}:host/", installed()))
                    .unwrap_or_else(|| panic!("unexpected show {spec}"));
                bytes(&self.etc[path].2)
            }
            (DELIVER_CLONE, ["show", spec]) => {
                let name = spec
                    .strip_prefix(&format!("{}:deploy/", installed()))
                    .unwrap_or_else(|| panic!("unexpected show {spec}"));
                match self.deploy.get(name) {
                    Some((_, _, b)) => bytes(b),
                    None => failed("fatal: path not found\n"),
                }
            }
            (DELIVER_CLONE, ["ls-tree", "-r", "-z", k, "host/etc/"]) => {
                assert_eq!(*k, installed());
                let all: String = self
                    .etc
                    .iter()
                    .map(|(p, (m, t, b))| entry(m, t, b, &format!("host/{p}")) + "\0")
                    .collect();
                ok(&all)
            }
            _ => panic!("unexpected git {args:?}"),
        }
    }
    fn systemctl(&self, args: &[String]) -> Answer {
        if args[0] == "--failed" {
            let lines: String = self.failed_units.iter().map(|l| format!("{l}\n")).collect();
            return ok(&lines);
        }
        assert_eq!(args[0], "show", "{args:?}");
        let (mut props, mut names) = (vec![], vec![]);
        let mut words = args[1..].iter();
        while let Some(w) = words.next() {
            match w.as_str() {
                "--" => {
                    names.extend(words.cloned());
                    break;
                }
                "-p" => props.push(words.next().unwrap().clone()),
                u => names.push(u.to_owned()),
            }
        }
        let mut blocks = vec![];
        for name in names {
            let u = self.units.get(&name);
            let mut lines = vec![];
            for p in &props {
                let v = match (p.as_str(), u) {
                    ("Id", _) => name.clone(),
                    ("LastTriggerUSec", _) => match self.trigger_age.get(&name) {
                        Some(a) => shown(self.now() - a),
                        None => u.and_then(|u| u.get(p).cloned()).unwrap_or_default(),
                    },
                    ("LoadState", None) => "not-found".into(),
                    ("ActiveState", None) => "inactive".into(),
                    (_, Some(u)) => u.get(p).cloned().unwrap_or_default(),
                    (_, None) => String::new(),
                };
                lines.push(format!("{p}={v}"));
            }
            blocks.push(lines.join("\n"));
        }
        ok(&format!("{}\n", blocks.join("\n\n")))
    }
    fn ont(&mut self, args: &[String], input: &Value) -> Answer {
        assert!(!args.contains(&"--store".to_owned()), "the host's store");
        match args[0].as_str() {
            "get" => {
                if let Some(code) = self.refuse.get("get") {
                    return json_reply(false, &json!({"status": "refused", "code": code}));
                }
                let kind = input["id"]["object_type"].as_str().unwrap();
                let k = input["id"]["native_key"].as_str().unwrap();
                let found = match kind {
                    "credit_pool" => self.credit_pools.get(k),
                    "finding" => self.findings.get(k),
                    other => panic!("unexpected ont get object_type {other}"),
                };
                match found {
                    Some(fields) => json_reply(
                        true,
                        &json!({"status": "ok", "now": self.now(), "result": {"objects": [{
                            "id": input["id"],
                            "head": "rev-1",
                            "observations": [{"revision": "rev-1", "fields": wrap(fields)}]
                        }]}}),
                    ),
                    None => json_reply(false, &json!({"status": "refused", "code": "unavailable"})),
                }
            }
            "search" => match input["object_type"].as_str() {
                Some("finding") => {
                    if let Some(code) = self.refuse.get("search_finding") {
                        return json_reply(false, &json!({"status": "refused", "code": code}));
                    }
                    let eq = &input["where"]["all"][0]["eq"];
                    assert_eq!(eq[0], "detector");
                    let objects: Vec<Value> = self
                        .findings
                        .iter()
                        .filter(|(_, f)| f["detector"] == eq[1])
                        .map(|(k, f)| json!({"id": fid(k), "head": {"fields": wrap(f)}}))
                        .collect();
                    json_reply(
                        true,
                        &json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": null}}),
                    )
                }
                Some("trunk") => {
                    if self.trunk_search_fails {
                        return json_reply(false, &json!({"status": "refused", "code": "busy"}));
                    }
                    let repos: Vec<(String, String)> = match &self.trunks {
                        Some(t) => t.iter().map(|(k, r)| (k.clone(), r.clone())).collect(),
                        None => self
                            .policy
                            .as_ref()
                            .and_then(|p| self.files.get(p.to_str().unwrap()))
                            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                            .and_then(|v| v["repositories"].as_object().cloned())
                            .map(|m| m.keys().map(|r| (format!("{r}:main"), r.clone())).collect())
                            .unwrap_or_default(),
                    };
                    let objects: Vec<Value> = repos
                        .iter()
                        .map(|(k, r)| json!({
                            "id": {"object_type": "trunk", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": k},
                            "head": {"fields": wrap(&json!({"repository": r, "branch": "main"}))}
                        }))
                        .collect();
                    json_reply(
                        true,
                        &json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": null}}),
                    )
                }
                Some("run") if input["where"]["all"][0]["eq"] == json!(["role", "batch"]) => {
                    // `batch_runs` of `crates/ap/src/api.rs`: role `batch`, started after a time.
                    let gt = &input["where"]["all"][1]["gt"];
                    assert_eq!(gt[0], "started_at");
                    let after = gt[1].as_str().and_then(epoch).unwrap();
                    let objects: Vec<Value> = self
                        .runs
                        .iter()
                        .filter(|(_, f)| f["role"] == "batch")
                        .filter(|(_, f)| {
                            f["started_at"]
                                .as_str()
                                .and_then(epoch)
                                .is_some_and(|t| t > after)
                        })
                        .map(|(k, f)| json!({
                            "id": {"object_type": "run", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": k},
                            "head": {"fields": wrap(f)}
                        }))
                        .collect();
                    json_reply(
                        true,
                        &json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": null}}),
                    )
                }
                Some("run") if input["where"]["all"][0]["eq"] == json!(["runtime", "claude"]) => {
                    let ge = &input["where"]["all"][1]["ge"];
                    assert_eq!(ge[0], "started_at");
                    let since = ge[1].as_str().and_then(epoch).unwrap();
                    let objects: Vec<Value> = self
                        .runs
                        .iter()
                        .filter(|(_, f)| f["runtime"] == "claude")
                        .filter(|(_, f)| {
                            f["started_at"]
                                .as_str()
                                .and_then(epoch)
                                .is_some_and(|t| t >= since)
                        })
                        .map(|(k, f)| json!({
                            "id": {"object_type": "run", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": k},
                            "head": {"fields": wrap(f)}
                        }))
                        .collect();
                    json_reply(
                        true,
                        &json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": null}}),
                    )
                }
                Some("run") => {
                    if self.run_search_fails {
                        return json_reply(false, &json!({"status": "refused", "code": "busy"}));
                    }
                    let ge = &input["where"]["all"][0]["ge"];
                    assert_eq!(ge[0], "started_at");
                    let since = ge[1].as_str().and_then(epoch).unwrap();
                    let objects: Vec<Value> = self
                        .runs
                        .iter()
                        .filter(|(_, f)| {
                            f["started_at"]
                                .as_str()
                                .and_then(epoch)
                                .is_some_and(|t| t >= since)
                        })
                        .map(|(k, f)| json!({
                            "id": {"object_type": "run", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": k},
                            "head": {"fields": wrap(f)}
                        }))
                        .collect();
                    json_reply(
                        true,
                        &json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": null}}),
                    )
                }
                Some("review") => {
                    if self.review_search_fails {
                        return json_reply(false, &json!({"status": "refused", "code": "busy"}));
                    }
                    let ge = &input["where"]["all"][0]["ge"];
                    assert_eq!(ge[0], "started_at");
                    let since = ge[1].as_str().and_then(epoch).unwrap();
                    let objects: Vec<Value> = self
                        .reviews
                        .iter()
                        .filter(|(_, f)| {
                            f["started_at"]
                                .as_str()
                                .and_then(epoch)
                                .is_some_and(|t| t >= since)
                        })
                        .map(|(k, f)| json!({
                            "id": {"object_type": "review", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": k},
                            "head": {"fields": wrap(f)}
                        }))
                        .collect();
                    json_reply(
                        true,
                        &json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": null}}),
                    )
                }
                Some("hold") => {
                    if self.hold_search_fails {
                        return json_reply(false, &json!({"status": "refused", "code": "busy"}));
                    }
                    let eq = &input["where"]["all"][0]["eq"];
                    assert_eq!(eq[0], "status");
                    let wanted = eq[1].as_str().unwrap();
                    let all_objects: Vec<Value> = self
                        .holds
                        .iter()
                        .filter(|(_, f)| f["status"] == wanted)
                        .map(|(k, f)| json!({
                            "id": {"object_type": "hold", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": k},
                            "head": {"fields": wrap(f)}
                        }))
                        .collect();
                    let (objects, continuation) = match self.hold_page_size {
                        Some(page) if page > 0 => {
                            let offset = input["continuation"]
                                .as_str()
                                .and_then(|c| c.parse::<usize>().ok())
                                .unwrap_or(0);
                            let end = (offset + page).min(all_objects.len());
                            let next = (end < all_objects.len()).then(|| json!(end.to_string()));
                            (
                                all_objects[offset..end].to_vec(),
                                next.unwrap_or(Value::Null),
                            )
                        }
                        _ => (all_objects, Value::Null),
                    };
                    json_reply(
                        true,
                        &json!({"status": "ok", "result": {"basis": {"qualified": true},
                        "objects": objects, "continuation": continuation}}),
                    )
                }
                Some("agent_session") | Some("host") => json_reply(
                    true,
                    &json!({"status": "ok", "result": {"basis": {"qualified": true},
                    "objects": [], "continuation": null}}),
                ),
                other => panic!("search {other:?}"),
            },
            "log" => {
                let since = input["since"].as_str().and_then(epoch).unwrap();
                assert_eq!(input["outcome"], "applied");
                let rows: Vec<&Value> = (self.log.iter())
                    .filter(|r| r["submitted_at"].as_str().and_then(epoch).unwrap() >= since)
                    .take(1)
                    .collect();
                json_reply(
                    true,
                    &json!({"status": "ok", "result": {"rows": rows, "withheld": 0, "skipped": 0,
                    "scan_limited": false, "continuation": null}}),
                )
            }
            "fn" => {
                assert_eq!(args, ["fn", "sql_check_host"]);
                assert_eq!(input["parameters"]["host"], "pc");
                match &self.pc_active_holds {
                    Some(Err(code)) => {
                        json_reply(false, &json!({"status": "refused", "code": code}))
                    }
                    Some(Ok(n)) => json_reply(
                        true,
                        &json!({
                            "function": "sql_check_host",
                            "answer": {
                                "host": "pc",
                                "declared": true,
                                "answers": false,
                                "free": false,
                                "active_holds": n,
                                "admitted": *n == 0
                            }
                        }),
                    ),
                    None => json_reply(
                        true,
                        &json!({
                            "function": "sql_check_host",
                            "answer": {
                                "host": "pc",
                                "declared": true,
                                "answers": false,
                                "free": false,
                                "active_holds": 0,
                                "admitted": true
                            }
                        }),
                    ),
                }
            }
            "action" if args == ["action", "batch", "--client", "ap"] => self.apply_batch(input),
            "action" => self.apply(input),
            other => panic!("ont {other}"),
        }
    }
    fn apply_batch(&mut self, b: &Value) -> Answer {
        assert_eq!(b["role"], "watch", "{b}");
        if b["agent"] == "ap-record-triage" {
            return self.apply_triage(b);
        }
        assert_eq!(b["agent"], "ap-watch", "{b}");
        self.batches.borrow_mut().push(b.clone());
        if let Some(code) = self.refuse.get("action_batch") {
            return json_reply(false, &json!({"status": "refused", "code": code}));
        }
        let actions = b["actions"].as_array().unwrap();
        assert!(!actions.is_empty() && actions.len() <= 64);
        let now = utc(self.now());
        let mut items = Vec::new();
        for item in actions {
            assert_eq!(item["action_type"], "upsert_credit_pool");
            let p = &item["parameters"];
            let k = p["credit_pool"]["native_key"].as_str().unwrap().to_owned();
            let entry = self.credit_pools.entry(k).or_insert_with(|| json!({}));
            let obj = entry.as_object_mut().unwrap();
            for field in [
                "provider",
                "pool_kind",
                "remaining_pct",
                "remaining_units",
                "resets_at",
                "expires_at",
                "priority",
                "notes",
            ] {
                if let Some(v) = p.get(field).filter(|v| !v.is_null()) {
                    obj.insert(field.to_owned(), v.clone());
                }
            }
            obj.insert("updated_at".to_owned(), json!(now));
            items.push(
                json!({"outcome": "applied", "action_type": "upsert_credit_pool", "edits": []}),
            );
        }
        json_reply(
            true,
            &json!({"status": "ok", "result": {"outcome": "applied", "request_id": b["request_id"], "items": items}}),
        )
    }
    /// The batch of `ap watch --triage-records` (R54): finding actions of `watch:triage`, each
    /// applied as `apply` would; the first refused one refuses the whole batch.
    fn apply_triage(&mut self, b: &Value) -> Answer {
        self.batches.borrow_mut().push(b.clone());
        if let Some(code) = self.refuse.get("action_batch") {
            return json_reply(false, &json!({"status": "refused", "code": code}));
        }
        let actions = b["actions"].as_array().unwrap();
        assert!(!actions.is_empty() && actions.len() <= 64);
        let mut items = Vec::new();
        // As the engine's batch does: an action without its own request_id is refused.
        if actions
            .iter()
            .any(|a| a["request_id"].as_str().is_none_or(str::is_empty))
        {
            let mut reply = json_reply(
                false,
                &json!({"status": "refused", "code": "invalid_request"}),
            )
            .unwrap();
            reply.exit = Some(2);
            return Ok(reply);
        }
        for item in actions {
            let action = item["action_type"].as_str().unwrap();
            assert!(
                ["open_finding", "see_finding_again", "reopen_finding"].contains(&action),
                "{item}"
            );
            let one = json!({"action_type": action, "role": "watch",
                "parameters": item["parameters"]});
            let reply = self.apply(&one).unwrap();
            if !reply.success {
                return Ok(reply);
            }
            items.push(json!({"outcome": "applied", "action_type": action, "edits": []}));
        }
        json_reply(
            true,
            &json!({"status": "ok", "result": {"outcome": "applied", "request_id": b["request_id"], "items": items}}),
        )
    }
    fn apply(&mut self, b: &Value) -> Answer {
        let action = b["action_type"].as_str().unwrap().to_owned();
        // Every apply of `ap watch` claims `watch` (specs/ap/roles.md R3).
        assert_eq!(b["role"], "watch", "{b}");
        if let Some(code) = self.refuse.get(&action) {
            return json_reply(false, &json!({"status": "refused", "code": code}));
        }
        let p = &b["parameters"];
        if action == "record_service_pass" {
            let rid = b["request_id"].as_str().unwrap_or("").to_owned();
            assert!(!rid.is_empty(), "record_service_pass requires request_id");
            assert_eq!(b["agent"], "ap-watch", "{b}");
            if let Some(prev) = self.service_passes.get(&rid) {
                if prev == p {
                    self.pass_replays.set(self.pass_replays.get() + 1);
                    return json_reply(
                        true,
                        &json!({"status": "ok", "result": {"outcome": "already_applied", "edits": []}}),
                    );
                }
                self.pass_reused.set(self.pass_reused.get() + 1);
                let mut reply = json_reply(
                    false,
                    &json!({"status": "refused", "code": "request_id_reused"}),
                )
                .unwrap();
                reply.exit = Some(2);
                return Ok(reply);
            }
            let members = p["members"].as_array().unwrap();
            assert!(!members.is_empty(), "members_empty");
            assert!(
                p["ended_at"].as_str().unwrap() >= p["started_at"].as_str().unwrap(),
                "ended_before_started"
            );
            let mut n_failed = 0usize;
            let mut n_ok = 0usize;
            for m in members {
                match m["member_result"].as_str().unwrap() {
                    "failed" => n_failed += 1,
                    "ok" => n_ok += 1,
                    "skipped" | "expected_offline" => {}
                    other => panic!("invalid member_result: {other}"),
                }
            }
            let expected_outcome = if n_failed > 0 && n_ok == 0 {
                "failed"
            } else if n_failed > 0 && n_ok > 0 {
                "degraded"
            } else {
                "ok"
            };
            assert_eq!(
                p["outcome"].as_str().unwrap(),
                expected_outcome,
                "outcome_mismatch: {p}"
            );
            assert!(p["host"]["native_key"].is_string(), "host ref missing");
            self.service_passes.insert(rid, p.clone());
            return json_reply(
                true,
                &json!({"status": "ok", "result": {"outcome": "applied", "edits": []}}),
            );
        }
        let k = p["finding"]["native_key"].as_str().unwrap().to_owned();
        let now = utc(self.now());
        let not = |codes: &str| {
            json_reply(
                false,
                &json!({"status": "refused", "code": "submission_criteria", "failed": [codes]}),
            )
        };
        let state = self.findings.get(&k).map(|f| f["state"].clone());
        let live = matches!(
            state.as_ref().and_then(Value::as_str),
            Some("open" | "planned")
        );
        match action.as_str() {
            "open_finding" => {
                if state.is_some() {
                    return json_reply(
                        false,
                        &json!({"status": "refused", "code": "revision_conflict"}),
                    );
                }
                for (field, max) in [("summary", 600), ("evidence", 2_000), ("detector", 60)] {
                    assert!(p[field].as_str().unwrap().len() <= max, "{field}");
                }
                self.findings.insert(
                    k.clone(),
                    json!({"kind": p["kind"], "detector": p["detector"], "summary": p["summary"],
                    "evidence": p["evidence"], "severity": p["severity"], "state": "open",
                    "first_seen_at": now, "last_seen_at": now}),
                );
                // Schema 24: the rule sets `subject` when it is given.
                if p.get("subject").is_some() {
                    self.findings.get_mut(&k).unwrap()["subject"] = p["subject"].clone();
                }
            }
            "see_finding_again" => {
                if !live {
                    return not("finding_not_live");
                }
                let f = self.findings.get_mut(&k).unwrap();
                if p.get("summary").is_some() {
                    f["summary"] = p["summary"].clone();
                }
                f["evidence"] = p["evidence"].clone();
                if p.get("severity").is_some() {
                    f["severity"] = p["severity"].clone();
                }
                f["last_seen_at"] = json!(now);
                if p.get("subject").is_some() {
                    f["subject"] = p["subject"].clone();
                }
            }
            "reopen_finding" => {
                if live || state.is_none() {
                    return not("finding_live");
                }
                assert!(!p["evidence"].as_str().unwrap().is_empty());
                let f = self.findings.get_mut(&k).unwrap();
                if p.get("summary").is_some() {
                    f["summary"] = p["summary"].clone();
                }
                (f["evidence"], f["state"], f["last_seen_at"]) =
                    (p["evidence"].clone(), json!("open"), json!(now));
                if p.get("subject").is_some() {
                    f["subject"] = p["subject"].clone();
                }
            }
            "close_finding" => {
                if !live {
                    return not("finding_not_live");
                }
                let f = self.findings.get_mut(&k).unwrap();
                (f["state"], f["reason"], f["ended_at"]) =
                    (json!("closed"), p["reason"].clone(), json!(now));
            }
            other => panic!("action {other}"),
        }
        json_reply(
            true,
            &json!({"status": "ok", "result": {"outcome": "applied", "edits": []}}),
        )
    }
}
impl System for F {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        self.calls
            .borrow_mut()
            .push((program.into(), args.to_vec(), input.clone()));
        if program == "python3" {
            assert_eq!(ms, 300_000);
        } else {
            assert!(ms <= 30_000);
        }
        if self.dead.contains(program) {
            return broken(program);
        }
        match program {
            "ont" => self.ont(args, input),
            "systemctl" => self.systemctl(args),
            "journalctl" => {
                let unit = args
                    .windows(2)
                    .find(|w| w[0] == "-u")
                    .map(|w| w[1].as_str())
                    .unwrap_or_else(|| panic!("unexpected journalctl {args:?}"));
                self.journalctl_out.get(unit).map_or_else(|| ok(""), dup)
            }
            "stat" => {
                let path = args[2].as_str();
                if self.stat_fails.contains(path) {
                    return failed(&format!("stat: cannot statx '{path}': Permission denied\n"));
                }
                if args[1] == "%a %F" {
                    return match self.modes.get(path) {
                        Some(m) => ok(&format!("{m}\n")),
                        None => failed(&format!(
                            "stat: cannot statx '{path}': No such file or directory\n"
                        )),
                    };
                }
                if args[1] == "%Y" {
                    assert_eq!(path, DELIVERY);
                    return match self.deliver {
                        Some(_) => ok(&format!("{}\n", self.now() - self.deliver_age)),
                        None => failed("stat: cannot statx: No such file or directory\n"),
                    };
                }
                assert_eq!(args[..2], ["-c", "%F"]);
                match self.types.get(path) {
                    Some(t) => ok(&format!("{t}\n")),
                    None => failed(&format!(
                        "stat: cannot statx '{path}': No such file or directory\n"
                    )),
                }
            }
            "find" => {
                let dir = args[0].as_str();
                assert_eq!(
                    args[1..],
                    [
                        "-mindepth",
                        "1",
                        "-maxdepth",
                        "1",
                        "-printf",
                        "%f\\t%y\\t%l\\n"
                    ]
                );
                assert_eq!(self.types.get(dir).map(String::as_str), Some("directory"));
                match self.find_fails.contains(dir) {
                    true => failed("find: Permission denied\n"),
                    false => ok(self.finds.get(dir).map_or("", String::as_str)),
                }
            }
            "sh" => {
                assert_eq!(args[0], "-c");
                assert!(args[1].starts_with("sshd -T"));
                ok(&self.sshd.clone())
            }
            "df" => {
                assert_eq!(args, ["-BM", "--output=avail", "/var/lib/agent-platform"]);
                ok(&self.df.clone())
            }
            "ps" => {
                assert_eq!(args, ["-eo", "pid=,etimes=,lstart=,comm="]);
                ok(&self.ps.clone())
            }
            "gh" => {
                if args.first().map(String::as_str) == Some("run") {
                    assert_eq!(args[1], "list");
                    assert_eq!(args[2], "-R");
                    self.gh_runs.get(&args[3]).map_or_else(|| ok("[]"), dup)
                } else if args.first().map(String::as_str) == Some("api") {
                    let rest = args[1]
                        .strip_prefix("repos/")
                        .and_then(|r| r.strip_suffix("/dependabot/alerts?state=open&per_page=100"))
                        .unwrap_or_else(|| panic!("unexpected gh api {args:?}"));
                    self.gh_alerts.get(rest).map_or_else(|| ok("[]"), dup)
                } else {
                    panic!("unexpected gh {args:?}")
                }
            }
            "python3" => {
                let apply = self
                    .platforms_root()
                    .join("lifecycle-platform/github/apply")
                    .to_string_lossy()
                    .into_owned();
                let repos = self
                    .platforms_root()
                    .join("lifecycle-platform/github/repositories.json")
                    .to_string_lossy()
                    .into_owned();
                assert_eq!(args, ["-I", "-B", &apply, "--check", "--file", &repos]);
                dup(&self.apply_check)
            }
            "git" if args.get(1).is_some_and(|c| c == DELIVER_CLONE) => self.clone_git(args),
            INSTALLED_AP => {
                assert_eq!(args, ["--version"]);
                dup(&self.ap_version)
            }
            INSTALLED_ONT => {
                assert_eq!(args, ["--version"]);
                dup(&self.ont_version)
            }
            "claude" | "agy" => {
                if args == ["--version"] {
                    self.cli_version
                        .get(program)
                        .map_or_else(|| broken(program), dup)
                } else if args == ["--help"] {
                    self.cli_help
                        .get(&(program.into(), String::new()))
                        .map_or_else(|| broken(program), dup)
                } else {
                    panic!("unexpected cli {program} {args:?}")
                }
            }
            "env" => {
                assert!(args.iter().any(|a| a == "agy") && args.iter().any(|a| a == "usage"));
                dup(&self.agy_quota)
            }
            other => panic!("unexpected program {other} {args:?}"),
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
        // Record ONLY env keys, NEVER env values.
        let keys: Vec<String> = env.iter().map(|(k, _)| (*k).to_owned()).collect();
        self.env_keys
            .borrow_mut()
            .push((program.into(), args.to_vec(), keys));
        self.calls
            .borrow_mut()
            .push((program.into(), args.to_vec(), input.clone()));
        assert!(ms <= 30_000);
        if self.dead.contains(program) {
            return broken(program);
        }
        if program == "gh"
            && args
                == [
                    "api".to_owned(),
                    "--include".to_owned(),
                    "/rate_limit".to_owned(),
                ]
        {
            let token = env
                .iter()
                .rev()
                .find(|(k, _)| *k == "GH_TOKEN")
                .map(|(_, v)| *v)
                .unwrap_or_else(|| panic!("gh api /rate_limit called without GH_TOKEN in env"));
            return self
                .gh_rate_limit
                .get(token)
                .map_or_else(|| broken("gh"), dup);
        }
        if program == "gh" {
            if args.first().map(String::as_str) == Some("run") {
                assert_eq!(args[1], "list");
                assert_eq!(args[2], "-R");
                return self.gh_runs.get(&args[3]).map_or_else(|| ok("[]"), dup);
            }
            if args.first().map(String::as_str) == Some("api") {
                if let Some(rest) = args[1]
                    .strip_prefix("repos/")
                    .and_then(|r| r.strip_suffix("/dependabot/alerts?state=open&per_page=100"))
                {
                    return self.gh_alerts.get(rest).map_or_else(|| ok("[]"), dup);
                }
                if let Some(repo) = args[1].strip_prefix("repos/").and_then(|r| {
                    r.strip_suffix("/actions/runs?event=pull_request&status=success&per_page=100")
                }) {
                    assert_eq!(
                        &args[2..],
                        [
                            "--jq",
                            "[.workflow_runs[] | {id, run_attempt, created_at, name}]"
                        ]
                    );
                    assert!(
                        env.iter().any(|(k, _)| *k == "GH_CONFIG_DIR"),
                        "ci gh call must use GH_CONFIG_DIR: {env:?}"
                    );
                    assert!(
                        !env.iter().any(|(k, _)| *k == "GH_TOKEN"),
                        "ci gh call must never inject GH_TOKEN: {env:?}"
                    );
                    return self.gh_actions_runs.get(repo).map_or_else(|| ok("[]"), dup);
                }
                if let Some(rest) = args[1]
                    .strip_prefix("repos/")
                    .and_then(|r| r.strip_suffix("/jobs?per_page=100"))
                    && let Some((repo, id_str)) = rest.rsplit_once("/actions/runs/")
                    && let Ok(run_id) = id_str.parse::<u64>()
                {
                    assert_eq!(
                        &args[2..],
                        [
                            "--jq",
                            "[.jobs[] | {name, conclusion, started_at, completed_at}]"
                        ]
                    );
                    assert!(
                        env.iter().any(|(k, _)| *k == "GH_CONFIG_DIR"),
                        "ci gh call must use GH_CONFIG_DIR: {env:?}"
                    );
                    assert!(
                        !env.iter().any(|(k, _)| *k == "GH_TOKEN"),
                        "ci gh call must never inject GH_TOKEN: {env:?}"
                    );
                    return self
                        .gh_run_jobs
                        .get(&(repo.to_owned(), run_id))
                        .map_or_else(|| ok("[]"), dup);
                }
                panic!("unexpected gh api {args:?}");
            }
        }
        panic!("unexpected call_env {program} {args:?}")
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    fn home(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.reads.borrow_mut().push(path.into());
        assert_ne!(path, TOTP, "the TOTP file is read");
        if self.unreadable.contains(path) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        if path == "/proc/sys/kernel/random/uuid" {
            let n = UUID_SEQ.fetch_add(1, Ordering::SeqCst);
            let pid = std::process::id();
            return Ok(format!(
                "{n:08x}-{:04x}-{:04x}-3333-444455556666\n",
                (pid >> 16) & 0xffff,
                pid & 0xffff,
            )
            .into_bytes());
        }
        let record = |v: &Option<Value>, age: u64| -> std::io::Result<Vec<u8>> {
            let mut v = v.clone().ok_or(ErrorKind::NotFound)?;
            if v["at"].is_null() {
                v["at"] = json!(utc(self.now() - age));
            }
            Ok(v.to_string().into_bytes())
        };
        let settings_path = self.dir.join("settings.json");
        let settings_str = settings_path.to_string_lossy();
        match path {
            DELIVERY => record(&self.deliver, self.deliver_age),
            BACKUP => record(&self.backup, self.backup_age),
            p if p == settings_str.as_ref() => {
                if let Some(bytes) = self.files.get(path) {
                    return Ok(bytes.clone());
                }
                if let Ok(bytes) = std::fs::read(&settings_path) {
                    return Ok(bytes);
                }
                let mut v = self.settings.clone().ok_or(ErrorKind::NotFound)?;
                if v["read_at"].is_null() {
                    v["read_at"] = json!(utc(self.now()));
                }
                Ok(v.to_string().into_bytes())
            }
            p if p.ends_with("/quota-weekly.json") => std::fs::read(p),
            _ => self
                .files
                .get(path)
                .cloned()
                .ok_or_else(|| ErrorKind::NotFound.into()),
        }
    }
    fn wall(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.now())
    }
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now() + self.clock_offset.get()
    }
    fn pause(&mut self, duration: Duration) {
        if self.advance_on_pause.is_zero() {
            std::thread::sleep(duration);
        } else {
            self.clock_offset
                .set(self.clock_offset.get() + self.advance_on_pause);
        }
    }
    fn environment(&self) -> Vec<(String, String)> {
        vec![
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("HOME".into(), "/root".into()),
            ("USER".into(), "root".into()),
            ("LOGNAME".into(), "root".into()),
        ]
        .into_iter()
        .chain(self.extra_env.clone())
        .collect()
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        let env_map: serde_json::Map<String, Value> =
            env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        self.calls.borrow_mut().push((
            argv[0].clone(),
            argv[1..].to_vec(),
            json!({"cwd": cwd, "env": env_map}),
        ));
        if argv[0] == "codex" {
            let [stdin, mut stdout, stderr] = files;
            self.codex_stdin = Some(stdin);
            drop(stderr);
            if let Some(res) = &self.codex_quota {
                use std::io::Write as _;
                let line = format!("{}\n", json!({"id": 2, "result": res}));
                stdout.write_all(line.as_bytes())?;
            }
            return Command::new("true").spawn();
        }
        assert_eq!(argv[0], "tailscale", "unexpected launch {argv:?}");
        let [stdin, stdout, stderr] = files;
        let reply = if argv.get(2).map(String::as_str) == Some("apcheck@gce-checks") {
            self.cloud_ssh.as_ref().unwrap_or(&self.pc_ssh)
        } else if argv.get(2).is_some_and(|a| a.starts_with("apstage@")) {
            &self.stage_ssh
        } else {
            &self.pc_ssh
        };
        match reply {
            Ok((exit, out)) => Command::new("sh")
                .args([
                    "-c",
                    "printf '%s' \"$1\"; exit \"$2\"",
                    "sh",
                    out,
                    &exit.to_string(),
                ])
                .env_clear()
                .stdin(stdin)
                .stdout(stdout)
                .stderr(stderr)
                .spawn(),
            Err(()) => Command::new("sh")
                .args(["-c", "sleep 60"])
                .stdin(stdin)
                .stdout(stdout)
                .stderr(stderr)
                .spawn(),
        }
    }
}
impl Drop for F {
    fn drop(&mut self) {
        if let Some(parent) = self.dir.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}
fn k(detector: &str, signature: &str) -> String {
    key(detector, signature)
}
/// A finding as the pass would have opened it, in `state`, last seen at `seen` (seconds).
fn stored(detector: &str, summary: &str, severity: &str, state: &str, seen: u64) -> Value {
    json!({"kind": "incident", "detector": format!("watch:{detector}"), "summary": summary,
        "evidence": "e", "severity": severity, "state": state, "first_seen_at": utc(seen),
        "last_seen_at": utc(seen)})
}
fn probe(f: &mut F, unit: &str) {
    f.failed_units
        .push(format!("{unit} loaded failed failed {unit}"));
    f.show(
        unit,
        &[
            ("Result", "exit-code"),
            ("ExecMainStatus", "1"),
            ("StateChangeTimestamp", "Thu 2026-11-19 00:00:00 UTC"),
            ("InactiveEnterTimestamp", "Thu 2026-11-19 00:00:00 UTC"),
            (
                "ExecStart",
                "{ path=/bin/false ; argv[]=/bin/false secret-argument }",
            ),
        ],
    );
}

// ---- The form, the lock, the record of the login reading.

// spec: specs/ap/watch.md#R1
#[test]
fn r1_another_argument_is_invalid_usage_and_nothing_is_done() {
    let bad: [&[&str]; 19] = [
        &["--store", "/x"],
        &["pass"],
        &["--record-login"],
        &["--totp-file", TOTP],
        &["--replace"],
        &["--record-login", "--totp-file", "relative/path"],
        &["--record-login", "--record-login", "--totp-file", TOTP],
        &[
            "--record-login",
            "--totp-file",
            TOTP,
            "--replace",
            "--replace",
        ],
        &["--read-settings", "--read-settings"],
        &["--read-settings", "--replace"],
        &["--read-settings", "--record-login", "--totp-file", TOTP],
        &["--record-login", "--totp-file", TOTP, "--read-settings"],
        &["--read-settings", "extra"],
        &["--feed-quota", "--feed-quota"],
        &["--feed-quota", "--read-settings"],
        &["--feed-quota", "--replace"],
        &["--feed-quota", "--record-login", "--totp-file", TOTP],
        &["--record-login", "--totp-file", TOTP, "--feed-quota"],
        &["--feed-quota", "extra"],
    ];
    for words in bad {
        let mut f = F::new();
        let (v, exit) = f.run(words);
        assert_eq!(exit, 2, "{words:?}");
        assert_eq!(v["error"]["code"], "invalid_usage", "{words:?}");
        assert!(f.calls.borrow().is_empty() && f.reads.borrow().is_empty());
        assert!(!f.dir.exists(), "{words:?}: the directory was made");
    }
}

// spec: specs/ap/watch.md#R2
#[test]
fn r2_a_held_lock_is_watch_busy_with_nothing_done() {
    use std::os::unix::fs::PermissionsExt;
    struct TestLock(std::fs::File);
    impl Drop for TestLock {
        fn drop(&mut self) {
            let _ = rustix::fs::flock(&self.0, rustix::fs::FlockOperation::Unlock);
        }
    }
    let lock_file = |path: PathBuf| {
        let f = std::fs::File::create(path).unwrap();
        rustix::fs::flock(&f, rustix::fs::FlockOperation::LockExclusive).unwrap();
        TestLock(f)
    };
    let mut f = F::new();
    std::fs::create_dir_all(&f.dir).unwrap();
    let held = lock_file(f.dir.join("pass.lock"));
    for words in [&[][..], &["--record-login", "--totp-file", TOTP][..]] {
        let (v, exit) = f.run(words);
        assert_eq!((v, exit), (json!({"status": "watch_busy"}), 0));
    }
    assert!(f.calls.borrow().is_empty() && f.reads.borrow().is_empty());
    assert!(!f.dir.join("state.json").exists() && !f.dir.join("login.json").exists());
    drop(held);
    // `settings.lock` is independent of `pass.lock`.
    let pass_held = lock_file(f.dir.join("pass.lock"));
    let (v, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{v}");
    assert!(f.dir.join("settings.json").exists());
    drop(pass_held);

    let settings_held = lock_file(f.dir.join("settings.lock"));
    f.reset();
    let (v, exit) = f.run(&["--read-settings"]);
    assert_eq!((v, exit), (json!({"status": "settings_busy"}), 0));
    assert!(f.calls.borrow().is_empty() && f.reads.borrow().is_empty());
    // A pass is never blocked by `settings.lock`: it runs its detectors.
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 0);
    assert!(
        v["detectors"].is_object() && v.get("status").is_none(),
        "{v}"
    );
    drop(settings_held);

    // `quota.lock` is independent of `pass.lock` and `settings.lock`.
    let pass_held = lock_file(f.dir.join("pass.lock"));
    set_policy(&mut f, json!({"accounts": {}}));
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["outcome"], "none");
    drop(pass_held);

    let quota_held = lock_file(f.dir.join("quota.lock"));
    f.reset();
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!((v, exit), (json!({"status": "quota_busy"}), 0));
    assert!(f.calls.borrow().is_empty() && f.reads.borrow().is_empty());
    // A pass is never blocked by `quota.lock`: it runs its detectors.
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 0);
    assert!(
        v["detectors"].is_object() && v.get("status").is_none(),
        "{v}"
    );
    drop(quota_held);

    std::fs::remove_dir_all(&f.dir).unwrap();
    f.pass();
    let mode = std::fs::metadata(&f.dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

// spec: specs/ap/watch.md#R3
#[test]
fn r3_record_login_writes_once_refuses_and_never_reads_the_totp_file() {
    let mut f = F::new();
    let (v, exit) = f.run(&["--totp-file", TOTP, "--record-login"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["totp_file"], TOTP);
    assert_eq!(v["parts"]["totp file"], json!({"type": "regular file"}));
    let parts = v["parts"].as_object().unwrap();
    assert_eq!(parts.len(), ap::watch::login::PARTS.len());
    let written: Value =
        serde_json::from_slice(&std::fs::read(f.dir.join("login.json")).unwrap()).unwrap();
    assert_eq!(written, v);
    let (v, exit) = f.run(&["--record-login", "--totp-file", TOTP]);
    assert_eq!(
        (v["error"]["code"].as_str(), exit),
        (Some("login_recorded"), 2)
    );
    f.types.insert(TOTP.into(), "directory".into());
    let (v, exit) = f.run(&["--record-login", "--totp-file", TOTP, "--replace"]);
    assert_eq!(
        (v["error"]["code"].as_str(), exit),
        (Some("totp_file_absent"), 2)
    );
    f.types.remove(TOTP);
    let (v, exit) = f.run(&["--record-login", "--replace", "--totp-file", TOTP]);
    assert_eq!(
        (v["error"]["code"].as_str(), exit),
        (Some("totp_file_absent"), 2)
    );
    f.types.insert(TOTP.into(), "regular file".into());
    f.sshd = "port 2222\nexit 0\n".into();
    let (v, exit) = f.run(&["--record-login", "--replace", "--totp-file", TOTP]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(
        v["parts"]["sshd -T"],
        json!(format!("sha256 {}", sha("port 2222")))
    );
    // The fake's `read` fails the test on a read of the TOTP path; it was stated, never read.
    assert!(!f.reads.borrow().iter().any(|p| p == TOTP));
    let stated = f
        .programs()
        .iter()
        .any(|(p, a)| p == "stat" && a[2] == TOTP);
    assert!(stated);
    assert!(f.findings.is_empty(), "--record-login applies no action");
}
fn sha(t: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(t.as_bytes()))
}

// ---- The rules of a pass.

// spec: specs/ap/watch.md#R4
// spec: specs/ap/watch.md#R5
#[test]
fn r5_a_signal_opens_one_finding_and_the_next_pass_records_nothing_for_it() {
    let mut f = F::quiet();
    probe(&mut f, "watch-probe-1.service");
    let v = f.pass();
    let kp = k("services", "failed watch-probe-1.service");
    assert_eq!(v["opened"], json!([kp]));
    let o = f.finding(&kp);
    assert_eq!(o["detector"], "watch:services");
    assert_eq!(
        (o["kind"].as_str(), o["severity"].as_str()),
        (Some("incident"), Some("act"))
    );
    assert!(
        o["summary"]
            .as_str()
            .unwrap()
            .starts_with("failed watch-probe-1.service")
    );
    let evidence = o["evidence"].as_str().unwrap();
    assert!(evidence.contains("Result=exit-code") && evidence.contains("ExecMainStatus=1"));
    assert!(!evidence.contains("secret-argument") && !evidence.contains("/bin/false"));
    f.reset();
    f.at(5);
    let v = f.pass();
    assert!(f.actions().is_empty(), "{:?}", f.actions());
    assert_eq!(
        v["detectors"]["services"],
        json!({"state": "ok", "signals": 1})
    );
    // spec: specs/ap/watch.md#R56 — act finding requires M_close = 2 consecutive clean passes.
    f.failed_units.clear();
    f.at(10);
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    f.at(15);
    let v = f.pass();
    assert_eq!(v["closed"], json!([kp]));
    let reason = f.finding(&kp)["reason"].as_str().unwrap().to_owned();
    assert_eq!(
        reason,
        format!("not seen by ap watch services at {}", utc(BASE + 900))
    );
}

// spec: specs/ap/watch.md#R5
#[test]
fn r5_over_two_hours_a_signal_is_opened_once_and_seen_again_at_60_and_120_minutes() {
    let mut f = F::quiet();
    probe(&mut f, "watch-probe-2.service");
    let kp = k("services", "failed watch-probe-2.service");
    let mut log = vec![];
    for m in (0..=120).step_by(5) {
        f.at(m);
        f.reset();
        f.pass();
        for (a, key) in f.actions() {
            assert_eq!(key, kp);
            log.push((m, a));
        }
    }
    assert_eq!(
        log,
        [
            (0, "open_finding".to_owned()),
            (60, "see_finding_again".to_owned()),
            (120, "see_finding_again".to_owned())
        ]
    );
}

// spec: specs/ap/watch.md#R5
#[test]
fn r5_a_severity_change_is_seen_at_once_with_the_new_severity() {
    let mut f = F::quiet();
    probe(&mut f, "u.service");
    let kp = k("services", "failed u.service");
    f.plant(
        &kp,
        stored("services", "failed u.service: x", "info", "planned", BASE),
    );
    f.at(1);
    f.pass();
    assert_eq!(f.actions(), [("see_finding_again".to_owned(), kp.clone())]);
    assert_eq!(f.bodies()[0]["parameters"]["severity"], "act");
    assert_eq!(f.finding(&kp)["severity"], "act");
    assert_eq!(f.finding(&kp)["state"], "planned");
    // The same severity and a recent sight: no severity is sent, nothing is applied.
    f.reset();
    f.at(2);
    f.pass();
    assert!(f.actions().is_empty());
}

// spec: specs/ap/watch.md#R5
#[test]
fn r5_a_closed_finding_is_reopened_and_a_dismissed_one_gets_nothing() {
    let mut f = F::quiet();
    probe(&mut f, "a.service");
    probe(&mut f, "b.service");
    let (ka, kb) = (
        k("services", "failed a.service"),
        k("services", "failed b.service"),
    );
    f.plant(
        &ka,
        stored(
            "services",
            "failed a.service: x",
            "act",
            "closed",
            BASE - 7_200,
        ),
    );
    f.plant(
        &kb,
        stored(
            "services",
            "failed b.service: x",
            "act",
            "dismissed",
            BASE - 7_200,
        ),
    );
    let v = f.pass();
    assert_eq!(v["reopened"], json!([ka]));
    assert_eq!(f.actions(), [("reopen_finding".to_owned(), ka.clone())]);
    assert!(
        f.finding(&ka)["evidence"]
            .as_str()
            .unwrap()
            .contains("Result=exit-code")
    );
    assert_eq!(f.finding(&kb)["state"], "dismissed");
}

/// The `subject` an applied action carried: its type and native key, or none.
fn subject_of(body: &Value) -> Option<(String, String)> {
    let s = body["parameters"].get("subject")?;
    Some((
        s["object_type"].as_str().unwrap().to_owned(),
        s["native_key"].as_str().unwrap().to_owned(),
    ))
}
// spec: specs/ap/watch.md#R32
#[test]
fn r32_findings_of_host_name_the_host_local() {
    let host = |key: &str| Some(("host".to_owned(), key.to_owned()));
    let kd = k("host", "disk floor");
    // `open_finding`, then `see_finding_again` an hour later, for a signal of the detector `host`.
    let mut f = F::quiet();
    f.df = " Avail\n10239M\n".into();
    f.pass();
    let bodies = f.bodies();
    assert_eq!(bodies.len(), 1);
    assert_eq!(
        (bodies[0]["action_type"].as_str(), subject_of(&bodies[0])),
        (Some("open_finding"), host("local"))
    );
    assert_eq!(f.finding(&kd)["subject"]["native_key"], "local");
    f.reset();
    f.at(60);
    f.pass();
    let bodies = f.bodies();
    assert_eq!(
        (bodies[0]["action_type"].as_str(), subject_of(&bodies[0])),
        (Some("see_finding_again"), host("local"))
    );
    // `reopen_finding` of a closed finding that had no subject sets it.
    let mut f = F::quiet();
    f.df = " Avail\n10239M\n".into();
    f.plant(
        &kd,
        stored("host", "disk floor: x", "act", "closed", BASE - 7_200),
    );
    assert!(f.finding(&kd).get("subject").is_none());
    f.pass();
    let bodies = f.bodies();
    assert_eq!(
        (bodies[0]["action_type"].as_str(), subject_of(&bodies[0])),
        (Some("reopen_finding"), host("local"))
    );
    assert_eq!(f.finding(&kd)["subject"]["native_key"], "local");
    // `pc down` (R30) names the host `pc`.
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(15);
    let now = f.now();
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now - 600, "local", json!("pc_unreachable"))],
    );
    f.pass();
    let bodies = f.bodies();
    assert_eq!(
        (bodies[0]["action_type"].as_str(), subject_of(&bodies[0])),
        (Some("open_finding"), host("pc"))
    );
    // The action of another detector carries none, and nor does a close.
    let mut f = F::quiet();
    probe(&mut f, "watch-probe-1.service");
    f.pass();
    assert_eq!(subject_of(&f.bodies()[0]), None);
    assert!(f.bodies()[0]["parameters"].get("subject").is_none());
    f.reset();
    f.failed_units.clear();
    f.at(10);
    let _ = f.pass();
    f.at(15);
    f.pass();
    assert_eq!(f.bodies()[0]["action_type"], "close_finding");
    assert_eq!(subject_of(&f.bodies()[0]), None);
    let mut f = F::quiet();
    f.df = " Avail\n10239M\n".into();
    f.pass();
    f.reset();
    f.df = " Avail\n10240M\n".into();
    f.at(5);
    let _ = f.pass();
    f.at(10);
    f.pass();
    assert_eq!(f.bodies()[0]["action_type"], "close_finding");
    assert_eq!(
        subject_of(&f.bodies()[0]),
        None,
        "a close of a host finding carries none"
    );
}

// spec: specs/ap/watch.md#R6
#[test]
fn r6_an_unseen_live_finding_of_a_detector_that_read_is_closed() {
    let mut f = F::quiet();
    let (open, planned, closed) = (
        k("services", "failed gone.service"),
        k("services", "timer gone"),
        k("services", "failed old.service"),
    );
    f.plant(
        &open,
        stored("services", "failed gone.service: x", "act", "open", BASE),
    );
    f.plant(
        &planned,
        stored("services", "timer gone: x", "act", "planned", BASE),
    );
    f.plant(
        &closed,
        stored("services", "failed old.service: x", "act", "closed", BASE),
    );
    // spec: specs/ap/watch.md#R56 — 1st clean pass keeps live act findings open; 2nd closes them.
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    f.at(5);
    let v = f.pass();
    let mut c: Vec<String> = serde_json::from_value(v["closed"].clone()).unwrap();
    c.sort();
    let mut want = vec![open.clone(), planned.clone()];
    want.sort();
    assert_eq!(c, want);
    for key in [&open, &planned] {
        assert!(
            f.finding(key)["reason"]
                .as_str()
                .unwrap()
                .starts_with("not seen by ap watch services at ")
        );
    }
}

// spec: specs/ap/watch.md#R6
#[test]
fn r6_an_unreadable_detector_closes_nothing_and_opens_its_own_finding() {
    let mut f = F::quiet();
    let live = k("services", "failed x.service");
    f.plant(
        &live,
        stored("services", "failed x.service: x", "act", "open", BASE),
    );
    f.dead.insert("systemctl".into());
    let v = f.pass();
    assert_eq!(
        v["detectors"]["services"],
        json!({"state": "unreadable", "signals": 1})
    );
    assert_eq!(v["detectors"]["delivery"]["state"], "ok");
    // `login` reads `systemctl show` too: it is unreadable for the same cause.
    assert_eq!(v["detectors"]["login"]["state"], "unreadable");
    let ku = k("services", "unreadable");
    assert!(v["opened"].as_array().unwrap().contains(&json!(ku)));
    assert_eq!(f.finding(&ku)["severity"], "act");
    assert!(
        f.finding(&ku)["summary"]
            .as_str()
            .unwrap()
            .starts_with("unreadable")
    );
    assert_eq!(f.finding(&live)["state"], "open");
    assert_eq!(v["closed"], json!([]));
    // Readable again: spec: specs/ap/watch.md#R56 — M_close = 2 consecutive clean passes.
    f.dead.clear();
    f.at(5);
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    f.at(10);
    let v = f.pass();
    assert!(v["closed"].as_array().unwrap().contains(&json!(ku)));
    assert!(v["closed"].as_array().unwrap().contains(&json!(live)));
}

// spec: specs/ap/watch.md#R6
#[test]
fn r6_a_finding_of_another_detector_is_never_read_for_closing_or_changed() {
    let mut f = F::quiet();
    let mine = k("services", "failed mine.service");
    f.plant(
        &mine,
        stored("services", "failed mine.service: x", "act", "open", BASE),
    );
    let mut lead = stored("services", "failed lead.service: x", "act", "open", BASE);
    lead["detector"] = json!("lead");
    f.plant("lead-note-1", lead.clone());
    let mut look_alike = stored("services", "failed y.service: x", "act", "open", BASE);
    look_alike["detector"] = json!("watching:services");
    f.plant("watching-1", look_alike.clone());
    // spec: specs/ap/watch.md#R56 — M_close = 2 consecutive clean passes.
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    f.at(5);
    let v = f.pass();
    assert_eq!(v["closed"], json!([mine]));
    assert_eq!(f.finding("lead-note-1"), &lead);
    assert_eq!(f.finding("watching-1"), &look_alike);
    let touched: Vec<String> = f.actions().into_iter().map(|(_, k)| k).collect();
    assert_eq!(touched, [mine]);
    for c in f
        .calls
        .borrow()
        .iter()
        .filter(|c| c.1[0] == "search" && c.2["object_type"] == "finding")
    {
        assert!(
            c.2["where"]["all"][0]["eq"][1]
                .as_str()
                .unwrap()
                .starts_with("watch:")
        );
    }
}

// spec: specs/ap/watch.md#R7
#[test]
fn r7_the_family_of_a_finding_is_the_longest_prefix_of_its_summary() {
    assert_eq!(
        family("records", "backup copy stale: x").as_deref(),
        Some("backup copy stale")
    );
    assert_eq!(
        family("records", "backup stale: x").as_deref(),
        Some("backup stale")
    );
    assert_eq!(
        family("login", "login /etc/sudoers.d/: x").as_deref(),
        Some("login /etc/sudoers.d/")
    );
    assert_eq!(
        family("login", "login /etc/sudoers: x").as_deref(),
        Some("login /etc/sudoers")
    );
    assert_eq!(
        family("delivery", "end refused build_busy: x").as_deref(),
        Some("end")
    );
    assert_eq!(
        family("services", "unreadable: x").as_deref(),
        Some("unreadable")
    );
    assert_eq!(family("host", "nothing known"), None);
    // A `login /etc/sudoers.d/` finding is closed while `login /etc/sudoers` is not when only the
    // first family is known; here no `login.json`: every part family is unknown.
    let mut f = F::new();
    f.pass();
    let part = k("login", "login /etc/sudoers.d/");
    f.plant(
        &part,
        stored("login", "login /etc/sudoers.d/: x", "urgent", "open", BASE),
    );
    f.reset();
    f.at(5);
    f.pass();
    assert_eq!(f.finding(&part)["state"], "open");
    assert!(f.actions().iter().all(|(_, k)| k != &part));
}

// spec: specs/ap/watch.md#R8
#[test]
fn r8_no_state_json_is_the_baseline_of_the_comparing_signals() {
    let mut f = F::new();
    f.record();
    f.files.insert(MEMORY_EVENTS.into(), b"high 900\n".to_vec());
    f.deliver.as_mut().unwrap()["end"] = json!("refused");
    f.deliver.as_mut().unwrap()["code"] = json!("build_busy");
    f.backup.as_mut().unwrap()["remote"] = json!("failed");
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    let s = f.state();
    assert_eq!(s["host"]["memory_high"], 900);
    assert_eq!(s["host"]["memory_rose_at"], Value::Null);
    assert_eq!(s["host"]["apt_start"], "2026-11-01 08:05:21");
    assert_eq!(
        s["delivery"]["refusal"],
        json!({"end": "refused", "code": "build_busy", "since": BASE})
    );
    assert_eq!(s["records"]["copied_at"], utc(BASE));
    assert_eq!(s["records"]["backup_at"], utc(BASE - 600));
    // A state.json that does not parse is the baseline again.
    std::fs::write(f.dir.join("state.json"), b"{not json").unwrap();
    f.files.insert(MEMORY_EVENTS.into(), b"high 950\n".to_vec());
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    assert_eq!(f.state()["host"]["memory_high"], 950);
    assert!(!f.dir.join(".state.json.tmp").exists());
}

// spec: specs/ap/watch.md#R8
#[test]
fn r8_an_unreadable_detectors_member_is_carried_over_unchanged() {
    let mut f = F::quiet();
    let before = f.state();
    f.files.insert(MEMORY_EVENTS.into(), b"high 7\n".to_vec());
    f.dead.insert("df".into());
    f.at(5);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["state"], "unreadable");
    assert_eq!(f.state()["host"], before["host"]);
    f.dead.clear();
    f.at(10);
    f.pass();
    assert_eq!(f.state()["host"]["memory_high"], 7);
}

// spec: specs/ap/watch.md#R9
#[test]
fn r9_actions_go_as_ap_watch_with_request_ids_of_the_pass_and_cut_texts() {
    let mut f = F::quiet();
    let long = format!("{}.service", "é".repeat(400));
    probe(&mut f, &long);
    f.pass();
    let bodies = f.bodies();
    assert_eq!(bodies.len(), 1);
    let b = &bodies[0];
    assert_eq!(b["agent"], "ap-watch");
    let rid = b["request_id"].as_str().unwrap();
    let session = b["session"].as_str().unwrap();
    assert!(
        rid.starts_with(&format!("{session}-")) && rid.ends_with("-1"),
        "{rid}"
    );
    let hex = session.strip_prefix("ww-").unwrap();
    assert!(
        hex.len() == 16 && hex.bytes().all(|c| c.is_ascii_hexdigit()),
        "{session}"
    );
    let summary = b["parameters"]["summary"].as_str().unwrap();
    assert!(
        summary.len() <= 600 && summary.len() > 590,
        "{}",
        summary.len()
    );
    assert!(summary.starts_with("failed é"));
    // Each pass draws its own ids.
    f.reset();
    f.failed_units.clear();
    f.at(5);
    let _ = f.pass();
    f.at(10);
    f.pass();
    let second = f.bodies()[0]["request_id"].as_str().unwrap().to_owned();
    assert_ne!(second, rid);
}

// spec: specs/ap/watch.md#R4
#[test]
fn r4_the_key_has_the_schemas_form_for_any_signature() {
    for d in ap::watch::DETECTORS {
        let key = key(d, "a signature with spaces /and/slashes");
        let hex = key.strip_prefix(&format!("watch-{d}-")).unwrap();
        assert_eq!(hex.len(), 16);
        assert!(
            key.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        );
        assert!((27..=31).contains(&key.len()), "{d}: {}", key.len());
    }
    for (d, sig) in [
        (
            "delivery",
            "checkout /home/some one/a path with spaces dirty",
        ),
        ("services", &format!("failed {}.service", "x".repeat(300))),
        ("host", "old cli 123 Sat Nov  7 07:03:38 2026"),
    ] {
        let key = key(d, sig);
        assert!((27..=31).contains(&key.len()), "{}", key.len());
    }
    assert_ne!(key("host", "apt a"), key("records", "apt a"));
}

// ---- delivery.

// spec: specs/ap/watch.md#R10
#[test]
fn r10_a_stale_last_json_and_an_end_not_current() {
    let mut f = F::quiet();
    f.deliver_age = 31 * 60;
    let d = f.deliver.as_mut().unwrap();
    (d["end"], d["code"]) = (json!("refused"), json!("pair_differs"));
    let v = f.pass();
    let (stale, end) = (
        k("delivery", "stale"),
        k("delivery", "end refused pair_differs"),
    );
    let mut opened: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    opened.sort();
    let mut want = vec![stale.clone(), end.clone()];
    want.sort();
    assert_eq!(opened, want);
    assert_eq!(f.finding(&end)["severity"], "act");
    assert_eq!(f.finding(&stale)["severity"], "act");
    // installed: both close.
    f.deliver_age = 60;
    f.deliver.as_mut().unwrap()["end"] = json!("installed");
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(v["closed"].as_array().unwrap().len(), 2);
}

// spec: specs/ap/watch.md#R10
#[test]
fn r10_failed_is_urgent_and_failed_then_suppressed_keeps_one_urgent_finding_open() {
    let mut f = F::quiet();
    let d = f.deliver.as_mut().unwrap();
    (d["end"], d["code"]) = (json!("failed"), json!("migrate_failed"));
    let v = f.pass();
    let kf = k("delivery", "end failed migrate_failed");
    assert_eq!(v["opened"], json!([kf]));
    assert_eq!(f.finding(&kf)["severity"], "urgent");
    for (m, code) in [
        (5, "suppressed"),
        (10, "pair_differs"),
        (15, "held_by_rollback"),
    ] {
        let d = f.deliver.as_mut().unwrap();
        (d["end"], d["code"]) = (json!("refused"), json!(code));
        f.reset();
        f.at(m);
        let v = f.pass();
        assert!(f.actions().is_empty(), "{code}: {v}");
        assert_eq!(f.finding(&kf)["state"], "open");
        assert_eq!(v["detectors"]["delivery"]["signals"], 1);
    }
    // Another refusal signals beside it; the kept failure holds.
    f.deliver.as_mut().unwrap()["code"] = json!("dirty");
    f.at(20);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("delivery", "end refused dirty")]));
    assert_eq!(f.finding(&kf)["state"], "open");
    // current ends the kept failure.
    let d = f.deliver.as_mut().unwrap();
    (d["end"], d["code"]) = (json!("current"), Value::Null);
    f.at(25);
    let v = f.pass_close2();
    assert!(v["closed"].as_array().unwrap().contains(&json!(kf)));
    assert_eq!(f.state()["delivery"]["failed"], Value::Null);
}

// spec: specs/ap/watch.md#R10
#[test]
fn r10_a_release_that_differs_signals_at_once_and_is_urgent() {
    let mut f = F::quiet();
    let d = f.deliver.as_mut().unwrap();
    (d["end"], d["code"]) = (json!("refused"), json!("release_differs"));
    let v = f.pass();
    let key = k("delivery", "end refused release_differs");
    assert_eq!(v["opened"], json!([key]));
    assert_eq!(f.finding(&key)["severity"], "urgent");
}

// spec: specs/ap/watch.md#R10
#[test]
fn r10_a_build_busy_refusal_cleared_within_30_minutes_gives_no_signal() {
    let mut f = F::quiet();
    let kb = k("delivery", "end refused build_busy");
    for m in [0, 10, 20, 30] {
        let d = f.deliver.as_mut().unwrap();
        (d["end"], d["code"]) = (json!("refused"), json!("build_busy"));
        f.at(m);
        f.pass();
    }
    let d = f.deliver.as_mut().unwrap();
    (d["end"], d["code"]) = (json!("current"), Value::Null);
    f.at(35);
    f.pass();
    assert!(!f.findings.contains_key(&kb));
    // Held over 30 minutes it signals; while under, an open `end` finding is neither seen nor closed.
    let other = k("delivery", "end refused dirty");
    f.plant(
        &other,
        stored("delivery", "end refused dirty: x", "act", "open", BASE),
    );
    for m in [40, 50, 60, 70] {
        let d = f.deliver.as_mut().unwrap();
        (d["end"], d["code"]) = (json!("refused"), json!("busy"));
        f.at(m);
        f.reset();
        f.pass();
        assert_eq!(f.finding(&other)["state"], "open", "minute {m}");
        assert!(f.actions().is_empty(), "minute {m}: {:?}", f.actions());
    }
    f.at(75);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("delivery", "end refused busy")]));
    assert_eq!(v["closed"], json!([]));
    f.at(80);
    let v = f.pass();
    assert_eq!(v["closed"], json!([other]));
}

// spec: specs/ap/watch.md#R10
#[test]
fn r10_a_checkout_not_forwarded_signals_and_null_checkouts_is_unknown() {
    let mut f = F::quiet();
    f.deliver.as_mut().unwrap()["checkouts"] = json!([
        {"path": "/invented/a", "from": "a", "to": "a", "result": "forwarded"},
        {"path": "/invented/b", "from": "b", "to": null, "result": "dirty"},
        {"path": "/invented/c", "from": "c", "to": "c", "result": "current"}]);
    let v = f.pass();
    let kc = k("delivery", "checkout /invented/b dirty");
    assert_eq!(v["opened"], json!([kc]));
    f.deliver.as_mut().unwrap()["checkouts"] = Value::Null;
    f.at(5);
    f.reset();
    f.pass();
    assert!(f.actions().is_empty());
    f.deliver
        .as_mut()
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("checkouts");
    f.at(10);
    f.pass();
    assert_eq!(f.finding(&kc)["state"], "open");
    f.deliver.as_mut().unwrap()["checkouts"] = json!([]);
    f.at(15);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kc]));
}

// spec: specs/ap/watch.md#R10
#[test]
fn r10_an_absent_last_json_makes_delivery_unreadable() {
    let mut f = F::quiet();
    f.deliver = None;
    let v = f.pass();
    assert_eq!(
        v["detectors"]["delivery"],
        json!({"state": "unreadable", "signals": 1})
    );
    assert_eq!(v["opened"], json!([k("delivery", "unreadable")]));
}

// ---- services.

// spec: specs/ap/watch.md#R11
#[test]
fn r11_failed_units_except_those_of_delivery_and_records() {
    let mut f = F::quiet();
    probe(&mut f, "ap-deliver.service");
    probe(&mut f, "ont-backup.service");
    probe(&mut f, "nginx.service");
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("services", "failed nginx.service")]));
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_a_timer_that_did_not_fire_unless_its_service_is_active() {
    let mut f = F::quiet();
    f.trigger_age.insert("ap-deliver.timer".into(), 31 * 60);
    f.show("ap-deliver.service", &[("ActiveState", "activating")]);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "a service that is active");
    f.show("ap-deliver.service", &[("ActiveState", "inactive")]);
    f.at(1);
    let v = f.pass();
    let kt = k("services", "timer ap-deliver");
    assert_eq!(v["opened"], json!([kt]));
    assert!(
        f.finding(&kt)["evidence"]
            .as_str()
            .unwrap()
            .contains("LastTriggerUSec=Thu")
    );
    // Under three intervals: no signal; the finding closes.
    f.trigger_age.insert("ap-deliver.timer".into(), 29 * 60);
    f.at(2);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kt]));
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_a_service_run_directly_within_three_intervals_suppresses_timer_alarm() {
    let mut f = F::quiet();
    f.trigger_age.insert("ap-deliver.timer".into(), 31 * 60);
    let five_min_ago = shown(f.now() - 5 * 60);
    f.show(
        "ap-deliver.service",
        &[
            ("ActiveState", "inactive"),
            ("InactiveEnterTimestamp", &five_min_ago),
        ],
    );
    let v = f.pass();
    assert_eq!(
        v["opened"],
        json!([]),
        "a service ended 5 minutes ago must not fire timer alarm: {v}"
    );

    // Once both LastTriggerUSec and InactiveEnterTimestamp are over three intervals old, it fires.
    let stale_end = shown(f.now() - 31 * 60);
    f.show(
        "ap-deliver.service",
        &[
            ("ActiveState", "inactive"),
            ("InactiveEnterTimestamp", &stale_end),
        ],
    );
    f.at(1);
    let v = f.pass();
    assert_eq!(
        v["opened"],
        json!([k("services", "timer ap-deliver")]),
        "{v}"
    );
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_a_timer_never_fired_signals_only_after_three_intervals_of_uptime() {
    let mut f = F::quiet();
    f.trigger_age.remove("ont-backup.timer");
    f.files
        .insert("/proc/uptime".into(), b"10000.5 1.0\n".to_vec());
    let v = f.pass();
    assert_eq!(v["opened"], json!([]));
    f.files
        .insert("/proc/uptime".into(), b"10801.5 1.0\n".to_vec());
    f.at(1);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("services", "timer ont-backup")]));
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_ap_watch_settings_is_read_once_installed() {
    let mut f = F::quiet();
    f.show(
        "ap-watch-settings.timer",
        &[("LoadState", "loaded"), ("ActiveState", "active")],
    );
    let v = f.pass();
    assert_eq!(
        v["opened"],
        json!([k("services", "timer ap-watch-settings")])
    );
    // 60-minute interval (3600s): 3 intervals = 10800s.
    f.trigger_age
        .insert("ap-watch-settings.timer".into(), 10_700);
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(v["opened"], json!([]));
    f.trigger_age
        .insert("ap-watch-settings.timer".into(), 10_801);
    f.at(10);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "a closed finding reopens");
    assert_eq!(
        v["reopened"],
        json!([k("services", "timer ap-watch-settings")])
    );
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_ap_quota_feed_is_read_once_installed() {
    // When `ap-quota-feed.timer` has LoadState=not-found (as in F::quiet()), it is skipped.
    let mut f = F::quiet();
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");

    // Once installed (`LoadState=loaded`), a missing/stale trigger opens `timer ap-quota-feed`.
    f.show(
        "ap-quota-feed.timer",
        &[("LoadState", "loaded"), ("ActiveState", "active")],
    );
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("services", "timer ap-quota-feed")]));
    // 60-minute interval (3600s): 3 intervals = 10800s.
    f.trigger_age.insert("ap-quota-feed.timer".into(), 10_700);
    f.at(10);
    let v = f.pass_close2();
    assert_eq!(v["opened"], json!([]));
    f.trigger_age.insert("ap-quota-feed.timer".into(), 10_801);
    f.at(15);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "a closed finding reopens");
    assert_eq!(v["reopened"], json!([k("services", "timer ap-quota-feed")]));
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_a_timer_that_never_fired_is_late_from_its_activation_not_the_boot() {
    // Host up for days; the timer was installed and activated 10 minutes ago and has not fired.
    let mut f = F::quiet();
    f.files
        .insert("/proc/uptime".into(), b"760000.00 190000.00\n".to_vec());
    let recent = shown(f.now() - 600);
    f.show(
        "ap-quota-feed.timer",
        &[
            ("LoadState", "loaded"),
            ("ActiveState", "active"),
            ("ActiveEnterTimestamp", recent.as_str()),
        ],
    );
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    // Three intervals and one second after its activation, still not fired: late.
    let old = shown(f.now() - 3 * 3_600 - 1);
    f.show(
        "ap-quota-feed.timer",
        &[
            ("LoadState", "loaded"),
            ("ActiveState", "active"),
            ("ActiveEnterTimestamp", old.as_str()),
        ],
    );
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("services", "timer ap-quota-feed")]));
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_ap_storage_check_is_read_once_installed() {
    let mut f = F::quiet();
    f.files
        .insert("/proc/uptime".into(), b"260000.00 190000.00\n".to_vec());
    f.show(
        "ap-storage-check.timer",
        &[("LoadState", "loaded"), ("ActiveState", "active")],
    );
    let v = f.pass();
    assert_eq!(
        v["opened"],
        json!([k("services", "timer ap-storage-check")])
    );
    // 24-hour interval (86400s): 3 intervals = 259200s.
    f.trigger_age
        .insert("ap-storage-check.timer".into(), 259_100);
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(v["opened"], json!([]));
    f.trigger_age
        .insert("ap-storage-check.timer".into(), 259_201);
    f.at(10);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "a closed finding reopens");
    assert_eq!(
        v["reopened"],
        json!([k("services", "timer ap-storage-check")])
    );
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_ap_disk_series_is_read_once_installed() {
    let mut f = F::quiet();
    f.files
        .insert("/proc/uptime".into(), b"260000.00 190000.00\n".to_vec());
    f.show(
        "ap-disk-series.timer",
        &[("LoadState", "loaded"), ("ActiveState", "active")],
    );
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("services", "timer ap-disk-series")]));
    // 24-hour interval (86400s): 3 intervals = 259200s.
    f.trigger_age.insert("ap-disk-series.timer".into(), 259_100);
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(v["opened"], json!([]));
    f.trigger_age.insert("ap-disk-series.timer".into(), 259_201);
    f.at(10);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "a closed finding reopens");
    assert_eq!(
        v["reopened"],
        json!([k("services", "timer ap-disk-series")])
    );
    // A failed ap-disk-series.service is surfaced directly by `services` (not in COVERED).
    probe(&mut f, "ap-disk-series.service");
    f.at(15);
    let v = f.pass();
    assert_eq!(
        v["opened"],
        json!([k("services", "failed ap-disk-series.service")])
    );
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_each_restore_drill_is_read_once_installed() {
    // The drill of the work's store and that of the Academy's: neither hides the other.
    for name in ["ap-restore-drill", "ap-restore-drill-academy"] {
        let timer = format!("{name}.timer");
        let mut f = F::quiet();
        f.files
            .insert("/proc/uptime".into(), b"8035205.00 190000.00\n".to_vec());
        f.show(
            &timer,
            &[("LoadState", "loaded"), ("ActiveState", "active")],
        );
        let v = f.pass();
        assert_eq!(
            v["opened"],
            json!([k("services", &format!("timer {name}"))])
        );
        // 31-day interval (2678400s): 3 intervals = 8035200s.
        f.trigger_age.insert(timer.clone(), 8_035_100);
        f.at(5);
        let v = f.pass_close2();
        assert_eq!(v["opened"], json!([]));
        f.trigger_age.insert(timer.clone(), 8_035_201);
        f.at(10);
        let v = f.pass();
        assert_eq!(v["opened"], json!([]), "a closed finding reopens");
        assert_eq!(
            v["reopened"],
            json!([k("services", &format!("timer {name}"))])
        );
        // Its failed service is surfaced directly by `services` (not in COVERED).
        probe(&mut f, &format!("{name}.service"));
        f.at(15);
        let v = f.pass();
        assert_eq!(
            v["opened"],
            json!([k("services", &format!("failed {name}.service"))])
        );
    }
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_a_timestamp_not_in_utc_makes_services_unreadable() {
    let mut f = F::quiet();
    f.trigger_age.remove("ap-deliver.timer");
    f.show(
        "ap-deliver.timer",
        &[("LastTriggerUSec", "Thu 2026-11-19 11:03:01 KST")],
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["services"]["state"], "unreadable");
    f.show("ap-deliver.timer", &[("LastTriggerUSec", "n/a")]);
    f.at(5);
    let v = f.pass();
    assert_eq!(v["detectors"]["services"]["state"], "ok");
    assert!(
        v["opened"]
            .as_array()
            .unwrap()
            .contains(&json!(k("services", "timer ap-deliver")))
    );
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_new_timers_are_read_once_installed() {
    let cases = [
        ("ap-credit-feed", 3_600),
        ("ap-cloud-cost", 3_600),
        ("ap-merge", 60),
        ("ap-measure-sessions", 14_400),
        ("ap-load-series", 60),
        ("ap-pc-memory", 120),
        ("ap-bypass-audit", 3_600),
        ("ap-pg-dump-hot", 900),
        ("ap-live-copy", 86_400),
        ("ap-live-copy-drill", 604_800),
        ("ap-record-triage", 3_600),
        ("ap-pupil-terms", 86_400),
        ("ap-pupil-texts", 3_600),
        ("ap-observatory-record", 300),
    ];
    // Absent (LoadState=not-found in F::quiet()): none of the new timers opens a finding.
    let mut f = F::quiet();
    assert_eq!(f.pass()["opened"], json!([]));

    for (name, interval) in cases {
        let timer = format!("{name}.timer");
        let mut f = F::quiet();
        f.files.insert(
            "/proc/uptime".into(),
            format!("{}.00 1.00\n", 3 * interval + 10).into_bytes(),
        );
        f.show(
            &timer,
            &[("LoadState", "loaded"), ("ActiveState", "active")],
        );
        let v = f.pass();
        assert_eq!(
            v["opened"],
            json!([k("services", &format!("timer {name}"))]),
            "{name}: expected open when installed and never fired"
        );
        f.trigger_age.insert(timer.clone(), 3 * interval - 10);
        f.at(5);
        let v = f.pass_close2();
        assert_eq!(
            v["closed"],
            json!([k("services", &format!("timer {name}"))]),
            "{name}: expected close under 3 intervals"
        );
        f.trigger_age.insert(timer, 3 * interval + 1);
        f.at(10);
        let v = f.pass();
        assert_eq!(
            v["reopened"],
            json!([k("services", &format!("timer {name}"))]),
            "{name}: expected reopen past 3 intervals"
        );
    }
}

// spec: specs/ap/watch.md#R11
// spec: specs/ap/observatory.md#R22
#[test]
fn r11_ap_observatory_record_is_late_only_when_idle_past_three_intervals() {
    let kt = k("services", "timer ap-observatory-record");
    // Not installed (LoadState=not-found in F::quiet()): no signal.
    let mut f = F::quiet();
    assert_eq!(f.pass()["opened"], json!([]));

    // Installed, last fired 16 min ago, service running now: not late.
    let mut f = F::quiet();
    f.show(
        "ap-observatory-record.timer",
        &[("LoadState", "loaded"), ("ActiveState", "active")],
    );
    f.trigger_age
        .insert("ap-observatory-record.timer".into(), 16 * 60);
    f.show(
        "ap-observatory-record.service",
        &[("ActiveState", "activating")],
    );
    assert_eq!(f.pass()["opened"], json!([]));

    // Last fired 16 min ago and service rests: late.
    f.show(
        "ap-observatory-record.service",
        &[("ActiveState", "inactive")],
    );
    f.at(5);
    assert_eq!(f.pass()["opened"], json!([kt]));

    // Last fired 14 min ago and service rests: not late.
    f.trigger_age
        .insert("ap-observatory-record.timer".into(), 14 * 60);
    f.at(10);
    assert_eq!(f.pass_close2()["closed"], json!([kt]));
}

// ---- host.

// spec: specs/ap/watch.md#R12
#[test]
fn r12_the_disk_floor() {
    let mut f = F::quiet();
    f.df = " Avail\n10239M\n".into();
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("host", "disk floor")]));
    f.df = " Avail\n10240M\n".into();
    f.at(5);
    // spec: specs/ap/watch.md#R56 — act finding stays open on 1st clean pass, closes on 2nd.
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    f.at(10);
    let v = f.pass();
    assert_eq!(v["closed"], json!([k("host", "disk floor")]));
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_slice_memory_high_holds_for_60_minutes_after_the_counter_rose() {
    let mut f = F::quiet();
    f.files.insert(MEMORY_EVENTS.into(), b"high 6\n".to_vec());
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]));
    f.at(6);
    let v = f.pass();
    let km = k("host", "slice memory high");
    assert_eq!(v["opened"], json!([km]));
    assert_eq!(f.finding(&km)["severity"], "info");
    f.at(64);
    f.reset();
    f.pass();
    assert!(f.actions().iter().all(|(a, _)| a == "see_finding_again"));
    assert_eq!(f.finding(&km)["state"], "open");
    f.at(66);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(67);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(68);
    let v = f.pass();
    assert_eq!(v["closed"], json!([km]));
    // A lower counter (the slice made again) is no rise; an absent file is unknown.
    f.files.insert(MEMORY_EVENTS.into(), b"high 0\n".to_vec());
    f.at(70);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]));
    f.files.remove(MEMORY_EVENTS);
    f.at(75);
    f.pass();
    assert_eq!(f.state()["host"]["memory_high"], 0);
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_an_apt_start_newer_than_state_json_signals_for_one_pass() {
    let mut f = F::quiet();
    let mut log = f.files[APT].clone();
    log.extend(b"\nStart-Date: 2026-11-19  00:02:00\nCommandline: apt-get install x\n");
    f.files.insert(APT.into(), log);
    f.at(5);
    let v = f.pass();
    // spec: specs/ap/watch.md#R56 — edge-triggered `apt <start>` opens on 1st pass, closes on M_close = 3.
    let ka = k("host", "apt 2026-11-19 00:02:00");
    assert_eq!(v["opened"], json!([ka]));
    assert_eq!(f.finding(&ka)["severity"], "info");
    f.at(10);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(15);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(20);
    let v = f.pass();
    assert_eq!(v["closed"], json!([ka]));
    assert_eq!(f.state()["host"]["apt_start"], "2026-11-19 00:02:00");
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_an_old_agent_cli_is_listed_with_its_pid_name_and_times_only() {
    let mut f = F::quiet();
    f.ps = [
        "      1 1018769 Sat Nov  7 07:03:38 2026 systemd",
        "   4242  604801 Wed Nov 11 23:59:59 2026 claude",
        "   4243  604799 Thu Nov 12 00:00:01 2026 codex",
        "   4244  999999 Sat Nov  7 07:03:38 2026 node",
    ]
    .join("\n");
    let v1 = f.pass();
    assert_eq!(v1["opened"], json!([]));
    let v = f.pass();
    let ko = k("host", "old cli 4242 Wed Nov 11 23:59:59 2026");
    assert_eq!(v["opened"], json!([ko]));
    let o = f.finding(&ko);
    assert_eq!(o["severity"], "info");
    assert_eq!(
        o["evidence"],
        "pid 4242, command claude, started Wed Nov 11 23:59:59 2026, elapsed 604801 seconds"
    );
    // Listed only: no call of the pass signals or kills.
    assert!(f.programs().iter().all(|(p, _)| p != "kill"));
}

// ---- records.

// spec: specs/ap/watch.md#R13
#[test]
fn r13_backup_stale_only_while_actions_were_applied_after_it() {
    let mut f = F::quiet();
    f.backup_age = 3 * 3_600;
    f.backup.as_mut().unwrap()["backup"] = Value::Null;
    f.at(120);
    let v = f.pass();
    // The record is three hours old, so its copy off the host is too; no action since the backup.
    let copy = k("records", "backup copy stale");
    assert_eq!(v["opened"], json!([copy]));
    f.log
        .push(json!({"action_type": "record_request", "submitted_at": utc(BASE + 119 * 60)}));
    f.at(125);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("records", "backup stale")]));
    // A new backup: closed.
    f.backup_age = 60;
    f.backup.as_mut().unwrap()["backup"] = json!("/invented/backups/c.sqlite");
    f.at(130);
    let v = f.pass_close2();
    let closed = v["closed"].as_array().unwrap();
    assert!(closed.contains(&json!(k("records", "backup stale"))), "{v}");
    assert!(closed.contains(&json!(copy)), "{v}");
}

// spec: specs/ap/watch.md#R13
#[test]
fn r13_two_hourly_copies_in_a_row_that_fail_raise_backup_copy_stale() {
    let mut f = F::quiet();
    let kc = k("records", "backup copy stale");
    f.backup.as_mut().unwrap()["remote"] = json!("failed");
    let mut raised = None;
    for h in 1..=3u64 {
        f.backup_age = 60;
        f.at(h * 60);
        let v = f.pass();
        if raised.is_none() && v["opened"].as_array().unwrap().contains(&json!(kc)) {
            raised = Some(h);
        }
    }
    // The baseline pass read `copied` ten minutes before the base: one failed copy raises nothing.
    assert_eq!(raised, Some(2));
    assert_eq!(f.finding(&kc)["state"], "open");
    f.backup.as_mut().unwrap()["remote"] = json!("unchanged");
    f.at(4 * 60);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kc]));
}

// spec: specs/ap/watch.md#R13
#[test]
fn r13_the_second_store_is_read_like_the_first_and_a_record_that_vanishes_ages() {
    let mut f = F::quiet();
    let second = k("records", "backup copy stale academy");
    let record = |at: u64, remote: &str| json!({"at": utc(at), "remote": remote}).to_string();
    assert!(f.state()["records"]["second_copied_at"].is_null());
    f.files
        .insert(SECOND_BACKUP.into(), record(BASE, "copied").into_bytes());
    f.at(5);
    assert_eq!(f.pass()["opened"], json!([]));
    assert_eq!(f.state()["records"]["second_copied_at"], utc(BASE));
    f.files.insert(
        SECOND_BACKUP.into(),
        record(BASE + 3_600, "failed").into_bytes(),
    );
    f.at(65);
    assert_eq!(f.pass()["opened"], json!([]));
    f.files.remove(SECOND_BACKUP);
    f.at(126);
    assert_eq!(f.pass()["opened"], json!([second]));
    // The word that names the second store is in the finding and not in the alert.
    assert_eq!(
        f.alerts(),
        json!([{"class": "backup", "unit": "ont-backup-2", "code": "stale"}])
    );
}

// ---- alerts.

// spec: specs/ap/watch.md#R57
#[test]
fn r57_alerts_json_holds_the_open_findings_of_the_classes_and_nothing_else_of_them() {
    let mut f = F::quiet();
    assert_eq!(f.alerts(), json!([]));
    f.deliver.as_mut().unwrap()["end"] = json!("refused");
    f.deliver.as_mut().unwrap()["code"] = json!("disk_low");
    f.deliver.as_mut().unwrap()["checkouts"] =
        json!([{"path": "/invented/checkout", "result": "not_on_main"}]);
    f.df = " Avail\n7317M\n".into();
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"].as_array().unwrap().len(), 3, "{v}");
    // The checkout is a finding of the store and no alert.
    let both = json!([
        {"class": "delivery", "unit": "ap-deliver.service", "code": "disk_low"},
        {"class": "disk", "unit": "filesystem", "code": "floor"},
    ]);
    assert_eq!(f.alerts(), both);
    let bytes = std::fs::read_to_string(f.dir.join("alerts.json")).unwrap();
    assert!(!bytes.contains("/invented") && !bytes.contains("7317"));
    let mode = std::fs::metadata(f.dir.join("alerts.json")).unwrap();
    assert_eq!(mode.permissions().mode() & 0o777, 0o600);

    // An alert ends with its finding: at the second pass that reads its source as good.
    f.deliver.as_mut().unwrap()["end"] = json!("current");
    f.deliver.as_mut().unwrap()["code"] = Value::Null;
    f.deliver.as_mut().unwrap()["checkouts"] = json!([]);
    f.df = " Avail\n50000M\n".into();
    f.at(10);
    f.pass();
    assert_eq!(f.alerts(), both);
    f.at(15);
    f.pass();
    assert_eq!(f.alerts(), json!([]));

    // A source that cannot be read is an alert, not silence.
    f.deliver = None;
    f.at(20);
    f.pass();
    assert_eq!(
        f.alerts(),
        json!([{"class": "delivery", "unit": "ap-deliver.service", "code": "unreadable"}])
    );
}

// spec: specs/ap/watch.md#R57
#[test]
fn r57_failed_pass_does_not_refresh_alerts_json() {
    let mut f = F::quiet();
    let before: Value =
        serde_json::from_slice(&std::fs::read(f.dir.join("alerts.json")).unwrap()).unwrap();
    assert_eq!(before["alerts"], json!([]));

    // Store search fails while disk is below the floor: alerts.json keeps its old time so a
    // prolonged store failure ages past 15 minutes instead of looking all clear.
    f.df = " Avail\n7317M\n".into();
    f.refuse.insert("search_finding".into(), "busy".into());
    f.at(20);
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 1, "{v}");
    assert!(!v["failed"].as_array().unwrap().is_empty(), "{v}");
    let after: Value =
        serde_json::from_slice(&std::fs::read(f.dir.join("alerts.json")).unwrap()).unwrap();
    assert_eq!(after["at"], before["at"]);

    // Once the store answers again, alerts.json updates with the disk floor alert.
    f.refuse.clear();
    f.at(25);
    let (v2, exit2) = f.run(&[]);
    assert_eq!(exit2, 0, "{v2}");
    let recovered: Value =
        serde_json::from_slice(&std::fs::read(f.dir.join("alerts.json")).unwrap()).unwrap();
    assert_ne!(recovered["at"], before["at"]);
    assert_eq!(
        recovered["alerts"],
        json!([{"class": "disk", "unit": "filesystem", "code": "floor"}])
    );
}

// spec: specs/ap/watch.md#R13
#[test]
fn r13_no_remote_raises_no_copy_stale() {
    let mut f = F::new();
    f.record();
    let kc = k("records", "backup copy stale");
    f.backup.as_mut().unwrap()["remote"] = json!("none");
    let v = f.pass();
    assert_eq!(v["opened"], json!([]));
    assert_eq!(f.state()["records"]["copied_at"], utc(BASE - 600));

    // Across 25 hours with `remote: "none"`, `copied_at` advances and no signal opens.
    f.at(25 * 60);
    f.backup_age = 60;
    let v = f.pass();
    assert_eq!(v["opened"], json!([]));
    assert_eq!(
        f.state()["records"]["copied_at"],
        utc(BASE + 25 * 60 * 60 - 60)
    );

    // A reading with `remote: "none"` closes an already open `backup copy stale` finding.
    let mut g = F::quiet();
    g.backup.as_mut().unwrap()["remote"] = json!("failed");
    g.at(24 * 60);
    let v = g.pass();
    assert_eq!(v["opened"], json!([kc]));
    assert_eq!(g.finding(&kc)["state"], "open");

    g.backup.as_mut().unwrap()["remote"] = json!("none");
    g.backup_age = 60;
    g.at(25 * 60);
    let v = g.pass_close2();
    assert_eq!(v["closed"], json!([kc]));
    assert_eq!(g.finding(&kc)["state"], "closed");
    assert_eq!(
        g.state()["records"]["copied_at"],
        utc(BASE + 25 * 60 * 60 - 60)
    );
}

// ---- login.

/// A quiet host whose `login.json` is recorded, after `plant` changed the host before the record.
fn login_host(plant: impl FnOnce(&mut F)) -> F {
    let mut f = F::new();
    plant(&mut f);
    f.record();
    f.pass();
    f.reset();
    f
}
fn login_signals(f: &mut F) -> Vec<String> {
    f.at(5);
    let v = f.pass();
    assert_eq!(v["detectors"]["login"]["state"], "ok", "{v}");
    let opened: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    let mut parts = vec![];
    for key in opened {
        let o = f.finding(&key);
        assert_eq!(o["detector"], "watch:login");
        assert_eq!(
            (o["kind"].as_str(), o["severity"].as_str()),
            (Some("security"), Some("urgent"))
        );
        let summary = o["summary"].as_str().unwrap();
        let part = summary.split(": ").next().unwrap().to_owned();
        assert_eq!(key, k("login", &part));
        parts.push(part);
    }
    parts.sort();
    parts
}

// spec: specs/ap/watch.md#R16
#[test]
fn r16_no_login_json_is_no_baseline_and_the_parts_are_unknown() {
    let mut f = F::new();
    let part = k("login", "login /etc/pam.d/sshd");
    f.plant(
        &part,
        stored("login", "login /etc/pam.d/sshd: x", "urgent", "open", BASE),
    );
    let v = f.pass();
    let kn = k("login", "no baseline");
    assert_eq!(v["opened"], json!([kn]));
    assert_eq!(
        (
            f.finding(&kn)["severity"].as_str(),
            f.finding(&kn)["kind"].as_str()
        ),
        (Some("act"), Some("security"))
    );
    assert_eq!(f.finding(&part)["state"], "open");
    f.record();
    f.at(5);
    let v = f.pass_close2();
    let mut closed: Vec<String> = serde_json::from_value(v["closed"].clone()).unwrap();
    closed.sort();
    let mut want = vec![kn, part];
    want.sort();
    assert_eq!(closed, want);
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_a_quiet_login_path_gives_no_signal() {
    let mut f = login_host(|_| {});
    assert_eq!(login_signals(&mut f), Vec::<String>::new());
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_a_directory_absent_at_both_gives_nothing_and_an_entry_planted_in_it_one_part() {
    let mut f = login_host(|_| {});
    assert!(!f.types.contains_key("/etc/systemd/system/ssh.service.d"));
    assert_eq!(login_signals(&mut f), Vec::<String>::new());
    f.file("/etc/systemd/system/ssh.service.d", "directory", None);
    f.finds.insert(
        "/etc/systemd/system/ssh.service.d".into(),
        "evil.conf\tf\t\n".into(),
    );
    f.files.insert(
        "/etc/systemd/system/ssh.service.d/evil.conf".into(),
        b"[Service]\n".to_vec(),
    );
    assert_eq!(
        login_signals(&mut f),
        ["login /etc/systemd/system/ssh.service.d/"]
    );
    // An empty directory that appears reads as the empty set: no difference.
    let mut g = login_host(|_| {});
    g.file("/etc/systemd/system/ssh.service.d", "directory", None);
    assert_eq!(login_signals(&mut g), Vec::<String>::new());
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_a_link_in_ssh_service_requires_pointed_to_a_new_target() {
    let plant = |f: &mut F| {
        f.file(REQUIRES, "directory", None);
        f.finds.insert(
            REQUIRES.into(),
            "x.service\tl\t/usr/lib/systemd/system/x.service\n".into(),
        );
    };
    let mut f = login_host(plant);
    assert_eq!(login_signals(&mut f), Vec::<String>::new());
    f.finds.insert(
        REQUIRES.into(),
        "x.service\tl\t/etc/evil/x.service\n".into(),
    );
    assert_eq!(
        login_signals(&mut f),
        ["login /etc/systemd/system/ssh.service.requires/"]
    );
    // The link's target was never read.
    assert!(!f.reads.borrow().iter().any(|p| p.contains("x.service")));
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_a_fragment_moved_from_usr_lib_to_etc_with_the_same_bytes() {
    let mut f = login_host(|_| {});
    let bytes = f.files["/usr/lib/systemd/system/ssh.service"].clone();
    f.file("/etc/systemd/system/ssh.service", "regular file", None);
    f.files
        .insert("/etc/systemd/system/ssh.service".into(), bytes);
    f.show(
        "ssh.service",
        &[("FragmentPath", "/etc/systemd/system/ssh.service")],
    );
    assert_eq!(login_signals(&mut f), ["login ssh.service fragment"]);
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_an_empty_fragment_path_and_a_masked_unit() {
    let mut f = login_host(|_| {});
    f.show("ssh.socket", &[("FragmentPath", "")]);
    assert_eq!(login_signals(&mut f), ["login ssh.socket fragment"]);
    let mut g = login_host(|_| {});
    g.file("/etc/systemd/system/ssh.socket", "symbolic link", None);
    g.show(
        "ssh.socket",
        &[("FragmentPath", "/etc/systemd/system/ssh.socket")],
    );
    assert_eq!(login_signals(&mut g), ["login ssh.socket fragment"]);
    let parts = &g.state();
    assert!(parts.get("login").is_none());
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_a_second_file_beside_override_conf_in_drop_in_paths() {
    let mut f = login_host(|_| {});
    let extra = "/run/systemd/system/ssh.socket.d/zz.conf";
    f.file(
        extra,
        "regular file",
        Some("[Socket]\nListenStream=0.0.0.0:2222\n"),
    );
    f.show(
        "ssh.socket",
        &[("DropInPaths", &format!("{OVERRIDE} {extra}"))],
    );
    assert_eq!(login_signals(&mut f), ["login ssh.socket drop-ins"]);
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_override_conf_removed_gives_two_urgent_parts_and_login_reads() {
    let mut f = login_host(|_| {});
    f.types.remove(OVERRIDE);
    f.files.remove(OVERRIDE);
    f.finds.insert(SOCKET_D.into(), String::new());
    f.show("ssh.socket", &[("DropInPaths", "")]);
    assert_eq!(
        login_signals(&mut f),
        [
            "login /etc/systemd/system/ssh.socket.d/",
            "login ssh.socket drop-ins"
        ]
    );
    // Still listed by systemctl but gone from the disk: absent, a reading, not unreadable.
    let mut g = login_host(|_| {});
    g.types.remove(OVERRIDE);
    g.files.remove(OVERRIDE);
    g.finds.insert(SOCKET_D.into(), String::new());
    assert_eq!(
        login_signals(&mut g),
        [
            "login /etc/systemd/system/ssh.socket.d/",
            "login ssh.socket drop-ins"
        ]
    );
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_sshd_exiting_non_zero_is_one_part_and_login_reads() {
    let mut f = login_host(|_| {});
    f.sshd = "exit 255\n".into();
    assert_eq!(login_signals(&mut f), ["login sshd -T"]);
    // The lines are sorted: another order of the same lines is no difference.
    let mut g = login_host(|_| {});
    g.sshd = "passwordauthentication no\nport 22\nexit 0\n".into();
    assert_eq!(login_signals(&mut g), Vec::<String>::new());
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_pam_sshd_absent_is_one_part() {
    let mut f = login_host(|_| {});
    f.types.remove("/etc/pam.d/sshd");
    f.files.remove("/etc/pam.d/sshd");
    assert_eq!(login_signals(&mut f), ["login /etc/pam.d/sshd"]);
    // Its bytes changed: the same part.
    let mut g = login_host(|_| {});
    g.files.insert(
        "/etc/pam.d/sshd".into(),
        b"auth sufficient pam_permit.so\n".to_vec(),
    );
    assert_eq!(login_signals(&mut g), ["login /etc/pam.d/sshd"]);
}

// spec: specs/ap/watch.md#R14
#[test]
fn r14_a_directory_part_that_is_a_link_to_a_directory_is_recorded_as_that_type() {
    let mut f = login_host(|_| {});
    f.file("/etc/sudoers.d", "symbolic link", None);
    assert_eq!(login_signals(&mut f), ["login /etc/sudoers.d/"]);
    let login: Value =
        serde_json::from_slice(&std::fs::read(f.dir.join("login.json")).unwrap()).unwrap();
    assert_eq!(
        login["parts"]["/etc/sudoers.d/"]["entries"][0]["name"],
        "README"
    );
    let (v, _) = f.run(&["--record-login", "--replace", "--totp-file", TOTP]);
    assert_eq!(
        v["parts"]["/etc/sudoers.d/"],
        json!({"type": "symbolic link", "entries": []})
    );
    // `find` is never called on a directory part that is not a directory.
    assert!(
        !f.programs()
            .iter()
            .any(|(p, a)| p == "find" && a[0] == "/etc/sudoers.d")
    );
}

// spec: specs/ap/watch.md#R15
#[test]
fn r15_the_totp_file_is_stated_never_read_and_its_absence_is_one_part() {
    let mut f = login_host(|_| {});
    assert_eq!(login_signals(&mut f), Vec::<String>::new());
    f.types.remove(TOTP);
    assert_eq!(login_signals(&mut f), ["login totp file"]);
    assert!(!f.reads.borrow().iter().any(|p| p == TOTP));
    let o = f.finding(&k("login", "login totp file"));
    let evidence = o["evidence"].as_str().unwrap();
    assert!(
        evidence.starts_with("part totp file: recorded "),
        "{evidence}"
    );
    let hexes = evidence
        .split(' ')
        .filter(|w| w.trim_end_matches(',').len() == 64)
        .count();
    assert_eq!(hexes, 2, "{evidence}");
    assert!(!evidence.contains(TOTP));
}

// spec: specs/ap/watch.md#R15
#[test]
fn r15_only_a_read_that_cannot_be_made_makes_login_unreadable() {
    let mut f = login_host(|_| {});
    f.find_fails.insert("/etc/sudoers.d".into());
    f.at(5);
    let v = f.pass();
    assert_eq!(v["detectors"]["login"]["state"], "unreadable");
    let mut g = login_host(|_| {});
    g.unreadable.insert("/etc/sudoers".into());
    g.at(5);
    assert_eq!(g.pass()["detectors"]["login"]["state"], "unreadable");
    let mut h = login_host(|_| {});
    h.stat_fails.insert("/etc/pam.d/sshd".into());
    h.at(5);
    assert_eq!(h.pass()["detectors"]["login"]["state"], "unreadable");
    let mut i = login_host(|_| {});
    i.dead.insert("sh".into());
    i.at(5);
    assert_eq!(i.pass()["detectors"]["login"]["state"], "unreadable");
}

// ---- The answer, the exits, the unit files, the calls.

// spec: specs/ap/watch.md#R17
#[test]
fn r17_the_answer_and_the_exits() {
    let mut f = F::quiet();
    let v = f.pass();
    let keys: BTreeSet<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "at",
            "detectors",
            "opened",
            "seen",
            "reopened",
            "closed",
            "failed"
        ])
    );
    assert_eq!(v["at"], utc(BASE));
    let names: Vec<&str> = v["detectors"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(names.len(), 14);
    assert_eq!(v["detectors"]["ci"], json!({"state": "ok", "signals": 0}));
    assert_eq!(
        v["detectors"]["sessions"],
        json!({"state": "ok", "signals": 0})
    );
    assert_eq!(
        v["detectors"]["holds"],
        json!({"state": "ok", "signals": 0})
    );
    assert_eq!(
        v["detectors"]["storage"],
        json!({"state": "ok", "signals": 0})
    );
    assert_eq!(
        v["detectors"]["compliance"],
        json!({"state": "ok", "signals": 0})
    );
    for d in ap::watch::DETECTORS {
        let want = match d {
            "host" => json!({"state": "ok", "signals": 0, "busy": null}),
            _ => json!({"state": "ok", "signals": 0}),
        };
        assert_eq!(v["detectors"][d], want);
    }
    probe(&mut f, "z.service");
    f.refuse
        .insert("open_finding".into(), "store_busy_forever".into());
    f.at(5);
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 1);
    assert_eq!(
        v["failed"],
        json!([{"key": k("services", "failed z.service"), "code": "store_busy_forever"}])
    );
    // A store that cannot be searched: that detector acts on nothing.
    f.refuse.clear();
    f.dead.insert("ont".into());
    f.at(10);
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 1);
    assert_eq!(v["failed"][0]["key"], "watch:delivery");
    assert_eq!(v["failed"].as_array().unwrap().len(), 14);
    assert!(f.dir.join("state.json").exists());
}

// spec: specs/ap/watch.md#R18
#[test]
fn r18_the_unit_files() {
    let service = include_str!("../../../deploy/ap-watch.service");
    for line in [
        "Type=oneshot",
        "ExecStart=/usr/local/bin/ap watch",
        "Nice=10",
        "CPUQuota=15%",
        "Environment=TZ=UTC",
        "Environment=HOME=/root",
    ] {
        assert!(service.lines().any(|l| l == line), "{line}");
    }
    let path = service
        .lines()
        .find_map(|l| l.strip_prefix("Environment=PATH="))
        .unwrap();
    assert!(path.split(':').any(|d| d == "/usr/sbin"));
    assert!(!service.contains("Restart="));
    let timer = include_str!("../../../deploy/ap-watch.timer");
    for line in [
        "[Timer]",
        "OnCalendar=*-*-* *:01/5:30 UTC",
        "RandomizedDelaySec=5s",
        "FixedRandomDelay=yes",
        "AccuracySec=1s",
        "Persistent=false",
        "WantedBy=timers.target",
    ] {
        assert!(timer.lines().any(|l| l == line), "{line}");
    }
    let readme = include_str!("../../../deploy/README.md");
    assert!(readme.contains("## The watch"));
    let (_, section) = readme.split_once("\n## The watch\n").unwrap();
    let section = section
        .split_once("\n## ")
        .map_or(section, |(head, _)| head);
    assert!(section.contains("ap-watch.service") && section.contains("ap-watch.timer"));
    assert!(
        section.contains("ap-watch-settings.service")
            && section.contains("ap-watch-settings.timer")
    );
    assert!(section.contains("ap-quota-feed.service") && section.contains("ap-quota-feed.timer"));
    let feed_service = include_str!("../../../deploy/ap-quota-feed.service");
    for line in [
        "Type=oneshot",
        "ExecStart=/usr/local/bin/ap watch --feed-quota",
        "Nice=10",
        "CPUQuota=100%",
        "TimeoutStartSec=240",
        "Environment=TZ=UTC",
        "Environment=HOME=/root",
        "Environment=ONT_ROLE=watch",
    ] {
        assert!(
            feed_service.lines().any(|l| l == line),
            "ap-quota-feed.service: {line}"
        );
    }
    let feed_path = feed_service
        .lines()
        .find_map(|l| l.strip_prefix("Environment=PATH="))
        .unwrap();
    let feed_dirs: Vec<&str> = feed_path.split(':').collect();
    for required_dir in ["/root/.local/bin", "/usr/local/bin"] {
        assert!(
            feed_dirs.contains(&required_dir),
            "ap-quota-feed.service PATH missing {required_dir}: {feed_path}"
        );
    }
    assert!(!feed_service.contains("Restart="));
    let feed_timer = include_str!("../../../deploy/ap-quota-feed.timer");
    for line in [
        "[Timer]",
        "OnCalendar=*-*-* *:23:10 UTC",
        "RandomizedDelaySec=10s",
        "FixedRandomDelay=yes",
        "AccuracySec=1s",
        "Persistent=false",
        "WantedBy=timers.target",
    ] {
        assert!(
            feed_timer.lines().any(|l| l == line),
            "ap-quota-feed.timer: {line}"
        );
    }
    let settings_service = include_str!("../../../deploy/ap-watch-settings.service");
    for line in [
        "Type=oneshot",
        "ExecStart=/usr/local/bin/ap watch --read-settings",
        "Nice=10",
        "CPUQuota=15%",
        "TimeoutStartSec=600",
        "Environment=TZ=UTC",
        "Environment=HOME=/root",
        "Environment=ONT_ROLE=watch",
    ] {
        assert!(
            settings_service.lines().any(|l| l == line),
            "ap-watch-settings.service: {line}"
        );
    }
    let settings_path = settings_service
        .lines()
        .find_map(|l| l.strip_prefix("Environment=PATH="))
        .unwrap();
    assert_eq!(settings_path, path);
    assert!(!settings_service.contains("Restart="));
    let settings_timer = include_str!("../../../deploy/ap-watch-settings.timer");
    for line in [
        "[Timer]",
        "OnCalendar=*-*-* *:07:20 UTC",
        "RandomizedDelaySec=10s",
        "FixedRandomDelay=yes",
        "AccuracySec=1s",
        "Persistent=false",
        "WantedBy=timers.target",
    ] {
        assert!(
            settings_timer.lines().any(|l| l == line),
            "ap-watch-settings.timer: {line}"
        );
    }
    assert!(
        !section
            .lines()
            .any(|l| l.starts_with("install -m 0644 deploy/"))
    );
    assert!(readme.contains("/etc/systemd/system/ap-watch.service.d/path.conf"));
    for d in ap::watch::DETECTORS {
        assert!(readme.contains(&format!("- `{d}`:")), "{d}");
    }
}

// spec: specs/ap/watch.md#R19
#[test]
fn r19_a_pass_only_reads_and_writes_only_its_directory() {
    let mut f = F::quiet();
    probe(&mut f, "watch-probe-3.service");
    ops(&mut f);
    set_policy(
        &mut f,
        json!({"hosts": {"pc": {"ssh": "apcheck@ap-checks", "work": "/invented/work", "busy_load": 0.5}},
            "repositories": {"example-owner/app": {}}}),
    );
    let v = f.pass();
    // With repositories the detector checks reads its sources (settings from settings.json).
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert!(f.programs().iter().any(|(p, _)| p == "gh"));
    assert!(
        f.programs()
            .iter()
            .any(|(p, a)| p == "git" && a.last().is_some_and(|x| x == "host/etc/"))
    );
    assert!(
        f.programs()
            .iter()
            .any(|(p, a)| p == "tailscale" && a[0] == "ssh" && a[1] == "apcheck@ap-checks")
    );
    for (program, a) in f.programs() {
        match program.as_str() {
            "systemctl" => assert!(a[0] == "show" || a[0] == "--failed", "{a:?}"),
            "journalctl" => assert!(
                a.windows(2).any(|w| w == ["-u", "ap-deliver.service"]
                    || w == ["-u", "ont-backup.service"]
                    || w == ["-u", "ap-pg-dump-hot.service"]
                    || w == ["-u", "ap-pg-dump.service"]),
                "{a:?}"
            ),
            "ont" => assert!(
                ["search", "log"].contains(&a[0].as_str())
                    || a == ["fn", "sql_check_host"]
                    || a.starts_with(&["action".to_owned(), "apply".to_owned()]),
                "{a:?}"
            ),
            "gh" => assert!((a[0] == "run" && a[1] == "list") || a[0] == "api", "{a:?}"),
            "python3" => panic!("a pass must not invoke python3: {a:?}"),
            "git" => assert!(
                ["rev-parse", "show", "cat-file", "ls-tree", "for-each-ref"]
                    .contains(&a[2].as_str()),
                "{a:?}"
            ),
            INSTALLED_AP | INSTALLED_ONT => assert_eq!(a, ["--version"]),
            "tailscale" => assert!(
                a.len() == 3 && a[0] == "ssh" && a[1].starts_with("apcheck@"),
                "{a:?}"
            ),
            "claude" | "agy" => assert!(a == ["--version"] || a == ["--help"], "{a:?}"),
            "stat" | "find" | "sh" | "df" | "ps" => {}
            other => panic!("{other}"),
        }
    }
    for b in f.bodies() {
        let a = b["action_type"].as_str().unwrap();
        assert!(
            [
                "open_finding",
                "see_finding_again",
                "reopen_finding",
                "close_finding",
                "record_service_pass"
            ]
            .contains(&a)
        );
    }
    let mut files: Vec<String> = std::fs::read_dir(&f.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(
        files,
        [
            "alerts.json",
            "ci-levels.json",
            "login.json",
            "pass.lock",
            "state.json"
        ]
    );
}

// spec: specs/ap/watch.md#R8
// spec: specs/ap/watch.md#R10
#[test]
fn r8_no_state_json_keeps_a_kept_end_failed_finding_open() {
    let mut f = F::quiet();
    f.deliver.as_mut().unwrap()["end"] = json!("failed");
    f.deliver.as_mut().unwrap()["code"] = json!("restore_failed");
    f.at(5);
    f.pass();
    let kf = k("delivery", "end failed restore_failed");
    f.deliver.as_mut().unwrap()["end"] = json!("refused");
    f.deliver.as_mut().unwrap()["code"] = json!("suppressed");
    f.at(10);
    f.pass();
    std::fs::remove_file(f.dir.join("state.json")).unwrap();
    f.at(15);
    let v = f.pass();
    assert_eq!(f.finding(&kf)["state"], "open", "{v}");
    assert_eq!(v["closed"], json!([]), "{v}");
    assert_eq!(v["opened"], json!([]), "{v}");
    // Whether a failure is kept stays unknown until an end `installed`, `current` or `failed`.
    f.at(20);
    let v = f.pass();
    assert_eq!(f.finding(&kf)["state"], "open", "{v}");
    assert_eq!(
        (v["closed"].clone(), v["opened"].clone()),
        (json!([]), json!([])),
        "{v}"
    );
    f.deliver.as_mut().unwrap()["code"] = json!("dirty");
    f.at(25);
    let v = f.pass();
    assert_eq!(
        v["opened"],
        json!([k("delivery", "end refused dirty")]),
        "{v}"
    );
    assert_eq!(f.finding(&kf)["state"], "open", "{v}");
    let d = f.deliver.as_mut().unwrap();
    (d["end"], d["code"]) = (json!("current"), Value::Null);
    f.at(30);
    let v = f.pass_close2();
    assert!(v["closed"].as_array().unwrap().contains(&json!(kf)), "{v}");
    assert_eq!(f.state()["delivery"]["failed"], Value::Null);
}

// spec: specs/ap/watch.md#R8
// spec: specs/ap/watch.md#R12
#[test]
fn r8_no_state_json_keeps_the_host_findings_that_compare_with_it() {
    let mut f = F::quiet();
    f.files.insert(MEMORY_EVENTS.into(), b"high 6\n".to_vec());
    let mut log = f.files[APT].clone();
    log.extend(b"\nStart-Date: 2026-11-19  00:02:00\nCommandline: apt-get install x\n");
    f.files.insert(APT.into(), log);
    let (km, ka) = (
        k("host", "slice memory high"),
        k("host", "apt 2026-11-19 00:02:00"),
    );
    // Pre-existing open info findings (R56: already-open findings are never re-gated by N_open).
    f.plant(
        &km,
        stored("host", "slice memory high: x", "info", "open", BASE),
    );
    f.plant(
        &ka,
        stored("host", "apt 2026-11-19 00:02:00: x", "info", "open", BASE),
    );
    std::fs::remove_file(f.dir.join("state.json")).unwrap();
    f.at(10);
    let v = f.pass();
    assert_eq!(v["closed"], json!([]), "{v}");
    assert_eq!(f.finding(&km)["state"], "open");
    assert_eq!(f.finding(&ka)["state"], "open");
    // Info M_close = 3 consecutive clean passes once state.json baseline exists.
    f.at(15);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(20);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(25);
    let v = f.pass();
    let closed = v["closed"].as_array().unwrap();
    assert!(
        closed.contains(&json!(km)) && closed.contains(&json!(ka)),
        "{v}"
    );
}

// ---- Failed unit names beginning with `-`.

// spec: specs/ap/watch.md#R11
#[test]
fn r11_a_failed_unit_starting_with_dash_passes_double_dash() {
    let mut f = F::quiet();
    probe(&mut f, "-.mount");
    let v = f.pass();
    assert_eq!(v["detectors"]["services"]["state"], "ok");
    let km = k("services", "failed -.mount");
    assert_eq!(v["opened"], json!([km]));
    let shown = f
        .programs()
        .into_iter()
        .find(|(p, a)| p == "systemctl" && a[0] == "show" && a.contains(&"-.mount".to_owned()))
        .unwrap();
    let dash = shown.1.iter().position(|a| a == "--").unwrap();
    let unit = shown.1.iter().position(|a| a == "-.mount").unwrap();
    assert!(dash < unit, "{:?}", shown.1);
}

// ---- host: cpu over (R12).

/// The `cpu ` counters of a baseline: 2,000 ticks, half idle.
const CPU0: [u64; 8] = [1_000, 0, 0, 1_000, 0, 0, 0, 0];
/// 1,000 ticks after `CPU0`, 250 of them idle, iowait or steal: 75 per cent busy.
const CPU75: [u64; 8] = [1_600, 0, 150, 1_100, 50, 0, 0, 100];
/// 1,000 ticks after `CPU0`, 500 of them idle, iowait or steal: 50 per cent busy.
const CPU50: [u64; 8] = [1_400, 0, 100, 1_300, 100, 0, 0, 100];

/// `/proc/stat` with the `cpu ` counters `c` and two CPUs, and the `usage_usec` of the top-level
/// groups `agents.slice` and `system.slice`, beside the root's own file `cgroup.procs`.
fn cpu(f: &mut F, c: [u64; 8], agents: u64, system: u64) {
    let line = c.map(|n| n.to_string()).join(" ");
    let stat = format!("cpu  {line} 0 0\ncpu0 {line} 0 0\ncpu1 {line} 0 0\nintr 7 1\n");
    f.files.insert(PROC_STAT.into(), stat.into_bytes());
    for (g, u) in [("agents.slice", agents), ("system.slice", system)] {
        let s = format!("usage_usec {u}\nuser_usec 1\nsystem_usec 1\n");
        f.files
            .insert(format!("{CGROUP}/{g}/cpu.stat"), s.into_bytes());
    }
    f.types.insert(CGROUP.into(), "directory".into());
    f.finds.insert(
        CGROUP.into(),
        "agents.slice\td\t\nsystem.slice\td\t\ncgroup.procs\tf\t\n".into(),
    );
}
fn cpu_policy(f: &mut F) {
    set_policy(
        f,
        json!({"quota": {"slice": "agents.slice", "busy_limit": 50}}),
    );
}
fn cpu_key() -> String {
    k("host", "cpu over 50%")
}
fn plant_cpu(f: &mut F) {
    f.plant(
        &cpu_key(),
        stored("host", "cpu over 50%: the host's CPU", "act", "open", BASE),
    );
}
/// The actions of the pass on the finding `cpu over 50%`.
fn cpu_actions(f: &F) -> Vec<String> {
    let all = f.actions().into_iter();
    all.filter(|(_, key)| key == &cpu_key())
        .map(|(a, _)| a)
        .collect()
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_cpu_over_the_limit_opens_with_each_groups_share() {
    let mut f = F::quiet();
    cpu_policy(&mut f);
    cpu(&mut f, CPU0, 1_000_000, 2_000_000);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["busy"], Value::Null, "{v}");
    f.reset();
    f.at(5);
    let (agents, system) = (241_000_000, 47_000_000);
    cpu(&mut f, CPU75, agents, system);
    let v = f.pass();
    assert_eq!(cpu_actions(&f), vec!["open_finding"], "{v}");
    assert!(v["opened"].as_array().unwrap().contains(&json!(cpu_key())));
    assert_eq!(v["detectors"]["host"]["busy"], 75, "{v}");
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
    let o = f.finding(&cpu_key());
    assert_eq!(o["severity"], "act");
    assert_eq!(o["kind"], "incident");
    assert_eq!(o["detector"], "watch:host");
    assert_eq!(o["subject"]["native_key"], "local");
    assert_eq!(
        o["summary"],
        "cpu over 50%: the host's CPU was 75% busy over the 300 seconds since the pass before \
         (quota.busy_limit 50%; idle, iowait and steal are not busy)"
    );
    // Each group's share of one core over the 300 seconds.
    let share = |du: u64| (du as f64 * 100.0 / 300_000_000.0).round() as i64;
    let (pa, ps) = (share(agents - 1_000_000), share(system - 2_000_000));
    assert_eq!((pa, ps), (80, 15));
    let evidence = o["evidence"].as_str().unwrap();
    assert_eq!(
        evidence,
        format!(
            "busy 75% of 2 CPUs over 300 s (limit 50%); per cent of one core: \
             agents.slice {pa}, system.slice {ps}"
        )
    );
    assert!(!evidence.contains("cgroup.procs"), "{evidence}");
    let s = f.state();
    assert_eq!(
        s["host"]["cpu"],
        json!({"at": utc(BASE + 300), "total": 3_000, "not_busy": 1_250,
            "groups": {"agents.slice": agents, "system.slice": system}})
    );
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_cpu_at_the_limit_is_no_signal() {
    let mut f = F::quiet();
    cpu_policy(&mut f);
    plant_cpu(&mut f);
    cpu(&mut f, CPU0, 0, 0);
    f.pass();
    assert_eq!(cpu_actions(&f), Vec::<String>::new());
    f.reset();
    f.at(5);
    cpu(&mut f, CPU50, 150_000_000, 0);
    let v1 = f.pass();
    assert_eq!(v1["detectors"]["host"]["busy"], 50, "{v1}");
    assert_eq!(v1["closed"], json!([]));
    // Second consecutive clean pass at 50% busy closes the act finding (R56 M_close = 2).
    f.at(10);
    cpu(
        &mut f,
        [1_800, 0, 200, 1_600, 200, 0, 0, 200],
        300_000_000,
        0,
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["busy"], 50, "{v}");
    assert_eq!(cpu_actions(&f), vec!["close_finding"], "{v}");
    assert_eq!(f.finding(&cpu_key())["state"], "closed");
    assert!(!v["opened"].as_array().unwrap().contains(&json!(cpu_key())));
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_cpu_first_pass_is_the_baseline_and_unknown() {
    let mut f = F::new();
    f.record();
    cpu_policy(&mut f);
    plant_cpu(&mut f);
    // Counters that would be far over the limit had a pass before been kept.
    cpu(&mut f, [9_000, 0, 0, 10, 0, 0, 0, 0], 5_000_000, 6_000_000);
    let v = f.pass();
    assert_eq!(cpu_actions(&f), Vec::<String>::new(), "{v}");
    assert_eq!(f.finding(&cpu_key())["state"], "open");
    assert_eq!(f.finding(&cpu_key())["last_seen_at"], utc(BASE));
    assert_eq!(v["detectors"]["host"]["busy"], Value::Null, "{v}");
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
    let c = &f.state()["host"]["cpu"];
    assert_eq!(c["at"], utc(BASE));
    assert_eq!(c["total"], 9_010);
    assert_eq!(c["not_busy"], 10);
    assert_eq!(
        c["groups"],
        json!({"agents.slice": 5_000_000, "system.slice": 6_000_000})
    );
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_cpu_a_fallen_counter_is_unknown() {
    let mut f = F::quiet();
    cpu_policy(&mut f);
    cpu(&mut f, CPU0, 9_000_000, 9_000_000);
    f.pass();
    plant_cpu(&mut f);
    f.reset();
    // A reboot: the counters start again below the pass before's.
    f.at(5);
    cpu(&mut f, [10, 0, 0, 10, 0, 0, 0, 0], 1_000, 1_000);
    let v = f.pass();
    assert_eq!(cpu_actions(&f), Vec::<String>::new(), "{v}");
    assert_eq!(f.finding(&cpu_key())["state"], "open");
    assert_eq!(v["detectors"]["host"]["busy"], Value::Null, "{v}");
    let c = &f.state()["host"]["cpu"];
    assert_eq!(
        (c["total"].clone(), c["not_busy"].clone()),
        (json!(20), json!(10))
    );
    assert_eq!(c["at"], utc(BASE + 300));
    // The next pass compares with the new counters: 1,000 ticks, 250 of them not busy, 75 per
    // cent, over the limit; it opens the finding (the planted one gone from the store).
    f.findings.remove(&cpu_key());
    f.reset();
    f.at(10);
    cpu(&mut f, [610, 0, 150, 110, 50, 0, 0, 100], 60_001_000, 1_000);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["busy"], 75, "{v}");
    assert_eq!(cpu_actions(&f), vec!["open_finding"], "{v}");
    let evidence = f.finding(&cpu_key())["evidence"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        evidence.ends_with("per cent of one core: agents.slice 20, system.slice 0"),
        "{evidence}"
    );
}

// spec: specs/ap/watch.md#R12
#[test]
fn r12_cpu_without_quota_is_unknown() {
    let mut f = F::quiet();
    set_policy(&mut f, json!({"repositories": []}));
    plant_cpu(&mut f);
    cpu(&mut f, CPU0, 0, 0);
    f.pass();
    f.reset();
    f.at(5);
    cpu(&mut f, CPU75, 0, 0);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["busy"], 75, "{v}");
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
    assert_eq!(cpu_actions(&f), Vec::<String>::new(), "{v}");
    assert_eq!(f.finding(&cpu_key())["state"], "open");
    assert_eq!(f.state()["host"]["cpu"]["total"], 3_000);
    // A `busy_limit` out of `quota_config`'s range: still unknown, still read.
    set_policy(
        &mut f,
        json!({"quota": {"slice": "agents.slice", "busy_limit": 5}}),
    );
    f.reset();
    f.at(10);
    cpu(&mut f, [2_600, 0, 150, 1_100, 50, 0, 0, 100], 0, 0);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["busy"], 100, "{v}");
    assert_eq!(cpu_actions(&f), Vec::<String>::new(), "{v}");
    assert_eq!(f.finding(&cpu_key())["state"], "open");
    assert_eq!(f.state()["host"]["cpu"]["total"], 4_000);
}

// ---- accounts, checks, runtimes, drift.

fn set_policy(f: &mut F, v: Value) {
    let path = "/invented/policy.json";
    f.policy = Some(PathBuf::from(path));
    f.files.insert(path.into(), v.to_string().into_bytes());
}

// spec: specs/ap/watch.md#R20
#[test]
fn r20_policy_absence_and_parse_failure_and_detector_order() {
    assert_eq!(
        ap::watch::DETECTORS,
        [
            "delivery", "login", "services", "host", "records", "accounts", "checks", "runtimes",
            "drift"
        ]
    );
    let mut f = F::quiet();
    let ks = k("accounts", "sign-in /invented/claude");
    let kl = k("accounts", "limit /invented/claude");
    let km = k("checks", "main red example-owner/app rust");
    let kd = k("checks", "dependabot example-owner/app");
    let ke = k(
        "checks",
        "settings example-owner/app settings.allow_merge_commit",
    );
    f.plant(
        &ks,
        stored(
            "accounts",
            "sign-in /invented/claude: x",
            "act",
            "open",
            BASE,
        ),
    );
    f.plant(
        &kl,
        stored(
            "accounts",
            "limit /invented/claude: x",
            "info",
            "open",
            BASE,
        ),
    );
    f.plant(
        &km,
        stored(
            "checks",
            "main red example-owner/app rust: x",
            "act",
            "open",
            BASE,
        ),
    );
    f.plant(
        &kd,
        stored(
            "checks",
            "dependabot example-owner/app: x",
            "act",
            "open",
            BASE,
        ),
    );
    f.plant(
        &ke,
        stored(
            "checks",
            "settings example-owner/app settings.allow_merge_commit: x",
            "act",
            "open",
            BASE,
        ),
    );
    let v = f.pass();
    assert_eq!(
        v["detectors"]["accounts"],
        json!({"state": "ok", "signals": 0})
    );
    assert_eq!(
        v["detectors"]["checks"],
        json!({"state": "ok", "signals": 0})
    );
    assert_eq!(v["closed"], json!([]));
    assert!(
        !f.programs()
            .iter()
            .any(|(p, _)| p == "gh" || p == "python3")
    );
    // Malformed policy makes both `accounts` and `checks` unreadable and closes nothing.
    let path = "/invented/bad-policy.json";
    f.policy = Some(PathBuf::from(path));
    f.files.insert(path.into(), b"{not json".to_vec());
    f.at(5);
    let v = f.pass();
    assert_eq!(v["detectors"]["accounts"]["state"], "unreadable");
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable");
    assert_eq!(v["closed"], json!([]));
    for key in [&ks, &kl, &km, &kd, &ke] {
        assert_eq!(f.finding(key)["state"], "open");
    }
}

// spec: specs/ap/watch.md#R21
#[test]
fn r21_accounts_sign_in_expiry_absent_and_no_secret_bytes() {
    let mut f = F::quiet();
    let d1 = "/invented/acc-one";
    let d2 = "/invented/acc-two";
    set_policy(
        &mut f,
        json!({
            "models": {"allowed": ["sonnet"], "never": []},
            "accounts": {
                "claude": [d1],
                "claude/implementer": [format!("{d1}/"), d2],
                "codex": ["/invented/codex-one"]
            }
        }),
    );
    // d1 expires in 72 hours exactly -> act; d2 is absent -> absent [act].
    let exp_72h_ms = (BASE + 72 * 3_600) * 1_000;
    f.files.insert(
        format!("{d1}/.credentials.json"),
        json!({
            "claudeAiOauth": {
                "accessToken": "sk-ant-oat01-MADEUPSECRET123",
                "refreshToken": "sk-ant-ort01-MADEUPREFRESH456",
                "refreshTokenExpiresAt": exp_72h_ms
            }
        })
        .to_string()
        .into_bytes(),
    );
    let v = f.pass();
    let k1 = k("accounts", &format!("sign-in {d1}"));
    let k2a = k("accounts", &format!("sign-in {d2} absent"));
    let mut opened: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    opened.sort();
    let mut want = vec![k1.clone(), k2a.clone()];
    want.sort();
    assert_eq!(opened, want);
    assert_eq!(f.finding(&k1)["severity"], "act");
    assert_eq!(f.finding(&k1)["kind"], "incident");
    let ev1 = f.finding(&k1)["evidence"].as_str().unwrap().to_owned();
    assert!(ev1.contains(&utc(BASE + 72 * 3_600)), "{ev1}");
    assert!(!ev1.contains("MADEUPSECRET123") && !ev1.contains("MADEUPREFRESH456"));
    assert_eq!(f.finding(&k2a)["severity"], "act");
    // d1 past expiry -> urgent; d2 invalid JSON with secret inside -> absent [act] without parser text.
    f.files.insert(
        format!("{d2}/.credentials.json"),
        b"\"MADEUPBADTOKEN\"".to_vec(),
    );
    f.at(73 * 60);
    f.reset();
    let v = f.pass();
    assert_eq!(f.finding(&k1)["severity"], "urgent");
    assert!(v["seen"].as_array().unwrap().contains(&json!(k1)));
    assert_eq!(f.finding(&k2a)["state"], "open");
    assert!(
        !f.finding(&k2a)["evidence"]
            .as_str()
            .unwrap()
            .contains("MADEUPBADTOKEN")
    );
    // Missing refreshTokenExpiresAt or non-integer -> absent [act]; over 72h -> closes.
    f.files.insert(
        format!("{d1}/.credentials.json"),
        json!({"claudeAiOauth": {"refreshTokenExpiresAt": (BASE + 200 * 3_600) * 1_000}})
            .to_string()
            .into_bytes(),
    );
    f.files.insert(
        format!("{d2}/.credentials.json"),
        json!({"claudeAiOauth": {"refreshTokenExpiresAt": 1.5}})
            .to_string()
            .into_bytes(),
    );
    f.at(74 * 60);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([k1]));
    assert_eq!(f.finding(&k2a)["state"], "open");
    // Check no secret text entered state.json or any store body.
    let state_bytes = std::fs::read_to_string(f.dir.join("state.json")).unwrap();
    assert!(!state_bytes.contains("MADEUP"));
    // Unreadable credentials file -> detector unreadable.
    f.unreadable.insert(format!("{d1}/.credentials.json"));
    f.at(75 * 60);
    let v = f.pass();
    assert_eq!(v["detectors"]["accounts"]["state"], "unreadable");
}

// spec: specs/ap/watch.md#R59
#[test]
fn r59_the_pc_sign_in_is_said_before_its_end_and_outlives_a_silent_pc() {
    let mut f = F::quiet();
    let stages = json!({"ssh": "apstage@ap-stages", "work": "/invented/stages"});
    set_policy(
        &mut f,
        json!({"hosts": {"pc": {"ssh": "apcheck@ap-checks", "work": "/invented/work", "busy_load": 0.5,
            "stages": stages}}}),
    );
    let end = |hours: u64| Ok((0, format!("end {}\n", (BASE + hours * 3_600) * 1_000)));
    let calls = |f: &F| -> Vec<Vec<String>> {
        let all = f.calls.borrow();
        all.iter()
            .filter(|(p, a, _)| p == "tailscale" && a[1] == "apstage@ap-stages")
            .map(|(_, a, _)| a.clone())
            .collect()
    };
    let key = k("accounts", "sign-in pc");
    let absent = k("accounts", "sign-in pc absent");
    // Far away: one call, no signal, and only the end's name is asked of the file.
    f.stage_ssh = end(200);
    assert!(f.pass()["opened"].as_array().unwrap().is_empty());
    let asked = calls(&f);
    assert_eq!(asked.len(), 1);
    assert!(asked[0][2].contains("refreshTokenExpiresAt"));
    assert!(!asked[0][2].contains("accessToken") && !asked[0][2].contains("claude --print"));
    // 72 hours ahead: act, with the end alone as evidence.
    f.stage_ssh = end(72);
    f.at(5);
    assert_eq!(f.pass()["opened"], json!([key]));
    assert_eq!(f.finding(&key)["severity"], "act");
    let evidence = f.finding(&key)["evidence"].as_str().unwrap().to_owned();
    assert!(evidence.contains(&utc(BASE + 72 * 3_600)), "{evidence}");
    // Past: urgent.
    f.at(73 * 60);
    f.pass();
    assert_eq!(f.finding(&key)["severity"], "urgent");
    // No answer, a failure, another line and a hold on the PC close nothing; the hold makes no call.
    for (i, reply) in [
        Ok((255, String::new())),
        Ok((0, "hello\n".into())),
        Ok((0, "end x\n".into())),
    ]
    .into_iter()
    .enumerate()
    {
        f.stage_ssh = reply;
        f.at(73 * 60 + 5 * (i as u64 + 1));
        assert_eq!(f.pass_close2()["closed"], json!([]), "{i}");
        assert_eq!(f.finding(&key)["state"], "open", "{i}");
    }
    f.stage_ssh = end(400);
    f.pc_active_holds = Some(Ok(1));
    let before = calls(&f).len();
    f.at(74 * 60);
    assert_eq!(f.pass_close2()["closed"], json!([]));
    assert_eq!(calls(&f).len(), before);
    // A new sign-in closes it; a file without an end is absent.
    f.pc_active_holds = None;
    f.at(75 * 60);
    assert_eq!(f.pass_close2()["closed"], json!([key]));
    f.stage_ssh = Ok((0, "end -\n".into()));
    f.at(76 * 60);
    assert_eq!(f.pass()["opened"], json!([absent]));
    assert_eq!(f.finding(&absent)["severity"], "act");
}

// spec: specs/ap/watch.md#R22
#[test]
fn r22_accounts_limit_newest_per_window_and_search_failure() {
    let mut f = F::quiet();
    let d1 = "/invented/acc-a";
    let d2 = "/invented/acc-b";
    let d3 = "/invented/acc-c";
    set_policy(
        &mut f,
        json!({
            "models": {"allowed": ["sonnet"], "never": []},
            "accounts": {"claude": [d1]}
        }),
    );
    f.files.insert(
        format!("{d1}/.credentials.json"),
        json!({"claudeAiOauth": {"refreshTokenExpiresAt": (BASE + 200 * 3_600) * 1_000}})
            .to_string()
            .into_bytes(),
    );
    // d1: older 0.95 superseded by newer 0.40 -> no signal.
    f.runs.insert(
        "run-a-old".into(),
        json!({
            "account": d1,
            "started_at": utc(BASE - 3_600),
            "limit": json!({"windows": {"five_hour": {"utilization": 0.95}}}).to_string()
        }),
    );
    f.runs.insert(
        "run-a-new".into(),
        json!({
            "account": d1,
            "started_at": utc(BASE - 600),
            "limit": json!({"windows": {"five_hour": {"utilization": 0.40}}}).to_string()
        }),
    );
    // d2: older seven_day 0.92, newer run only has five_hour 0.50 -> seven_day newest is 0.92 -> signal.
    f.runs.insert(
        "run-b-old".into(),
        json!({
            "account": d2,
            "started_at": utc(BASE - 2 * 3_600),
            "limit": json!({"windows": {"seven_day": {"utilization": 0.92}}}).to_string()
        }),
    );
    f.runs.insert(
        "run-b-new".into(),
        json!({
            "account": d2,
            "started_at": utc(BASE - 300),
            "limit": json!({"window": "five_hour", "utilization": 0.50}).to_string()
        }),
    );
    // d3: exact 0.90 in single-window shape, plus an >6h old run ignored.
    f.runs.insert(
        "run-c-now".into(),
        json!({
            "account": d3,
            "started_at": utc(BASE - 100),
            "limit": json!({"window": "five_hour", "utilization": 0.90}).to_string()
        }),
    );
    f.runs.insert(
        "run-d-stale".into(),
        json!({
            "account": "/invented/acc-old",
            "started_at": utc(BASE - 6 * 3_600 - 1),
            "limit": json!({"window": "five_hour", "utilization": 0.99}).to_string()
        }),
    );
    let _ = f.pass();
    let v = f.pass();
    let kb = k("accounts", &format!("limit {d2}"));
    let kc = k("accounts", &format!("limit {d3}"));
    let mut opened: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    opened.sort();
    let mut want = vec![kb.clone(), kc.clone()];
    want.sort();
    assert_eq!(opened, want);
    assert_eq!(f.finding(&kb)["severity"], "info");
    let ev = f.finding(&kb)["evidence"].as_str().unwrap();
    assert!(
        ev.contains("seven_day") && ev.contains("0.92") && ev.contains("run-b-old"),
        "{ev}"
    );
    // Search failure -> unreadable.
    f.dead.insert("ont".into());
    f.at(5);
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 1);
    assert_eq!(v["detectors"]["accounts"]["state"], "unreadable");
}

/// A `run` row of `runtime` and `account` started `ago` seconds before the base.
fn run_of(runtime: &str, account: &str, ago: u64) -> Value {
    json!({"role": "implementer", "runtime": runtime, "model": "invented-model",
        "account": account, "started_at": utc(BASE - ago)})
}

/// The `ont search` calls of `run` a pass made.
fn run_searches(f: &F) -> usize {
    let calls = f.calls.borrow();
    calls
        .iter()
        .filter(|(p, a, i)| {
            p == "ont" && a.iter().any(|w| w == "search") && i["object_type"] == "run"
        })
        .count()
}

// spec: specs/ap/watch.md#R51
#[test]
fn accounts_unused_for_30_days_listed() {
    const DAY: u64 = 86_400;
    let mut f = F::quiet();
    let claude = "/invented/home/.claude";
    set_policy(
        &mut f,
        json!({
            "accounts": {
                "claude/opus": [claude],
                "claude/sonnet": [format!("{claude}/")],
                "agy": ["/invented/agy/a", "/invented/agy/b"],
                "agy/fixer": ["/invented/agy/a"],
                "codex": ["/invented/.codex-template"],
                "other": ["/invented/other/z"]
            }
        }),
    );
    f.files.insert(
        format!("{claude}/.credentials.json"),
        json!({"claudeAiOauth": {"refreshTokenExpiresAt": (BASE + 200 * 3_600) * 1_000}})
            .to_string()
            .into_bytes(),
    );
    // claude .claude: newest run 31 days ago -> unused, evidence the newest run.
    f.runs.insert(
        "run-claude-old".into(),
        run_of("claude", ".claude", 40 * DAY),
    );
    f.runs.insert(
        "run-claude-new".into(),
        run_of("claude", ".claude", 31 * DAY),
    );
    // agy a: 30 days exactly is not more than 30 days -> listed nowhere.
    f.runs
        .insert("run-agy-a".into(), run_of("agy", "a", 30 * DAY));
    // agy b: no run; codex: only a run 91 days ago -> no run in 90 days.
    f.runs.insert(
        "run-codex-old".into(),
        run_of("codex", ".codex-template", 91 * DAY),
    );
    // A sign-in only the store names: codex ws-x 45 days ago; agy c used yesterday.
    f.runs
        .insert("run-codex-ws".into(), run_of("codex", "ws-x", 45 * DAY));
    f.runs.insert("run-agy-c".into(), run_of("agy", "c", DAY));
    let v1 = f.pass();
    assert_eq!(run_searches(&f), 1);
    assert_eq!(v1["opened"], json!([]));
    let v = f.pass();
    let kc = k("accounts", "unused claude .claude");
    let kb = k("accounts", "unused agy b");
    let kx = k("accounts", "unused codex .codex-template");
    let kw = k("accounts", "unused codex ws-x");
    let mut opened: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    opened.sort();
    let mut want = vec![kc.clone(), kb.clone(), kx.clone(), kw.clone()];
    want.sort();
    assert_eq!(opened, want, "{v}");
    for key in &want {
        let finding = f.finding(key);
        assert_eq!(finding["severity"], "info");
        assert_eq!(finding["kind"], "incident");
        assert_eq!(finding["detector"], "watch:accounts");
        assert!(finding["summary"].as_str().unwrap().starts_with("unused "));
        assert_eq!(
            ap::watch::family("accounts", finding["summary"].as_str().unwrap()).as_deref(),
            Some("unused")
        );
    }
    assert_eq!(
        f.finding(&kc)["evidence"],
        format!("started_at {}, run run-claude-new", utc(BASE - 31 * DAY))
    );
    assert_eq!(
        f.finding(&kw)["evidence"],
        format!("started_at {}, run run-codex-ws", utc(BASE - 45 * DAY))
    );
    assert_eq!(f.finding(&kb)["evidence"], "no run in 90 days");
    assert_eq!(f.finding(&kx)["evidence"], "no run in 90 days");
    // A run of agy b closes its finding; the others stay open.
    f.runs
        .insert("run-agy-b".into(), run_of("agy", "b", 2 * DAY));
    // spec: specs/ap/watch.md#R56 — Info finding closes on 3rd consecutive clean pass.
    f.at(5);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(10);
    assert_eq!(f.pass()["closed"], json!([]));
    f.at(15);
    f.reset();
    let v = f.pass();
    assert_eq!(run_searches(&f), 1);
    assert_eq!(v["closed"], json!([kb]));
    for key in [&kc, &kx, &kw] {
        assert_eq!(f.finding(key)["state"], "open");
    }
    // A store with no run in 90 days leaves the family unknown: nothing closes.
    f.runs.clear();
    f.at(10);
    let v = f.pass();
    assert_eq!(v["detectors"]["accounts"]["state"], "ok");
    assert_eq!(v["closed"], json!([]));
    for key in [&kc, &kx, &kw] {
        assert_eq!(f.finding(key)["state"], "open");
    }
    // No policy file: the family is unknown (R20).
    f.runs
        .insert("run-agy-c2".into(), run_of("agy", "c", 50 * DAY));
    f.policy = None;
    f.at(15);
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    assert_eq!(v["opened"], json!([]));
    // A failed search makes `accounts` unreadable (R22).
    set_policy(&mut f, json!({"accounts": {"agy": ["/invented/agy/b"]}}));
    f.dead.insert("ont".into());
    f.at(20);
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 1);
    assert_eq!(v["detectors"]["accounts"]["state"], "unreadable");
}

// spec: specs/ap/watch.md#R51
#[test]
fn accounts_unused_reads_no_account_file() {
    let mut f = F::quiet();
    let claude = "/invented/home/.claude";
    let agy = "/invented/agy/a";
    let codex = "/invented/codex-template";
    set_policy(
        &mut f,
        json!({"accounts": {"claude": [claude], "agy": [agy], "codex/fixer": [codex]}}),
    );
    // Files in every directory: only R21's credentials file of the Claude directory is read.
    for dir in [claude, agy, codex] {
        f.files.insert(
            format!("{dir}/.credentials.json"),
            json!({"claudeAiOauth": {"refreshTokenExpiresAt": (BASE + 200 * 3_600) * 1_000}})
                .to_string()
                .into_bytes(),
        );
        f.files
            .insert(format!("{dir}/auth.json"), b"{\"invented\":1}".to_vec());
    }
    f.runs
        .insert("run-other".into(), run_of("agy", "other", 3_600));
    let _ = f.pass();
    let v = f.pass();
    let mut opened: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    opened.sort();
    let mut want = vec![
        k("accounts", "unused claude .claude"),
        k("accounts", "unused agy a"),
        k("accounts", "unused codex codex-template"),
    ];
    want.sort();
    assert_eq!(opened, want, "{v}");
    let reads = f.reads.borrow().clone();
    let touched: Vec<&String> = reads
        .iter()
        .filter(|p| [claude, agy, codex].iter().any(|d| p.starts_with(d)))
        .collect();
    // Two passes ran for R56 N_open = 2 on Info findings; each pass read only .credentials.json.
    assert!(
        !touched.is_empty()
            && touched
                .iter()
                .all(|p| **p == format!("{claude}/.credentials.json")),
        "{touched:?}"
    );
    for (program, args) in f.programs() {
        assert!(
            !args
                .iter()
                .any(|a| [agy, codex].iter().any(|d| a.contains(d))),
            "{program} {args:?}"
        );
    }
}

// spec: specs/ap/watch.md#R23
#[test]
fn r23_checks_main_red_newest_completed_workflow() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    set_policy(
        &mut f,
        json!({"repositories": {repo: {"clone": "/invented/app"}}}),
    );
    f.gh_runs.insert(
        repo.into(),
        json_reply(
            true,
            &json!([
                {"workflowName": "rust", "status": "completed", "conclusion": "failure", "headSha": "deadbeef1234567890abcdef", "createdAt": "2026-11-18T23:50:00Z"},
                {"workflowName": "rust", "status": "in_progress", "conclusion": null, "headSha": "1111111111111111", "createdAt": "2026-11-18T23:59:00Z"},
                {"workflowName": "lint", "status": "completed", "conclusion": "success", "headSha": "2222222222222222", "createdAt": "2026-11-18T23:55:00Z"},
                {"workflowName": "lint", "status": "completed", "conclusion": "failure", "headSha": "3333333333333333", "createdAt": "2026-11-18T23:40:00Z"},
                {"workflowName": "audit", "status": "completed", "conclusion": "skipped", "headSha": "4444444444444444", "createdAt": "2026-11-18T23:55:00Z"}
            ]),
        ),
    );
    let v = f.pass();
    let kr = k("checks", &format!("main red {repo} rust"));
    assert_eq!(v["opened"], json!([kr]));
    assert_eq!(f.finding(&kr)["severity"], "act");
    let ev = f.finding(&kr)["evidence"].as_str().unwrap();
    assert!(
        ev.contains("rust") && ev.contains("failure") && ev.contains("deadbeef1234"),
        "{ev}"
    );
    assert!(!ev.contains("deadbeef12345678"), "{ev}");
    // Newer completed success closes the finding.
    f.gh_runs.insert(
        repo.into(),
        json_reply(
            true,
            &json!([
                {"workflowName": "rust", "status": "completed", "conclusion": "success", "headSha": "abcdef1234567890", "createdAt": "2026-11-19T00:02:00Z"}
            ]),
        ),
    );
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kr]));
}

// spec: specs/ap/watch.md#R49
#[test]
fn trunk_missing_signal_for_a_policy_repository_without_trunk() {
    let mut f = F::quiet();
    let (a, b) = ("example-owner/alpha", "example-owner/beta");
    set_policy(
        &mut f,
        json!({"repositories": {a: {"clone": "/invented/a"}, b: {"clone": "/invented/b"}}}),
    );
    f.trunks = Some(BTreeMap::from([(format!("{a}:main"), a.to_owned())]));
    let v = f.pass();
    let kb = k("checks", &format!("trunk missing {b}"));
    assert_eq!(v["opened"], json!([kb]), "{v}");
    assert_eq!(f.finding(&kb)["severity"], "act");
    assert_eq!(f.finding(&kb)["kind"], "incident");
    let ev = f.finding(&kb)["evidence"].as_str().unwrap();
    assert_eq!(ev, format!("repository {b}, policy_key {b}"));
    // One search of `trunk` per pass, and the pass writes only finding actions.
    let calls = f.calls.borrow();
    let searches = calls
        .iter()
        .filter(|c| c.1[0] == "search" && c.2["object_type"] == "trunk")
        .count();
    assert_eq!(searches, 1);
    drop(calls);
    assert!(f.actions().iter().all(|(a, _)| a == "open_finding"));
    // No policy file: unknown, nothing opened; an unreadable search makes `checks` unreadable.
    f.trunk_search_fails = true;
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("checks", "unreadable")]), "{v}");
    assert_eq!(v["closed"], json!([]), "{v}");
    assert!(f.finding(&kb)["state"] == "open");
}

// spec: specs/ap/watch.md#R49
#[test]
fn trunk_missing_closes_when_declared() {
    let mut f = F::quiet();
    let repo = "example-owner/alpha";
    set_policy(
        &mut f,
        json!({"repositories": {repo: {"clone": "/invented/a"}}}),
    );
    f.trunks = Some(BTreeMap::new());
    let v = f.pass();
    let kt = k("checks", &format!("trunk missing {repo}"));
    assert_eq!(v["opened"], json!([kt]), "{v}");
    f.trunks = Some(BTreeMap::from([(format!("{repo}:main"), repo.to_owned())]));
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(v["opened"], json!([]), "{v}");
    assert_eq!(v["closed"], json!([kt]), "{v}");
}

// spec: specs/ap/watch.md#R24
#[test]
fn r24_checks_dependabot_alerts_off_vs_open_vs_other_403() {
    let mut f = F::quiet();
    let r1 = "example-owner/alpha";
    let r2 = "example-owner/beta";
    let r3 = "example-owner/gamma";
    set_policy(&mut f, json!({"repositories": {r1: {}, r2: {}, r3: {}}}));
    f.files.insert(
        GITHUB_REPOSITORIES.into(),
        json!({
            "rulesets": [],
            "repositories": [
                {"repository": r1, "vulnerability_alerts": true},
                {"repository": r2, "vulnerability_alerts": true},
                {"repository": r3}
            ]
        })
        .to_string()
        .into_bytes(),
    );
    f.gh_alerts.insert(
        r1.into(),
        json_reply(
            true,
            &json!([
                {"security_vulnerability": {"severity": "medium"}, "security_advisory": {"summary": "SECRET_ADVISORY_TEXT"}},
                {"security_vulnerability": {"severity": "critical"}, "security_advisory": {"summary": "OTHER_ADVISORY_TEXT"}}
            ]),
        ),
    );
    // r2 returns 403 disabled -> off, no signal.
    f.gh_alerts.insert(
        r2.into(),
        json_reply(
            false,
            &json!({"message": "Dependabot alerts are disabled for this repository.", "status": "403"}),
        ),
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok");
    let kd = k("checks", &format!("dependabot {r1}"));
    assert_eq!(v["opened"], json!([kd]));
    let summary = f.finding(&kd)["summary"].as_str().unwrap();
    assert_eq!(
        summary,
        format!("dependabot {r1}: 2 open, highest critical")
    );
    assert!(summary.len() <= 64, "{summary}");
    let ev = f.finding(&kd)["evidence"].as_str().unwrap();
    assert!(ev.contains('2') && ev.contains("critical"), "{ev}");
    assert!(!ev.contains("SECRET_ADVISORY_TEXT") && !ev.contains("OTHER_ADVISORY_TEXT"));
    // r3 was not queried for dependabot alerts.
    assert!(!f.programs().iter().any(|(p, a)| {
        p == "gh" && a[0] == "api" && a[1].contains(r3) && a[1].contains("dependabot")
    }));
    // r2 returning 404 -> unreadable (strict R24: ONLY HTTP 403 disabled message is off).
    f.gh_alerts.insert(
        r2.into(),
        json_reply(false, &json!({"message": "Not Found", "status": "404"})),
    );
    f.at(5);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    // r2 returning another 403 -> unreadable.
    f.gh_alerts.insert(
        r2.into(),
        json_reply(
            false,
            &json!({"message": "Must have admin rights to Repository.", "status": "403"}),
        ),
    );
    f.at(10);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable");
}

// spec: specs/ap/watch.md#R23
// spec: specs/ap/watch.md#R24
#[test]
fn r23_r24_checks_main_red_uses_stage_tokens_and_dependabot_uses_watch_tokens_or_gh_config_dir() {
    let mut f = F::quiet();
    let repo = "example-owner/alpha";
    let stage_tok_path = "/tmp/fake-stage-token-alpha";
    let watch_tok_path = "/tmp/fake-watch-token-alpha";
    let synthetic_stage = format!("{}{}", "github_pat_", "stageAlpha0123456789");
    let synthetic_watch = format!("{}{}", "github_pat_", "watchAlpha0123456789");
    f.files.insert(
        stage_tok_path.into(),
        format!("{synthetic_stage}\n").into_bytes(),
    );
    f.files.insert(
        watch_tok_path.into(),
        format!("{synthetic_watch}\n").into_bytes(),
    );
    f.gh_rate_limit.insert(
        synthetic_stage.clone(),
        Ok(Reply {
            success: true,
            exit: Some(0),
            bytes: Vec::new(),
            stdout: "HTTP/2.0 200 OK\r\ngithub-authentication-token-expiration: 2027-06-01 00:00:00 UTC\r\n\r\n{}"
                .as_bytes()
                .to_vec(),
        }),
    );
    f.files.insert(
        GITHUB_REPOSITORIES.into(),
        json!({
            "rulesets": [],
            "repositories": [{"repository": repo, "vulnerability_alerts": true}]
        })
        .to_string()
        .into_bytes(),
    );
    // Case 1: stage_tokens configured, watch_tokens absent -> main_red injects GH_TOKEN,
    // dependabot MUST NOT use stage_tokens and instead passes GH_CONFIG_DIR.
    set_policy(
        &mut f,
        json!({
            "repositories": {repo: {}},
            "units": {"github": {"stage_tokens": {repo: stage_tok_path}}}
        }),
    );
    f.extra_env
        .push(("HOME".into(), "/nonexistent-home".into()));
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    let env_keys = f.env_keys.borrow().clone();
    let main_red_keys = env_keys
        .iter()
        .find(|(p, a, _)| p == "gh" && a.first().map(String::as_str) == Some("run"))
        .map(|(_, _, k)| k.clone())
        .expect("gh run list recorded");
    assert_eq!(main_red_keys, vec!["GH_TOKEN".to_owned()]);
    let dep_keys = env_keys
        .iter()
        .find(|(p, a, _)| {
            p == "gh"
                && a.first().map(String::as_str) == Some("api")
                && a.get(1).is_some_and(|u| u.contains("dependabot/alerts"))
        })
        .map(|(_, _, k)| k.clone())
        .expect("gh api dependabot recorded");
    assert_eq!(
        dep_keys,
        vec!["GH_CONFIG_DIR".to_owned()],
        "dependabot must use GH_CONFIG_DIR, never stage_tokens"
    );

    // Case 2: watch_tokens configured -> dependabot injects GH_TOKEN from watch_tokens.
    f.env_keys.borrow_mut().clear();
    set_policy(
        &mut f,
        json!({
            "repositories": {repo: {}},
            "units": {
                "github": {
                    "stage_tokens": {repo: stage_tok_path},
                    "watch_tokens": {repo: watch_tok_path}
                }
            }
        }),
    );
    f.at(5);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    let env_keys = f.env_keys.borrow().clone();
    let dep_keys = env_keys
        .iter()
        .find(|(p, a, _)| {
            p == "gh"
                && a.first().map(String::as_str) == Some("api")
                && a.get(1).is_some_and(|u| u.contains("dependabot/alerts"))
        })
        .map(|(_, _, k)| k.clone())
        .expect("gh api dependabot recorded");
    assert_eq!(dep_keys, vec!["GH_TOKEN".to_owned()]);

    // Case 3: malformed watch_token fails closed (never falls back to GH_CONFIG_DIR).
    f.files
        .insert(watch_tok_path.into(), b"not-a-valid-pat\n".to_vec());
    f.env_keys.borrow_mut().clear();
    f.at(10);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable", "{v}");
    assert!(
        !f.env_keys.borrow().iter().any(|(p, a, _)| {
            p == "gh" && a.get(1).is_some_and(|u| u.contains("dependabot/alerts"))
        }),
        "malformed watch_token must fail closed without calling gh"
    );

    // Case 4: unreadable stage_token fails closed on main_red.
    f.unreadable.insert(stage_tok_path.into());
    f.at(15);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable", "{v}");
}

// spec: specs/ap/watch.md#R25
#[test]
fn r25_checks_settings_exit_1_refused_failed_and_gh_failures() {
    let mut f = F::quiet();
    let repo = "example-owner/alpha";
    set_policy(&mut f, json!({"repositories": {repo: {}}}));
    // Exit 1 with valid JSON reading via `--read-settings`: wanted non-null [act], wanted null [info], refused [act].
    let answer = json!({
        "mode": "check",
        "repositories": [
            {
                "repository": repo,
                "result": "refused",
                "code": "classic_protection_present",
                "differences": [
                    {"setting": "settings.delete_branch_on_merge", "present": false, "wanted": true},
                    {"setting": "ruleset:extra", "present": {"name": "extra"}, "wanted": null}
                ],
                "undo": null
            }
        ]
    });
    f.apply_check = json_reply(false, &answer);
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["exit"], 1);
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["answer"], answer);
    assert_eq!(written["read_at"], utc(BASE));
    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(f.dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(on_disk, written);
    let mode = std::fs::metadata(f.dir.join("settings.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!f.dir.join(".settings.json.tmp").exists());

    // A pass uses the fresh settings.json and makes no github/apply (python3) call.
    f.reset();
    let _ = f.pass();
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok");
    assert!(
        !f.programs().iter().any(|(p, _)| p == "python3"),
        "a pass must not invoke github/apply: {:?}",
        f.programs()
    );
    let kc = k("checks", &format!("settings {repo} classic protection"));
    let kd = k(
        "checks",
        &format!("settings {repo} settings.delete_branch_on_merge"),
    );
    let ku = k("checks", &format!("settings {repo} ruleset:extra"));
    assert_eq!(f.finding(&kc)["severity"], "act");
    assert_eq!(f.finding(&kd)["severity"], "act");
    assert_eq!(f.finding(&ku)["severity"], "info");

    // A repository answered `failed` -> checks stays ok and opens a finding naming that repository.
    f.settings = Some(json!({
        "read_at": null,
        "exit": 1,
        "cause": null,
        "answer": {
            "mode": "check",
            "repositories": [{"repository": repo, "result": "failed", "code": "read_failed", "differences": [], "undo": null}]
        }
    }));
    let _ = std::fs::remove_file(f.dir.join("settings.json"));
    f.at(5);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "ok");
    let kf = k("checks", &format!("settings {repo} unreadable"));
    assert_eq!(f.finding(&kf)["severity"], "act");
    assert!(
        f.finding(&kf)["evidence"]
            .as_str()
            .unwrap()
            .contains("read_failed")
    );

    // `gh` timeout, spawn failure, and exit code keep their causes in unreadable evidence.
    f.settings = Some(json!({
        "read_at": null,
        "exit": 0,
        "cause": null,
        "answer": {"mode": "check", "repositories": []}
    }));
    let ku_checks = k("checks", "unreadable");
    f.gh_runs.insert(repo.into(), timed_out("gh"));
    f.at(65);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    assert!(
        f.finding(&ku_checks)["evidence"]
            .as_str()
            .unwrap()
            .contains("timeout")
    );

    f.gh_runs.insert(repo.into(), spawn_failed("gh"));
    f.at(125);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    assert!(
        f.finding(&ku_checks)["evidence"]
            .as_str()
            .unwrap()
            .contains("spawn")
    );

    f.gh_runs.insert(repo.into(), exited(4, "", "gh failed"));
    f.at(185);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    assert!(
        f.finding(&ku_checks)["evidence"]
            .as_str()
            .unwrap()
            .contains("exit 4")
    );
}

// spec: specs/ap/watch.md#R25
#[test]
fn r25_visibility_opens_closes_stays_when_unreadable_and_reads_others() {
    let mut f = F::quiet();
    let repo_a = "example-owner/alpha";
    let repo_b = "example-owner/beta";
    let repo_c = "example-owner/gamma";
    set_policy(&mut f, json!({"repositories": {repo_a: {}}}));

    let k_sa = k(
        "checks",
        &format!("settings {repo_a} settings.delete_branch_on_merge"),
    );
    let k_ua = k("checks", &format!("settings {repo_a} unreadable"));
    let k_vb = k("checks", &format!("settings {repo_b} visibility"));
    let k_vc = k("checks", &format!("settings {repo_c} visibility"));
    let k_sr = k("checks", "settings read failed");

    let diff_entry = |repo: &str, setting: &str, present: Value, wanted: Value| {
        json!({
            "repository": repo,
            "result": "differs",
            "code": null,
            "differences": [{"setting": setting, "present": present, "wanted": wanted}],
            "undo": null
        })
    };
    let same_entry = |repo: &str| {
        json!({
            "repository": repo,
            "result": "same",
            "code": null,
            "differences": [],
            "undo": null
        })
    };
    let failed_entry = |repo: &str| {
        json!({
            "repository": repo,
            "result": "failed",
            "code": "read_failed",
            "differences": [],
            "undo": null
        })
    };

    // t=0: alpha differs on delete_branch_on_merge, beta is equal, gamma differs on visibility.
    f.at(0);
    f.apply_check = json_reply(
        false,
        &json!({
            "mode": "check",
            "repositories": [
                diff_entry(repo_a, "settings.delete_branch_on_merge", json!(false), json!(true)),
                same_entry(repo_b),
                diff_entry(repo_c, "visibility", json!("public"), json!("private")),
            ]
        }),
    );
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["last_good"]["read_at"], utc(BASE));
    assert_eq!(written["last_good_repos"][repo_a]["read_at"], utc(BASE));
    assert_eq!(written["last_good_repos"][repo_b]["read_at"], utc(BASE));
    assert_eq!(written["last_good_repos"][repo_c]["read_at"], utc(BASE));

    f.at(5);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.finding(&k_sa)["state"], "open");
    assert_eq!(f.finding(&k_vc)["state"], "open");
    assert!(!f.findings.contains_key(&k_vb));
    assert!(!f.findings.contains_key(&k_ua));

    // (a), (c), (d): t=60: one transient failure for alpha while beta turns public and gamma drops
    // from the declared files. beta's visibility opens, gamma closes, nothing opens for alpha's
    // failure (no `settings read failed`, no `settings alpha unreadable`), and alpha's open finding
    // stays open from its own last good entry at t=0.
    f.at(60);
    f.apply_check = json_reply(
        false,
        &json!({
            "mode": "check",
            "repositories": [
                failed_entry(repo_a),
                diff_entry(repo_b, "visibility", json!("public"), json!("private")),
            ]
        }),
    );
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["last_good"]["read_at"], utc(BASE));
    assert_eq!(written["last_good_repos"][repo_a]["read_at"], utc(BASE));
    assert_eq!(
        written["last_good_repos"][repo_b]["read_at"],
        utc(BASE + 60 * 60)
    );
    assert!(written["last_good_repos"].get(repo_c).is_none());

    f.at(65);
    let v = f.pass_close2();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.finding(&k_vb)["state"], "open");
    assert_eq!(f.finding(&k_vb)["severity"], "act");
    assert_eq!(f.finding(&k_sa)["state"], "open");
    assert_eq!(f.finding(&k_vc)["state"], "closed");
    assert!(!f.findings.contains_key(&k_ua));
    assert!(!f.findings.contains_key(&k_sr));

    // (b): t=120: alpha fails again (its last good entry at t=0 is now >2h old at t=125) while
    // beta stays public. `settings alpha unreadable` opens [act] with `read_failed`, alpha's open
    // finding stays frozen, and beta's visibility finding stays open.
    f.at(120);
    f.apply_check = json_reply(
        false,
        &json!({
            "mode": "check",
            "repositories": [
                failed_entry(repo_a),
                diff_entry(repo_b, "visibility", json!("public"), json!("private")),
            ]
        }),
    );
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["last_good_repos"][repo_a]["read_at"], utc(BASE));

    f.at(125);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.state()["unreadable"].get("checks"), None);
    assert_eq!(f.finding(&k_ua)["state"], "open");
    assert_eq!(f.finding(&k_ua)["severity"], "act");
    assert!(
        f.finding(&k_ua)["evidence"]
            .as_str()
            .unwrap()
            .contains("read_failed")
    );
    assert_eq!(f.finding(&k_sa)["state"], "open");
    assert_eq!(f.finding(&k_vb)["state"], "open");

    // (b) cont.: t=180: beta is repaired while alpha stays unreadable -> beta's visibility closes,
    // alpha's unreadable and frozen findings stay open.
    f.at(180);
    f.apply_check = json_reply(
        false,
        &json!({
            "mode": "check",
            "repositories": [failed_entry(repo_a), same_entry(repo_b)]
        }),
    );
    let (_, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0);

    f.at(185);
    let v = f.pass_close2();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.finding(&k_vb)["state"], "closed");
    assert_eq!(f.finding(&k_ua)["state"], "open");
    assert_eq!(f.finding(&k_sa)["state"], "open");

    // (d) cont.: t=240: alpha's first good read shows it equal -> both alpha findings close.
    f.at(240);
    f.apply_check = json_reply(
        true,
        &json!({
            "mode": "check",
            "repositories": [same_entry(repo_a), same_entry(repo_b)]
        }),
    );
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(
        written["last_good_repos"][repo_a]["read_at"],
        utc(BASE + 240 * 60)
    );

    f.at(245);
    let v = f.pass_close2();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.finding(&k_ua)["state"], "closed");
    assert_eq!(f.finding(&k_sa)["state"], "closed");

    // Legacy `settings.json` (no `last_good_repos`, `cause: "failed"` with full `answer`) is still
    // read repository by repository: beta's fresh visibility opens while alpha uses `last_good`.
    let settings_path = f.dir.join("settings.json").to_string_lossy().into_owned();
    f.files.insert(
        settings_path,
        json!({
            "read_at": utc(BASE + 300 * 60),
            "exit": 1,
            "cause": "failed",
            "answer": {
                "mode": "check",
                "repositories": [
                    failed_entry(repo_a),
                    diff_entry(repo_b, "visibility", json!("public"), json!("private")),
                ]
            },
            "last_good": {
                "read_at": utc(BASE + 240 * 60),
                "answer": {
                    "mode": "check",
                    "repositories": [same_entry(repo_a), same_entry(repo_b)]
                }
            }
        })
        .to_string()
        .into_bytes(),
    );
    f.at(305);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.finding(&k_vb)["state"], "open");
    assert_eq!(f.finding(&k_ua)["state"], "closed");
    assert!(!f.findings.contains_key(&k_sr));
}

// spec: specs/ap/watch.md#R25
#[test]
fn r25_settings_file_absent_malformed_stale_and_read_settings_causes() {
    let mut f = F::quiet();
    let repo = "example-owner/alpha";
    set_policy(&mut f, json!({"repositories": {repo: {}}}));
    let ku = k("checks", "unreadable");

    // Absent settings.json -> unreadable with `settings.json absent`.
    f.settings = None;
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable");
    assert!(
        f.finding(&ku)["evidence"]
            .as_str()
            .unwrap()
            .contains("settings.json absent")
    );

    // Malformed (non-JSON and lacking members) -> unreadable with `settings.json malformed`.
    let settings_path = f.dir.join("settings.json").to_string_lossy().into_owned();
    f.files.insert(settings_path.clone(), b"{not json".to_vec());
    f.at(60);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    assert!(
        f.finding(&ku)["evidence"]
            .as_str()
            .unwrap()
            .contains("settings.json malformed")
    );
    f.files.insert(
        settings_path.clone(),
        json!({"read_at": utc(BASE)}).to_string().into_bytes(),
    );
    f.at(120);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    assert!(
        f.finding(&ku)["evidence"]
            .as_str()
            .unwrap()
            .contains("settings.json malformed")
    );

    // Older than 2 hours -> unreadable with age in minutes in evidence.
    f.files.remove(&settings_path);
    f.at(180);
    f.settings = Some(json!({
        "read_at": utc(BASE + (180 - 125) * 60),
        "exit": 0,
        "cause": null,
        "answer": {"mode": "check", "repositories": []}
    }));
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    let ev = f.finding(&ku)["evidence"].as_str().unwrap().to_owned();
    assert!(
        ev.contains("settings.json stale 125 min"),
        "expected stale age in minutes in evidence: {ev}"
    );

    // `--read-settings` timeout writes cause `timeout`, and `checks` names `timeout` in evidence.
    f.at(240);
    f.apply_check = timed_out("python3");
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["exit"], Value::Null);
    assert_eq!(written["cause"], "timeout");
    assert_eq!(written["answer"], Value::Null);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    let ev = f.finding(&ku)["evidence"].as_str().unwrap().to_owned();
    assert!(ev.contains("timeout"), "expected timeout in evidence: {ev}");

    // `--read-settings` spawn, exit 2, not_json, and success exit 0.
    f.apply_check = spawn_failed("python3");
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!((exit, written["cause"].as_str()), (0, Some("spawn")));

    f.apply_check = exited(2, "", "invalid_file@github/apply: bad\n");
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0);
    assert_eq!(written["exit"], 2);
    assert_eq!(written["cause"], "exit 2");
    assert_eq!(written["answer"], Value::Null);

    f.apply_check = exited(1, "traceback", "traceback");
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0);
    assert_eq!(written["exit"], 1);
    assert_eq!(written["cause"], "not_json");
    assert_eq!(written["answer"], Value::Null);

    let ok_answer = json!({"mode": "check", "repositories": []});
    f.apply_check = json_reply(true, &ok_answer);
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0);
    assert_eq!(written["exit"], 0);
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["answer"], ok_answer);
    f.at(300);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "ok");

    // Failed write of settings.json exits 1 with `io_error`.
    std::fs::remove_file(f.dir.join("settings.json")).unwrap();
    std::fs::create_dir(f.dir.join("settings.json")).unwrap();
    let (err, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 1);
    assert_eq!(err["error"]["code"], "io_error");
}

// spec: specs/ap/watch.md#R8
// spec: specs/ap/watch.md#R38
#[test]
fn r38_unreadable_escalates_to_urgent_on_twelfth_consecutive_pass() {
    let mut f = F::quiet();
    let ku = k("checks", "unreadable");
    set_policy(&mut f, json!({"repositories": {"example-owner/app": {}}}));
    f.settings = None;

    for pass_num in 1_u64..=11 {
        f.at(pass_num * 5);
        let v = f.pass();
        assert_eq!(v["detectors"]["checks"]["state"], "unreadable");
        assert_eq!(f.state()["unreadable"]["checks"], json!(pass_num));
        assert_eq!(
            f.finding(&ku)["severity"],
            "act",
            "pass {pass_num} must stay act"
        );
    }

    // 12th consecutive unreadable pass escalates severity to `urgent` and calls `see_finding_again`.
    f.at(12 * 5);
    f.reset();
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable");
    assert_eq!(f.state()["unreadable"]["checks"], json!(12));
    assert_eq!(f.finding(&ku)["severity"], "urgent");
    assert_eq!(v["seen"], json!([ku]));

    // 13th consecutive unreadable pass keeps `urgent` without re-sending within 57 min.
    f.at(13 * 5);
    f.reset();
    let v = f.pass();
    assert_eq!(f.state()["unreadable"]["checks"], json!(13));
    assert_eq!(f.finding(&ku)["severity"], "urgent");
    assert_eq!(v["seen"], json!([]));

    // A readable pass closes the finding and clears/resets the count while keeping `unreadable` in state.json.
    f.settings = Some(json!({
        "read_at": null,
        "exit": 0,
        "cause": null,
        "answer": {"mode": "check", "repositories": []}
    }));
    f.at(14 * 5);
    let v = f.pass_close2();
    assert_eq!(v["detectors"]["checks"]["state"], "ok");
    assert_eq!(v["closed"], json!([ku]));
    let s = f.state();
    assert!(s.get("unreadable").is_some_and(Value::is_object));
    assert_eq!(s["unreadable"].get("checks"), None);

    // An unreadable pass after the close reopens the finding at `act`, not at the stored `urgent`.
    f.settings = None;
    f.at(15 * 5);
    f.reset();
    let v = f.pass();
    assert_eq!(f.state()["unreadable"]["checks"], json!(1));
    assert_eq!(v["reopened"], json!([ku]));
    assert_eq!(f.finding(&ku)["severity"], "act");
}

// spec: specs/ap/watch.md#R26
#[test]
fn r26_runtimes_version_change_help_matching_and_kept_version() {
    assert!(flag_on_line("  --a, --b <x>", "--a"));
    assert!(flag_on_line("  --a, --b <x>", "--b"));
    assert!(!flag_on_line("  --print-timeout <t>", "--print"));
    assert!(!flag_on_line("  see --print for details", "--print"));

    let mut f = F::quiet();
    let before = f.state();
    assert_eq!(before["runtimes"]["claude"]["version"], "claude 1.0.0");
    // Same version and flags digest -> --help is not called.
    f.reset();
    f.at(5);
    f.pass();
    assert!(
        !f.programs()
            .iter()
            .any(|(p, a)| a.contains(&"--help".to_owned()) && p == "claude")
    );
    // Ensure codex is never called.
    assert!(!f.programs().iter().any(|(p, _)| p == "codex"));
    // Version change where one flag is missing and another uses `--a, --b <x>` form:
    f.cli_version.insert("agy".into(), ok("agy 2.0.0\n"));
    f.cli_help.insert(
        ("agy".into(), String::new()),
        ok("  --print, --output-format <fmt>\n  --model <m>\n  --dangerously-skip-permissions\n  --print-timeout <t>\n"),
    );
    f.at(10);
    let v = f.pass();
    let kf = k("runtimes", "cli agy flag --conversation");
    assert_eq!(v["opened"], json!([kf]));
    // Kept version is NOT replaced when a flag is missing.
    assert_eq!(f.state()["runtimes"]["agy"]["version"], "agy 1.0.0");
    // Now `--conversation` is present on `--a, --b <x>` line -> closes and updates kept version.
    f.cli_help.insert(
        ("agy".into(), String::new()),
        ok("  --print, --output-format <fmt>\n  --model <m>\n  --dangerously-skip-permissions\n  --print-timeout <t>\n  --x, --conversation <id>\n"),
    );
    f.at(15);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kf]));
    assert_eq!(f.state()["runtimes"]["agy"]["version"], "agy 2.0.0");
    // `--help` failure -> `cli <name> help`, kept version unchanged.
    f.cli_version.insert("agy".into(), ok("agy 3.0.0\n"));
    f.cli_help
        .insert(("agy".into(), String::new()), failed("err"));
    f.at(20);
    let v = f.pass();
    assert_eq!(v["opened"], json!([k("runtimes", "cli agy help")]));
    assert_eq!(f.state()["runtimes"]["agy"]["version"], "agy 2.0.0");
    // Missing CLI (`--version` fails) -> `cli <name> absent`, kept version unchanged.
    f.cli_version.insert("claude".into(), broken("claude"));
    f.at(25);
    let v = f.pass();
    assert!(
        v["opened"]
            .as_array()
            .unwrap()
            .contains(&json!(k("runtimes", "cli claude absent")))
    );
    assert_eq!(f.state()["runtimes"]["claude"]["version"], "claude 1.0.0");
}

struct RunFake {
    t: PathBuf,
    env: Vec<(String, String)>,
    groups: BTreeMap<String, u32>,
    alive: BTreeSet<String>,
    launches: Vec<Vec<String>>,
}
impl RunFake {
    fn new() -> Self {
        let t = std::env::temp_dir().join(format!(
            "ap-watch-run-flags-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&t);
        for d in [
            "bin",
            "acc_claude",
            "acc_agy/.gemini/antigravity-cli",
            "cwd",
        ] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        std::fs::write(
            t.join("acc_agy/.gemini/antigravity-cli/antigravity-oauth-token"),
            "tok\n",
        )
        .unwrap();
        for (name, text) in [
            ("claude", include_str!("fixtures/watch/fake-claude.sh")),
            ("agy", include_str!("fixtures/watch/fake-agy.sh")),
        ] {
            // A stage that must read (R17 of run) ran a tool before its answer: the fake `claude`
            // calls `tool` after `init` for such a role, in the modes that answer.
            let init = r#"init() { printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"; }"#;
            let reads = r#"init() { printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"; case $ONT_ROLE in implementer|fixer) case $mode in limit1|limitok|limitrej|noout|other) ;; *) tool ;; esac ;; esac; }"#;
            let text = if name == "claude" {
                assert!(text.contains(init));
                text.replacen(init, reads, 1)
            } else {
                text.to_owned()
            };
            let fake = t.join("bin").join(name);
            std::fs::write(&fake, text).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(t.join("prompt.md"), "review this\n").unwrap();
        Self {
            t,
            env: vec![
                ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
                ("HOME".into(), "/root".into()),
                ("LANG".into(), "C.UTF-8".into()),
            ],
            groups: BTreeMap::new(),
            alive: BTreeSet::new(),
            launches: vec![],
        }
    }
    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_str().unwrap().to_owned()
    }
}
impl Drop for RunFake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.t);
    }
}
impl System for RunFake {
    fn call(&mut self, program: &str, args: &[String], _input: &Value, _ms: u64) -> Answer {
        if program == "env" {
            return failed("fatal: not a git repository\n");
        }
        // The probe of `limits` (`specs/ap/run-limits.md` R3).
        if program == "/usr/bin/bwrap" {
            return ok("bubblewrap 0.9.0\n");
        }
        assert_eq!(program, "systemctl", "{program} {args:?}");
        let unit = args.last().unwrap();
        match args[0].as_str() {
            "stop" => {
                if let Some(pgid) = self.groups.get(unit) {
                    let _ = Command::new("kill")
                        .args(["-KILL", "--", &format!("-{pgid}")])
                        .stderr(std::process::Stdio::null())
                        .status();
                }
                self.alive.remove(unit);
                ok("")
            }
            "is-active" if self.alive.contains(unit) => ok("active\n"),
            "is-active" => Ok(Reply {
                success: false,
                exit: Some(3),
                stdout: b"inactive\n".to_vec(),
                bytes: b"inactive\n".to_vec(),
            }),
            other => panic!("systemctl {other}"),
        }
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        self.launches.push(argv.to_vec());
        let pos = argv.iter().rposition(|a| a == "--").unwrap();
        let unit = argv[..pos]
            .iter()
            .find_map(|a| a.strip_prefix("--unit="))
            .unwrap()
            .to_owned();
        let child = Command::new(self.t.join("bin").join(&argv[pos + 1]))
            .args(&argv[pos + 2..])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(files[0].try_clone()?)
            .stdout(files[1].try_clone()?)
            .stderr(files[2].try_clone()?)
            .process_group(0)
            .spawn()?;
        self.groups.insert(unit.clone(), child.id());
        self.alive.insert(unit);
        Ok(child)
    }
    fn units(&self) -> bool {
        true
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
}

// spec: specs/ap/watch.md#R26
#[test]
fn r26_a_help_printed_on_standard_error_is_read() {
    // A CLI that prints its `--help` on standard error with exit 0 (the installed Antigravity CLI
    // does): the host's reply then carries the text in `bytes` with an empty `stdout`.
    fn on_stderr(text: &str) -> Answer {
        Ok(Reply {
            success: true,
            exit: Some(0),
            stdout: vec![],
            bytes: text.as_bytes().to_vec(),
        })
    }
    let mut f = F::quiet();
    let spec = RUNTIMES.iter().find(|r| r.name == "agy").unwrap();
    let help = spec
        .flags
        .iter()
        .map(|fl| format!("  {fl}  flag\n"))
        .collect::<String>();
    f.cli_version.insert("agy".into(), ok("agy 2.0.0\n"));
    f.cli_help
        .insert(("agy".into(), String::new()), on_stderr(&help));
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    assert_eq!(f.state()["runtimes"]["agy"]["version"], "agy 2.0.0");
}

// spec: specs/ap/watch.md#R26
#[test]
fn r26_runtimes_flag_lists_match_ap_run_stages() {
    let mut rf = RunFake::new();
    // Every stage holds `limits`: its scratch directory and, for an author, its worktree.
    let scratch = rf.p("scratch");
    let reader = json!({"scratch": scratch});
    let author = json!({"scratch": scratch, "write": [rf.p("cwd")]});
    let mut requests = vec![];
    for role in ["implementer", "fixer", "reviewer"] {
        requests.push(json!({
            "role": role,
            "runtime": "claude",
            "account": rf.p("acc_claude"),
            "model": "sonnet",
            "effort": "high",
            "cwd": rf.p("cwd"),
            "prompt": rf.p("prompt.md"),
            "out": rf.p(&format!("claude-{role}")),
            "limits": if role == "reviewer" { &reader } else { &author },
        }));
    }
    requests.push(json!({
        "role": "reviewer",
        "runtime": "claude",
        "account": rf.p("acc_claude"),
        "model": "sonnet",
        "effort": "high",
        "cwd": rf.p("cwd"),
        "prompt": rf.p("prompt.md"),
        "resume": {"record": rf.p("claude-reviewer.run.json")},
        "out": rf.p("claude-extra"),
        "limits": reader,
    }));
    requests.push(json!({
        "role": "reviewer",
        "runtime": "agy",
        "account": rf.p("acc_agy"),
        "model": "gemini-4-hydrogen-medium",
        "effort": "medium",
        "cwd": rf.p("cwd"),
        "prompt": rf.p("prompt.md"),
        "out": rf.p("agy-reviewer"),
        "limits": reader,
    }));
    requests.push(json!({
        "role": "reviewer",
        "runtime": "agy",
        "account": rf.p("acc_agy"),
        "model": "gemini-4-hydrogen-medium",
        "effort": "medium",
        "cwd": rf.p("cwd"),
        "prompt": rf.p("prompt.md"),
        "resume": {"record": rf.p("agy-reviewer.run.json")},
        "out": rf.p("agy-resume"),
        "limits": reader,
    }));
    for req in &requests {
        let (v, exit) = ap::run::execute(&mut rf, req).unwrap();
        assert_eq!(exit, 0, "{req}: {v}");
    }
    let mut seen_flags: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for argv in &rf.launches {
        let pos = argv.iter().rposition(|a| a == "--").unwrap();
        let cli = &argv[pos + 1];
        let rest = &argv[pos + 2..];
        let spec = RUNTIMES
            .iter()
            .find(|s| s.name == cli)
            .unwrap_or_else(|| panic!("unexpected cli {cli}"));
        let flags = seen_flags.entry(cli.clone()).or_default();
        for w in rest {
            if w.starts_with('-') {
                assert!(
                    spec.flags.contains(&w.as_str()),
                    "{cli}: composed flag {w} missing from RUNTIMES"
                );
                flags.insert(w.clone());
            }
        }
    }
    for spec in &RUNTIMES {
        let composed = seen_flags.get(spec.name).unwrap();
        for flag in spec.flags {
            assert!(
                composed.contains(*flag),
                "{}: RUNTIMES flag {flag} not in any composed vector",
                spec.name
            );
        }
    }
}

// spec: specs/ap/watch.md#R27
#[test]
fn r27_drift_inventory_validation_digests_absent_and_unreadable() {
    let mut f = F::quiet();
    let commit = installed();
    let commit = commit.as_str();
    let src_ok = "/invented/host/ok.conf";
    let src_drift = "/invented/host/drift.conf";
    let src_abs = "/invented/host/absent.conf";
    let src_bad_dest = "/invented/host/should-not-read-dest";
    let src_untracked = "/invented/host/should-not-read-untracked";
    let src_rel = "relative/source.conf";
    f.files.insert(src_ok.into(), b"same\n".to_vec());
    f.files
        .insert(src_drift.into(), b"SECRET_HOST_BYTES\n".to_vec());
    f.files.insert(src_bad_dest.into(), b"never-read".to_vec());
    f.files.insert(src_untracked.into(), b"never-read".to_vec());
    f.git_cat_file.insert(
        format!("{commit}:host/deployments/missing-blob.conf"),
        failed("fatal: Not a valid object name\n"),
    );
    let rows = json!([
        {"source": src_ok, "destination": "deployments/ok.conf", "sha256": sha("same\n")},
        {"source": src_drift, "destination": "deployments/drift.conf", "sha256": sha("expected\n")},
        {"source": src_abs, "destination": "deployments/absent.conf", "sha256": sha("expected\n")},
        {"source": src_bad_dest, "destination": "deployments/../escape.conf", "sha256": sha("x")},
        {"source": src_bad_dest, "destination": "/etc/abs.conf", "sha256": sha("x")},
        {"source": src_untracked, "destination": "deployments/missing-blob.conf", "sha256": sha("x")},
        {"source": src_rel, "destination": "deployments/rel-src.conf", "sha256": sha("x")}
    ]);
    f.git_show = ok(&rows.to_string());
    f.reset();
    let v = f.pass();
    let kd = k("drift", "deployments/drift.conf");
    let kd = {
        let _ = kd;
        k("drift", "drift deployments/drift.conf")
    };
    let ka = k("drift", "drift deployments/absent.conf absent");
    let ki1 = k("drift", "inventory deployments/../escape.conf");
    let ki2 = k("drift", "inventory /etc/abs.conf");
    let ki3 = k("drift", "inventory deployments/missing-blob.conf");
    let ki4 = k("drift", "inventory deployments/rel-src.conf");
    let mut opened: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    opened.sort();
    let mut want = vec![kd.clone(), ka.clone(), ki1, ki2, ki3, ki4];
    want.sort();
    assert_eq!(opened, want);
    assert_eq!(f.finding(&kd)["kind"], "drift");
    assert_eq!(f.finding(&kd)["severity"], "act");
    let ev = f.finding(&kd)["evidence"].as_str().unwrap();
    assert!(
        ev.contains(&sha("expected\n"))
            && ev.contains(&sha("SECRET_HOST_BYTES\n"))
            && ev.contains(commit),
        "{ev}"
    );
    assert!(!ev.contains("SECRET_HOST_BYTES"), "{ev}");
    assert_eq!(f.finding(&ka)["severity"], "act");
    // Invalid inventory rows never read host files.
    let reads = f.reads.borrow();
    assert!(
        !reads
            .iter()
            .any(|p| p == src_bad_dest || p == src_untracked || p == src_rel)
    );
    drop(reads);
    // Never runs git fetch or write commands.
    assert!(
        f.programs()
            .iter()
            .filter(|(p, _)| p == "git")
            .all(
                |(_, a)| ["rev-parse", "show", "cat-file", "ls-tree", "for-each-ref"]
                    .contains(&a[2].as_str())
            )
    );
    // Unreadable host file -> drift unreadable.
    f.git_show = ok(&json!([
        {"source": src_ok, "destination": "deployments/ok.conf", "sha256": sha("same\n")}
    ])
    .to_string());
    f.unreadable.insert(src_ok.into());
    f.at(5);
    assert_eq!(f.pass()["detectors"]["drift"]["state"], "unreadable");
    // Non-array inventory -> drift unreadable.
    f.unreadable.clear();
    f.git_show = ok("{\"not\": \"an array\"}");
    f.at(10);
    assert_eq!(f.pass()["detectors"]["drift"]["state"], "unreadable");
}

/// K's `host/etc/` in delivery's clone holds the policy file, and the host's copy has the same bytes
/// (R29).
fn ops(f: &mut F) {
    let policy = b"{\"version\": 1}\n".to_vec();
    f.etc.insert(
        "etc/agent-platform/policy.json".into(),
        ("100644".into(), "blob".into(), policy.clone()),
    );
    f.files
        .insert("/etc/agent-platform/policy.json".into(), policy);
}
fn opened(v: &Value) -> Vec<String> {
    let mut o: Vec<String> = serde_json::from_value(v["opened"].clone()).unwrap();
    o.sort();
    o
}
fn drift_state(v: &Value) -> &str {
    v["detectors"]["drift"]["state"].as_str().unwrap()
}

// spec: specs/ap/watch.md#R28
#[test]
fn r28_unit_files_of_the_installed_commit_are_compared() {
    let mut f = F::quiet();
    // The quiet host compares both unit files of the installed commit, read from delivery's clone.
    f.pass();
    let reads = f.reads.borrow().clone();
    for name in ["ap-watch.service", "ap-watch.timer"] {
        assert!(reads.contains(&format!("{UNIT_DIR}/{name}")), "{name}");
    }
    assert!(
        f.programs()
            .contains(&(INSTALLED_AP.into(), vec!["--version".into()]))
    );
    // A hand edit, an absent copy, and entries that are no unit file (a link, a README, a directory).
    f.files.insert(
        format!("{UNIT_DIR}/ap-watch.service"),
        b"SECRET_UNIT_BYTES\n".to_vec(),
    );
    f.files.remove(&format!("{UNIT_DIR}/ap-watch.timer"));
    for (name, mode, kind) in [
        ("link.timer", "120000", "blob"),
        ("README.md", "100644", "blob"),
        ("sub.service", "040000", "tree"),
        ("exec.service", "100755", "blob"),
    ] {
        f.deploy
            .insert(name.into(), (mode.into(), kind.into(), b"x\n".to_vec()));
    }
    f.reset();
    f.at(5);
    let v = f.pass();
    let changed = k("drift", "drift deploy/ap-watch.service");
    let absent = k("drift", "drift deploy/ap-watch.timer absent");
    let mut want = vec![changed.clone(), absent.clone()];
    want.sort();
    assert_eq!(opened(&v), want, "{v}");
    let found = f.finding(&changed);
    assert_eq!(
        (&found["kind"], &found["severity"]),
        (&json!("drift"), &json!("act"))
    );
    let ev = found["evidence"].as_str().unwrap();
    let theirs = String::from_utf8(f.deploy["ap-watch.service"].2.clone()).unwrap();
    assert_eq!(
        ev,
        format!(
            "expected {}, actual {}, commit {}",
            sha(&theirs),
            sha("SECRET_UNIT_BYTES\n"),
            installed()
        )
    );
    assert!(!found["summary"].as_str().unwrap().contains("SECRET"));
    let ev = f.finding(&absent)["evidence"].as_str().unwrap().to_owned();
    assert!(ev.contains("absent") && ev.contains(&installed()), "{ev}");
    // The entries that are no unit file are not read on the host.
    let reads = f.reads.borrow().clone();
    for name in ["link.timer", "README.md", "sub.service", "exec.service"] {
        assert!(!reads.contains(&format!("{UNIT_DIR}/{name}")), "{name}");
    }
    // The next pass that sees the copies equal again closes both.
    let bytes = f.deploy["ap-watch.service"].2.clone();
    f.files
        .insert(format!("{UNIT_DIR}/ap-watch.service"), bytes.clone());
    f.files.insert(
        format!("{UNIT_DIR}/ap-watch.timer"),
        f.deploy["ap-watch.timer"].2.clone(),
    );
    f.at(10);
    let v = f.pass_close2();
    let mut closed: Vec<String> = serde_json::from_value(v["closed"].clone()).unwrap();
    closed.sort();
    assert_eq!(closed, want);
}

// spec: specs/ap/watch.md#R28
// spec: specs/ap/watch.md#R34
#[test]
fn r28_each_cause_of_unreadable() {
    type Setup = fn(&mut F);
    let causes: [(&str, Setup); 6] = [
        ("no commit", |f| f.ap_version = ok("ap 0.1.0 unknown\n")),
        ("no version", |f| f.ap_version = failed("")),
        ("two words", |f| {
            f.ap_version = ok(&format!("ap {}\n", installed()))
        }),
        ("ls-tree", |f| {
            f.git_fails.insert(format!("{DELIVER_CLONE} ls-tree"));
        }),
        ("show", |f| {
            f.git_fails.insert(format!("{DELIVER_CLONE} show"));
        }),
        ("host file", |f| {
            f.unreadable.insert(format!("{UNIT_DIR}/ap-watch.timer"));
        }),
    ];
    for (what, setup) in causes {
        let mut f = F::quiet();
        setup(&mut f);
        f.at(5);
        let v = f.pass();
        assert_eq!(drift_state(&v), "unreadable", "{what}: {v}");
        assert_eq!(opened(&v), [k("drift", "unreadable")], "{what}");
        // Without K no source of `drift` is read (R34).
        if ["no commit", "no version", "two words"].contains(&what) {
            assert!(f.programs().iter().all(|(p, _)| p != "git"), "{what}");
        }
    }
}

// spec: specs/ap/watch.md#R29
// spec: specs/ap/watch.md#R35
#[test]
fn r29_files_of_etc_at_the_fetched_tip_are_compared() {
    let mut f = F::quiet();
    ops(&mut f);
    f.at(5);
    let v = f.pass();
    assert_eq!(opened(&v), Vec::<String>::new(), "{v}");
    assert!(
        f.reads
            .borrow()
            .contains(&"/etc/agent-platform/policy.json".to_owned())
    );
    // A hand edit of the policy, a file of the tip absent on the host, and entries the watch does
    // not compare: a link, a submodule, a path with a space or a `..`-like component.
    f.files.insert(
        "/etc/agent-platform/policy.json".into(),
        b"{\"SECRET_POLICY\": 2}\n".to_vec(),
    );
    f.etc.insert(
        "etc/agent-platform/extra.conf".into(),
        ("100755".into(), "blob".into(), b"extra\n".to_vec()),
    );
    for (path, mode, kind) in [
        ("etc/link.conf", "120000", "blob"),
        ("etc/module", "160000", "commit"),
        ("etc/a b.conf", "100644", "blob"),
        ("etc/x/../y", "100644", "blob"),
    ] {
        f.etc
            .insert(path.into(), (mode.into(), kind.into(), b"y\n".to_vec()));
        f.files.insert(format!("/{path}"), b"never read\n".to_vec());
    }
    f.reset();
    f.at(10);
    let v = f.pass();
    let changed = k("drift", "drift etc/agent-platform/policy.json");
    let absent = k("drift", "drift etc/agent-platform/extra.conf absent");
    let mut want = vec![changed.clone(), absent];
    for path in ["etc/link.conf", "etc/module", "etc/a b.conf", "etc/x/../y"] {
        want.push(k("drift", &format!("inventory {path}")));
    }
    want.sort();
    assert_eq!(opened(&v), want, "{v}");
    let found = f.finding(&changed);
    assert_eq!(
        (&found["kind"], &found["severity"]),
        (&json!("drift"), &json!("act"))
    );
    let ev = found["evidence"].as_str().unwrap();
    assert_eq!(
        ev,
        format!(
            "expected {}, actual {}, commit {}",
            sha("{\"version\": 1}\n"),
            sha("{\"SECRET_POLICY\": 2}\n"),
            installed()
        )
    );
    for finding in f.findings.values() {
        let text = finding.to_string();
        assert!(
            !text.contains("SECRET_POLICY") && !text.contains("never read"),
            "{text}"
        );
    }
    let reads = f.reads.borrow().clone();
    for path in ["etc/link.conf", "etc/module", "etc/a b.conf", "etc/x/../y"] {
        assert!(!reads.contains(&format!("/{path}")), "{path}");
    }
}

// spec: specs/ap/watch.md#R29
// spec: specs/ap/watch.md#R36
#[test]
fn r29_a_commit_without_host_etc_compares_nothing() {
    // K holds no file under `host/etc/`: one listing, no `show`, no host file of `/etc/` read.
    let mut f = F::quiet();
    f.files
        .insert("/etc/agent-platform/policy.json".into(), b"{}\n".to_vec());
    f.at(5);
    let v = f.pass();
    assert_eq!((drift_state(&v), opened(&v)), ("ok", vec![]), "{v}");
    assert!(
        !f.reads
            .borrow()
            .contains(&"/etc/agent-platform/policy.json".to_owned())
    );
    let listed: Vec<Vec<String>> = f
        .programs()
        .into_iter()
        .filter(|(p, a)| p == "git" && a.iter().any(|x| x.contains("host/etc/")))
        .map(|(_, a)| a[2..].to_vec())
        .collect();
    assert_eq!(
        listed,
        [vec![
            "ls-tree".to_owned(),
            "-r".into(),
            "-z".into(),
            installed(),
            "host/etc/".into()
        ]]
    );
}

// spec: specs/ap/watch.md#R29
#[test]
fn r29_each_cause_of_unreadable() {
    type Setup = fn(&mut F);
    let causes: [(&str, Setup); 3] = [
        ("ls-tree", |f| {
            f.git_fails.insert(format!(
                "{DELIVER_CLONE} ls-tree -r -z {} host/etc/",
                installed()
            ));
        }),
        ("show", |f| {
            f.git_fails
                .insert(format!("{DELIVER_CLONE} show {}:host/etc/", installed()));
        }),
        ("host file", |f| {
            f.unreadable
                .insert("/etc/agent-platform/policy.json".into());
        }),
    ];
    for (what, setup) in causes {
        let mut f = F::quiet();
        ops(&mut f);
        setup(&mut f);
        f.at(5);
        let v = f.pass();
        assert_eq!(drift_state(&v), "unreadable", "{what}: {v}");
        assert_eq!(opened(&v), [k("drift", "unreadable")], "{what}");
    }
}

// spec: specs/ap/watch.md#R28
// spec: specs/ap/watch.md#R29
// spec: specs/ap/watch.md#R34
#[test]
fn r28_r29_the_clones_are_those_of_the_host_s_request() {
    let request: Value =
        serde_json::from_str(include_str!("../../../deploy/deliver.json")).unwrap();
    let state = request["state"].as_str().unwrap();
    let clone = |repository: &Value| {
        let name = repository.as_str().unwrap().split_once('/').unwrap().1;
        format!("{state}/{name}")
    };
    assert_eq!(clone(&request["repository"]), DELIVER_CLONE);
    // The configuration files are this repository's own `host/`, read from the same clone (R34).
    assert_eq!(request["etc"]["repository"], request["repository"]);
    assert_eq!(HOST_TREE, "host/");
    assert_eq!(INSTALLED_AP, "/usr/local/bin/ap");
    assert_eq!(UNIT_DIR, "/etc/systemd/system");
}

// ---- pc down (R30).

fn pc_policy(f: &mut F) {
    set_policy(
        f,
        json!({"hosts": {"pc": {"ssh": "agent@ap-checks", "work": "/invented/work", "busy_load": 0.5}}}),
    );
}
/// A line of the checks log ending at `end`, with the members R30 must never repeat planted.
fn checks_line(end: u64, host: &str, reason: Value) -> String {
    json!({"start": utc(end - 5), "end": utc(end), "seconds": 5.0, "host": host, "reason": reason,
        "dir": "/planted/dir-7", "repository": "planted-owner/planted-repo", "head": "c".repeat(40),
        "command": ["planted-command", "--flag"], "exit": 0, "pc_cpus": 8, "pc_load": 0.1,
        "pc_available_mb": 4096})
    .to_string()
}
/// A line of the door's record arriving at `at` and closed `ms` milliseconds later.
fn door_line(at: u64, ms: u64, verb: Value, exit: Value, reason: Value) -> String {
    json!({"at": utc(at), "run": "/planted/run-9.run.json", "role": "planted-role", "verb": verb,
        "name": "planted-name", "ms": ms, "exit": exit, "reason": reason})
    .to_string()
}
fn put(f: &mut F, path: &str, lines: &[String]) {
    f.files
        .insert(path.into(), format!("{}\n", lines.join("\n")).into_bytes());
}
fn pc_key() -> String {
    k("host", "pc down")
}

// spec: specs/ap/watch.md#R58
// spec: specs/ap/watch.md#R7
#[test]
fn r58_more_than_two_checks_without_a_worker_in_24_hours_open_one_finding() {
    let key = k("host", "check fallback");
    let day = 86_400;
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(20);
    let now = f.now();
    let local = |ago: u64, reason: &str| checks_line(now - ago, "local", json!(reason));
    // Two in 24 hours, an older one, and calls that are no fallback: a hold, a declared skip, a call
    // that asked for this host, a host without a PC, and calls a worker ran.
    let mut lines = vec![
        local(day + 60, "pc_engine_differs"),
        local(7_200, "pc_engine_differs"),
        local(6_000, "pc_held"),
        local(5_900, "skip_rows_owed"),
        local(5_800, "here_asked"),
        local(5_700, "no_pc_in_policy"),
        local(3_600, "cloud_busy"),
        checks_line(now - 60, "cloud", json!("pc_queue_timeout")),
        checks_line(now - 30, "pc", Value::Null),
    ];
    put(&mut f, CHECKS_LOG, &lines);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    lines.insert(7, local(1_800, "pc_engine_differs"));
    put(&mut f, CHECKS_LOG, &lines);
    let v = f.pass();
    assert_eq!(v["opened"], json!([key]), "{v}");
    let o = f.finding(&key);
    assert_eq!(o["severity"], "act", "{o}");
    assert_eq!(
        o["evidence"],
        format!(
            "3 in 24 hours: cloud_busy 1, pc_engine_differs 2; the newest at {}",
            utc(now - 1_800)
        )
    );
    // It closes when the day holds two again.
    lines.remove(1);
    put(&mut f, CHECKS_LOG, &lines);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([key]), "{v}");
}

// spec: specs/ap/watch.md#R58
#[test]
fn r58_checks_that_did_not_run_count_and_are_not_said_to_have_run_here() {
    let key = k("host", "check fallback");
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(20);
    let now = f.now();
    // The rows of `specs/ap/check.md` R47: a call of its own (exit 75) and a stage's report (exit null).
    let row = |ago: u64, reason: &str, stage: bool| {
        let mut v: Value =
            serde_json::from_str(&checks_line(now - ago, "not_run", json!(reason))).unwrap();
        v["exit"] = json!(75);
        if stage {
            v["exit"] = Value::Null;
            v["reported_by"] = json!("stage");
        }
        v.to_string()
    };
    // Two without a worker; a hold, a refusal of the door and a skip row past its time are none.
    let mut lines = vec![
        row(7_200, "pc_queue_timeout", false),
        row(7_100, "pc_held", false),
        row(7_000, "door_refused", true),
        row(6_900, "skip_rows_owed", true),
        row(6_800, "pc_queue_timeout", true),
    ];
    put(&mut f, CHECKS_LOG, &lines);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    lines.push(row(6_000, "cloud_unreachable", false));
    put(&mut f, CHECKS_LOG, &lines);
    let v = f.pass();
    assert_eq!(v["opened"], json!([key]), "{v}");
    let o = f.finding(&key);
    let summary = o["summary"].as_str().unwrap();
    assert!(summary.contains("no worker took"), "{summary}");
    assert!(!summary.contains("this host ran"), "{summary}");
    assert_eq!(
        o["evidence"],
        format!(
            "3 in 24 hours: cloud_unreachable 1, pc_queue_timeout 2; the newest at {}",
            utc(now - 6_000)
        )
    );
}

// spec: specs/ap/watch.md#R30
#[test]
fn r30_an_unreachable_check_opens_pc_down_and_a_newer_one_on_the_pc_closes_it() {
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(15);
    let now = f.now();
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now - 600, "local", json!("pc_unreachable"))],
    );
    let v = f.pass();
    assert_eq!(v["opened"], json!([pc_key()]), "{v}");
    assert_eq!(
        v["detectors"]["host"],
        json!({"state": "ok", "signals": 1, "busy": null})
    );
    let o = f.finding(&pc_key());
    assert_eq!(o["severity"], "act");
    assert_eq!(o["kind"], "incident");
    assert_eq!(o["detector"], "watch:host");
    let summary = o["summary"].as_str().unwrap();
    assert!(summary.starts_with("pc down: "), "{summary}");
    assert!(summary.contains("`Start-ScheduledTask -TaskName ap-checks-keepalive`"));
    assert!(summary.contains("`tailscale ping ap-checks`"), "{summary}");
    assert_eq!(
        o["evidence"],
        format!(
            "checks.jsonl at {}: host local, reason pc_unreachable",
            utc(now - 600)
        )
    );
    // Nothing of it is kept in state.json.
    let state = f.state();
    let host = state["host"].as_object().unwrap();
    assert!(host.keys().all(|m| !m.contains("pc")), "{host:?}");
    // The same reading seen again within the hour records nothing.
    f.at(20);
    f.reset();
    let v = f.pass();
    assert_eq!(v["opened"], json!([]));
    assert_eq!(f.actions(), vec![]);
    // A newer line on the PC closes it at the next pass.
    f.at(25);
    let now = f.now();
    let lines = [
        checks_line(now - 600, "local", json!("pc_unreachable")),
        checks_line(now - 60, "pc", Value::Null),
    ];
    put(&mut f, CHECKS_LOG, &lines);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([pc_key()]), "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "closed");
}

// spec: specs/ap/watch.md#R30
#[test]
fn r30_a_door_check_that_fell_back_is_a_reading_and_a_door_fn_is_not() {
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(30);
    let now = f.now();
    let old_pc = checks_line(now - 1_200, "pc", Value::Null);
    put(&mut f, CHECKS_LOG, &[old_pc]);
    // `fn` lines (even with a `pc_lost` reason) and a check that went elsewhere are no reading.
    let lines = [
        door_line(now - 300, 1_000, json!("fn"), Value::Null, json!("pc_lost")),
        door_line(now - 200, 1_000, Value::Null, Value::Null, json!("pc_lost")),
        door_line(now - 100, 1_000, json!("check"), Value::Null, json!("here")),
        door_line(
            now - 90,
            1_000,
            json!("check"),
            Value::Null,
            json!("client_gone"),
        ),
    ];
    put(&mut f, DOOR_LOG, &lines);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    // A `check` line with `pc_lost` newer than the checks-log line on the PC opens it.
    let mut lines = lines.to_vec();
    lines.push(door_line(
        now - 900,
        60_000,
        json!("check"),
        Value::Null,
        json!("pc_lost"),
    ));
    put(&mut f, DOOR_LOG, &lines);
    f.at(31);
    let v = f.pass();
    assert_eq!(v["opened"], json!([pc_key()]), "{v}");
    // The time of a door line is its arrival plus the whole seconds of `ms`: 900 - 60 = 840 s old.
    assert_eq!(
        f.finding(&pc_key())["evidence"],
        format!("door.jsonl at {}: reason pc_lost", utc(now - 840))
    );
    // At an equal time `reached` wins: the checks line on the PC ends at the door line's time.
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now - 840, "pc", Value::Null)],
    );
    f.at(32);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([pc_key()]), "{v}");
    // A door line with an integer exit reached the PC; a later one that ran on it closes as well.
    lines.push(door_line(
        now + 60,
        2_999,
        json!("check"),
        json!(1),
        Value::Null,
    ));
    put(&mut f, DOOR_LOG, &lines);
    put(&mut f, CHECKS_LOG, &[]);
    f.at(33);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "closed");
}

// spec: specs/ap/watch.md#R30
#[test]
fn r30_a_row_a_stage_reported_is_no_reading_and_its_door_line_is_one() {
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(40);
    let now = f.now();
    // The door's row of a call the stage ran here after `pc_unreachable`, and the door's lines of it.
    let mut reported: Value =
        serde_json::from_str(&checks_line(now - 100, "local", json!("pc_unreachable"))).unwrap();
    reported["reported_by"] = json!("stage");
    reported["run"] = json!("/planted/run-9.run.json");
    reported["lock_wait_seconds"] = json!(0.5);
    put(&mut f, CHECKS_LOG, &[reported.to_string()]);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    // Neither a `checked` line, nor a check refused `reason_required`, nor one closed
    // `no_pc_in_policy` is a reading; the `check` line of the call is the one.
    let mut lines = vec![
        door_line(now - 100, 1_000, json!("checked"), json!(0), Value::Null),
        door_line(
            now - 90,
            10,
            json!("check"),
            Value::Null,
            json!("reason_required"),
        ),
        door_line(
            now - 80,
            10,
            json!("check"),
            Value::Null,
            json!("no_pc_in_policy"),
        ),
    ];
    put(&mut f, DOOR_LOG, &lines);
    f.at(41);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    lines.push(door_line(
        now - 101,
        1_000,
        json!("check"),
        Value::Null,
        json!("pc_unreachable"),
    ));
    put(&mut f, DOOR_LOG, &lines);
    f.at(42);
    let v = f.pass();
    assert_eq!(v["opened"], json!([pc_key()]), "{v}");
    assert_eq!(
        f.finding(&pc_key())["evidence"],
        format!("door.jsonl at {}: reason pc_unreachable", utc(now - 100))
    );
}

// spec: specs/ap/watch.md#R30
// spec: specs/ap/watch.md#R7
#[test]
fn r30_without_a_reading_of_the_last_60_minutes_an_open_pc_down_is_neither_seen_nor_closed() {
    assert_eq!(family("host", "pc down: x").as_deref(), Some("pc down"));
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(70);
    let now = f.now();
    let open = stored(
        "host",
        "pc down: the local PC took no check",
        "act",
        "open",
        now - 7_200,
    );
    f.plant(&pc_key(), open);
    f.reset();
    // No record at all.
    let v = f.pass();
    assert_eq!(
        v["detectors"]["host"],
        json!({"state": "ok", "signals": 0, "busy": null})
    );
    assert_eq!(f.actions(), vec![], "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "open");
    // Only a reading 61 minutes old, among lines that are no reading (garbage included).
    let lines = [
        "not json".to_owned(),
        "[1,2]".to_owned(),
        json!({"end": "yesterday", "host": "pc"}).to_string(),
        checks_line(now - 3_660, "local", json!("pc_unreachable")),
        door_line(now - 3_700, 0, json!("check"), json!(0), Value::Null),
    ];
    put(&mut f, CHECKS_LOG, &lines);
    f.at(71);
    let v = f.pass();
    assert_eq!(f.actions(), vec![], "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "open");
    // A reading exactly 60 minutes old counts, and a later one than the pass counts too.
    f.at(70);
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now - 3_600, "local", json!("pc_lost"))],
    );
    let v = f.pass();
    assert_eq!(v["seen"], json!([pc_key()]), "{v}");
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now + 90, "pc", Value::Null)],
    );
    f.at(71);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([pc_key()]), "{v}");
}

// spec: specs/ap/watch.md#R30
// spec: specs/ap/watch.md#R7
#[test]
fn r30_a_policy_without_the_pc_closes_it_and_no_policy_or_a_malformed_one_leaves_it_open() {
    let mut f = F::quiet();
    f.at(10);
    let now = f.now();
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now - 60, "local", json!("pc_unreachable"))],
    );
    put(
        &mut f,
        DOOR_LOG,
        &[door_line(
            now - 60,
            0,
            json!("check"),
            Value::Null,
            json!("pc_lost"),
        )],
    );
    let open = stored(
        "host",
        "pc down: the local PC took no check",
        "act",
        "open",
        now - 7_200,
    );
    f.plant(&pc_key(), open);
    f.reset();
    // No policy file: unknown, `host` reads, nothing is changed and no record is read.
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
    assert_eq!(f.actions(), vec![]);
    // A policy that does not parse: the same.
    f.policy = Some(PathBuf::from("/invented/policy.json"));
    f.files
        .insert("/invented/policy.json".into(), b"{not json".to_vec());
    f.at(11);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
    assert!(f.actions().iter().all(|(_, key)| key != &pc_key()));
    assert_eq!(f.finding(&pc_key())["state"], "open");
    // A policy without `hosts.pc` (or whose `hosts.pc` is no object): known, no signal, closed.
    for policy in [
        json!({}),
        json!({"hosts": {}}),
        json!({"hosts": {"pc": null}}),
    ] {
        set_policy(&mut f, policy);
        f.plant(
            &pc_key(),
            stored(
                "host",
                "pc down: the local PC took no check",
                "act",
                "open",
                now - 7_200,
            ),
        );
        f.reset();
        f.at(12);
        let v = f.pass_close2();
        assert!(
            v["closed"].as_array().unwrap().contains(&json!(pc_key())),
            "{v}"
        );
        let reads = f.reads.borrow();
        assert!(
            !reads.iter().any(|p| p == CHECKS_LOG || p == DOOR_LOG),
            "{reads:?}"
        );
    }
    // Each pass in pass_close2 reads the policy file once (2 passes = 2 reads).
    let reads = f.reads.borrow();
    assert_eq!(
        reads
            .iter()
            .filter(|p| *p == "/invented/policy.json")
            .count(),
        2
    );
}

// spec: specs/ap/watch.md#R30
#[test]
fn r30_a_busy_pc_that_answered_gives_no_signal_and_closes_an_open_finding() {
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(20);
    let now = f.now();
    for reason in ["pc_busy", "pc_memory_low", "pc_engine_differs"] {
        let lines = [
            checks_line(now - 600, "local", json!("pc_unreachable")),
            checks_line(now - 300, "local", json!(reason)),
        ];
        put(&mut f, CHECKS_LOG, &lines);
        let v = f.pass();
        assert_eq!(v["opened"], json!([]), "{reason}: {v}");
    }
    let door = [
        door_line(now - 600, 0, json!("check"), Value::Null, json!("pc_lost")),
        door_line(now - 300, 0, json!("check"), Value::Null, json!("pc_busy")),
    ];
    put(&mut f, CHECKS_LOG, &[]);
    put(&mut f, DOOR_LOG, &door);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    f.plant(
        &pc_key(),
        stored(
            "host",
            "pc down: the local PC took no check",
            "act",
            "open",
            now - 7_200,
        ),
    );
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([pc_key()]), "{v}");
}

// spec: specs/ap/watch.md#R30
#[test]
fn r30_the_evidence_holds_no_byte_of_a_planted_dir_command_or_repository() {
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(20);
    let now = f.now();
    for (path, lines) in [
        (
            CHECKS_LOG,
            vec![checks_line(now - 60, "local", json!("pc_lost"))],
        ),
        (
            DOOR_LOG,
            vec![door_line(
                now - 60,
                0,
                json!("check"),
                Value::Null,
                json!("pc_lost"),
            )],
        ),
    ] {
        f.files.remove(CHECKS_LOG);
        f.files.remove(DOOR_LOG);
        put(&mut f, path, &lines);
        let v = f.pass();
        assert_eq!(f.finding(&pc_key())["state"], "open", "{v}");
        let o = f.finding(&pc_key());
        let text = format!("{} {}", o["summary"], o["evidence"]);
        for planted in [
            "/planted", "planted-", "run-9", "cccccccc", "--flag", "pc_cpus", "pc_load", "4096",
        ] {
            assert!(!text.contains(planted), "{planted} in {text}");
        }
        f.findings.clear();
        f.reset();
    }
}

// spec: specs/ap/watch.md#R30
#[test]
fn r30_a_record_that_exists_and_cannot_be_read_makes_host_unreadable() {
    for path in [CHECKS_LOG, DOOR_LOG] {
        let mut f = F::quiet();
        pc_policy(&mut f);
        f.at(20);
        let now = f.now();
        put(
            &mut f,
            path,
            &[checks_line(now - 60, "local", json!("pc_unreachable"))],
        );
        f.unreadable.insert(path.into());
        f.plant(
            &pc_key(),
            stored(
                "host",
                "pc down: the local PC took no check",
                "act",
                "open",
                now - 7_200,
            ),
        );
        let v = f.pass();
        assert_eq!(v["detectors"]["host"]["state"], "unreadable", "{path}: {v}");
        assert!(v["closed"].as_array().unwrap().is_empty(), "{v}");
        assert!(f.finding(&k("host", "unreadable"))["summary"].is_string());
        assert_eq!(f.finding(&pc_key())["state"], "open");
    }
    // A record that does not exist adds nothing and is no cause of `unreadable`.
    let mut f = F::quiet();
    pc_policy(&mut f);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
}

// ---- PC checks account ont drift (R33).

fn apcheck_policy(f: &mut F) {
    set_policy(
        f,
        json!({"hosts": {"pc": {"ssh": "apcheck@ap-checks", "work": "/invented/work", "busy_load": 0.5}}}),
    );
}

// spec: specs/ap/watch.md#R33
// spec: specs/ap/watch.md#R19
#[test]
fn r33_pc_ont_drift_detects_absent_and_altered_and_skips_offline_or_unconfigured() {
    // 1. Without policy, with unparsable policy, or with non-apcheck ssh: skipped silently, no tailscale.
    let mut f = F::quiet();
    f.pc_ssh = Ok((0, "ABSENT\n".into()));
    let v = f.pass();
    assert_eq!((drift_state(&v), opened(&v)), ("ok", vec![]));
    assert!(!f.programs().iter().any(|(p, _)| p == "tailscale"));

    pc_policy(&mut f); // agent@ap-checks (not apcheck@)
    f.reset();
    f.at(5);
    let v = f.pass();
    assert_eq!((drift_state(&v), opened(&v)), ("ok", vec![]));
    assert!(!f.programs().iter().any(|(p, _)| p == "tailscale"));

    // 2. Valid apcheck@ policy with matching SHA-256 -> no drift signal, reads deploy/deliver.json
    //    pc.bin, passes only TAILSCALE_ENV, and reads the policy file only once per pass (R30).
    let mut f = F::quiet();
    apcheck_policy(&mut f);
    f.extra_env = vec![
        ("LANG".into(), "C.UTF-8".into()),
        ("SSH_AUTH_SOCK".into(), "/tmp/agent.sock".into()),
    ];
    let custom_bin = "/home/apcheck/custom/ont";
    f.deploy.insert(
        "deliver.json".into(),
        (
            "100644".into(),
            "blob".into(),
            json!({"pc": {"host": "pc", "ssh": "apcheck@ap-checks", "bin": custom_bin}})
                .to_string()
                .into_bytes(),
        ),
    );
    f.pc_ssh = Ok((0, format!("{}\n", sha("ont-binary\n"))));
    f.reset();
    f.at(5);
    let v = f.pass();
    assert_eq!((drift_state(&v), opened(&v)), ("ok", vec![]), "{v}");
    let policy_reads = f
        .reads
        .borrow()
        .iter()
        .filter(|p| p.as_str() == "/invented/policy.json")
        .count();
    assert_eq!(policy_reads, 1, "policy must be read once per pass");
    let ts_call = f
        .calls
        .borrow()
        .iter()
        .find(|(p, _, _)| p == "tailscale")
        .unwrap()
        .clone();
    assert_eq!(ts_call.1[0], "ssh");
    assert_eq!(ts_call.1[1], "apcheck@ap-checks");
    assert!(ts_call.1[2].contains(custom_bin), "{}", ts_call.1[2]);
    let mut env_keys: Vec<&str> = ts_call.2["env"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    env_keys.sort();
    assert_eq!(env_keys, ["HOME", "LOGNAME", "PATH", "USER"]);

    // 3. Fallback to DEFAULT_PC_ONT when deploy/deliver.json is absent; remote ABSENT -> opens
    //    `drift pc ont absent`.
    let mut f = F::quiet();
    apcheck_policy(&mut f);
    f.pc_ssh = Ok((0, "ABSENT\n".into()));
    f.at(5);
    let v = f.pass();
    let ka = k("drift", "drift pc ont absent");
    assert_eq!(
        (drift_state(&v), opened(&v)),
        ("ok", vec![ka.clone()]),
        "{v}"
    );
    let found = f.finding(&ka);
    assert_eq!(
        (&found["kind"], &found["severity"]),
        (&json!("drift"), &json!("act"))
    );
    assert_eq!(
        found["evidence"],
        format!(
            "expected {}, absent, commit {}",
            sha("ont-binary\n"),
            installed()
        )
    );
    assert!(
        f.calls
            .borrow()
            .iter()
            .any(|(p, a, _)| p == "tailscale" && a[2].contains(DEFAULT_PC_ONT))
    );

    // 4. Remote tampered digest -> opens `drift pc ont`, closes `drift pc ont absent`.
    let bad_sha = sha("tampered-ont\n");
    f.pc_ssh = Ok((0, format!("{bad_sha}\n")));
    f.at(10);
    let v1 = f.pass();
    let kd = k("drift", "drift pc ont");
    assert_eq!(opened(&v1), vec![kd.clone()], "{v1}");
    assert_eq!(v1["closed"], json!([]));
    let v = f.pass();
    assert_eq!(v["closed"], json!([ka]), "{v}");
    let found = f.finding(&kd);
    assert_eq!(
        found["evidence"],
        format!(
            "expected {}, actual {}, commit {}",
            sha("ont-binary\n"),
            bad_sha,
            installed()
        )
    );

    // 5. Next pass with matching digest closes `drift pc ont`.
    f.pc_ssh = Ok((0, format!("{}\n", sha("ont-binary\n"))));
    f.at(15);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kd]), "{v}");

    // 6. PC offline (non-zero exit or 15 s timeout) emits NO drift signal.
    let mut f = F::quiet();
    apcheck_policy(&mut f);
    f.pc_ssh = Ok((255, String::new()));
    f.at(5);
    let v = f.pass();
    assert_eq!((drift_state(&v), opened(&v)), ("ok", vec![]), "{v}");

    let mut f = F::quiet();
    apcheck_policy(&mut f);
    f.pc_ssh = Err(());
    f.advance_on_pause = Duration::from_secs(20);
    f.at(5);
    let v = f.pass();
    assert_eq!((drift_state(&v), opened(&v)), ("ok", vec![]), "{v}");

    // 7. An already-open `drift pc ont` finding is preserved (not falsely closed) when the PC goes
    //    offline, and closes only when the PC reconnects with a matching digest.
    let mut f = F::quiet();
    apcheck_policy(&mut f);
    f.pc_ssh = Ok((0, format!("{bad_sha}\n")));
    f.at(5);
    let v = f.pass();
    assert_eq!(opened(&v), vec![kd.clone()], "{v}");
    f.pc_ssh = Ok((255, String::new()));
    f.at(10);
    let v = f.pass();
    assert_eq!(
        v["closed"],
        json!([]),
        "offline PC must not close drift pc ont: {v}"
    );
    assert_eq!(f.finding(&kd)["state"], "open");
    f.pc_ssh = Ok((0, format!("{}\n", sha("ont-binary\n"))));
    f.at(15);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kd]), "{v}");
}

// spec: specs/ap/watch.md#R7
// spec: specs/ap/watch.md#R10
#[test]
fn r10_delivery_pc_sync_blocked_opens_escalates_preserves_on_unreachable_and_closes() {
    let mut f = F::quiet();

    // 1. Blocked PC sync (`not_accepted` / `local_attempt_missing_review`) opens an `act` finding.
    f.deliver.as_mut().unwrap()["pc"] = json!({
        "host": "pc",
        "target": "/home/apcheck/.cargo/bin/ont",
        "from": "1111111111111111111111111111111111111111",
        "to": "1111111111111111111111111111111111111111",
        "sha256": null,
        "install": null,
        "result": "not_accepted",
        "code": "local_attempt_missing_review",
    });
    f.at(5);
    let v = f.pass();
    let kp = k(
        "delivery",
        "pc pc not_accepted local_attempt_missing_review",
    );
    assert_eq!(opened(&v), vec![kp.clone()], "{v}");
    let found = f.finding(&kp);
    assert_eq!(found["severity"], "act");
    assert!(
        found["evidence"]
            .as_str()
            .unwrap()
            .contains("code local_attempt_missing_review"),
        "{found}"
    );

    // 2. Transient PC offline (`unreachable`) preserves the open finding and does not close it.
    f.deliver.as_mut().unwrap()["pc"] = json!({
        "host": "pc",
        "target": "/home/apcheck/.cargo/bin/ont",
        "from": null,
        "to": null,
        "sha256": null,
        "install": null,
        "result": "unreachable",
        "code": "pc_unreachable",
    });
    f.at(35);
    let v = f.pass();
    assert_eq!(
        v["closed"],
        json!([]),
        "unreachable must keep pc finding open: {v}"
    );
    assert_eq!(f.finding(&kp)["state"], "open");

    // 3. Same blocked PC sync persisting > 60 min escalates to `urgent`.
    f.deliver.as_mut().unwrap()["pc"] = json!({
        "host": "pc",
        "target": "/home/apcheck/.cargo/bin/ont",
        "from": "1111111111111111111111111111111111111111",
        "to": "1111111111111111111111111111111111111111",
        "sha256": null,
        "install": null,
        "result": "not_accepted",
        "code": "local_attempt_missing_review",
    });
    f.at(70);
    let v = f.pass();
    assert_eq!(v["seen"], json!([kp]), "{v}");
    assert_eq!(f.finding(&kp)["severity"], "urgent");

    // 4. Sync succeeds (`installed`) -> closes the finding automatically.
    f.deliver.as_mut().unwrap()["pc"] = json!({
        "host": "pc",
        "target": "/home/apcheck/.cargo/bin/ont",
        "from": "1111111111111111111111111111111111111111",
        "to": "2222222222222222222222222222222222222222",
        "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "install": null,
        "result": "installed",
        "code": null,
    });
    f.at(75);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kp]), "{v}");
}

// spec: specs/ap/watch.md#R25
#[test]
fn ap_workspace_root_parametrizes_github_checks_paths() {
    let mut f = F::quiet();
    set_policy(
        &mut f,
        json!({"repositories": {"park-kyungchan/lifecycle-platform": {}}}),
    );
    f.extra_env
        .push(("AP_WORKSPACE_ROOT".into(), "/srv/custom-workspace".into()));
    let custom_repos =
        "/srv/custom-workspace/platforms/lifecycle-platform/github/repositories.json";
    let custom_apply = "/srv/custom-workspace/platforms/lifecycle-platform/github/apply";
    f.files.insert(
        custom_repos.into(),
        json!({"repositories": [{"repository": "park-kyungchan/lifecycle-platform", "vulnerability_alerts": false}]})
            .to_string()
            .into_bytes(),
    );
    let (_, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0);
    let saw_apply = f.calls.borrow().iter().any(|(prog, args, _)| {
        prog == "python3"
            && args.iter().any(|a| a == custom_apply)
            && args.iter().any(|a| a == custom_repos)
    });
    assert!(
        saw_apply,
        "expected watch --read-settings to use AP_WORKSPACE_ROOT: {:?}",
        f.calls.borrow()
    );
    f.reset();
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert!(
        f.reads.borrow().iter().any(|p| p == custom_repos),
        "expected watch pass to read custom repos: {:?}",
        f.reads.borrow()
    );
}

fn rate_limit_200(header_line: Option<&str>) -> Answer {
    let mut text = String::from("HTTP/2.0 200 OK\r\nContent-Type: application/json\r\n");
    if let Some(h) = header_line {
        text.push_str(h);
        text.push_str("\r\n");
    }
    text.push_str("\r\n{\"resources\":{\"core\":{\"remaining\":4999}}}\n");
    ok(&text)
}

fn stage_token_policy(f: &mut F, entries: Value) {
    set_policy(
        f,
        json!({
            "repositories": {},
            "units": {
                "github": {
                    "stage_tokens": entries
                }
            }
        }),
    );
}

// spec: specs/ap/watch.md#R37
#[test]
fn token_expiry_healthy_over_14_days_emits_no_signal() {
    // Direct parser checks for both RFC3339 and GitHub UTC formats.
    assert_eq!(
        parse_token_expiry("2026-12-10 00:00:00 UTC"),
        epoch("2026-12-10T00:00:00Z")
    );
    assert_eq!(
        parse_token_expiry("2026-12-10T00:00:00Z"),
        epoch("2026-12-10T00:00:00Z")
    );
    assert_eq!(
        parse_token_expiry("2026-12-10T09:00:00+09:00"),
        epoch("2026-12-10T00:00:00Z")
    );
    assert_eq!(
        parse_token_expiry("2026-12-10 00:00:00 +0000"),
        epoch("2026-12-10T00:00:00Z")
    );
    assert_eq!(parse_token_expiry("2026-02-30 00:00:00 UTC"), None);
    assert_eq!(parse_token_expiry("not-a-timestamp"), None);

    let mut f = F::quiet();
    let repo_a = "example-owner/alpha";
    let repo_b = "example-owner/beta";
    let path_a = "/invented/creds/stage-token-alpha";
    let path_b = "/invented/creds/stage-token-beta";
    let tok_a = "github_pat_HEALTHY_ALPHA_000000000000000001";
    let tok_b = "github_pat_HEALTHY_BETA_0000000000000000002";
    stage_token_policy(&mut f, json!({repo_a: path_a, repo_b: path_b}));
    f.files
        .insert(path_a.into(), format!("{tok_a}\n").into_bytes());
    f.files
        .insert(path_b.into(), format!("{tok_b}\r\n").into_bytes());
    // BASE is 2026-11-19T00:00:00Z; +14d + 1s is 2026-12-03T00:00:01Z (healthy).
    let healthy_utc = utc(BASE + 14 * 86_400 + 1);
    let healthy_gh = format!("{} {} UTC", &healthy_utc[..10], &healthy_utc[11..19]);
    f.gh_rate_limit.insert(
        tok_a.into(),
        rate_limit_200(Some(&format!(
            "Github-Authentication-Token-Expiration: {healthy_gh}"
        ))),
    );
    f.gh_rate_limit.insert(
        tok_b.into(),
        rate_limit_200(Some(&format!(
            "github-authentication-token-expiration: {healthy_utc}"
        ))),
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(v["opened"], json!([]), "{v}");
}

// spec: specs/ap/watch.md#R37
#[test]
fn token_expiry_within_14_days_emits_act_signal() {
    let mut f = F::quiet();
    let repo = "example-owner/expiring";
    let path = "/invented/creds/stage-token-expiring";
    let tok = "github_pat_EXPIRING_SOON_000000000000000003";
    stage_token_policy(&mut f, json!({repo: path}));
    f.files.insert(path.into(), format!("{tok}\n").into_bytes());
    // Exact 14-day boundary: BASE + 14 * 86_400 -> must emit [act].
    let exp_secs = BASE + 14 * 86_400;
    let exp_utc = utc(exp_secs);
    let exp_gh = format!("{} {} UTC", &exp_utc[..10], &exp_utc[11..19]);
    f.gh_rate_limit.insert(
        tok.into(),
        rate_limit_200(Some(&format!(
            "github-authentication-token-expiration: {exp_gh}"
        ))),
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    let kt = k("checks", &format!("token expiry {repo}"));
    assert_eq!(v["opened"], json!([kt]), "{v}");
    assert_eq!(f.finding(&kt)["severity"], "act");
    assert_eq!(
        family("checks", f.finding(&kt)["summary"].as_str().unwrap()),
        Some("token expiry".into())
    );
    let ev = f.finding(&kt)["evidence"].as_str().unwrap();
    assert!(
        ev.contains(repo) && ev.contains("expiring") && ev.contains(&exp_utc),
        "{ev}"
    );
    // Rotating to a fresh token (>14d) closes the finding.
    let fresh_tok = "github_pat_ROTATED_FRESH_000000000000000004";
    f.files
        .insert(path.into(), format!("{fresh_tok}\n").into_bytes());
    let fresh_utc = utc(BASE + 30 * 86_400);
    f.gh_rate_limit.insert(
        fresh_tok.into(),
        rate_limit_200(Some(&format!(
            "github-authentication-token-expiration: {fresh_utc}"
        ))),
    );
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kt]), "{v}");
}

// spec: specs/ap/watch.md#R37
#[test]
fn token_expiry_expired_and_http_401_emit_act_signal() {
    let mut f = F::quiet();
    let repo_past = "example-owner/past";
    let repo_401 = "example-owner/revoked";
    let path_past = "/invented/creds/stage-token-past";
    let path_401 = "/invented/creds/stage-token-revoked";
    let tok_past = "github_pat_PAST_EXPIRED_0000000000000000005";
    let tok_401 = "github_pat_REVOKED_401_00000000000000000006";
    stage_token_policy(&mut f, json!({repo_past: path_past, repo_401: path_401}));
    f.files
        .insert(path_past.into(), format!("{tok_past}\n").into_bytes());
    f.files
        .insert(path_401.into(), format!("{tok_401}\n").into_bytes());
    let past_utc = utc(BASE - 3_600);
    f.gh_rate_limit.insert(
        tok_past.into(),
        rate_limit_200(Some(&format!(
            "github-authentication-token-expiration: {past_utc}"
        ))),
    );
    f.gh_rate_limit.insert(
        tok_401.into(),
        Ok(Reply {
            success: false,
            exit: Some(1),
            stdout: b"HTTP/2.0 401 Unauthorized\r\n\r\n{\"message\":\"Bad credentials\"}\n"
                .to_vec(),
            bytes: b"HTTP/2.0 401 Unauthorized\r\n\r\n{\"message\":\"Bad credentials\"}\n".to_vec(),
        }),
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    let kp = k("checks", &format!("token expiry {repo_past}"));
    let k4 = k("checks", &format!("token expiry {repo_401}"));
    let opened: BTreeSet<String> = v["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(opened, BTreeSet::from([kp.clone(), k4.clone()]));
    assert_eq!(f.finding(&kp)["severity"], "act");
    let ev_past = f.finding(&kp)["evidence"].as_str().unwrap();
    assert!(
        ev_past.contains(repo_past) && ev_past.contains("expired") && ev_past.contains(&past_utc),
        "{ev_past}"
    );
    assert_eq!(f.finding(&k4)["severity"], "act");
    let ev_401 = f.finding(&k4)["evidence"].as_str().unwrap();
    assert!(
        ev_401.contains(repo_401) && ev_401.contains("unauthorized"),
        "{ev_401}"
    );
}

// spec: specs/ap/watch.md#R37
#[test]
fn token_expiry_missing_and_unparsable_header_emit_act_signal() {
    let mut f = F::quiet();
    let repo_missing = "example-owner/missing-hdr";
    let repo_bad = "example-owner/bad-hdr";
    let path_missing = "/invented/creds/stage-token-missing-hdr";
    let path_bad = "/invented/creds/stage-token-bad-hdr";
    let tok_missing = "github_pat_MISSING_HDR_00000000000000000007";
    let tok_bad = "github_pat_BAD_HEADER_000000000000000000008";
    stage_token_policy(
        &mut f,
        json!({repo_missing: path_missing, repo_bad: path_bad}),
    );
    f.files
        .insert(path_missing.into(), format!("{tok_missing}\n").into_bytes());
    f.files
        .insert(path_bad.into(), format!("{tok_bad}\n").into_bytes());
    f.gh_rate_limit
        .insert(tok_missing.into(), rate_limit_200(None));
    f.gh_rate_limit.insert(
        tok_bad.into(),
        rate_limit_200(Some(
            "github-authentication-token-expiration: garbage-date-value",
        )),
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    let km = k("checks", &format!("token expiry {repo_missing}"));
    let kb = k("checks", &format!("token expiry {repo_bad}"));
    assert_eq!(f.finding(&km)["severity"], "act");
    assert!(
        f.finding(&km)["evidence"]
            .as_str()
            .unwrap()
            .contains("header_absent")
    );
    assert_eq!(f.finding(&kb)["severity"], "act");
    assert!(
        f.finding(&kb)["evidence"]
            .as_str()
            .unwrap()
            .contains("header_unparsable")
    );
}

// spec: specs/ap/watch.md#R37
#[test]
fn token_expiry_no_stage_tokens_and_gh_failure_marks_unreadable() {
    // Without stage_tokens in policy, no token expiry signal is emitted and no /rate_limit call is made.
    let mut f = F::quiet();
    set_policy(&mut f, json!({"repositories": {}, "units": {}}));
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(v["opened"], json!([]));
    assert!(f.env_keys.borrow().is_empty());

    // When gh fails or times out, `checks` is marked `unreadable` per R25.
    let mut f = F::quiet();
    let repo = "example-owner/timeout";
    let path = "/invented/creds/stage-token-timeout";
    let tok = "github_pat_TIMEOUT_TEST_0000000000000000009";
    stage_token_policy(&mut f, json!({repo: path}));
    f.files.insert(path.into(), format!("{tok}\n").into_bytes());
    f.gh_rate_limit.insert(tok.into(), broken("gh"));
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable", "{v}");

    // Non-401 gh error (e.g. HTTP 500) also marks `checks` unreadable.
    let mut f = F::quiet();
    stage_token_policy(&mut f, json!({repo: path}));
    f.files.insert(path.into(), format!("{tok}\n").into_bytes());
    f.gh_rate_limit
        .insert(tok.into(), failed("gh: Internal Server Error (HTTP 500)"));
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable", "{v}");
}

// spec: specs/ap/watch.md#R37
#[test]
fn token_expiry_never_leaks_token_in_evidence_argv_or_env_keys() {
    let mut f = F::quiet();
    let repo = "example-owner/secret-guard";
    let path = "/invented/creds/stage-token-secret";
    let secret = "github_pat_SUPER_SECRET_NEVER_LEAK_99999999";
    stage_token_policy(&mut f, json!({repo: path}));
    f.files
        .insert(path.into(), format!("{secret}\n").into_bytes());
    let soon_utc = utc(BASE + 3 * 86_400);
    f.gh_rate_limit.insert(
        secret.into(),
        rate_limit_200(Some(&format!(
            "github-authentication-token-expiration: {soon_utc}"
        ))),
    );
    let v = f.pass();
    let kt = k("checks", &format!("token expiry {repo}"));
    assert_eq!(v["opened"], json!([kt]), "{v}");

    // Verify GH_TOKEN was passed via call_env (keys only recorded) and NOT in argv.
    let env_calls = f.env_keys.borrow();
    assert_eq!(env_calls.len(), 1, "{env_calls:?}");
    assert_eq!(env_calls[0].0, "gh");
    assert_eq!(env_calls[0].1, ["api", "--include", "/rate_limit"]);
    assert_eq!(env_calls[0].2, ["GH_TOKEN"]);

    // Secret must never appear anywhere in findings, output JSON, state, call argv, or env keys.
    let serialized = format!(
        "{}\n{}\n{}\n{:?}\n{:?}",
        v,
        f.finding(&kt),
        f.state(),
        f.calls.borrow(),
        env_calls
    );
    assert!(
        !serialized.contains(secret) && !serialized.contains("SUPER_SECRET_NEVER_LEAK"),
        "token leaked into recorded output"
    );
}

// spec: specs/ap/watch.md#R19
#[test]
fn r19_feed_quota_writes_no_state_file() {
    let mut f = F::new();
    set_policy(&mut f, json!({"accounts": {}}));
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    let files: BTreeSet<String> = std::fs::read_dir(&f.dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let want = ["quota.lock", "quota-weekly.json"];
    assert_eq!(files, want.map(str::to_owned).into());
}

// spec: specs/ap/watch.md#R39
#[test]
fn r39_feed_quota_reads_live_and_observed_quota_and_applies_one_batch() {
    let mut f = F::quiet();
    let work_root = f.dir.parent().unwrap().to_path_buf();
    let agy_dir = work_root.join("agy-acct");
    let agy_token = agy_dir.join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(agy_token.parent().unwrap()).unwrap();
    std::fs::write(&agy_token, "synthetic-agy").unwrap();

    let codex_dir = work_root.join("codex-acct");
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::write(codex_dir.join("auth.json"), "{\"auth_mode\":\"chatgpt\"}").unwrap();

    set_policy(
        &mut f,
        json!({
            "accounts": {
                "agy": [agy_dir.to_string_lossy()],
                "codex": [codex_dir.to_string_lossy()],
                "claude/sonnet": ["/invented/claude-obs"]
            }
        }),
    );
    f.agy_quota = json_reply(
        true,
        &json!({
            "command": {
                "data": {
                    "groups": [
                        {
                            "name": "Gemini Models",
                            "buckets": [
                                {"window": "5h", "remaining_fraction": 0.8979, "reset_time": "2026-11-19T05:00:00Z"},
                                {"window": "weekly", "remaining_fraction": 0.701, "reset_time": "2026-11-23T00:00:00Z"}
                            ]
                        }
                    ]
                }
            }
        }),
    );
    // 1795046400 is BASE (2026-11-19T00:00:00Z); + 10800 = 2026-11-19T03:00:00Z.
    f.codex_quota = Some(json!({
        "rateLimitsByLimitId": {
            "codex": {
                "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": BASE + 10_800},
                "secondary": {"usedPercent": 98, "windowDurationMins": 10080, "resetsAt": BASE + 86_400}
            }
        }
    }));
    f.runs.insert(
        "run-claude-1".into(),
        json!({
            "runtime": "claude",
            "account": "claude-obs",
            "started_at": utc(BASE - 120),
            "ended_at": utc(BASE - 60),
            "limit": json!({"windows": {
                "five_hour": {"utilization": 0.35, "resets_at": BASE + 7_200},
                "seven_day": {"utilization": 0.10, "resets_at": BASE + 172_800}
            }}).to_string()
        }),
    );
    f.credit_pools.insert(
        "agy-ultra-5h".into(),
        json!({
            "provider": "provider-a",
            "pool_kind": "rolling_5h",
            "remaining_pct": 80,
            "priority": 1
        }),
    );

    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["outcome"], "applied");
    assert_eq!(v["retired"], true);
    assert_eq!(f.batches.borrow().len(), 1);
    assert_eq!(f.credit_pools["quota-agy"]["remaining_pct"], 70);
    assert_eq!(f.credit_pools["quota-agy"]["priority"], 1);
    assert_eq!(
        f.credit_pools["quota-agy"]["resets_at"],
        "2026-11-23T00:00:00Z"
    );
    assert_eq!(f.credit_pools["quota-codex"]["remaining_pct"], 2);
    assert_eq!(f.credit_pools["quota-codex"]["priority"], 1);
    assert_eq!(
        f.credit_pools["quota-codex"]["resets_at"],
        utc(BASE + 86_400)
    );
    assert_eq!(f.credit_pools["quota-claude"]["remaining_pct"], 65);
    assert_eq!(f.credit_pools["quota-claude"]["priority"], 1);
    assert_eq!(f.credit_pools["agy-ultra-5h"]["remaining_pct"], -1);
    assert_eq!(f.credit_pools["agy-ultra-5h"]["priority"], 99);
    assert_eq!(f.credit_pools["agy-ultra-5h"]["provider"], "provider-a");

    // Second run: agy-ultra-5h is already -1 / 99, so it is not re-included in the batch.
    f.batches.borrow_mut().clear();
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["retired"], false);
    assert_eq!(
        f.batches.borrow()[0]["actions"].as_array().unwrap().len(),
        3
    );
}

// spec: specs/ap/watch.md#R39
// spec: specs/ap/status.md#R57
#[test]
fn r39_feed_quota_notes_every_pool_drops_passed_resets_and_counts_a_pc_stage_claude_run() {
    let mut f = F::quiet();
    let work_root = f.dir.parent().unwrap().to_path_buf();
    let agy_dir = work_root.join(".agy-accounts").join("a");
    let agy_token = agy_dir.join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(agy_token.parent().unwrap()).unwrap();
    std::fs::write(&agy_token, "synthetic-agy").unwrap();
    set_policy(
        &mut f,
        json!({"accounts": {
            "agy": [agy_dir.to_string_lossy()],
            "claude/opus": ["/invented/.claude"]
        }}),
    );
    f.agy_quota = json_reply(
        true,
        &json!({"command": {"data": {"groups": [
            {"name": "Gemini Models", "buckets": [
                {"window": "5h", "remaining_fraction": 0.9, "reset_time": "2026-11-19T05:00:00Z"}
            ]},
            {"name": "Claude and GPT models", "buckets": [
                {"window": "5h", "remaining_fraction": 0.1, "reset_time": "2026-11-18T23:00:00Z"},
                {"window": "weekly", "remaining_fraction": 0.4, "reset_time": "2026-11-23T00:00:00Z"}
            ]}
        ]}}}),
    );
    // The only Claude run of the last hours ran on the PC: its account is the PC stage host's label.
    f.runs.insert(
        "run-claude-pc".into(),
        json!({
            "runtime": "claude",
            "account": "pc-stages",
            "started_at": utc(BASE - 120),
            "ended_at": utc(BASE - 60),
            "limit": json!({"windows": {
                "five_hour": {"utilization": 0.35, "resets_at": BASE - 1},
                "seven_day": {"utilization": 0.83, "resets_at": BASE + 172_800}
            }}).to_string()
        }),
    );
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(f.batches.borrow().len(), 1);
    let agy = &f.credit_pools["quota-agy"];
    assert_eq!(agy["remaining_pct"], 90);
    assert_eq!(agy["resets_at"], "2026-11-19T05:00:00Z");
    assert_eq!(
        agy["notes"],
        "a Gemini Models/5h 90 reset 2026-11-19T05:00:00Z; a Claude and GPT models/weekly 40 reset 2026-11-23T00:00:00Z"
    );
    let claude = &f.credit_pools["quota-claude"];
    assert_eq!(claude["remaining_pct"], 17);
    assert_eq!(claude["priority"], 1);
    assert_eq!(claude["resets_at"], utc(BASE + 172_800));
    assert_eq!(
        claude["notes"],
        format!("claude seven_day 17 reset {}", utc(BASE + 172_800))
    );
}

/// A feed fixture with three accounts under the weekly bound: AGY `c` at 16.4, Codex at 2 and Claude at 15.
fn weekly_low_fixture() -> F {
    let mut f = F::quiet();
    let work_root = f.dir.parent().unwrap().to_path_buf();
    let agy_dir = work_root.join(".agy-template-c");
    let agy_token = agy_dir.join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(agy_token.parent().unwrap()).unwrap();
    std::fs::write(&agy_token, "synthetic-agy").unwrap();
    let codex_dir = work_root.join(".codex-template");
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::write(codex_dir.join("auth.json"), "{\"auth_mode\":\"chatgpt\"}").unwrap();
    set_policy(
        &mut f,
        json!({"accounts": {
            "agy": [agy_dir.to_string_lossy()],
            "codex": [codex_dir.to_string_lossy()],
            "claude/sonnet": ["/invented/.claude-obs"]
        }}),
    );
    f.agy_quota = json_reply(
        true,
        &json!({"command": {"data": {"groups": [{"name": "Gemini Models", "buckets": [
            {"window": "5h", "remaining_fraction": 0.9, "reset_time": "2026-11-19T05:00:00Z"},
            {"window": "weekly", "remaining_fraction": 0.164, "reset_time": "2026-11-23T00:00:00Z"}
        ]}]}}}),
    );
    f.codex_quota = Some(json!({"rateLimitsByLimitId": {"codex": {
        "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": BASE + 10_800},
        "secondary": {"usedPercent": 98, "windowDurationMins": 10080, "resetsAt": BASE + 86_400}
    }}}));
    f.runs.insert(
        "run-claude-1".into(),
        json!({
            "runtime": "claude",
            "account": ".claude-obs",
            "started_at": utc(BASE - 120),
            "ended_at": utc(BASE - 60),
            "limit": json!({"windows": {
                "five_hour": {"utilization": 0.35, "resets_at": BASE + 7_200},
                "seven_day": {"utilization": 0.85, "resets_at": BASE + 172_800}
            }}).to_string()
        }),
    );
    f
}

// spec: specs/ap/watch.md#R40
#[test]
fn r40_a_low_weekly_window_opens_one_finding_until_its_reset() {
    let mut f = weekly_low_fixture();
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["outcome"], "applied");
    let read = |f: &F| -> Value {
        serde_json::from_slice(&std::fs::read(f.dir.join("quota-weekly.json")).unwrap()).unwrap()
    };
    assert_eq!(
        read(&f),
        json!({"read_at": utc(BASE), "low": [
            {"runtime": "agy", "account": "c", "remaining_pct": 16, "resets_at": "2026-11-23T00:00:00Z"},
            {"runtime": "codex", "account": "codex-template", "remaining_pct": 2, "resets_at": utc(BASE + 86_400)},
            {"runtime": "claude", "account": "claude-obs", "remaining_pct": 15, "resets_at": utc(BASE + 172_800)}
        ]})
    );
    let mode = std::fs::metadata(f.dir.join("quota-weekly.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    // An `info` signal opens on its second pass (R56); a later pass opens none again.
    let low = |v: &Value, member: &str| -> Vec<String> {
        let keys = ["agy c", "codex codex-template", "claude claude-obs"];
        keys.iter()
            .filter(|a| {
                let key = k("accounts", &format!("quota low {a}"));
                v[member].as_array().unwrap().contains(&json!(key))
            })
            .map(|a| (*a).to_owned())
            .collect()
    };
    assert!(low(&f.pass(), "opened").is_empty());
    assert_eq!(
        low(&f.pass(), "opened"),
        ["agy c", "codex codex-template", "claude claude-obs"]
    );
    assert!(low(&f.pass(), "opened").is_empty());
    let finding = f.finding(&k("accounts", "quota low agy c"));
    assert_eq!(finding["severity"], "info");
    let summary = finding["summary"].as_str().unwrap();
    assert!(summary.starts_with("quota low agy c: "), "{summary}");
    assert_eq!(family("accounts", summary).as_deref(), Some("quota low"));
    assert_eq!(
        finding["evidence"],
        "16 percent left, resets at 2026-11-23T00:00:00Z"
    );

    // An old file is no reading: nothing closes.
    f.at(4 * 60);
    for _ in 0..4 {
        assert!(low(&f.pass(), "closed").is_empty());
    }
    // The feed runs again after the reset of Codex's window, whose account it cannot read any more.
    f.at(24 * 60 + 1);
    f.codex_quota = None;
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    let closed: Vec<String> = (0..3).flat_map(|_| low(&f.pass(), "closed")).collect();
    assert!(
        closed.contains(&"codex codex-template".to_owned()),
        "{closed:?}"
    );
    assert!(!closed.contains(&"agy c".to_owned()), "{closed:?}");
}

// spec: specs/ap/watch.md#R40
#[test]
fn r40_no_window_under_the_bound_yields_nothing_and_a_failing_write_keeps_the_feed() {
    // Every weekly reading at or over 20.
    let mut f = weekly_low_fixture();
    f.agy_quota = json_reply(
        true,
        &json!({"command": {"data": {"groups": [{"name": "Gemini Models", "buckets": [
            {"window": "weekly", "remaining_fraction": 0.25, "reset_time": "2026-11-23T00:00:00Z"}
        ]}]}}}),
    );
    f.codex_quota = Some(json!({"rateLimitsByLimitId": {"codex": {
        "secondary": {"usedPercent": 80, "windowDurationMins": 10080, "resetsAt": BASE + 86_400}
    }}}));
    f.runs.clear();
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    let written = std::fs::read_to_string(f.dir.join("quota-weekly.json")).unwrap();
    assert!(written.contains("\"low\":[]"), "{written}");

    // A file that cannot be written (a directory has its name) leaves the answer, the batch and the exit code.
    let mut f = weekly_low_fixture();
    std::fs::create_dir(f.dir.join("quota-weekly.json")).unwrap();
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["outcome"], "applied");
    assert_eq!(f.batches.borrow().len(), 1);
}

// spec: specs/ap/watch.md#R39
#[test]
fn r39_feed_quota_empty_skips_batch_and_errors_exit_1_or_3() {
    // Empty policy accounts and absent agy-ultra-5h -> no ont action batch, exit 0.
    let mut f = F::quiet();
    set_policy(&mut f, json!({"accounts": {}}));
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["outcome"], "none");
    assert!(f.batches.borrow().is_empty());

    // Store refused on batch -> exit 1.
    let mut f = F::quiet();
    set_policy(&mut f, json!({"accounts": {"agy": ["/absent-agy"]}}));
    f.refuse.insert("action_batch".into(), "store_busy".into());
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 1, "{v}");
    assert_eq!(v["error"]["code"], "store_refused");

    // Store refused on ont get -> exit 1.
    let mut f = F::quiet();
    set_policy(&mut f, json!({"accounts": {"agy": ["/absent-agy"]}}));
    f.refuse.insert("get".into(), "store_busy".into());
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 1, "{v}");
    assert_eq!(v["error"]["code"], "store_refused");

    // Policy absent -> exit 3.
    let mut f = F::quiet();
    f.policy = None;
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 3, "{v}");
    assert_eq!(v["error"]["code"], "policy_absent");

    // Policy invalid JSON -> exit 3.
    let mut f = F::quiet();
    f.policy = Some(PathBuf::from("/invented/policy.json"));
    f.files
        .insert("/invented/policy.json".into(), b"{not-json".to_vec());
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 3, "{v}");
    assert_eq!(v["error"]["code"], "policy_invalid");

    // UUID I/O error -> exit 3.
    let mut f = F::quiet();
    set_policy(&mut f, json!({"accounts": {}}));
    f.unreadable.insert("/proc/sys/kernel/random/uuid".into());
    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 3, "{v}");
    assert_eq!(v["error"]["code"], "io_error");
}

// spec: specs/ap/watch.md#R30
// spec: specs/ap/watch.md#R33
#[test]
fn r30_r33_stopped_cloud_is_never_pc_down_or_drift_and_drift_runs_only_when_it_answers() {
    let cloud_policy = json!({
        "hosts": {
            "pc": {"ssh": "apcheck@ap-checks", "work": "/invented/work", "busy_load": 1.0},
            "cloud": {
                "ssh": "apcheck@gce-checks",
                "work": "/invented/work",
                "busy_load": 1.0,
                "start": {"project": "proj-1", "zone": "asia-northeast3-a", "instance": "gce-checks"},
                "wait_seconds": 240
            }
        }
    });

    // 1. Cloud rows and `cloud_*` reasons in checks.jsonl and door.jsonl never open `pc down`.
    let mut f = F::quiet();
    set_policy(&mut f, cloud_policy.clone());
    f.pc_ssh = Ok((0, format!("{}\n", sha("ont-binary\n"))));
    f.cloud_ssh = Some(Ok((255, String::new()))); // cloud stopped
    let checks_rows = [
        json!({"end": utc(BASE - 120), "host": "cloud", "reason": null}),
        json!({"end": utc(BASE - 90), "host": "local", "reason": "cloud_start_failed"}),
        json!({"end": utc(BASE - 60), "host": "local", "reason": "cloud_unreachable"}),
        json!({"end": utc(BASE - 30), "host": "local", "reason": "cloud_engine_differs"}),
        json!({"end": utc(BASE - 20), "host": "local", "reason": "cloud_busy"}),
        json!({"end": utc(BASE - 15), "host": "local", "reason": "cloud_memory_low"}),
        json!({"end": utc(BASE - 10), "host": "local", "reason": "cloud_lost"}),
    ]
    .iter()
    .map(ToString::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    let door_rows = [
        json!({"at": utc(BASE - 50), "ms": 1000, "verb": "check", "exit": null, "reason": "cloud_start_failed"}),
        json!({"at": utc(BASE - 40), "ms": 1000, "verb": "check", "exit": null, "reason": "cloud_unreachable"}),
        json!({"at": utc(BASE - 30), "ms": 1000, "verb": "check", "exit": null, "reason": "cloud_lost"}),
    ]
    .iter()
    .map(ToString::to_string)
    .collect::<Vec<_>>()
    .join("\n");
    f.files.insert(
        "/var/lib/agent-platform/checks.jsonl".into(),
        format!("{checks_rows}\n").into_bytes(),
    );
    f.files.insert(
        "/var/lib/agent-platform/door.jsonl".into(),
        format!("{door_rows}\n").into_bytes(),
    );
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
    assert_eq!(drift_state(&v), "ok", "{v}");
    // The calls no worker took are the finding of R58, and no other.
    assert_eq!(opened(&v), [k("host", "check fallback")], "{v}");
    assert!(
        !f.programs().iter().any(|(p, _)| p == "gcloud"),
        "watch must never invoke gcloud"
    );

    // 2. When cloud answers with tampered digest -> emits `drift cloud ont`; when stopped again -> no signal.
    let bad_sha = sha("tampered-cloud-ont\n");
    f.cloud_ssh = Some(Ok((0, format!("{bad_sha}\n"))));
    f.at(5);
    let v = f.pass();
    let kc = k("drift", "drift cloud ont");
    assert_eq!(opened(&v), vec![kc.clone()], "{v}");
    assert_eq!(
        f.finding(&kc)["evidence"],
        format!(
            "expected {}, actual {}, commit {}",
            sha("ont-binary\n"),
            bad_sha,
            installed()
        )
    );

    // 3. When cloud answers `ABSENT` -> emits `drift cloud ont absent` and closes `drift cloud ont`.
    f.cloud_ssh = Some(Ok((0, "ABSENT\n".into())));
    f.at(10);
    let v1 = f.pass();
    let ka = k("drift", "drift cloud ont absent");
    assert_eq!(opened(&v1), vec![ka.clone()], "{v1}");
    assert_eq!(v1["closed"], json!([]));
    let v = f.pass();
    assert_eq!(v["closed"], json!([kc]), "{v}");
}

// spec: specs/ap/watch.md#R7
// spec: specs/ap/watch.md#R33
#[test]
fn r33_stopped_cloud_vm_preserves_open_drift_cloud_ont_until_fixed() {
    let cloud_policy = json!({
        "hosts": {
            "pc": {"ssh": "apcheck@ap-checks", "work": "/home/apcheck/work/ap-checks", "busy_load": 1.0},
            "cloud": {
                "ssh": "apcheck@gce-checks",
                "work": "/home/apcheck/work/ap-checks",
                "busy_load": 1.0,
                "start": {"project": "proj-1", "zone": "asia-northeast3-a", "instance": "gce-checks"}
            }
        }
    });
    let mut f = F::quiet();
    set_policy(&mut f, cloud_policy);
    f.pc_ssh = Ok((255, String::new()));

    // 1. VM runs with stale `ont` -> `drift cloud ont` opens.
    let bad_sha = sha("stale-cloud-ont\n");
    f.cloud_ssh = Some(Ok((0, format!("{bad_sha}\n"))));
    let v = f.pass();
    let kc = k("drift", "drift cloud ont");
    assert_eq!(opened(&v), vec![kc.clone()], "{v}");
    assert_eq!(f.finding(&kc)["state"], "open");

    // 2. VM idle-stops -> `drift cloud` family is unknown, so the open finding survives!
    f.cloud_ssh = Some(Ok((255, String::new())));
    f.at(10);
    let v = f.pass();
    assert_eq!(drift_state(&v), "ok", "{v}");
    assert_eq!(
        v["closed"],
        json!([]),
        "stopped VM must not close open drift cloud ont: {v}"
    );
    assert_eq!(f.finding(&kc)["state"], "open");

    // 3. VM wakes with matching `ont` digest -> `drift cloud` is known and finding closes.
    let good_sha = sha("ont-binary\n");
    f.cloud_ssh = Some(Ok((0, format!("{good_sha}\n"))));
    f.at(20);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kc]), "{v}");
    assert_eq!(f.finding(&kc)["state"], "closed");
}

// spec: specs/ap/watch.md#R30
// spec: specs/ap/door.md#R6
#[test]
fn r30_door_cloud_check_never_closes_open_pc_down() {
    let cloud_policy = json!({
        "hosts": {
            "pc": {"ssh": "apcheck@ap-checks", "work": "/home/apcheck/work/ap-checks", "busy_load": 1.0},
            "cloud": {
                "ssh": "apcheck@gce-checks",
                "work": "/home/apcheck/work/ap-checks",
                "busy_load": 1.0,
                "start": {"project": "proj-1", "zone": "asia-northeast3-a", "instance": "gce-checks"}
            }
        }
    });
    let mut f = F::quiet();
    set_policy(&mut f, cloud_policy);
    f.pc_ssh = Ok((255, String::new()));
    f.cloud_ssh = Some(Ok((255, String::new())));

    // 1. Light call fails to reach PC -> `pc down` opens.
    f.files.insert(
        "/var/lib/agent-platform/checks.jsonl".into(),
        format!(
            "{}\n",
            json!({"end": utc(BASE - 120), "host": "local", "reason": "pc_unreachable"})
        )
        .into_bytes(),
    );
    let v = f.pass();
    let kd = k("host", "pc down");
    assert_eq!(opened(&v), vec![kd.clone()], "{v}");
    assert_eq!(f.finding(&kd)["state"], "open");

    // 2. Newer stage whole check runs on cloud via door: door.jsonl has `exit: 0, host: "cloud"`.
    //    Must NOT count as PC reached and must NOT close `pc down`.
    f.files.insert(
        "/var/lib/agent-platform/door.jsonl".into(),
        format!(
            "{}\n",
            json!({"at": utc(BASE - 30), "ms": 5000, "verb": "check", "exit": 0, "reason": null, "host": "cloud"})
        )
        .into_bytes(),
    );
    f.at(5);
    let v = f.pass();
    assert_eq!(
        v["closed"],
        json!([]),
        "door cloud check must not close pc down: {v}"
    );
    assert_eq!(f.finding(&kd)["state"], "open");

    // 3. Even when checks.jsonl also has the cloud row with `reason: "pc_unreachable"`, `pc down` stays open.
    f.files.insert(
        "/var/lib/agent-platform/checks.jsonl".into(),
        format!(
            "{}\n{}\n",
            json!({"end": utc(BASE - 120), "host": "local", "reason": "pc_unreachable"}),
            json!({"end": utc(BASE - 25), "host": "cloud", "reason": "pc_unreachable"}),
        )
        .into_bytes(),
    );
    f.at(10);
    let v = f.pass();
    assert_eq!(v["closed"], json!([]), "{v}");
    assert_eq!(f.finding(&kd)["state"], "open");
}

// spec: specs/ap/watch.md#R25
// spec: specs/ap/watch.md#R38
#[test]
fn r25_r38_one_failed_hourly_settings_read_uses_last_good_and_does_not_escalate() {
    let mut f = F::quiet();
    let repo = "example-owner/alpha";
    set_policy(&mut f, json!({"repositories": {repo: {}}}));
    let drift_answer = json!({
        "mode": "check",
        "repositories": [{
            "repository": repo,
            "result": "differs",
            "code": null,
            "differences": [
                {"setting": "settings.delete_branch_on_merge", "present": false, "wanted": true}
            ],
            "undo": null
        }]
    });
    let kd = k(
        "checks",
        &format!("settings {repo} settings.delete_branch_on_merge"),
    );
    let ku = k("checks", "unreadable");
    let ksr = k("checks", "settings read timeout");

    // 1. t=0 min: hourly --read-settings succeeds; settings.json stores `last_good`.
    f.at(0);
    f.apply_check = json_reply(false, &drift_answer);
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["last_good"]["read_at"], utc(BASE));
    assert_eq!(written["last_good"]["answer"], drift_answer);

    // 11 passes every 5 min (t=5..55): `checks` is ok and opens the drift finding.
    for m in (5..=55).step_by(5) {
        f.at(m);
        let v = f.pass();
        assert_eq!(v["detectors"]["checks"]["state"], "ok", "at {m} min: {v}");
        assert_eq!(f.state()["unreadable"].get("checks"), None);
    }
    assert_eq!(f.finding(&kd)["state"], "open");

    // 2. t=60 min: hourly --read-settings fails (`timeout`), preserving `last_good` from t=0.
    f.at(60);
    f.apply_check = timed_out("python3");
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], "timeout");
    assert_eq!(written["answer"], Value::Null);
    assert_eq!(written["last_good"]["read_at"], utc(BASE));
    assert_eq!(written["last_good"]["answer"], drift_answer);

    // Passes every 5 min for the entire hour (t=65..120):
    // `checks` remains ok (not unreadable), emits `settings read timeout` at `act` (never `urgent`),
    // and continues evaluating `last_good.answer` so the drift finding stays open.
    for m in (65..=120).step_by(5) {
        f.at(m);
        let v = f.pass();
        assert_eq!(v["detectors"]["checks"]["state"], "ok", "at {m} min: {v}");
        assert_eq!(f.state()["unreadable"].get("checks"), None);
        assert_eq!(f.finding(&ksr)["state"], "open");
        assert_eq!(f.finding(&ksr)["severity"], "act");
        assert_eq!(f.finding(&kd)["state"], "open");
        assert!(!f.findings.contains_key(&ku));
    }

    // 3. t=120 min: next hourly --read-settings succeeds cleanly; t=125 closes both signals.
    f.at(120);
    f.apply_check = json_reply(true, &json!({"mode": "check", "repositories": []}));
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["last_good"]["read_at"], utc(BASE + 120 * 60));

    f.at(125);
    let v = f.pass_close2();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.finding(&ksr)["state"], "closed");
    assert_eq!(f.finding(&kd)["state"], "closed");

    // 4. Two consecutive failed hourly reads (t=180 and t=240) age `last_good` past 2h -> unreadable.
    f.at(180);
    f.apply_check = timed_out("python3");
    let (_, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0);
    f.at(185);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "ok");

    f.at(240);
    f.apply_check = timed_out("python3");
    let (_, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0);
    f.at(245);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "unreadable", "{v}");
    assert_eq!(f.state()["unreadable"]["checks"], json!(1));
    assert_eq!(f.finding(&ku)["severity"], "act");
    assert!(
        f.finding(&ku)["evidence"]
            .as_str()
            .unwrap()
            .contains("settings read timeout")
    );

    // 5. Malformed `last_good` -> settings.json malformed.
    let settings_path = f.dir.join("settings.json").to_string_lossy().into_owned();
    f.files.insert(
        settings_path,
        json!({
            "read_at": utc(BASE + 245 * 60),
            "exit": null,
            "cause": "timeout",
            "answer": null,
            "last_good": {"read_at": "bad", "answer": {}}
        })
        .to_string()
        .into_bytes(),
    );
    f.at(305);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "unreadable");
    assert!(
        f.finding(&ku)["evidence"]
            .as_str()
            .unwrap()
            .contains("settings.json malformed")
    );
}

// spec: specs/ap/watch.md#R17
// spec: specs/ap/watch.md#R38
#[test]
fn r17_r38_closed_reopen_failure_skips_see_again_and_success_lists_key_once() {
    let mut f = F::quiet();
    let ku = k("checks", "unreadable");
    set_policy(&mut f, json!({"repositories": {"example-owner/app": {}}}));

    // Seed a closed finding stored at `urgent` (different from the `act` signal on pass 1).
    f.findings.insert(
        ku.clone(),
        json!({
            "kind": "incident",
            "detector": "watch:checks",
            "summary": "unreadable: ap watch could not read the sources of the detector checks",
            "evidence": "prior",
            "severity": "urgent",
            "state": "closed",
            "last_seen_at": utc(BASE - 3600),
        }),
    );

    // 1. When `reopen_finding` is refused, `see_finding_again` must NOT be sent -> single `failed` entry.
    f.settings = None;
    f.refuse
        .insert("reopen_finding".into(), "invalid_state".into());
    f.at(5);
    f.reset();
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 1, "{v}");
    assert_eq!(v["reopened"], json!([]));
    assert_eq!(v["seen"], json!([]));
    assert_eq!(v["failed"], json!([{"key": ku, "code": "invalid_state"}]));
    assert_eq!(
        f.actions(),
        vec![("reopen_finding".to_owned(), ku.clone())],
        "see_finding_again must not run when reopen_finding failed"
    );

    // 2. When `reopen_finding` succeeds and stored severity differs, `see_finding_again` updates
    // severity in the same pass, and the key appears once in `reopened` (not in `seen`).
    f.refuse.clear();
    f.at(10);
    f.reset();
    let (v, exit) = f.run(&[]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(v["reopened"], json!([ku]));
    assert_eq!(v["seen"], json!([]));
    assert_eq!(v["failed"], json!([]));
    assert_eq!(f.finding(&ku)["state"], "open");
    assert_eq!(f.finding(&ku)["severity"], "act");
    assert_eq!(
        f.actions(),
        vec![
            ("reopen_finding".to_owned(), ku.clone()),
            ("see_finding_again".to_owned(), ku),
        ]
    );
}

// spec: specs/ap/watch.md#R25
#[test]
fn r25_settings_cause_maps_all_system_call_failures() {
    let mut f = F::quiet();
    f.settings = None;
    set_policy(&mut f, json!({"repositories": {"example-owner/app": {}}}));
    let ku = k("checks", "unreadable");

    for (idx, cause) in [
        "timeout",
        "spawn",
        "output_too_large",
        "output_read",
        "stdin",
    ]
    .into_iter()
    .enumerate()
    {
        f.at((idx as u64 + 1) * 60);
        f.apply_check = failed_cause("python3", cause);
        let (written, exit) = f.run(&["--read-settings"]);
        assert_eq!(exit, 0, "{cause}: {written}");
        assert_eq!(written["exit"], Value::Null);
        assert_eq!(written["cause"], cause);
        assert_eq!(written["answer"], Value::Null);
        assert_eq!(written["last_good"], Value::Null);

        let v = f.pass();
        assert_eq!(
            v["detectors"]["checks"]["state"], "unreadable",
            "{cause}: {v}"
        );
        let ev = f.finding(&ku)["evidence"].as_str().unwrap();
        assert!(
            ev.contains(&format!("settings read {cause}")),
            "expected settings read {cause} in evidence: {ev}"
        );
    }
}

// spec: specs/ap/watch.md#R39
#[test]
fn r39_feed_quota_writes_read_time_on_missing_reset_and_marks_live_null_window_unknown() {
    let mut f = F::quiet();
    let work_root = f.dir.parent().unwrap().to_path_buf();

    let agy_dir = work_root.join("agy-acct");
    let agy_token = agy_dir.join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(agy_token.parent().unwrap()).unwrap();
    std::fs::write(&agy_token, "synthetic-agy").unwrap();

    let codex_dir = work_root.join("codex-acct");
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::write(codex_dir.join("auth.json"), "{\"auth_mode\":\"chatgpt\"}").unwrap();

    set_policy(
        &mut f,
        json!({
            "accounts": {
                "agy": [agy_dir.to_string_lossy()],
                "codex": [codex_dir.to_string_lossy()]
            }
        }),
    );

    // 1. Existing stale resets_at on quota-agy must be overwritten by read time when winning
    // window has no reset, with "reset unknown" in notes.
    f.credit_pools.insert(
        "quota-agy".into(),
        json!({
            "provider": "agy",
            "pool_kind": "rolling_5h",
            "remaining_pct": 40,
            "priority": 1,
            "resets_at": "2026-11-18T00:00:00Z",
        }),
    );
    f.agy_quota = json_reply(
        true,
        &json!({
            "command": {
                "data": {
                    "groups": [{
                        "name": "Gemini Models",
                        "buckets": [
                            {"window": "5h", "remaining_fraction": 1.0, "reset_time": null}
                        ]
                    }]
                }
            }
        }),
    );
    f.codex_quota = Some(json!({
        "rateLimits": {
            "limitId": "codex_custom",
            "primary": {"usedPercent": 20, "windowDurationMins": 300, "resetsAt": null},
            "secondary": {"usedPercent": 10, "windowDurationMins": 10080, "resetsAt": null}
        }
    }));

    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(f.credit_pools["quota-agy"]["remaining_pct"], 100);
    assert_eq!(f.credit_pools["quota-agy"]["priority"], 1);
    assert_eq!(f.credit_pools["quota-agy"]["resets_at"], utc(BASE));
    assert!(
        f.credit_pools["quota-agy"]["notes"]
            .as_str()
            .unwrap()
            .contains("reset unknown"),
        "{}",
        f.credit_pools["quota-agy"]
    );
    // Non-"codex" limitId still routes through pool "codex" and writes read time when reset absent.
    assert_eq!(f.credit_pools["quota-codex"]["remaining_pct"], 80);
    assert_eq!(f.credit_pools["quota-codex"]["priority"], 1);
    assert_eq!(f.credit_pools["quota-codex"]["resets_at"], utc(BASE));
    assert!(
        f.credit_pools["quota-codex"]["notes"]
            .as_str()
            .unwrap()
            .contains("reset unknown")
    );

    // 2. Live account with any routed window null (missing/out-of-range/disabled) is written unknown.
    f.at(60);
    f.agy_quota = json_reply(
        true,
        &json!({
            "command": {
                "data": {
                    "groups": [{
                        "name": "Gemini Models",
                        "buckets": [
                            {"window": "5h", "remaining_fraction": 0.99, "reset_time": "2026-11-19T05:00:00Z"},
                            {"window": "weekly", "remaining_fraction": 1.7, "reset_time": "2026-11-23T00:00:00Z"}
                        ]
                    }]
                }
            }
        }),
    );
    f.codex_quota = Some(json!({
        "rateLimitsByLimitId": {
            "codex": {
                "primary": {"usedPercent": 1, "windowDurationMins": 300, "resetsAt": BASE + 10_800},
                "secondary": {"usedPercent": null, "windowDurationMins": 10080, "resetsAt": BASE + 86_400}
            }
        }
    }));

    let (v, exit) = f.run(&["--feed-quota"]);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(f.credit_pools["quota-agy"]["remaining_pct"], -1);
    assert_eq!(f.credit_pools["quota-agy"]["priority"], 99);
    assert_eq!(
        f.credit_pools["quota-agy"]["notes"],
        "unknown: Gemini Models/weekly null; resets_at stale; agy-acct Gemini Models/5h 99 reset 2026-11-19T05:00:00Z; agy-acct Gemini Models/weekly - reset 2026-11-23T00:00:00Z"
    );
    assert_eq!(f.credit_pools["quota-codex"]["remaining_pct"], -1);
    assert_eq!(f.credit_pools["quota-codex"]["priority"], 99);
    assert_eq!(
        f.credit_pools["quota-codex"]["notes"],
        format!(
            "unknown: codex/secondary null; resets_at stale; codex-acct codex/primary 99 reset {}; codex-acct codex/secondary - reset {}",
            utc(BASE + 10_800),
            utc(BASE + 86_400)
        )
    );
}

// spec: specs/ap/watch.md#R25
// spec: specs/ap/watch.md#R38
#[test]
fn r25_r38_gh_read_failure_in_apply_uses_last_good_and_does_not_escalate() {
    let mut f = F::quiet();
    let repo = "example-owner/alpha";
    set_policy(&mut f, json!({"repositories": {repo: {}}}));
    let drift_answer = json!({
        "mode": "check",
        "repositories": [{
            "repository": repo,
            "result": "differs",
            "code": null,
            "differences": [
                {"setting": "settings.delete_branch_on_merge", "present": false, "wanted": true}
            ],
            "undo": null
        }]
    });
    let gh_failed_answer = json!({
        "mode": "check",
        "repositories": [{
            "repository": repo,
            "result": "failed",
            "code": "read_failed",
            "differences": [],
            "undo": null
        }]
    });
    let kd = k(
        "checks",
        &format!("settings {repo} settings.delete_branch_on_merge"),
    );
    let ku = k("checks", "unreadable");
    let krepo_u = k("checks", &format!("settings {repo} unreadable"));
    let ksr = k("checks", "settings read failed");

    // 1. t=0 min: hourly --read-settings succeeds; settings.json stores `last_good` and `last_good_repos`.
    f.at(0);
    f.apply_check = json_reply(false, &drift_answer);
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["last_good"]["read_at"], utc(BASE));
    assert_eq!(written["last_good"]["answer"], drift_answer);
    assert_eq!(written["last_good_repos"][repo]["read_at"], utc(BASE));

    for m in (5..=55).step_by(5) {
        f.at(m);
        let v = f.pass();
        assert_eq!(v["detectors"]["checks"]["state"], "ok", "at {m} min: {v}");
    }
    assert_eq!(f.finding(&kd)["state"], "open");

    // 2. t=60 min: transient gh failure inside github/apply --check -> exit 1 with result "failed".
    // Recorded with cause "null", carrying forward both `last_good` and `last_good_repos[repo]` from t=0.
    f.at(60);
    f.apply_check = json_reply(false, &gh_failed_answer);
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["exit"], 1);
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["answer"], gh_failed_answer);
    assert_eq!(written["last_good"]["read_at"], utc(BASE));
    assert_eq!(written["last_good"]["answer"], drift_answer);
    assert_eq!(written["last_good_repos"][repo]["read_at"], utc(BASE));

    // All 12 five-minute passes across the hour (t=65..120) stay `ok` with no failure finding,
    // keeping the open drift finding from `last_good_repos[repo]`.
    for m in (65..=120).step_by(5) {
        f.at(m);
        let v = f.pass();
        assert_eq!(v["detectors"]["checks"]["state"], "ok", "at {m} min: {v}");
        assert_eq!(f.state()["unreadable"].get("checks"), None);
        assert!(!f.findings.contains_key(&ksr));
        assert!(!f.findings.contains_key(&krepo_u));
        assert_eq!(f.finding(&kd)["state"], "open");
        assert!(!f.findings.contains_key(&ku));
    }

    // 3. t=120 min: next hourly read succeeds -> t=125 closes drift.
    f.at(120);
    f.apply_check = json_reply(
        true,
        &json!({
            "mode": "check",
            "repositories": [{
                "repository": repo,
                "result": "same",
                "code": null,
                "differences": [],
                "undo": null
            }]
        }),
    );
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    assert_eq!(written["last_good"]["read_at"], utc(BASE + 120 * 60));
    assert_eq!(
        written["last_good_repos"][repo]["read_at"],
        utc(BASE + 120 * 60)
    );

    f.at(125);
    let v = f.pass_close2();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.finding(&kd)["state"], "closed");

    // 4. Two consecutive hourly `result: "failed"` reads age `repo`'s last good entry past 2h ->
    // `checks` stays `ok` and `settings <repo> unreadable` [act] opens with `read_failed`.
    f.at(180);
    f.apply_check = json_reply(false, &gh_failed_answer);
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    f.at(185);
    assert_eq!(f.pass()["detectors"]["checks"]["state"], "ok");
    assert!(!f.findings.contains_key(&krepo_u));

    f.at(240);
    f.apply_check = json_reply(false, &gh_failed_answer);
    let (written, exit) = f.run(&["--read-settings"]);
    assert_eq!(exit, 0, "{written}");
    assert_eq!(written["cause"], Value::Null);
    f.at(245);
    let v = f.pass();
    assert_eq!(v["detectors"]["checks"]["state"], "ok", "{v}");
    assert_eq!(f.state()["unreadable"].get("checks"), None);
    assert_eq!(f.finding(&krepo_u)["state"], "open");
    assert_eq!(f.finding(&krepo_u)["severity"], "act");
    assert!(
        f.finding(&krepo_u)["evidence"]
            .as_str()
            .unwrap()
            .contains("read_failed")
    );
    assert!(!f.findings.contains_key(&ku));
}

// spec: specs/ap/watch.md#R39
#[test]
fn r39_feed_quota_fixtures_draw_distinct_uuids_for_parallel_probes() {
    let f1 = F::quiet();
    let f2 = F::quiet();
    let u1 = f1.read("/proc/sys/kernel/random/uuid").unwrap();
    let u2 = f2.read("/proc/sys/kernel/random/uuid").unwrap();
    assert_ne!(
        u1, u2,
        "separate test fixtures must not draw identical UUIDs and collide on /tmp/ap-*-quota-<id>"
    );

    // Run two full AGY + Codex --feed-quota fixtures concurrently across threads.
    let run_one = |pct: f64| {
        let mut f = F::quiet();
        let work_root = f.dir.parent().unwrap().to_path_buf();
        let agy_dir = work_root.join("agy-acct");
        let agy_token = agy_dir.join(".gemini/antigravity-cli/antigravity-oauth-token");
        std::fs::create_dir_all(agy_token.parent().unwrap()).unwrap();
        std::fs::write(&agy_token, "synthetic-agy").unwrap();

        let codex_dir = work_root.join("codex-acct");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(codex_dir.join("auth.json"), "{\"auth_mode\":\"chatgpt\"}").unwrap();

        set_policy(
            &mut f,
            json!({
                "accounts": {
                    "agy": [agy_dir.to_string_lossy()],
                    "codex": [codex_dir.to_string_lossy()]
                }
            }),
        );
        f.agy_quota = json_reply(
            true,
            &json!({
                "command": {
                    "data": {
                        "groups": [{
                            "name": "Gemini Models",
                            "buckets": [
                                {"window": "5h", "remaining_fraction": pct / 100.0, "reset_time": "2026-11-19T05:00:00Z"}
                            ]
                        }]
                    }
                }
            }),
        );
        f.codex_quota = Some(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "primary": {"usedPercent": 100.0 - pct, "windowDurationMins": 300, "resetsAt": BASE + 10_800}
                }
            }
        }));
        let (v, exit) = f.run(&["--feed-quota"]);
        assert_eq!(exit, 0, "{v}");
        assert_eq!(f.credit_pools["quota-agy"]["remaining_pct"], pct as i64);
        assert_eq!(f.credit_pools["quota-codex"]["remaining_pct"], pct as i64);
    };

    std::thread::scope(|s| {
        let t1 = s.spawn(|| run_one(70.0));
        let t2 = s.spawn(|| run_one(80.0));
        t1.join().unwrap();
        t2.join().unwrap();
    });
}

// ---- transcripts: a secret spilled in a session record (R50).

/// Sets the modification time of `path` to `secs` since 1970.
fn set_mtime(path: &std::path::Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}
/// Writes `text` as the record `rel` under the fake home, modified at `mtime`; its path.
fn put_record(f: &F, rel: &str, text: &str, mtime: u64) -> String {
    let path = f.home.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    set_mtime(&path, mtime);
    path.to_string_lossy().into_owned()
}
/// Appends `text` to the record `path`, modified at `mtime`.
fn append_record(path: &str, text: &str, mtime: u64) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
    drop(file);
    set_mtime(std::path::Path::new(path), mtime);
}
/// A GitHub token of the scan's form, built at run time around the marker `Zq9Marker`.
fn github_secret() -> String {
    ["gh", "p_", &"Zq9Marker".repeat(4)].concat()
}
/// A pasted sign-in code of the form `oauth code`, built at run time around `Oc7Marker`.
fn oauth_secret() -> String {
    ["4", "/", "0", &"Oc7Marker".repeat(3)].concat()
}
/// The base64 (`url` for base64url) of `bytes`, without padding.
fn b64(bytes: &[u8], url: bool) -> String {
    let abc: &[u8] = if url {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
    } else {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    };
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c.len();
        let v = u32::from(c[0]) << 16
            | u32::from(*c.get(1).unwrap_or(&0)) << 8
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=n {
            out.push(abc[(v >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}
/// Everything a pass leaves where a secret must never be: the answer, the store's findings and
/// log, the action bodies, every call's argv and input, the reads, and every file of the watch
/// directory.
fn everything(f: &F, v: &Value) -> String {
    let mut all = format!(
        "{v}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n",
        f.findings,
        f.log,
        f.bodies(),
        f.calls.borrow(),
        f.reads.borrow()
    );
    for entry in std::fs::read_dir(&f.dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            all.push_str(&String::from_utf8_lossy(&std::fs::read(&path).unwrap()));
        }
    }
    all
}

// spec: specs/ap/watch.md#R50
// spec: specs/ap/watch.md#R4
// spec: specs/ap/watch.md#R19
#[test]
fn transcripts_hit_names_path_and_line_never_the_text() {
    let order = ap::watch::PASS_ORDER;
    assert_eq!(order[..9], ap::watch::DETECTORS);
    assert_eq!(order[9], "storage");
    assert_eq!(order[10], "transcripts");
    let mut f = F::quiet();
    // No record in the window and none kept: the detector is idle, with no search and no entry.
    f.reset();
    let v = f.pass();
    assert_eq!(v["detectors"]["transcripts"], Value::Null, "{v}");
    assert_eq!(f.state()["transcripts"], json!({}));
    assert!(
        f.calls
            .borrow()
            .iter()
            .all(|c| c.1[0] != "search" || c.2["where"]["all"][0]["eq"][1] != "watch:transcripts")
    );
    let now = f.now();
    let secret = github_secret();
    let line = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"use {secret} now\"}}}}");
    let text = format!("{{\"type\":\"user\"}}\n{{\"type\":\"assistant\"}}\n{line}\n");
    let rec = put_record(&f, ".claude/projects/-root-work/s1.jsonl", &text, now - 60);
    // Not sources: a name not ending `.jsonl`, a record older than 30 days, a link under a root,
    // and a root that is a link.
    put_record(&f, ".claude/projects/-root-work/notes.txt", &text, now - 60);
    put_record(
        &f,
        ".claude/projects/-root-old/s0.jsonl",
        &text,
        now - 31 * 86_400,
    );
    let outside = put_record(&f, "elsewhere/brain/c/t.jsonl", &text, now - 60);
    std::os::unix::fs::symlink(&outside, f.home.join(".claude/projects/-root-work/l.jsonl"))
        .unwrap();
    std::fs::create_dir_all(f.home.join(".gemini/antigravity")).unwrap();
    std::os::unix::fs::symlink(
        f.home.join("elsewhere/brain"),
        f.home.join(".gemini/antigravity/brain"),
    )
    .unwrap();
    f.reset();
    f.at(5);
    let v = f.pass();
    let kt = k(
        "transcripts",
        &ap::watch::record_scan::signature("github_token", &rec),
    );
    assert_eq!(v["opened"], json!([kt]), "{v}");
    assert_eq!(
        v["detectors"]["transcripts"],
        json!({"state": "ok", "signals": 1})
    );
    let o = f.finding(&kt);
    assert_eq!(o["detector"], "watch:transcripts");
    assert_eq!(
        (o["kind"].as_str(), o["severity"].as_str()),
        (Some("security"), Some("act"))
    );
    assert!(o["summary"].as_str().unwrap().starts_with(&format!(
        "{}: ",
        ap::watch::record_scan::signature("github_token", &rec)
    )));
    assert_eq!(o["evidence"], format!("1 hit in 1 record: {rec}:3"));
    assert_eq!(
        family("transcripts", o["summary"].as_str().unwrap()).as_deref(),
        Some("secret")
    );
    let size = std::fs::metadata(&rec).unwrap().len();
    assert_eq!(
        f.state()["transcripts"],
        json!({rec.clone(): {"length": size, "lines": 3, "hits": [[3, "github_token"]]}})
    );
    // No byte of the line, of the value or of a digest of either is anywhere.
    let all = everything(&f, &v);
    for leak in [
        secret.clone(),
        "Zq9Marker".to_owned(),
        line.clone(),
        sha(&secret),
        sha(&line),
        sha(&format!("{line}\n")),
    ] {
        assert!(!all.contains(&leak), "leaked: {leak}");
    }
    // The pass made no call to read the records: they are read by the file system.
    assert!(
        f.programs()
            .iter()
            .all(|(_, a)| a.iter().all(|w| !w.contains(".jsonl")))
    );
    // The secret line removed (the record shrank): the next pass closes the finding.
    std::fs::write(&rec, "{\"type\":\"user\"}\n").unwrap();
    set_mtime(std::path::Path::new(&rec), now + 600);
    f.reset();
    f.at(10);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([kt]), "{v}");
    assert_eq!(
        v["detectors"]["transcripts"],
        json!({"state": "ok", "signals": 0})
    );
    assert_eq!(
        f.state()["transcripts"][&rec],
        json!({"length": 16, "lines": 1, "hits": []})
    );
    // A directory of a root that cannot be listed makes the detector unreadable (unless the tests
    // run with a capability that lists it anyway).
    let locked = f.home.join(".claude/projects/-root-locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&locked).is_err() {
        f.at(15);
        let v = f.pass();
        assert_eq!(v["detectors"]["transcripts"]["state"], "unreadable", "{v}");
        assert_eq!(f.state()["transcripts"][&rec]["lines"], 1);
    }
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
}

// spec: specs/ap/watch.md#R50
// spec: specs/ap/watch.md#R7
#[test]
fn transcripts_pasted_sign_in_forms() {
    use ap::watch::record_scan::form;
    let oauth = oauth_secret();
    assert_eq!(
        form(format!("code: {oauth}").as_bytes()),
        Some("oauth code")
    );
    let short = ["4", "/", "0", &"a".repeat(19)].concat();
    assert_eq!(form(format!("code: {short} x").as_bytes()), None);
    let token = |member: &str| {
        let object = format!("{{\"{member}\":\"Et5Marker\",\"expiry\":\"2026-12-31T00:00:00Z\"}}");
        b64(object.as_bytes(), member.len().is_multiple_of(2))
    };
    for member in ["client_secret", "refresh_token", "access_token", "id_token"] {
        let t = token(member);
        assert!(t.len() >= 40 && t.starts_with("eyJ"), "{t}");
        assert_eq!(
            form(format!("pasted {t}==").as_bytes()),
            Some("encoded token"),
            "{member}"
        );
        // Pasted text in a record is a JSON string: after an escaped line feed the run begins.
        let escaped = format!("{{\"text\":\"output:\\n{t}\"}}");
        assert_eq!(form(escaped.as_bytes()), Some("encoded token"), "{member}");
        // A run that begins before `eyJ` is not one.
        assert_eq!(form(format!("pasted x{t}").as_bytes()), None, "{member}");
    }
    // A header without a token member, a short run, and an array are no hit.
    let header = b64(
        b"{\"alg\":\"RS256\",\"typ\":\"JWT\",\"kid\":\"0123456789\"}",
        true,
    );
    assert!(header.len() >= 40);
    assert_eq!(form(format!("jwt {header}.x").as_bytes()), None);
    let tiny = b64(b"{\"id_token\":\"x\"}", true);
    assert!(tiny.len() < 40);
    assert_eq!(form(format!("t {tiny}").as_bytes()), None);
    let array = b64(
        b"[\"access_token\",\"refresh_token\",\"client_secret\"]",
        true,
    );
    assert_eq!(form(format!("t {array}").as_bytes()), None);
    // One line yields one hit, of the first form it holds.
    let both = format!("{} and {oauth}", github_secret());
    assert_eq!(form(both.as_bytes()), Some("github_token"));

    // A pass over the Antigravity roots: one signal per form, newest records first.
    let mut f = F::quiet();
    let now = f.now();
    let older = put_record(
        &f,
        ".gemini/antigravity-cli/brain/c1/transcript.jsonl",
        &format!("a\nb\nc\n{{\"out\":\"{oauth}\"}}\n"),
        now - 3_600,
    );
    let newer = put_record(
        &f,
        ".gemini/antigravity-ide/brain/c2/transcript.jsonl",
        &format!("a\n{{\"out\":\"{oauth}\"}}\nc\n"),
        now - 60,
    );
    let t = token("refresh_token");
    let encoded = put_record(
        &f,
        ".gemini/antigravity/brain/c3/transcript.jsonl",
        &format!("{{\"text\":\"{t}\"}}\n"),
        now - 120,
    );
    f.at(5);
    let v = f.pass();
    let (ko_newer, ko_older, ke) = (
        k(
            "transcripts",
            &ap::watch::record_scan::signature("oauth code", &newer),
        ),
        k(
            "transcripts",
            &ap::watch::record_scan::signature("oauth code", &older),
        ),
        k(
            "transcripts",
            &ap::watch::record_scan::signature("encoded token", &encoded),
        ),
    );
    assert_eq!(v["opened"], json!([ko_newer, ko_older, ke]), "{v}");
    assert_eq!(
        v["detectors"]["transcripts"],
        json!({"state": "ok", "signals": 3})
    );
    assert_eq!(
        f.finding(&ko_newer)["evidence"],
        format!("1 hit in 1 record: {newer}:2")
    );
    assert_eq!(
        f.finding(&ko_older)["evidence"],
        format!("1 hit in 1 record: {older}:4")
    );
    assert_eq!(
        f.finding(&ke)["evidence"],
        format!("1 hit in 1 record: {encoded}:1")
    );
    assert_eq!(f.finding(&ke)["kind"], "security");
    let all = everything(&f, &v);
    for leak in [oauth.as_str(), "Oc7Marker", t.as_str(), "Et5Marker"] {
        assert!(!all.contains(leak), "leaked: {leak}");
    }
}

// spec: specs/ap/watch.md#R50
#[test]
fn transcripts_oauth_code_inside_base64_is_no_hit() {
    use ap::watch::record_scan::{form, scan};
    let oauth = oauth_secret();
    let tail = "Oc7Marker".repeat(3);
    // Inside a base64 run: the byte before `4` is of the base64 alphabet.
    for before in ["A", "z", "9", "+", "/"] {
        let line = format!("{{\"data\":\"iVBORw0KGgo{before}{oauth}\"}}");
        assert_eq!(form(line.as_bytes()), None, "{before}");
    }
    // Standing apart before, but the run goes on into base64 or its padding.
    for after in ["+", "/", "=", "+AAAA", "/AAAA", "=="] {
        let line = format!("{{\"data\":\"{oauth}{after}\"}}");
        assert_eq!(form(line.as_bytes()), None, "{after}");
    }
    // A pasted code standing apart on both sides is a hit: at the line's start and end, in a
    // JSON string, and after a space before a period.
    for line in [
        oauth.clone(),
        format!("{{\"text\":\"{oauth}\"}}"),
        format!("code {oauth}. done"),
        format!("({oauth})"),
    ] {
        assert_eq!(form(line.as_bytes()), Some("oauth code"), "{line}");
    }
    // Fewer than 20 bytes before the run ends is no hit.
    let short = ["4", "/", "0", &tail[..19]].concat();
    assert_eq!(form(format!("\"{short}\"").as_bytes()), None);

    // A hit kept under the earlier form is judged again: a record whose entry holds an
    // `oauth code` hit is read from 0, so an image line loses its hit and a pasted code keeps it.
    let f = F::quiet();
    let now = f.now();
    let home = f.home.join("rejudge");
    let write = |rel: &str, text: &str| {
        let path = home.join(".claude/projects/p").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        set_mtime(&path, now - 60);
        let size = std::fs::metadata(&path).unwrap().len();
        (path.to_string_lossy().into_owned(), size)
    };
    let (image, image_size) = write(
        "image.jsonl",
        &format!("{{\"m\":\"a\"}}\n{{\"data\":\"iVBORw0KGgoA{oauth}+AAAA==\"}}\n"),
    );
    let (pasted, pasted_size) = write("pasted.jsonl", &format!("{{\"text\":\"{oauth}\"}}\n"));
    let (clean, clean_size) = write("clean.jsonl", "{\"m\":\"a\"}\n");
    let prior = json!({
        image.clone(): {"length": image_size, "lines": 2, "hits": [[2, "oauth code"]]},
        pasted.clone(): {"length": pasted_size, "lines": 1, "hits": [[1, "oauth code"]]},
        clean.clone(): {"length": clean_size, "lines": 1, "hits": []},
    });
    let next = scan(&home, now, Some(&prior), 1 << 20).unwrap();
    assert_eq!(
        next.read,
        image_size + pasted_size,
        "the clean record is not read"
    );
    assert_eq!(
        next.state,
        json!({
            image.clone(): {"length": image_size, "lines": 2, "hits": []},
            pasted.clone(): {"length": pasted_size, "lines": 1, "hits": [[1, "oauth code"]]},
            clean.clone(): {"length": clean_size, "lines": 1, "hits": []},
        })
    );
    // A record that does not fit in what is left of the bound keeps its entry unread.
    let kept = scan(&home, now, Some(&prior), 8).unwrap();
    assert_eq!(kept.read, 0);
    assert_eq!(kept.state, prior);
    // Once judged again, an entry without an `oauth code` hit is not read again.
    let after = scan(&home, now, Some(&next.state), 1 << 20).unwrap();
    assert_eq!(after.read, pasted_size);
    assert_eq!(after.state, next.state);

    // A pass: the finding names the pasted code only.
    let mut f = F::quiet();
    let now = f.now();
    put_record(
        &f,
        ".claude/projects/-root-work/img.jsonl",
        &format!("{{\"data\":\"iVBORw0KGgoA{oauth}+AAAA==\"}}\n"),
        now - 120,
    );
    let rec = put_record(
        &f,
        ".claude/projects/-root-work/code.jsonl",
        &format!("a\n{{\"text\":\"{oauth}\"}}\n"),
        now - 60,
    );
    f.at(5);
    let v = f.pass();
    let ko = k(
        "transcripts",
        &ap::watch::record_scan::signature("oauth code", &rec),
    );
    assert_eq!(v["opened"], json!([ko]), "{v}");
    assert_eq!(
        f.finding(&ko)["evidence"],
        format!("1 hit in 1 record: {rec}:2")
    );
    let all = everything(&f, &v);
    for leak in [oauth.as_str(), "Oc7Marker"] {
        assert!(!all.contains(leak), "leaked: {leak}");
    }
}

// spec: specs/ap/watch.md#R50
// spec: specs/ap/watch.md#R8
#[test]
fn transcripts_reads_appended_bytes_only_and_bounds_a_pass() {
    use ap::watch::record_scan::{BOUND, scan};
    assert_eq!(BOUND, 256 * 1024 * 1024);
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    let clean = format!("{{\"m\":\"{}\"}}\n", "a".repeat(secret.len()));
    let dirty = format!("{{\"m\":\"{secret}\"}}\n");
    assert_eq!(clean.len(), dirty.len());
    let rec = put_record(
        &f,
        ".claude/projects/-root-work/s.jsonl",
        &format!("{clean}{clean}"),
        now - 60,
    );
    f.at(1);
    f.pass();
    let len = |n: usize| json!(clean.len() * n);
    assert_eq!(
        f.state()["transcripts"][&rec],
        json!({"length": len(2), "lines": 2, "hits": []})
    );
    // The first line rewritten in place, the size unchanged: the record is not read.
    std::fs::write(&rec, format!("{dirty}{clean}")).unwrap();
    set_mtime(std::path::Path::new(&rec), now + 60);
    f.at(2);
    let v = f.pass();
    assert_eq!(v["detectors"]["transcripts"]["signals"], 0, "{v}");
    // Two lines appended: only they are read, from the scanned length, numbered on.
    let oauth = oauth_secret();
    append_record(&rec, &format!("{clean}{{\"o\":\"{oauth}\"}}\n"), now + 120);
    f.at(3);
    let v = f.pass();
    let ko = k(
        "transcripts",
        &ap::watch::record_scan::signature("oauth code", &rec),
    );
    assert_eq!(v["opened"], json!([ko]), "{v}");
    assert_eq!(
        f.finding(&ko)["evidence"],
        format!("1 hit in 1 record: {rec}:4")
    );
    let size = std::fs::metadata(&rec).unwrap().len();
    assert_eq!(
        f.state()["transcripts"][&rec],
        json!({"length": size, "lines": 4, "hits": [[4, "oauth code"]]})
    );
    // A line not yet ended by a line feed is not scanned; once ended, it is line 5.
    append_record(&rec, "{\"m\":\"tail", now + 180);
    f.at(4);
    f.pass();
    assert_eq!(f.state()["transcripts"][&rec]["length"], size);
    append_record(&rec, "\"}\n", now + 240);
    f.at(5);
    f.pass();
    assert_eq!(f.state()["transcripts"][&rec]["lines"], 5);
    // The record shrank: it is read from 0, and the line rewritten in place is found.
    std::fs::write(&rec, &dirty).unwrap();
    set_mtime(std::path::Path::new(&rec), now + 300);
    f.at(6);
    let v1 = f.pass();
    let kg = k(
        "transcripts",
        &ap::watch::record_scan::signature("github_token", &rec),
    );
    assert_eq!(v1["opened"], json!([kg]), "{v1}");
    assert_eq!(v1["closed"], json!([]));
    f.at(7);
    let v = f.pass();
    assert_eq!(v["closed"], json!([ko]), "{v}");
    assert_eq!(
        f.finding(&kg)["evidence"],
        format!("1 hit in 1 record: {rec}:1")
    );

    // The bound: records newest first, at most `bound` bytes in all; a record not reached keeps
    // its entry and is read on a later pass; one outside the window is dropped.
    let home = f.home.join("bounded");
    let line = format!("{{\"m\":\"{}\"}}\n", "b".repeat(11)); // 20 bytes
    assert_eq!(line.len(), 20);
    let write = |rel: &str, n: usize, mtime: u64| {
        let path = home.join(".claude/projects/p").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, line.repeat(n)).unwrap();
        set_mtime(&path, mtime);
        path.to_string_lossy().into_owned()
    };
    let a = write("a.jsonl", 3, now - 10);
    let b = write("b.jsonl", 3, now - 20);
    let c = write("c.jsonl", 3, now - 30);
    let entry = |n: u64| json!({"length": 20 * n, "lines": n, "hits": []});
    let first = scan(&home, now, None, 100).unwrap();
    assert_eq!(first.read, 100);
    assert_eq!(
        first.state,
        json!({a.clone(): entry(3), b.clone(): entry(2)})
    );
    assert_eq!(first.order, [a.clone(), b.clone()]);
    let second = scan(&home, now, Some(&first.state), 100).unwrap();
    assert_eq!(second.read, 80);
    assert_eq!(
        second.state,
        json!({a.clone(): entry(3), b.clone(): entry(3), c.clone(): entry(3)})
    );
    let third = scan(&home, now, Some(&second.state), 100).unwrap();
    assert_eq!((third.read, &third.state), (0, &second.state));
    // a and c grow by one line; a bound of 20 reaches only a, and c keeps its entry.
    append_record(&a, &line, now - 10);
    append_record(&c, &line, now - 30);
    let fourth = scan(&home, now, Some(&third.state), 20).unwrap();
    assert_eq!(fourth.read, 20);
    assert_eq!(fourth.state[&a], entry(4));
    assert_eq!(fourth.state[&c], entry(3));
    // b falls outside the window of 30 days: its entry is dropped.
    set_mtime(std::path::Path::new(&b), now - 31 * 86_400);
    let fifth = scan(&home, now, Some(&fourth.state), 100).unwrap();
    assert_eq!(fifth.read, 20);
    assert_eq!(
        fifth.state,
        json!({a.clone(): entry(4), c.clone(): entry(4)})
    );
}

// spec: specs/ap/watch.md#R50
// spec: specs/ap/watch.md#R54
#[test]
fn transcripts_dismiss_only_mutes_one_record_and_keeps_legacy_dismissed() {
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    let line = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"use {secret} now\"}}}}\n");
    let rec1 = put_record(&f, ".claude/projects/-root-work/s1.jsonl", &line, now - 60);
    f.at(5);
    let v1 = f.pass();
    let opened1 = v1["opened"].as_array().unwrap();
    assert_eq!(opened1.len(), 1, "{v1}");
    let k1 = opened1[0].as_str().unwrap().to_owned();
    let summary1 = f.finding(&k1)["summary"].as_str().unwrap().to_owned();
    assert!(summary1.starts_with("secret github_token "), "{summary1}");
    assert!(
        !summary1.contains("s1.jsonl") && !summary1.contains(".claude"),
        "path must not be readable in signature: {summary1}"
    );

    // Dismissing the finding for s1 must not mute a hit of the same form in another record.
    f.findings.get_mut(&k1).unwrap()["state"] = json!("dismissed");
    let rec2 = put_record(&f, ".claude/projects/-root-work/s2.jsonl", &line, now - 30);
    f.at(10);
    let v2 = f.pass();
    let opened2 = v2["opened"].as_array().unwrap();
    assert_eq!(opened2.len(), 1, "{v2}");
    let k2 = opened2[0].as_str().unwrap().to_owned();
    assert_ne!(k1, k2);
    assert_eq!(f.finding(&k1)["state"], "dismissed");
    assert_eq!(
        f.finding(&k2)["evidence"],
        format!("1 hit in 1 record: {rec2}:1")
    );
    let all = everything(&f, &v2);
    for leak in [secret.as_str(), "Zq9Marker", &sha(&secret)] {
        assert!(!all.contains(leak), "leaked: {leak}");
    }

    // Legacy dismissed form: a record already seen before the change must not reopen, while a new
    // record of that form still opens its own finding.
    let mut g = F::quiet();
    let gnow = g.now();
    let old_rec = put_record(
        &g,
        ".claude/projects/-root-work/old.jsonl",
        &line,
        gnow - 60,
    );
    let old_size = std::fs::metadata(&old_rec).unwrap().len();
    let legacy = k("transcripts", "secret github_token");
    g.findings.insert(
        legacy.clone(),
        json!({
            "detector": "watch:transcripts",
            "kind": "security",
            "severity": "act",
            "state": "dismissed",
            "summary": "secret github_token: a session record of this host holds a secret of this form",
            "evidence": format!("1 hit in 1 record: {old_rec}:1"),
        }),
    );
    let pre_state = json!({
        "transcripts": {
            old_rec.clone(): {"length": old_size, "lines": 1, "hits": [[1, "github_token"]]}
        },
        "unreadable": {},
        "hysteresis": {}
    });
    std::fs::write(g.dir.join("state.json"), format!("{pre_state}\n")).unwrap();
    g.at(5);
    let g1 = g.pass();
    assert_eq!(g1["opened"], json!([]), "{g1}");
    assert_eq!(g.finding(&legacy)["state"], "dismissed");
    // A second pass still does not open the already-judged record.
    g.at(10);
    let g2 = g.pass();
    assert_eq!(g2["opened"], json!([]), "{g2}");
    // A new record of the same form opens a new finding.
    let new_rec = put_record(
        &g,
        ".claude/projects/-root-work/new.jsonl",
        &line,
        gnow + 300,
    );
    g.at(15);
    let g3 = g.pass();
    assert_eq!(g3["opened"].as_array().unwrap().len(), 1, "{g3}");
    let knew = g3["opened"][0].as_str().unwrap().to_owned();
    assert_ne!(knew, legacy);
    assert_eq!(
        g.finding(&knew)["evidence"],
        format!("1 hit in 1 record: {new_rec}:1")
    );
    // The judged set kept in state.json never exposes the record path or secret.
    let judged = g.state()["transcripts_judged"].to_string();
    assert!(
        !judged.contains("old.jsonl") && !judged.contains(".claude"),
        "{judged}"
    );
    assert!(!rec1.is_empty());
}

// ---- The detector `storage` (R52).

/// One line of the storage check's record, at `at`, with these Stage 3 triggers.
fn storage_line(at: u64, triggers: &Value) -> String {
    let status = if triggers.as_array().unwrap().is_empty() {
        "ok"
    } else {
        "warn"
    };
    json!({"at": utc(at), "status": status, "stage3_triggers": triggers,
        "measurement_failed": [], "thresholds": {"db_mib": 500}})
    .to_string()
}
fn put_storage(f: &mut F, path: &str, lines: &[String]) {
    f.files
        .insert(path.into(), format!("{}\n", lines.join("\n")).into_bytes());
}
fn db_trigger() -> Value {
    json!({"metric": "db_mib", "target": "work", "value": 612.5, "threshold": 500})
}
fn describe_trigger() -> Value {
    json!({"metric": "describe_bytes", "target": "all_domains", "value": 240_000,
        "threshold": 235_930})
}
fn sorted(v: &Value) -> Vec<String> {
    let mut keys: Vec<String> = serde_json::from_value(v.clone()).unwrap();
    keys.sort();
    keys
}

// spec: specs/ap/watch.md#R52
// spec: specs/ap/watch.md#R4
// spec: specs/ap/watch.md#R5
// spec: specs/ap/watch.md#R6
#[test]
fn a_met_stage3_trigger_opens_one_storage_finding() {
    let mut f = F::quiet();
    let (db, describe) = (
        k("storage", "stage3 db_mib work"),
        k("storage", "stage3 describe_bytes all_domains"),
    );
    // Only the newest line counts: the older line's `heads` trigger opens nothing.
    f.at(5);
    let older = storage_line(
        f.now() - 86_400,
        &json!([{"metric": "heads", "target": "all_domains", "value": 60_000, "threshold": 50_000}]),
    );
    let at = f.now() - 3_600;
    let newest = storage_line(at, &json!([db_trigger(), describe_trigger()]));
    put_storage(&mut f, STORAGE_CHECK, &[older.clone(), newest.clone()]);
    let v = f.pass();
    assert_eq!(
        v["detectors"]["storage"],
        json!({"state": "ok", "signals": 2})
    );
    let mut want = vec![db.clone(), describe.clone()];
    want.sort();
    assert_eq!(sorted(&v["opened"]), want, "{v}");
    let found = f.finding(&db).clone();
    assert_eq!(found["detector"], "watch:storage");
    assert_eq!(found["kind"], "incident");
    assert_eq!(found["severity"], "act");
    assert!(
        found["summary"]
            .as_str()
            .unwrap()
            .starts_with("stage3 db_mib work: ")
    );
    let ev = found["evidence"].as_str().unwrap();
    assert!(
        ev.contains(&format!("at {}", utc(at))) && ev.contains("612.5") && ev.contains("500"),
        "{ev}"
    );
    assert!(
        f.finding(&describe)["evidence"]
            .as_str()
            .unwrap()
            .contains("value 240000, threshold 235930")
    );
    // While it stays met it is one finding: nothing within the hour, seen again after it.
    f.at(10);
    let v = f.pass();
    assert_eq!(
        (&v["opened"], &v["seen"], &v["closed"]),
        (&json!([]), &json!([]), &json!([])),
        "{v}"
    );
    f.at(70);
    let v = f.pass();
    assert_eq!(sorted(&v["seen"]), want, "{v}");
    assert_eq!(v["opened"], json!([]));
    // A trigger no longer met closes its finding; an empty list closes the rest.
    let only = storage_line(f.now() - 60, &json!([describe_trigger()]));
    put_storage(&mut f, STORAGE_CHECK, &[newest.clone(), only]);
    f.at(75);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([db.clone()]), "{v}");
    assert!(
        f.finding(&db)["reason"]
            .as_str()
            .unwrap()
            .starts_with("not seen by ap watch storage at ")
    );
    let none = storage_line(f.now() - 60, &json!([]));
    put_storage(&mut f, STORAGE_CHECK, &[newest.clone(), none]);
    f.at(80);
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([describe.clone()]), "{v}");
    // Met again: the closed findings reopen.
    put_storage(&mut f, STORAGE_CHECK, std::slice::from_ref(&newest));
    f.at(85);
    let v = f.pass();
    assert_eq!(sorted(&v["reopened"]), want, "{v}");
    // No record: the family is unknown, and the open finding is neither seen nor closed.
    f.files.remove(STORAGE_CHECK);
    f.at(200);
    let v = f.pass();
    assert_eq!(
        v["detectors"]["storage"],
        json!({"state": "ok", "signals": 0})
    );
    assert!(!v["closed"].as_array().unwrap().contains(&json!(db)), "{v}");
    assert!(!v["seen"].as_array().unwrap().contains(&json!(db)), "{v}");
    assert_eq!(f.finding(&db)["state"], "open");
    // Storage findings come only through the four finding actions of the pass (R19).
    for (action, key) in f.actions() {
        if key.starts_with("watch-storage-") {
            assert!(
                [
                    "open_finding",
                    "see_finding_again",
                    "reopen_finding",
                    "close_finding"
                ]
                .contains(&action.as_str()),
                "{action}"
            );
        }
    }
}

// spec: specs/ap/watch.md#R52
// spec: specs/ap/watch.md#R6
#[test]
fn a_stale_or_bad_storage_line_makes_the_detector_unreadable() {
    let mut f = F::quiet();
    let db = k("storage", "stage3 db_mib work");
    let unreadable = k("storage", "unreadable");
    f.at(5);
    let fresh = storage_line(f.now() - 60, &json!([db_trigger()]));
    put_storage(&mut f, STORAGE_CHECK, std::slice::from_ref(&fresh));
    let v = f.pass();
    assert_eq!(v["opened"], json!([db.clone()]), "{v}");
    // A newest line older than 48 hours: unreadable, its own finding, nothing closed.
    f.at(10);
    let stale = storage_line(f.now() - 48 * 3_600 - 1, &json!([]));
    put_storage(&mut f, STORAGE_CHECK, &[fresh.clone(), stale]);
    let v = f.pass();
    assert_eq!(
        v["detectors"]["storage"],
        json!({"state": "unreadable", "signals": 1})
    );
    assert_eq!(v["opened"], json!([unreadable.clone()]), "{v}");
    assert_eq!(v["closed"], json!([]));
    assert_eq!(f.finding(&db)["state"], "open");
    assert_eq!(f.finding(&unreadable)["severity"], "act");
    assert!(
        f.finding(&unreadable)["evidence"]
            .as_str()
            .unwrap()
            .contains("over 48 hours")
    );
    // A line exactly 48 hours old still reads.
    f.at(15);
    let edge = storage_line(f.now() - 48 * 3_600, &json!([db_trigger()]));
    put_storage(&mut f, STORAGE_CHECK, &[edge]);
    let v = f.pass_close2();
    assert_eq!(v["detectors"]["storage"]["state"], "ok", "{v}");
    assert_eq!(v["closed"], json!([unreadable.clone()]), "{v}");
    // A newest line that is not JSON, one without `stage3_triggers`, a trigger without a metric
    // and a record that cannot be read are each unreadable.
    let bad = [
        "not json".to_owned(),
        json!({"at": utc(f.now())}).to_string(),
        storage_line(f.now(), &json!([{"value": 1}])),
        json!({"at": "yesterday", "stage3_triggers": []}).to_string(),
    ];
    for (i, line) in bad.iter().enumerate() {
        put_storage(&mut f, STORAGE_CHECK, &[fresh.clone(), line.clone()]);
        f.at(20 + 5 * u64::try_from(i).unwrap());
        let v = f.pass();
        assert_eq!(v["detectors"]["storage"]["state"], "unreadable", "{line}");
    }
    f.unreadable.insert(STORAGE_CHECK.into());
    f.at(60);
    let v = f.pass();
    assert_eq!(v["detectors"]["storage"]["state"], "unreadable", "{v}");
}

// spec: specs/ap/watch.md#R52
// spec: specs/ap/watch.md#R7
// spec: specs/ap/watch.md#R6
#[test]
fn telemetry_missing_keeps_open_findings_and_emits_root_free_critical() {
    let mut f = F::quiet();
    let db = k("storage", "stage3 db_mib work");
    // Real scripts/ap-storage-check emits trigger metric `latency_p95_ms` and unknown_metrics
    // metric `latency_p95`.
    let latency = k("storage", "stage3 latency_p95_ms query");
    let root_crit = k("storage", "stage3 root_free_gib_critical /");
    f.at(5);
    let initial = storage_line(
        f.now() - 60,
        &json!([
            db_trigger(),
            {"metric": "latency_p95_ms", "target": "query", "value": 900.0, "threshold": 500.0}
        ]),
    );
    put_storage(&mut f, STORAGE_CHECK, &[initial]);
    let v = f.pass();
    assert_eq!(v["opened"], json!([db.clone(), latency.clone()]), "{v}");
    // Verify obsolete Cloud SQL wording is gone.
    let summary = f.finding(&db)["summary"].as_str().unwrap();
    assert!(!summary.contains("plan the move to Cloud SQL"), "{summary}");

    // MF-11 composite fixture: telemetry_missing (< 20 p95 samples) + root_free_gib_critical (< 15.0 GiB).
    f.at(10);
    let composite = json!({
        "at": utc(f.now() - 60),
        "status": "warn",
        "stage3_triggers": [
            {"metric": "root_free_gib_critical", "target": "/", "value": 12.4, "threshold": 15.0}
        ],
        "unknown_metrics": [
            {
                "metric": "latency_p95",
                "target": "query",
                "status": "unknown",
                "reason": "telemetry_missing",
                "samples": 5,
                "min_samples": 20
            }
        ],
        "measurement_failed": []
    })
    .to_string();
    put_storage(&mut f, STORAGE_CHECK, &[composite]);
    let v1 = f.pass();
    assert_eq!(
        v1["detectors"]["storage"],
        json!({"state": "ok", "signals": 1})
    );
    // Active [act] signal MUST still be emitted and opened on the first pass.
    assert_eq!(v1["opened"], json!([root_crit.clone()]), "{v1}");
    assert_eq!(f.finding(&root_crit)["severity"], "act");
    // On pass 1 neither finding closes yet (M_close = 2 for act).
    assert_eq!(v1["closed"], json!([]), "{v1}");

    // On pass 2, db_mib (measured and clear) closes while latency_p95_ms (frozen by unknown
    // latency_p95) stays open.
    f.at(15);
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["storage"],
        json!({"state": "ok", "signals": 1})
    );
    assert_eq!(v2["opened"], json!([]), "{v2}");
    assert_eq!(v2["closed"], json!([db.clone()]), "{v2}");
    assert_eq!(f.finding(&db)["state"], "closed");
    assert_eq!(f.finding(&latency)["state"], "open");
    assert_eq!(f.finding(&root_crit)["state"], "open");

    // When the record itself is absent, every stage3 metric stays frozen.
    f.files.remove(STORAGE_CHECK);
    f.at(20);
    let v3 = f.pass_close2();
    assert_eq!(v3["closed"], json!([]), "{v3}");
    assert_eq!(f.finding(&latency)["state"], "open");
    assert_eq!(f.finding(&root_crit)["state"], "open");

    // Once a measured line clears all triggers with empty unknown_metrics, latency_p95_ms closes.
    f.at(30);
    let clear = storage_line(f.now() - 60, &json!([]));
    put_storage(&mut f, STORAGE_CHECK, &[clear]);
    let v4 = f.pass_close2();
    let closed = v4["closed"].as_array().unwrap();
    assert!(closed.contains(&json!(latency)), "{v4}");
    assert!(closed.contains(&json!(root_crit)), "{v4}");
    assert_eq!(f.finding(&latency)["state"], "closed");
    assert_eq!(f.finding(&root_crit)["state"], "closed");
}

// spec: specs/ap/watch.md#R52
#[test]
fn the_storage_record_is_the_one_the_policys_measure_member_names() {
    let mut f = F::quiet();
    let custom = "/invented/storage-check.jsonl";
    f.policy = Some(PathBuf::from("/invented/policy.json"));
    f.files.insert(
        "/invented/policy.json".into(),
        json!({"measure": {"storage_check": custom}})
            .to_string()
            .into_bytes(),
    );
    f.at(5);
    // The default record says nothing is met; the named one holds the trigger.
    let quiet = storage_line(f.now() - 60, &json!([]));
    put_storage(&mut f, STORAGE_CHECK, std::slice::from_ref(&quiet));
    let met = storage_line(f.now() - 60, &json!([db_trigger()]));
    put_storage(&mut f, custom, &[met]);
    f.reset();
    let v = f.pass();
    let db = k("storage", "stage3 db_mib work");
    assert!(v["opened"].as_array().unwrap().contains(&json!(db)), "{v}");
    let reads = f.reads.borrow().clone();
    assert!(reads.iter().any(|p| p == custom));
    assert!(!reads.iter().any(|p| p == STORAGE_CHECK));
    // A member that is no absolute path leaves the default.
    f.files.insert(
        "/invented/policy.json".into(),
        json!({"measure": {"storage_check": "storage-check.jsonl"}})
            .to_string()
            .into_bytes(),
    );
    f.at(10);
    f.reset();
    let v = f.pass_close2();
    assert!(v["closed"].as_array().unwrap().contains(&json!(db)), "{v}");
    assert!(f.reads.borrow().iter().any(|p| p == STORAGE_CHECK));
}

// spec: specs/ap/watch.md#R11
#[test]
fn r11_ap_pg_dump_is_read_once_installed() {
    let name = "ap-pg-dump";
    let mut f = F::quiet();
    f.files
        .insert("/proc/uptime".into(), b"260000.00 190000.00\n".to_vec());
    f.show(
        &format!("{name}.timer"),
        &[("LoadState", "loaded"), ("ActiveState", "active")],
    );
    let v = f.pass();
    assert_eq!(
        v["opened"],
        json!([k("services", &format!("timer {name}"))])
    );
    // A daily timer: three intervals are 259,200 seconds.
    f.trigger_age.insert(format!("{name}.timer"), 259_100);
    f.at(5);
    let v = f.pass_close2();
    assert_eq!(
        v["closed"],
        json!([k("services", &format!("timer {name}"))])
    );
    f.trigger_age.insert(format!("{name}.timer"), 259_201);
    f.at(10);
    let v = f.pass();
    assert_eq!(
        v["reopened"],
        json!([k("services", &format!("timer {name}"))])
    );
}

// spec: specs/ap/watch.md#R53
#[test]
fn pc_flow_port_and_idle_open_findings_with_pc_subject_watch_md_r53() {
    let mut f = F::quiet();
    f.policy = Some("/etc/agent-platform/policy.json".into());
    f.files.insert(
        "/etc/agent-platform/policy.json".into(),
        json!({
            "hosts": {
                "pc": {
                    "ssh": "apcheck@ap-checks",
                    "stages": {"ssh": "apstage@ap-stages"}
                }
            }
        })
        .to_string()
        .into_bytes(),
    );
    f.files.insert(
        "/var/lib/agent-platform/measure/load.jsonl".into(),
        json!({
            "at": "2026-11-18T23:55:00Z",
            "load1": 0.5,
            "cpus": 2,
            "agents_slice": null,
            "tailnet": [
                {
                    "peer": "ap-stages",
                    "port": 8080,
                    "opened_by": "peer",
                    "bytes_in": 123,
                    "bytes_out": 456,
                    "sockets": 1,
                    "new": 1
                }
            ]
        })
        .to_string()
        .into_bytes(),
    );
    let v1 = f.pass();
    assert!(
        v1["opened"]
            .as_array()
            .unwrap()
            .contains(&json!(k("host", "pc flow port 8080"))),
        "{v1}"
    );
    // Append a newer load.jsonl minute so pass #2 satisfies R56 N_open = 2 for Info `pc flow idle`.
    let mut load = f.files["/var/lib/agent-platform/measure/load.jsonl"].clone();
    load.extend(b"\n");
    load.extend(
        json!({
            "at": "2026-11-18T23:58:00Z",
            "load1": 0.5,
            "cpus": 2,
            "agents_slice": null,
            "tailnet": [{
                "peer": "ap-stages",
                "port": 8080,
                "opened_by": "peer",
                "bytes_in": 123,
                "bytes_out": 456,
                "sockets": 1,
                "new": 1
            }]
        })
        .to_string()
        .into_bytes(),
    );
    f.files
        .insert("/var/lib/agent-platform/measure/load.jsonl".into(), load);
    let v = f.pass();
    let opened = v["opened"].as_array().unwrap();
    assert!(opened.contains(&json!(k("host", "pc flow idle"))), "{v}");
}

// spec: specs/ap/watch.md#R53
#[test]
fn pc_flow_idle_respects_open_and_ended_pc_runs_watch_md_r53() {
    let mut f = F::quiet();
    f.policy = Some("/etc/agent-platform/policy.json".into());
    f.files.insert(
        "/etc/agent-platform/policy.json".into(),
        json!({
            "hosts": {
                "pc": {
                    "ssh": "apcheck@ap-checks",
                    "stages": {"ssh": "apstage@ap-stages"}
                }
            }
        })
        .to_string()
        .into_bytes(),
    );
    f.files.insert(
        "/var/lib/agent-platform/measure/load.jsonl".into(),
        json!({
            "at": "2026-11-18T23:55:00Z",
            "load1": 0.5,
            "cpus": 2,
            "agents_slice": null,
            "tailnet": [
                {
                    "peer": "ap-stages",
                    "port": 7432,
                    "opened_by": "peer",
                    "bytes_in": 100,
                    "bytes_out": 200,
                    "sockets": 1,
                    "new": 0
                }
            ]
        })
        .to_string()
        .into_bytes(),
    );
    // Open pc run covers 2026-11-18T23:55:00Z: no pc flow idle.
    f.runs.insert(
        "run-pc-open".into(),
        json!({
            "host": {"object_type": "host", "namespace": "ap", "native_key": "pc"},
            "started_at": "2026-11-18T23:50:00Z"
        }),
    );
    let v = f.pass();
    let opened = v["opened"].as_array().unwrap();
    assert!(!opened.contains(&json!(k("host", "pc flow idle"))), "{v}");

    // Ended pc run before 2026-11-18T23:57:00Z: pc flow idle opens.
    f.runs.insert(
        "run-pc-open".into(),
        json!({
            "host": {"object_type": "host", "namespace": "ap", "native_key": "pc"},
            "started_at": "2026-11-18T23:50:00Z",
            "ended_at": "2026-11-18T23:56:00Z"
        }),
    );
    f.files.insert(
        "/var/lib/agent-platform/measure/load.jsonl".into(),
        json!({
            "at": "2026-11-18T23:57:00Z",
            "load1": 0.5,
            "cpus": 2,
            "agents_slice": null,
            "tailnet": [
                {
                    "peer": "ap-stages",
                    "port": 7432,
                    "opened_by": "peer",
                    "bytes_in": 100,
                    "bytes_out": 200,
                    "sockets": 1,
                    "new": 0
                }
            ]
        })
        .to_string()
        .into_bytes(),
    );
    let _ = f.pass();
    // Append a second idle minute after flow_at so R56 N_open = 2 opens `pc flow idle`.
    let mut load = f.files["/var/lib/agent-platform/measure/load.jsonl"].clone();
    load.extend(b"\n");
    load.extend(
        json!({
            "at": "2026-11-18T23:58:00Z",
            "load1": 0.5,
            "cpus": 2,
            "agents_slice": null,
            "tailnet": [{
                "peer": "ap-stages",
                "port": 7432,
                "opened_by": "peer",
                "bytes_in": 100,
                "bytes_out": 200,
                "sockets": 1,
                "new": 0
            }]
        })
        .to_string()
        .into_bytes(),
    );
    f.files
        .insert("/var/lib/agent-platform/measure/load.jsonl".into(), load);
    let v2 = f.pass();
    let opened2 = v2["opened"].as_array().unwrap();
    assert!(opened2.contains(&json!(k("host", "pc flow idle"))), "{v2}");
}

// spec: specs/ap/watch.md#R53
#[test]
fn pc_flow_a_failed_run_search_makes_only_pc_flow_idle_unknown_watch_md_r53() {
    let mut f = F::quiet();
    f.policy = Some("/etc/agent-platform/policy.json".into());
    f.files.insert(
        "/etc/agent-platform/policy.json".into(),
        json!({
            "hosts": {
                "pc": {
                    "ssh": "apcheck@ap-checks",
                    "stages": {"ssh": "apstage@ap-stages"}
                }
            }
        })
        .to_string()
        .into_bytes(),
    );
    // The lines as scripts/ap-load-series writes them: `at` first.
    let series = |at: &str, port: u64| {
        format!(
            r#"{{"at":"{at}","load1":0.5,"cpus":2,"agents_slice":null,"tailnet":[{{"peer":"ap-stages","port":{port},"opened_by":"peer","bytes_in":10,"bytes_out":20,"sockets":1,"new":1}}]}}"#
        )
        .into_bytes()
    };
    // First pass: no pc run is open, so `pc flow idle` opens.
    f.files.insert(
        "/var/lib/agent-platform/measure/load.jsonl".into(),
        series("2026-11-18T23:55:00Z", 7432),
    );
    let _ = f.pass();
    let mut load = f.files["/var/lib/agent-platform/measure/load.jsonl"].clone();
    load.push(b'\n');
    load.extend(series("2026-11-18T23:55:30Z", 7432));
    f.files
        .insert("/var/lib/agent-platform/measure/load.jsonl".into(), load);
    let v = f.pass();
    let idle = k("host", "pc flow idle");
    assert!(
        v["opened"].as_array().unwrap().contains(&json!(idle)),
        "{v}"
    );
    let first_at = f.state()["host"]["flow_at"].as_u64().unwrap();

    // Second pass: the run search fails while the PC peer has a socket on port 8080.
    f.run_search_fails = true;
    let mut lines = series("2026-11-18T23:55:00Z", 7432);
    lines.push(b'\n');
    lines.extend(series("2026-11-18T23:56:00Z", 8080));
    f.files
        .insert("/var/lib/agent-platform/measure/load.jsonl".into(), lines);
    f.at(1);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["state"], "ok", "{v}");
    assert!(
        v["opened"]
            .as_array()
            .unwrap()
            .contains(&json!(k("host", "pc flow port 8080"))),
        "{v}"
    );
    // `pc flow idle` is unknown: neither judged anew nor closed as not seen.
    assert!(
        !v["closed"].as_array().unwrap().contains(&json!(idle)),
        "{v}"
    );
    assert_eq!(f.finding(&idle)["state"], "open");
    assert!(f.state()["host"]["flow_at"].as_u64().unwrap() > first_at);
}

// ---- The triage of the scan's hits (R54): `ap watch --triage-records`.

/// The credential directory of a triage test, beside the fake's watch directory and home.
fn credentials_dir(f: &F) -> PathBuf {
    let dir = f.dir.parent().unwrap().join("credentials");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
/// The triage of `f`, with `creds` for `/etc/agent-platform/credentials/`.
fn triage(f: &mut F, creds: &std::path::Path) -> (Value, u8) {
    let dir = f.dir.clone();
    ap::watch::record_scan::triage(f, &dir, creds)
}
/// Writes `text` to `path`, making its directories.
fn put_file(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

// spec: specs/ap/watch.md#R54
// spec: specs/ap/watch.md#R19
// spec: specs/ap/watch.md#R1
#[test]
fn record_triage_prints_counts_never_the_text() {
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    let code = oauth_secret();
    let line = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"use {secret} now\"}}}}");
    let text = format!("{{\"type\":\"user\"}}\n{{\"type\":\"assistant\"}}\n{line}\n");
    let rec = put_record(&f, ".claude/projects/-root-work/s1.jsonl", &text, now - 60);
    let pasted = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"{code}\"}}}}\n");
    let rec2 = put_record(
        &f,
        ".claude/projects/-root-work/s2.jsonl",
        &pasted,
        now - 120,
    );
    f.at(5);
    let v = f.pass();
    let kg = k(
        "transcripts",
        &ap::watch::record_scan::signature("github_token", &rec),
    );
    let ko = k(
        "transcripts",
        &ap::watch::record_scan::signature("oauth code", &rec2),
    );
    assert_eq!(v["opened"], json!([kg.clone(), ko.clone()]), "{v}");
    let before = f.findings.clone();
    let state = std::fs::read(f.dir.join("state.json")).unwrap();

    // In an agent session it is refused before any read or call.
    for name in [
        "CLAUDE_CODE_SESSION_ID",
        "AGY_CONVERSATION_ID",
        "AP_SESSION_ID",
    ] {
        f.extra_env = vec![(name.to_owned(), "s".to_owned())];
        f.reset();
        let (v, exit) = f.run(&["--triage-records"]);
        assert_eq!(exit, 2, "{v}");
        assert_eq!(
            v,
            json!({"error": {"code": "role_in_environment", "field": "environment", "detail": name}})
        );
        assert!(f.reads.borrow().is_empty() && f.calls.borrow().is_empty());
    }
    f.extra_env = vec![];
    // Not root: refused after reading only its status.
    for (status, uid) in [
        (None, Value::Null),
        (Some("Uid:\t1000\t1000\t1000\t1000\n"), json!(1000)),
    ] {
        if let Some(s) = status {
            f.files
                .insert("/proc/self/status".into(), s.as_bytes().to_vec());
        }
        f.reset();
        let (v, exit) = f.run(&["--triage-records"]);
        assert_eq!(exit, 2, "{v}");
        assert_eq!(
            v,
            json!({"error": {"code": "not_root", "field": "euid", "detail": uid}})
        );
        assert_eq!(*f.reads.borrow(), vec!["/proc/self/status".to_owned()]);
        assert!(f.calls.borrow().is_empty());
    }
    // Another argument beside it is a usage error.
    let (v, exit) = f.run(&["--triage-records", "--feed-quota"]);
    assert_eq!(
        (exit, &v["error"]["code"]),
        (2, &json!("invalid_usage")),
        "{v}"
    );

    // Root, with credential files none of whose values a hit holds.
    f.files
        .insert("/proc/self/status".into(), b"Uid:\t0\t0\t0\t0\n".to_vec());
    let creds = credentials_dir(&f);
    put_file(
        &creds.join("api-key"),
        "Unrelated7Value0Of40Bytes0000000000000000\n",
    );
    put_file(&creds.join("short"), "tiny\n");
    std::os::unix::fs::symlink(f.home.join("elsewhere"), creds.join("linked")).unwrap();
    let account = f.dir.parent().unwrap().join("accounts/claude-a");
    put_file(
        &account.join(".credentials.json"),
        &json!({"claudeAiOauth": {"accessToken": "Unrelated7Access0Token000000", "expiresAt": 1}})
            .to_string(),
    );
    put_file(
        &account.join("settings.json"),
        &json!({"k": secret}).to_string(),
    );
    set_policy(
        &mut f,
        json!({"accounts": {"claude/a": [account.to_string_lossy()]}}),
    );
    put_file(
        &f.home.join(".config/gh/hosts.yml"),
        "github.com:\n    oauth_token: Unrelated7Gh0Token00000000\n    user: someone\n",
    );
    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 0, "{v}");
    let counts = json!({
        "findings": [
            {"finding": kg, "form": "github_token", "hits": 1, "records": 1, "hits_lost": 0, "matches": 0},
            {"finding": ko, "form": "oauth code", "hits": 1, "records": 1, "hits_lost": 0, "matches": 0},
        ],
        // api-key, short, .credentials.json and hosts.yml; the link is not followed.
        "credentials_read": 4,
        "credentials_unreadable": 1,
        "matched_credentials": 0,
    });
    assert_eq!(v, counts);
    // Nothing is applied, searched or written: the findings and state.json are as they were.
    assert!(f.batches.borrow().is_empty());
    assert!(f.calls.borrow().is_empty(), "{:?}", f.calls.borrow());
    assert_eq!(f.findings, before);
    assert_eq!(std::fs::read(f.dir.join("state.json")).unwrap(), state);
    assert!(std::fs::read_to_string(&rec).unwrap().contains(&secret));
    let all = everything(&f, &v);
    for leak in [
        secret.clone(),
        code.clone(),
        "Zq9Marker".to_owned(),
        "Oc7Marker".to_owned(),
        "Unrelated7".to_owned(),
        line.clone(),
        sha(&secret),
        sha(&code),
        sha(&line),
    ] {
        assert!(!all.contains(&leak), "leaked: {leak}");
    }

    // The record rewritten: its hit is lost, and still nothing is applied.
    std::fs::write(
        &rec,
        "{\"type\":\"user\"}\n{\"type\":\"assistant\"}\n{\"m\":\"gone\"}\n",
    )
    .unwrap();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(
        v["findings"][0],
        json!({"finding": kg, "form": "github_token", "hits": 1, "records": 1, "hits_lost": 1, "matches": 0})
    );
    assert_eq!(v["findings"][1]["hits_lost"], 0, "{v}");
    std::fs::remove_file(&rec).unwrap();
    let (v, _) = triage(&mut f, &creds);
    assert_eq!(v["findings"][0]["hits_lost"], 1, "{v}");
    assert!(f.batches.borrow().is_empty());
}

// spec: specs/ap/watch.md#R54
#[test]
fn record_triage_batch_gives_each_action_a_request_id() {
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    let line = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"use {secret} now\"}}}}");
    put_record(
        &f,
        ".claude/projects/-root-work/s1.jsonl",
        &format!("{{\"type\":\"user\"}}\n{line}\n"),
        now - 60,
    );
    f.at(5);
    f.pass();
    f.files
        .insert("/proc/self/status".into(), b"Uid:\t0\t0\t0\t0\n".to_vec());
    let creds = credentials_dir(&f);
    put_file(&creds.join("github-token"), &format!("{secret}\n"));
    put_file(&creds.join("second-token"), &format!("{secret}\n"));
    set_policy(&mut f, json!({"accounts": {}}));
    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!((exit, &v["matched_credentials"]), (0, &json!(2)), "{v}");
    let batches = f.batches.borrow();
    assert_eq!(batches.len(), 1);
    let ids: Vec<&str> = batches[0]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["request_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["1", "2"]);
    assert_eq!(batches[0]["agent"], "ap-record-triage");
    assert_eq!(batches[0]["role"], "watch");
    assert!(batches[0]["request_id"].is_string());
}

// spec: specs/ap/watch.md#R54
#[test]
fn record_triage_leaves_out_the_identifiers_of_the_rclone_configuration() {
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    put_record(
        &f,
        ".claude/projects/-root-work/s1.jsonl",
        &format!("{{\"content\":\"use {secret} now\"}}\n"),
        now - 60,
    );
    f.at(5);
    f.pass();
    f.files
        .insert("/proc/self/status".into(), b"Uid:\t0\t0\t0\t0\n".to_vec());
    let creds = credentials_dir(&f);
    set_policy(&mut f, json!({"accounts": {}}));
    // The same value under every name, so that only the name decides.
    let rclone = f.home.join(".config/rclone/rclone.conf");
    put_file(
        &rclone,
        &format!(
            "[a.b]\nclient_id = {secret}\nroot_folder_id = {secret}\nclient_secret = {secret}\n\
             token = {{\"access_token\":\"{secret}\",\"refresh_token\":\"{secret}\"}}\n"
        ),
    );
    // The same name in another credential file is still a credential.
    let other = creds.join("other.conf");
    put_file(&other, &format!("client_id = {secret}\n"));
    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!((exit, &v["matched_credentials"]), (0, &json!(4)), "{v}");
    for (label, opened) in [
        (format!("{}#a.b.client_secret", rclone.display()), true),
        (format!("{}#a.b.token.access_token", rclone.display()), true),
        (
            format!("{}#a.b.token.refresh_token", rclone.display()),
            true,
        ),
        (format!("{}#client_id", other.display()), true),
        (format!("{}#a.b.client_id", rclone.display()), false),
        (format!("{}#a.b.root_folder_id", rclone.display()), false),
    ] {
        assert_eq!(
            f.findings.contains_key(&k("triage", &label)),
            opened,
            "{label}"
        );
    }
}

// spec: specs/ap/watch.md#R54
#[test]
fn record_triage_reads_the_sign_in_of_codex_behind_its_link() {
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    put_record(
        &f,
        ".claude/projects/-root-work/s1.jsonl",
        &format!("{{\"content\":\"use {secret} now\"}}\n"),
        now - 60,
    );
    f.at(5);
    f.pass();
    f.files
        .insert("/proc/self/status".into(), b"Uid:\t0\t0\t0\t0\n".to_vec());
    let creds = credentials_dir(&f);
    // The same value under every name, so that only the name decides.
    let auth = f.home.join(".codex/auth.json");
    put_file(
        &auth,
        &json!({
            "OPENAI_API_KEY": secret,
            "last_refresh": secret,
            "tokens": {
                "access_token": secret, "id_token": secret, "refresh_token": secret,
                "account_id": secret, "login_owner_id": secret,
                "oauth_provenance": {"client_id": secret, "issuer": secret},
            },
        })
        .to_string(),
    );
    // The account the policy names holds a link to it, which is counted and not followed.
    let account = f.home.join(".codex-template");
    std::fs::create_dir_all(&account).unwrap();
    std::os::unix::fs::symlink(&auth, account.join("auth.json")).unwrap();
    set_policy(
        &mut f,
        json!({"accounts": {"codex": account.to_string_lossy()}}),
    );
    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(
        (
            exit,
            &v["matched_credentials"],
            &v["credentials_unreadable"]
        ),
        (0, &json!(4), &json!(1)),
        "{v}"
    );
    for (member, opened) in [
        ("OPENAI_API_KEY", true),
        ("tokens.access_token", true),
        ("tokens.id_token", true),
        ("tokens.refresh_token", true),
        ("last_refresh", false),
        ("tokens.account_id", false),
        ("tokens.login_owner_id", false),
        ("tokens.oauth_provenance.client_id", false),
        ("tokens.oauth_provenance.issuer", false),
    ] {
        let label = format!("{}#{member}", auth.display());
        assert_eq!(
            f.findings.contains_key(&k("triage", &label)),
            opened,
            "{label}"
        );
    }
}

// spec: specs/ap/watch.md#R54
#[test]
fn record_triage_match_opens_one_urgent_finding_per_credential() {
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    let line = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"use {secret} now\"}}}}");
    let text = format!("{{\"type\":\"user\"}}\n{line}\n{line}\n");
    let s1 = put_record(&f, ".claude/projects/-root-work/s1.jsonl", &text, now - 60);
    let s2 = put_record(
        &f,
        ".claude/projects/-root-work/s2.jsonl",
        &format!("{line}\n"),
        now - 90,
    );
    f.at(5);
    let v = f.pass();
    let kg1 = k(
        "transcripts",
        &ap::watch::record_scan::signature("github_token", &s1),
    );
    let kg2 = k(
        "transcripts",
        &ap::watch::record_scan::signature("github_token", &s2),
    );
    assert_eq!(v["opened"], json!([kg1.clone(), kg2.clone()]), "{v}");
    f.files
        .insert("/proc/self/status".into(), b"Uid:\t0\t0\t0\t0\n".to_vec());
    let creds = credentials_dir(&f);
    // Equal digests: the file's trimmed content is the value.
    put_file(&creds.join("github-token"), &format!("{secret}\n"));
    let account = f.dir.parent().unwrap().join("accounts/claude-a");
    // A JSON leaf equal to the hit, and a leaf holding it at depth 2.
    put_file(
        &account.join(".credentials.json"),
        &json!({"oauth": {"token": secret}}).to_string(),
    );
    put_file(
        &account.join("sub/gh-auth.json"),
        &json!({"header": format!("Bearer {secret}")}).to_string(),
    );
    // Not listed: a name without a word, and a file at depth 3.
    put_file(
        &account.join("sub/other.json"),
        &json!({"v": secret}).to_string(),
    );
    put_file(
        &account.join("sub/deep/token.json"),
        &json!({"v": secret}).to_string(),
    );
    set_policy(
        &mut f,
        json!({"accounts": {"claude/a": account.to_string_lossy()}}),
    );
    put_file(
        &f.home.join(".config/rclone/rclone.conf"),
        "[remote]\ntype = drive\ntoken = {\"access_token\":\"Unrelated7Drive0Token00000\"}\n",
    );
    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(
        v,
        json!({
            "findings": [
                {"finding": kg1, "form": "github_token", "hits": 2, "records": 1,
                    "hits_lost": 0, "matches": 2},
                {"finding": kg2, "form": "github_token", "hits": 1, "records": 1,
                    "hits_lost": 0, "matches": 1},
            ],
            "credentials_read": 4,
            "credentials_unreadable": 0,
            "matched_credentials": 3,
        })
    );
    let labels = [
        format!(
            "{}#oauth.token",
            account.join(".credentials.json").display()
        ),
        format!("{}#header", account.join("sub/gh-auth.json").display()),
        creds.join("github-token").display().to_string(),
    ];
    let mut of = [format!("{kg1} (2)"), format!("{kg2} (1)")];
    of.sort();
    let expected_evidence = format!("3 hits in 2 records, of the findings {}", of.join(", "));
    for label in &labels {
        let o = f.finding(&k("triage", label));
        assert_eq!(o["detector"], "watch:triage");
        assert_eq!(o["kind"], "security");
        assert_eq!(o["severity"], "urgent");
        assert_eq!(o["state"], "open");
        assert_eq!(
            o["summary"],
            format!("credential match {label}: rotation owed (3 hits in 2 records)")
        );
        assert_eq!(o["evidence"], expected_evidence);
    }
    let triaged: Vec<&String> = f
        .findings
        .iter()
        .filter(|(_, o)| o["detector"] == "watch:triage")
        .map(|(key, _)| key)
        .collect();
    assert_eq!(triaged.len(), 3);
    assert!(
        triaged
            .iter()
            .all(|key| key.starts_with("watch-triage-") && key.len() == 29)
    );
    // One batch, claiming `watch` as `ap-record-triage`; the findings of R50 are left as they were.
    {
        let batches = f.batches.borrow();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0]["agent"], "ap-record-triage");
        assert_eq!(batches[0]["role"], "watch");
        let kinds: Vec<&str> = batches[0]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["action_type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, vec!["open_finding"; 3]);
    }
    assert_eq!(f.finding(&kg1)["state"], "open");
    assert_eq!(f.finding(&kg1)["severity"], "act");
    assert_eq!(f.finding(&kg2)["state"], "open");
    assert_eq!(f.finding(&kg2)["severity"], "act");

    // Again: each is seen again; then a closed one is reopened.
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!((exit, &v["matched_credentials"]), (0, &json!(3)), "{v}");
    let again = k("triage", &labels[0]);
    f.findings.get_mut(&again).unwrap()["state"] = json!("closed");
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 0, "{v}");
    {
        let batches = f.batches.borrow();
        assert_eq!(batches.len(), 3);
        let kinds = |b: &Value| -> Vec<String> {
            b["actions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["action_type"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(kinds(&batches[1]), vec!["see_finding_again"; 3]);
        let mut third = kinds(&batches[2]);
        third.sort();
        assert_eq!(
            third,
            ["reopen_finding", "see_finding_again", "see_finding_again"]
        );
    }
    assert_eq!(f.finding(&again)["state"], "open");
    // A refused batch is named by its code, exit 1.
    f.refuse.insert("action_batch".into(), "busy".into());
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 1, "{v}");
    assert_eq!(v["failed"], json!({"code": "busy"}));
    assert_eq!(v["matched_credentials"], 3);

    let mut all = everything(&f, &v);
    all.push_str(&format!("{:?}", f.batches.borrow()));
    for leak in [
        secret.clone(),
        "Zq9Marker".to_owned(),
        "Unrelated7".to_owned(),
        line.clone(),
        sha(&secret),
        sha(&line),
    ] {
        assert!(!all.contains(&leak), "leaked: {leak}");
    }
}

// spec: specs/ap/watch.md#R7
// spec: specs/ap/watch.md#R30
#[test]
fn r30_pc_down_suppressed_by_active_host_hold_and_counts_pc_queue_timeout_reached() {
    let mut f = F::quiet();
    pc_policy(&mut f);
    f.at(15);
    let now = f.now();
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now - 600, "local", json!("pc_unreachable"))],
    );
    // 1. Active hold on host `pc` suppresses opening `pc down`.
    f.pc_active_holds = Some(Ok(1));
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "{v}");
    assert_eq!(v["detectors"]["host"]["signals"], json!(0));
    // 2. Store read error (`unknown_function`) continues cleanly and opens `pc down`.
    f.pc_active_holds = Some(Err("unknown_function".into()));
    let v = f.pass();
    assert_eq!(v["opened"], json!([pc_key()]), "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "open");
    // 3. Active hold does not falsely close an already-open `pc down` finding.
    f.at(20);
    f.pc_active_holds = Some(Ok(1));
    let v = f.pass();
    assert_eq!(v["closed"], json!([]), "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "open");
    // 4. `cloud_queue_timeout` never counts as a `pc down` reading (does not close `pc down`).
    f.at(25);
    let now = f.now();
    f.pc_active_holds = Some(Ok(0));
    put(
        &mut f,
        CHECKS_LOG,
        &[
            checks_line(now - 600, "local", json!("pc_unreachable")),
            checks_line(now - 60, "local", json!("cloud_queue_timeout")),
        ],
    );
    let v = f.pass();
    assert_eq!(v["closed"], json!([]), "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "open");
    // 5. `pc_queue_timeout` proves the probe answered (`reached`) and closes `pc down`.
    f.at(30);
    let now = f.now();
    put(
        &mut f,
        CHECKS_LOG,
        &[
            checks_line(now - 600, "local", json!("pc_unreachable")),
            checks_line(now - 30, "local", json!("pc_queue_timeout")),
        ],
    );
    let v = f.pass_close2();
    assert_eq!(v["closed"], json!([pc_key()]), "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "closed");
    // 6. Door line with `pc_queue_timeout` also counts as `reached` (re-check against unreachable).
    f.at(35);
    let now = f.now();
    put(
        &mut f,
        CHECKS_LOG,
        &[checks_line(now - 300, "local", json!("pc_unreachable"))],
    );
    put(
        &mut f,
        DOOR_LOG,
        &[door_line(
            now - 10,
            0,
            json!("check"),
            Value::Null,
            json!("pc_queue_timeout"),
        )],
    );
    let v = f.pass();
    assert_eq!(v["reopened"], json!([]), "{v}");
    assert_eq!(f.finding(&pc_key())["state"], "closed");
}

fn jline(v: Value) -> String {
    serde_json::to_string(&v).unwrap()
}

fn j_start(unit: &str, inv: &str, ts_secs: u64, cursor: &str) -> String {
    jline(json!({
        "__CURSOR": cursor,
        "__REALTIME_TIMESTAMP": (ts_secs * 1_000_000).to_string(),
        "UNIT": unit,
        "INVOCATION_ID": inv,
        "MESSAGE_ID": "7d4958e842da4a758f6c1cdc7b36dcc5",
        "MESSAGE": format!("Starting {unit}...")
    }))
}

fn j_pass(service: &str, inv: &str, ts_secs: u64, cursor: &str, members: Value) -> String {
    let payload = json!({
        "schema": 1,
        "service": service,
        "invocation": inv,
        "members": members
    });
    jline(json!({
        "__CURSOR": cursor,
        "__REALTIME_TIMESTAMP": (ts_secs * 1_000_000).to_string(),
        "_SYSTEMD_UNIT": service,
        "_SYSTEMD_INVOCATION_ID": inv,
        "MESSAGE": format!("AP_PASS {payload}")
    }))
}

fn j_finished(unit: &str, inv: &str, ts_secs: u64, cursor: &str) -> String {
    jline(json!({
        "__CURSOR": cursor,
        "__REALTIME_TIMESTAMP": (ts_secs * 1_000_000).to_string(),
        "UNIT": unit,
        "INVOCATION_ID": inv,
        "MESSAGE_ID": "39f53479d3a045ac8e11786248231fbf",
        "MESSAGE": format!("Finished {unit}.")
    }))
}

fn j_failed(unit: &str, inv: &str, ts_secs: u64, cursor: &str, result: &str) -> String {
    jline(json!({
        "__CURSOR": cursor,
        "__REALTIME_TIMESTAMP": (ts_secs * 1_000_000).to_string(),
        "UNIT": unit,
        "INVOCATION_ID": inv,
        "UNIT_RESULT": result,
        "MESSAGE_ID": "d9b373ed55a64feb8242e02dbe79a49c",
        "MESSAGE": format!("{unit}: Failed with result '{result}'.")
    }))
}

// spec: specs/ap/watch.md#R7
// spec: specs/ap/watch.md#R10
// spec: specs/ap/watch.md#R13
#[test]
fn pass_order_stays_fifteen_and_pass_family_registered_on_delivery_and_records() {
    assert_eq!(ap::watch::PASS_ORDER.len(), 15);
    assert!(ap::watch::PASS_ORDER.contains(&"holds"));
    assert_eq!(ap::watch::PASS_ORDER.last(), Some(&"ci"));
    assert!(!ap::watch::PASS_ORDER.contains(&"service-pass"));
    assert_eq!(
        family("delivery", "pass roles roles_install_failed").as_deref(),
        Some("pass")
    );
    assert_eq!(
        family("records", "pass remote_copy remote_copy_failed").as_deref(),
        Some("pass")
    );
    assert_eq!(family("services", "pass unit exit-code"), None);
}

// spec: specs/ap/watch.md#R10
#[test]
fn delivery_pass_feed_deduplicates_covered_causes_ignores_skipped_and_is_idempotent() {
    let mut f = F::quiet();
    let inv1 = "11111111111144448888aaaaaaaa0001";
    let t = f.now() - 120;
    f.deliver = Some(json!({
        "at": utc(t),
        "end": "failed",
        "code": "roles_install_failed",
        "outcome": "failed",
        "tip": "a".repeat(40),
        "checkouts": [{"path": "/invented/b", "from": "a", "to": "b", "result": "dirty"}],
        "pc": {"host": "pc", "target": "t", "from": "a", "to": "b", "result": "differs", "code": "engine_differs"}
    }));
    let journal1 = [
        j_start("ap-deliver.service", inv1, t, "c1"),
        j_pass(
            "ap-deliver.service",
            inv1,
            t + 5,
            "c2",
            json!([
                {"member": "deliver", "member_result": "failed", "reason_code": "roles_install_failed", "detail": ""},
                {"member": "roles", "member_result": "failed", "reason_code": "roles_install_failed", "detail": ""},
                {"member": "installer:migrate", "member_result": "failed", "reason_code": "roles_install_failed", "detail": ""},
                {"member": "checkout:abcdef123456", "member_result": "failed", "reason_code": "dirty", "detail": ""},
                {"member": "spoke:pc", "member_result": "failed", "reason_code": "engine_differs", "detail": ""},
                {"member": "scripts:ap-batch-vertex", "member_result": "skipped", "reason_code": "busy", "detail": ""},
                {"member": "scripts:ap-batch-claude", "member_result": "failed", "reason_code": "write_failed", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv1, t + 6, "c3"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal1));

    // Pass 1:
    // - `end failed roles_install_failed` opens (urgent); NO duplicate `pass roles` or `pass installer:migrate`
    // - `checkout` and `pc` open; NO duplicate `pass checkout:*` or `pass spoke:pc`
    // - `skipped` (`scripts:ap-batch-vertex`) opens nothing
    // - genuinely separate failure (`scripts:ap-batch-claude` `write_failed`) opens ONE `pass` finding
    let v1 = f.pass();
    let opened: BTreeSet<String> = v1["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        opened,
        BTreeSet::from([
            k("delivery", "end failed roles_install_failed"),
            k("delivery", "checkout /invented/b dirty"),
            k("delivery", "pc pc differs engine_differs"),
            k("delivery", "pass scripts:ap-batch-claude write_failed"),
        ]),
        "{v1}"
    );
    assert_eq!(f.service_passes.len(), 1);
    assert_eq!(
        f.service_passes["sp-deliver-11111111111144448888aaaaaaaa0001"]["outcome"],
        "failed"
    );
    assert_eq!(f.state()["delivery"]["pass_cursor"], "c3");
    assert_eq!(f.pass_reused.get(), 0);

    // Pass 2: quiet journal (no new invocations), cursor passed cleanly, finding stays open, no re-record.
    f.reset();
    f.journalctl_out.insert("ap-deliver.service".into(), ok(""));
    let v2 = f.pass();
    assert_eq!(v2["closed"], json!([]), "{v2}");
    assert_eq!(
        f.finding(&k("delivery", "pass scripts:ap-batch-claude write_failed"))["state"],
        "open"
    );
    assert!(f.programs().iter().any(|(p, a)| {
        p == "journalctl" && a.windows(2).any(|w| w == ["--after-cursor", "c3"])
    }));
    assert_eq!(f.service_passes.len(), 1);
    assert_eq!(f.pass_reused.get(), 0);

    // Pass 3: scripts:ap-batch-claude succeeds -> closes pass finding cleanly.
    let inv2 = "11111111111144448888aaaaaaaa0002";
    let t2 = f.now();
    f.deliver = Some(json!({
        "at": utc(t2),
        "end": "installed",
        "code": null,
        "outcome": "installed",
        "tip": "a".repeat(40),
        "checkouts": [],
        "pc": {"host": "pc", "target": "t", "from": "a", "to": "a", "result": "same", "code": null}
    }));
    let journal2 = [
        j_start("ap-deliver.service", inv2, t2, "c4"),
        j_pass(
            "ap-deliver.service",
            inv2,
            t2 + 3,
            "c5",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "installed", "detail": ""},
                {"member": "roles", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "scripts:ap-batch-claude", "member_result": "ok", "reason_code": "same", "detail": ""},
                {"member": "spoke:pc", "member_result": "ok", "reason_code": "same", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv2, t2 + 4, "c6"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal2));
    let v3 = f.pass_close2();
    assert_eq!(
        f.finding(&k("delivery", "pass scripts:ap-batch-claude write_failed"))["state"],
        "closed",
        "{v3}"
    );
    assert_eq!(f.service_passes.len(), 2);
    assert_eq!(f.state()["delivery"]["pass_cursor"], "c6");
    assert_eq!(f.pass_reused.get(), 0);
}

// spec: specs/ap/watch.md#R10
#[test]
fn delivery_pass_preserves_intermittent_cloud_spoke_finding_across_gaps() {
    let mut f = F::quiet();
    let inv1 = "22222222222244448888aaaaaaaa0001";
    let t = f.now() - 60;
    let journal1 = [
        j_start("ap-deliver.service", inv1, t, "d1"),
        j_pass(
            "ap-deliver.service",
            inv1,
            t + 2,
            "d2",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "spoke:cloud", "member_result": "failed", "reason_code": "engine_differs", "detail": ""},
                {"member": "spoke:pc_stage", "member_result": "failed", "reason_code": "engine_differs", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv1, t + 3, "d3"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal1));
    let v1 = f.pass();
    let ck = k("delivery", "pass spoke:cloud engine_differs");
    let pk = k("delivery", "pass spoke:pc_stage engine_differs");
    let opened: BTreeSet<String> = v1["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(opened, BTreeSet::from([ck.clone(), pk.clone()]), "{v1}");

    // Gap 1: real production codes `cloud_unreachable` / `pc_unreachable` -> both stay open, no new *_unreachable finding.
    let inv2 = "22222222222244448888aaaaaaaa0002";
    let journal2 = [
        j_start("ap-deliver.service", inv2, t + 300, "d4"),
        j_pass(
            "ap-deliver.service",
            inv2,
            t + 302,
            "d5",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "spoke:cloud", "member_result": "failed", "reason_code": "cloud_unreachable", "detail": ""},
                {"member": "spoke:pc_stage", "member_result": "failed", "reason_code": "pc_unreachable", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv2, t + 303, "d6"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal2));
    let v2 = f.pass();
    assert_eq!(v2["opened"], json!([]), "{v2}");
    assert_eq!(v2["closed"], json!([]), "{v2}");
    assert_eq!(f.finding(&ck)["state"], "open");
    assert_eq!(f.finding(&pk)["state"], "open");

    // Gap 2: spoke:cloud skipped -> stays open.
    let inv3 = "22222222222244448888aaaaaaaa0003";
    let journal3 = [
        j_start("ap-deliver.service", inv3, t + 600, "d7"),
        j_pass(
            "ap-deliver.service",
            inv3,
            t + 602,
            "d8",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "spoke:cloud", "member_result": "skipped", "reason_code": "pc_held", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv3, t + 603, "d9"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal3));
    let v3 = f.pass();
    assert_eq!(v3["closed"], json!([]), "{v3}");
    assert_eq!(f.finding(&ck)["state"], "open");
    assert_eq!(f.finding(&pk)["state"], "open");
    assert_eq!(f.service_passes.len(), 3);

    // Recovery: spoke:cloud and spoke:pc_stage ok -> close cleanly.
    let inv4 = "22222222222244448888aaaaaaaa0004";
    let journal4 = [
        j_start("ap-deliver.service", inv4, t + 900, "d10"),
        j_pass(
            "ap-deliver.service",
            inv4,
            t + 902,
            "d11",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "spoke:cloud", "member_result": "ok", "reason_code": "same", "detail": ""},
                {"member": "spoke:pc_stage", "member_result": "ok", "reason_code": "same", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv4, t + 903, "d12"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal4));
    let v4 = f.pass_close2();
    let closed: BTreeSet<String> = v4["closed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(closed, BTreeSet::from([ck.clone(), pk.clone()]), "{v4}");
    assert_eq!(f.finding(&ck)["state"], "closed");
    assert_eq!(f.finding(&pk)["state"], "closed");
}

// spec: specs/ap/watch.md#R10
#[test]
fn delivery_pass_reads_both_lines_of_a_run_once_it_has_ended() {
    let mut f = F::quiet();
    let inv = "99999999999944448888aaaaaaaa0001";
    let t = f.now() - 60;
    // The first run installed the pair with a unit file that failed; the second found it current.
    let first = j_pass(
        "ap-deliver.service",
        inv,
        t + 20,
        "e2",
        json!([
            {"member": "deliver", "member_result": "ok", "reason_code": "installed", "detail": ""},
            {"member": "units", "member_result": "failed", "reason_code": "units_failed", "detail": "failed=1"},
            {"member": "etc", "member_result": "failed", "reason_code": "fetch_failed", "detail": ""}
        ]),
    );
    let second = j_pass(
        "ap-deliver.service",
        inv,
        t + 30,
        "e3",
        json!([
            {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
            {"member": "units", "member_result": "skipped", "reason_code": "not_run", "detail": ""},
            {"member": "etc", "member_result": "ok", "reason_code": "same", "detail": ""}
        ]),
    );
    let mut journal = vec![j_start("ap-deliver.service", inv, t, "e1"), first];
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal.join("\n")));
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "still running: {v}");
    assert!(f.service_passes.is_empty());

    journal.push(second);
    journal.push(j_finished("ap-deliver.service", inv, t + 31, "e4"));
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal.join("\n")));
    let v = f.pass();
    let units = k("delivery", "pass units units_failed");
    assert_eq!(v["opened"], json!([units]), "{v}");
    let pass = &f.service_passes["sp-deliver-99999999999944448888aaaaaaaa0001"];
    assert_eq!(pass["ended_at"], utc(t + 30));
}

// spec: specs/ap/watch.md#R13
#[test]
fn records_pass_feed_opens_failed_member_and_ignores_busy_skipped() {
    let mut f = F::quiet();
    let inv1 = "33333333333344448888aaaaaaaa0001";
    let t = f.now() - 120;
    let journal1 = [
        j_start("ont-backup.service", inv1, t, "b1"),
        j_pass(
            "ont-backup.service",
            inv1,
            t + 4,
            "b2",
            json!([
                {"member": "config", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "backup", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "remote_copy", "member_result": "failed", "reason_code": "remote_copy_failed", "detail": "step=copyto,exit=1,class=network"}
            ]),
        ),
        j_finished("ont-backup.service", inv1, t + 5, "b3"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ont-backup.service".into(), ok(&journal1));
    let v1 = f.pass();
    let bk = k("records", "pass remote_copy remote_copy_failed");
    assert_eq!(v1["opened"], json!([bk]), "{v1}");
    assert_eq!(
        f.service_passes["sp-backup-33333333333344448888aaaaaaaa0001"]["outcome"],
        "degraded"
    );

    // Busy skipped backup run: outcome is ok, does not open a spurious finding.
    let inv2 = "33333333333344448888aaaaaaaa0002";
    let journal2 = [
        j_start("ont-backup.service", inv2, t + 300, "b4"),
        j_pass(
            "ont-backup.service",
            inv2,
            t + 301,
            "b5",
            json!([
                {"member": "lock", "member_result": "skipped", "reason_code": "busy", "detail": ""},
                {"member": "backup", "member_result": "skipped", "reason_code": "busy", "detail": ""}
            ]),
        ),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ont-backup.service".into(), ok(&journal2));
    let v2 = f.pass();
    assert_eq!(v2["opened"], json!([]), "{v2}");
    assert_eq!(
        f.service_passes["sp-backup-33333333333344448888aaaaaaaa0002"]["outcome"],
        "ok"
    );
}

// spec: specs/ap/watch.md#R10
// spec: specs/ap/watch.md#R13
#[test]
fn unit_only_failure_without_ap_pass_opens_pass_unit_and_recovers() {
    let mut f = F::quiet();
    let inv_d = "44444444444444448888aaaaaaaa0001";
    let inv_b = "55555555555544448888aaaaaaaa0001";
    let t = f.now() - 60;
    f.journalctl_out.insert(
        "ap-deliver.service".into(),
        ok(&[
            j_start("ap-deliver.service", inv_d, t, "u1"),
            j_failed("ap-deliver.service", inv_d, t + 2, "u2", "exit-code"),
        ]
        .join("\n")),
    );
    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&[
            j_start("ont-backup.service", inv_b, t, "r1"),
            j_failed("ont-backup.service", inv_b, t + 3, "r2", "timeout"),
        ]
        .join("\n")),
    );
    let v = f.pass();
    let kd = k("delivery", "pass unit exit-code");
    let kb = k("records", "pass unit timeout");
    let opened: BTreeSet<String> = v["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(opened, BTreeSet::from([kd.clone(), kb.clone()]), "{v}");
    assert_eq!(
        f.service_passes["sp-deliver-44444444444444448888aaaaaaaa0001"]["outcome"],
        "failed"
    );
    assert_eq!(
        f.service_passes["sp-backup-55555555555544448888aaaaaaaa0001"]["outcome"],
        "failed"
    );

    // Next invocation emits AP_PASS -> clears `pass unit ...`.
    let inv_d2 = "44444444444444448888aaaaaaaa0002";
    let inv_b2 = "55555555555544448888aaaaaaaa0002";
    let pass_d2 = j_pass(
        "ap-deliver.service",
        inv_d2,
        t + 60,
        "u3",
        json!([{"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""}]),
    );
    let finished_d2 = j_finished("ap-deliver.service", inv_d2, t + 61, "u4");
    f.journalctl_out.insert(
        "ap-deliver.service".into(),
        ok(&format!("{pass_d2}\n{finished_d2}")),
    );
    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&j_pass(
            "ont-backup.service",
            inv_b2,
            t + 60,
            "r3",
            json!([{"member": "backup", "member_result": "ok", "reason_code": "ok", "detail": ""}]),
        )),
    );
    let v2 = f.pass_close2();
    let closed: BTreeSet<String> = v2["closed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(closed, BTreeSet::from([kd, kb]), "{v2}");
}

// spec: specs/ap/watch.md#R10
#[test]
fn cursor_replay_after_store_outage_is_idempotent_without_request_id_reused() {
    let mut f = F::quiet();
    let inv = "66666666666644448888aaaaaaaa0001";
    let t = f.now() - 60;
    let journal = [
        j_start("ont-backup.service", inv, t, "x1"),
        j_pass(
            "ont-backup.service",
            inv,
            t + 5,
            "x2",
            json!([{"member": "backup", "member_result": "ok", "reason_code": "ok", "detail": ""}]),
        ),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ont-backup.service".into(), ok(&journal));

    // 1. Store refuses record_service_pass -> exit 1, cursor NOT advanced.
    f.refuse
        .insert("record_service_pass".into(), "store_busy".into());
    let (v1, exit1) = f.run(&[]);
    assert_eq!(exit1, 1, "{v1}");
    assert!(f.state()["records"].get("pass_cursor").is_none());
    assert_eq!(f.service_passes.len(), 0);

    // 2. Store recovers -> applies cleanly and saves cursor.
    f.refuse.remove("record_service_pass");
    let v2 = f.pass();
    assert_eq!(v2["failed"], json!([]), "{v2}");
    assert_eq!(f.state()["records"]["pass_cursor"], "x2");
    assert_eq!(f.service_passes.len(), 1);
    assert_eq!(f.pass_reused.get(), 0);

    // 3. Simulate lost cursor (state.json lost) with trailing Finished now present ->
    //    replays exact same request_id + canonical params -> already_applied, ZERO request_id_reused!
    let _ = std::fs::remove_file(f.dir.join("state.json"));
    let journal_with_finish = format!(
        "{journal}\n{}",
        j_finished("ont-backup.service", inv, t + 9, "x3")
    );
    f.journalctl_out
        .insert("ont-backup.service".into(), ok(&journal_with_finish));
    let v3 = f.pass();
    assert_eq!(v3["failed"], json!([]), "{v3}");
    assert_eq!(f.pass_replays.get(), 1);
    assert_eq!(f.pass_reused.get(), 0);
    assert_eq!(f.state()["records"]["pass_cursor"], "x3");
}

// spec: specs/ap/watch.md#R7
// spec: specs/ap/watch.md#R13
#[test]
fn journalctl_failure_keeps_records_readable_and_preserves_open_pass_finding() {
    let mut f = F::quiet();
    let inv = "77777777777744448888aaaaaaaa0001";
    let t = f.now() - 60;
    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&j_pass(
            "ont-backup.service",
            inv,
            t + 2,
            "j1",
            json!([{"member": "remote_verify", "member_result": "failed", "reason_code": "remote_verify_failed", "detail": ""}]),
        )),
    );
    let bk = k("records", "pass remote_verify remote_verify_failed");
    assert_eq!(f.pass()["opened"], json!([bk]));

    f.journalctl_out
        .insert("ont-backup.service".into(), failed("journal unavailable"));
    let v2 = f.pass();
    assert_eq!(v2["detectors"]["records"]["state"], "ok", "{v2}");
    assert_eq!(v2["closed"], json!([]), "{v2}");
    assert_eq!(f.finding(&bk)["state"], "open");
    assert_eq!(f.state()["records"]["pass_cursor"], "j1");
}

// spec: specs/ap/watch.md#R10
#[test]
fn journalctl_uses_all_and_preserves_ap_pass_over_4kib_and_skips_bad_member() {
    let mut f = F::quiet();
    let inv = "88888888888844448888aaaaaaaa0001";
    let t = f.now() - 60;
    let mut members: Vec<Value> = vec![
        json!({"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""}),
        json!({"member": "", "member_result": "failed", "reason_code": "bad_entry", "detail": ""}),
    ];
    for i in 0..45 {
        members.push(json!({
            "member": format!("checkout:{i:012x}"),
            "member_result": "ok",
            "reason_code": "current",
            "detail": "x".repeat(40)
        }));
    }
    members.push(json!({
        "member": "merges",
        "member_result": "failed",
        "reason_code": "merges_failed",
        "detail": "failed=1"
    }));
    let line = j_pass("ap-deliver.service", inv, t + 2, "l1", json!(members));
    assert!(
        line.len() > 4096,
        "expected >4 KiB AP_PASS line, got {}",
        line.len()
    );
    let finished = j_finished("ap-deliver.service", inv, t + 3, "l2");
    f.journalctl_out.insert(
        "ap-deliver.service".into(),
        ok(&format!("{line}\n{finished}")),
    );
    let v = f.pass();
    assert!(f.programs().iter().any(|(p, a)| {
        p == "journalctl"
            && a.iter().any(|x| x == "--all")
            && a.windows(2).any(|w| w == ["-n", "+250"])
    }));
    let mk = k("delivery", "pass merges merges_failed");
    assert_eq!(v["opened"], json!([mk]), "{v}");
    assert_eq!(
        f.service_passes["sp-deliver-88888888888844448888aaaaaaaa0001"]["outcome"],
        "degraded"
    );
}

#[test]
fn compliance_detects_missing_review_unit_and_banned_models() {
    let mut f = F::quiet();
    f.extra_env.push((
        "AP_COMPLIANCE_REVIEW_CUTOFF".into(),
        "2026-12-19T05:31:00Z".into(),
    ));
    f.extra_env.push((
        "AP_COMPLIANCE_RUN_CUTOFF".into(),
        "2026-12-19T07:00:00Z".into(),
    ));
    let pre_cutoff = "2026-12-19T05:30:59Z";
    let post_cutoff = "2026-12-19T05:31:00Z";
    let pre_run_cutoff = "2026-12-19T06:59:59Z";
    let post_run_cutoff = "2026-12-19T07:00:00Z";
    f.reviews = vec![
        (
            "rev-pre".into(),
            json!({"started_at": pre_cutoff, "unit": null}),
        ),
        (
            "rev-ok".into(),
            json!({"started_at": post_cutoff, "unit": {"native_key": "u1"}}),
        ),
        (
            "rev-bad".into(),
            json!({"started_at": post_cutoff, "unit": null}),
        ),
        (
            "rev-packet-intent".into(),
            json!({"started_at": post_cutoff, "kind": "packet", "unit": null, "intent": {"native_key": "forest-keeper-interaction"}}),
        ),
        (
            "rev-packet-orphan".into(),
            json!({"started_at": post_cutoff, "kind": "packet", "unit": null}),
        ),
    ];
    f.runs = BTreeMap::from([
        (
            "run-pre-xhigh".into(),
            json!({"started_at": pre_run_cutoff, "model": "gemini-helium-xhigh"}),
        ),
        (
            "run-good".into(),
            json!({"started_at": post_run_cutoff, "model": "gemini-helium-high"}),
        ),
        (
            "run-xhigh".into(),
            json!({"started_at": post_run_cutoff, "model": "gemini-helium-xhigh"}),
        ),
        (
            "run-contrib".into(),
            json!({"started_at": post_run_cutoff, "model": "gpt-5-contributor"}),
        ),
    ]);
    let v = f.pass();
    let rk_bad = k("compliance", "review_unit_missing rev-bad");
    let rk_orphan = k("compliance", "review_unit_missing rev-packet-orphan");
    let mk_xhigh = k("compliance", "banned_model_run run-xhigh");
    let mk_contrib = k("compliance", "banned_model_run run-contrib");
    assert_eq!(
        v["detectors"]["compliance"],
        json!({"state": "ok", "signals": 4}),
        "{v}"
    );
    let opened: BTreeSet<String> = v["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    for expected in [&rk_bad, &rk_orphan, &mk_xhigh, &mk_contrib] {
        assert!(opened.contains(expected), "{v}");
    }
    assert!(
        !opened.contains(&k("compliance", "review_unit_missing rev-packet-intent"))
            && !opened.contains(&k("compliance", "review_unit_missing rev-pre"))
            && !opened.contains(&k("compliance", "banned_model_run run-good"))
            && !opened.contains(&k("compliance", "banned_model_run run-pre-xhigh")),
        "{v}"
    );
    assert!(
        f.finding(&rk_bad)["evidence"]
            .as_str()
            .unwrap()
            .contains("rev-bad")
    );
    assert!(
        f.finding(&mk_xhigh)["evidence"]
            .as_str()
            .unwrap()
            .contains("gemini-helium-xhigh")
    );

    // Search failure marks detector unreadable without closing open findings.
    f.review_search_fails = true;
    let v_err = f.pass();
    assert_eq!(
        v_err["detectors"]["compliance"]["state"], "unreadable",
        "{v_err}"
    );
    assert_eq!(f.finding(&rk_bad)["state"], "open");
    assert_eq!(f.finding(&mk_xhigh)["state"], "open");

    // Clearing offenders closes compliance findings after M_close = 2 clean passes (R56).
    f.review_search_fails = false;
    f.reviews
        .retain(|(k, _)| k != "rev-bad" && k != "rev-packet-orphan");
    f.runs
        .retain(|k, _| k == "run-good" || k == "run-pre-xhigh");
    let v_ok = f.pass();
    assert_eq!(
        v_ok["detectors"]["compliance"],
        json!({"state": "ok", "signals": 0}),
        "{v_ok}"
    );
    assert_eq!(f.finding(&rk_bad)["state"], "open");
    assert_eq!(f.finding(&mk_xhigh)["state"], "open");
    f.at(10);
    let _ = f.pass();
    assert_eq!(f.finding(&rk_bad)["state"], "closed");
    assert_eq!(f.finding(&rk_orphan)["state"], "closed");
    assert_eq!(f.finding(&mk_xhigh)["state"], "closed");
    assert_eq!(f.finding(&mk_contrib)["state"], "closed");
}

#[test]
fn compliance_closes_offence_after_24h_and_opens_second_per_row() {
    let mut f = F::quiet();
    let now = f.now();
    let old_cutoff = utc(now - 48 * 3_600);
    f.extra_env
        .push(("AP_COMPLIANCE_REVIEW_CUTOFF".into(), old_cutoff.clone()));
    f.extra_env
        .push(("AP_COMPLIANCE_RUN_CUTOFF".into(), old_cutoff));

    let at_23h = utc(now - 23 * 3_600);
    let at_1h = utc(now - 3_600);
    f.reviews = vec![("rev-1".into(), json!({"started_at": at_23h, "unit": null}))];
    f.runs = BTreeMap::from([(
        "run-1".into(),
        json!({"started_at": at_23h, "model": "gemini-helium-xhigh"}),
    )]);

    let v1 = f.pass();
    let r1 = k("compliance", "review_unit_missing rev-1");
    let m1 = k("compliance", "banned_model_run run-1");
    let opened1: BTreeSet<&str> = v1["opened"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(opened1.contains(r1.as_str()), "{v1}");
    assert!(opened1.contains(m1.as_str()), "{v1}");

    // A second offence opens its own distinct finding while the first is still open.
    f.reviews
        .push(("rev-2".into(), json!({"started_at": at_1h, "unit": null})));
    f.runs.insert(
        "run-2".into(),
        json!({"started_at": at_1h, "model": "gpt-5-contributor"}),
    );
    f.at(5);
    let v2 = f.pass();
    let r2 = k("compliance", "review_unit_missing rev-2");
    let m2 = k("compliance", "banned_model_run run-2");
    let opened2: BTreeSet<&str> = v2["opened"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(opened2.contains(r2.as_str()), "{v2}");
    assert!(opened2.contains(m2.as_str()), "{v2}");

    // Two hours later the first offences are 25 hours old and close; the second offences stay open.
    f.at(120);
    let _ = f.pass();
    f.at(125);
    let v3 = f.pass();
    let closed3: BTreeSet<&str> = v3["closed"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(closed3.contains(r1.as_str()), "{v3}");
    assert!(closed3.contains(m1.as_str()), "{v3}");
    assert_eq!(f.finding(&r1)["state"], "closed");
    assert_eq!(f.finding(&m1)["state"], "closed");
    assert_eq!(f.finding(&r2)["state"], "open");
    assert_eq!(f.finding(&m2)["state"], "open");
}

// spec: specs/ap/watch.md#R56
#[test]
fn w16_r56_info_hysteresis_opens_on_2_and_closes_on_3_and_error_freezes() {
    let mut f = F::quiet();
    let key = k("host", "slice memory high");
    // F::quiet() already recorded memory_high = 0, so high 6 is breach #1 (deferred by N_open=2).
    f.files.insert(MEMORY_EVENTS.into(), b"high 6\n".to_vec());
    f.at(5);
    let v = f.pass();
    assert_eq!(v["opened"], json!([]), "Info must not open on 1st breach");
    // Rise counter -> 7 (2nd consecutive Info breach within 60m hold): opens!
    f.files.insert(MEMORY_EVENTS.into(), b"high 7\n".to_vec());
    f.at(10);
    let v = f.pass();
    assert!(v["opened"].as_array().unwrap().contains(&json!(key)));
    assert_eq!(f.finding(&key)["severity"], "info");

    // Advance past 60m hold so signal clears: 1st clean pass keeps open.
    f.at(80);
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    // 2nd clean pass keeps open (Info M_close = 3).
    f.at(85);
    let v = f.pass();
    assert_eq!(v["closed"], json!([]));
    // Detector error freezes clear_streak at 2 (never closes!).
    f.dead.insert("df".into());
    f.at(90);
    let v = f.pass();
    assert_eq!(v["detectors"]["host"]["state"], "unreadable");
    assert_eq!(v["closed"], json!([]));
    assert_eq!(f.finding(&key)["state"], "open");
    // Detector recovers: 3rd clean pass closes!
    f.dead.clear();
    f.at(95);
    let v = f.pass();
    assert!(v["closed"].as_array().unwrap().contains(&json!(key)));
}

// spec: specs/ap/watch.md#R56
#[test]
fn w16_r56_pre_upgrade_open_info_not_regated_and_warn_state_loads() {
    let mut f = F::quiet();
    let key = k("host", "slice memory high");
    // Plant pre-upgrade open Info finding with RECENT last_seen_at + legacy state.json holding "warn".
    f.plant(
        &key,
        stored("host", "slice memory high: x", "info", "open", BASE),
    );
    std::fs::write(
        f.dir.join("state.json"),
        serde_json::to_vec(&json!({
            "host": {"memory_high": 6, "memory_high_at": BASE},
            "hysteresis": {
                key.clone(): {
                    "detector": "host",
                    "breach_streak": 0,
                    "clear_streak": 0,
                    "severity": "warn"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    f.files.insert(MEMORY_EVENTS.into(), b"high 7\n".to_vec());
    f.at(5);
    let _ = f.pass();
    // Legacy "warn" loaded cleanly and streak incremented to 1 on open finding (not reset/dropped).
    assert_eq!(f.state()["hysteresis"][&key]["breach_streak"], 1);
    assert_eq!(f.finding(&key)["state"], "open");
}

// spec: specs/ap/watch.md#R56
#[test]
fn w16_r56_unopened_info_unknown_family_freezes_streak() {
    let mut f = F::quiet();
    f.policy = Some("/etc/agent-platform/policy.json".into());
    f.files.insert(
        "/etc/agent-platform/policy.json".into(),
        json!({"hosts": {"pc": {"ssh": "apcheck@ap-checks", "stages": {"ssh": "apstage@ap-stages"}}}})
            .to_string()
            .into_bytes(),
    );
    let series = |at: &str| {
        format!(
            r#"{{"at":"{at}","load1":0.5,"cpus":2,"agents_slice":null,"tailnet":[{{"peer":"ap-stages","port":7432,"opened_by":"peer","bytes_in":10,"bytes_out":20,"sockets":1,"new":1}}]}}"#
        )
        .into_bytes()
    };
    let idle = k("host", "pc flow idle");
    // Pass 1: 1st Info breach (N_open = 2 defers opening, breach_streak = 1 saved with family).
    f.files.insert(
        "/var/lib/agent-platform/measure/load.jsonl".into(),
        series("2026-11-18T23:55:00Z"),
    );
    assert_eq!(f.pass()["opened"], json!([]));
    assert_eq!(f.state()["hysteresis"][&idle]["breach_streak"], 1);
    assert_eq!(f.state()["hysteresis"][&idle]["family"], "pc flow idle");

    // Pass 2: run search fails -> `pc flow idle` is unknown; unopened streak MUST freeze, not prune!
    f.run_search_fails = true;
    f.at(5);
    let v2 = f.pass();
    assert!(
        !v2["opened"].as_array().unwrap().contains(&json!(idle)),
        "{v2}"
    );
    assert_eq!(f.state()["hysteresis"][&idle]["breach_streak"], 1);

    // Pass 3: run search recovers + 2nd breach -> opens immediately (streak reached 2).
    f.run_search_fails = false;
    let mut load = f.files["/var/lib/agent-platform/measure/load.jsonl"].clone();
    load.push(b'\n');
    load.extend(series("2026-11-18T23:56:00Z"));
    f.files
        .insert("/var/lib/agent-platform/measure/load.jsonl".into(), load);
    f.at(10);
    let v = f.pass();
    assert!(
        v["opened"].as_array().unwrap().contains(&json!(idle)),
        "{v}"
    );
}

// spec: specs/ap/deliver.md#R84
#[test]
fn r84_deliver_ci_pending_grace_and_immediate_failed_unverified() {
    // <= 30m pending is silent (keeps open unrelated `end` finding), > 30m escalates to Act.
    let mut f = F::quiet();
    let kp = k("delivery", "end refused deliver_ci_pending");
    let other = k("delivery", "end refused dirty");
    f.plant(
        &other,
        stored("delivery", "end refused dirty: x", "act", "open", BASE),
    );
    for m in [0, 10, 20, 30] {
        let d = f.deliver.as_mut().unwrap();
        (d["end"], d["code"]) = (json!("refused"), json!("deliver_ci_pending"));
        f.at(m);
        f.reset();
        let v = f.pass();
        assert_eq!(v["opened"], json!([]), "minute {m}: {v}");
        assert_eq!(f.finding(&other)["state"], "open", "minute {m}");
    }
    f.at(35);
    let v = f.pass();
    assert_eq!(v["opened"], json!([kp]), "{v}");
    assert_eq!(f.finding(&kp)["severity"], "act");

    // Failed and unverified escalate immediately at t = 0.
    for code in ["deliver_ci_failed", "deliver_ci_unverified"] {
        let mut f = F::quiet();
        let d = f.deliver.as_mut().unwrap();
        (d["end"], d["code"]) = (json!("refused"), json!(code));
        f.at(0);
        let v = f.pass();
        let want = k("delivery", &format!("end refused {code}"));
        assert_eq!(v["opened"], json!([want]), "{code}: {v}");
        assert_eq!(f.finding(&want)["severity"], "act", "{code}");
    }
}

// spec: specs/ap/deliver.md#R84
#[test]
fn r84_deliver_ci_pending_cross_tip_starvation_escalates() {
    // E-7: T1 pending for 20 min, then T2 pending for 15 min (35 min continuous) -> Severity::Act.
    let mut f = F::quiet();
    let kp = k("delivery", "end refused deliver_ci_pending");
    for (m, tip) in [
        (0, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        (20, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
        (25, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
        (35, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
    ] {
        let d = f.deliver.as_mut().unwrap();
        (d["end"], d["code"], d["tip"]) =
            (json!("refused"), json!("deliver_ci_pending"), json!(tip));
        f.at(m);
        let v = f.pass();
        if m < 35 {
            assert_eq!(v["opened"], json!([]), "minute {m}: {v}");
        } else {
            assert_eq!(v["opened"], json!([kp]), "minute {m}: {v}");
            assert_eq!(f.finding(&kp)["severity"], "act");
        }
    }
}

// spec: specs/ap/watch.md#R9
// spec: specs/ap/watch.md#R13
#[test]
fn records_ingests_pg_dump_services_with_scoped_state_and_independent_findings() {
    let mut f = F::quiet();
    let t = f.now() - 120;
    let inv_b = "aaaa0000000044448888aaaaaaaa0001";
    let inv_h = "bbbb0000000044448888aaaaaaaa0001";
    let inv_d = "cccc0000000044448888aaaaaaaa0001";

    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&j_pass(
            "ont-backup.service",
            inv_b,
            t,
            "b1",
            json!([{"member": "backup", "member_result": "ok", "reason_code": "ok", "detail": ""}]),
        )),
    );
    f.journalctl_out.insert(
        "ap-pg-dump-hot.service".into(),
        ok(&j_pass(
            "ap-pg-dump-hot.service",
            inv_h,
            t + 10,
            "h1",
            json!([{"member": "pg_dump", "member_result": "failed", "reason_code": "pg_dump_failed", "detail": ""}]),
        )),
    );
    f.journalctl_out.insert(
        "ap-pg-dump.service".into(),
        ok(&j_pass(
            "ap-pg-dump.service",
            inv_d,
            t + 20,
            "d1",
            json!([{"member": "pg_dump", "member_result": "ok", "reason_code": "ok", "detail": ""}]),
        )),
    );

    let v1 = f.pass();
    let pk = k("records", "pass pg_dump pg_dump_failed");
    assert_eq!(v1["opened"], json!([pk]), "{v1}");
    assert_eq!(
        f.service_passes["sp-backup-aaaa0000000044448888aaaaaaaa0001"]["outcome"],
        "ok"
    );
    assert_eq!(
        f.service_passes["sp-pg-dump-hot-bbbb0000000044448888aaaaaaaa0001"]["outcome"],
        "failed"
    );
    assert_eq!(
        f.service_passes["sp-pg-dump-hot-bbbb0000000044448888aaaaaaaa0001"]["next_due_by"],
        utc(t + 10 + 3 * 3_600)
    );
    assert_eq!(
        f.service_passes["sp-pg-dump-cccc0000000044448888aaaaaaaa0001"]["outcome"],
        "ok"
    );
    assert_eq!(
        f.service_passes["sp-pg-dump-cccc0000000044448888aaaaaaaa0001"]["next_due_by"],
        utc(t + 20 + 3 * 86_400)
    );

    // State keys are strictly scoped per service; ont-backup.service keys remain intact.
    let rec = &f.state()["records"];
    assert_eq!(rec["pass_cursor"], "b1");
    assert_eq!(rec["pass_seen"], json!([inv_b]));
    assert!(rec.get("pass_active").is_none());
    assert_eq!(rec["pg_dump_hot_pass_cursor"], "h1");
    assert_eq!(rec["pg_dump_hot_pass_seen"], json!([inv_h]));
    assert!(
        rec["pg_dump_hot_pass_active"]
            .get("pass pg_dump pg_dump_failed")
            .is_some()
    );
    assert_eq!(rec["pg_dump_pass_cursor"], "d1");
    assert_eq!(rec["pg_dump_pass_seen"], json!([inv_d]));
    assert!(rec.get("pg_dump_pass_active").is_none());

    // Passing daily dump or failing hot journalctl must NOT clear the hot failure finding.
    let inv_d2 = "cccc0000000044448888aaaaaaaa0002";
    f.journalctl_out.insert(
        "ap-pg-dump-hot.service".into(),
        failed("journal unavailable"),
    );
    f.journalctl_out.insert(
        "ap-pg-dump.service".into(),
        ok(&j_pass(
            "ap-pg-dump.service",
            inv_d2,
            t + 300,
            "d2",
            json!([{"member": "pg_dump", "member_result": "ok", "reason_code": "ok", "detail": ""}]),
        )),
    );
    let v2 = f.pass();
    assert_eq!(v2["detectors"]["records"]["state"], "ok", "{v2}");
    assert_eq!(v2["closed"], json!([]), "{v2}");
    assert_eq!(f.finding(&pk)["state"], "open");
    assert_eq!(f.state()["records"]["pg_dump_hot_pass_cursor"], "h1");
    assert_eq!(f.state()["records"]["pg_dump_pass_cursor"], "d2");
    assert_eq!(f.state()["records"]["pass_cursor"], "b1");

    // Hot dump recovers -> finding closes cleanly.
    let inv_h2 = "bbbb0000000044448888aaaaaaaa0002";
    f.journalctl_out.insert(
        "ap-pg-dump-hot.service".into(),
        ok(&j_pass(
            "ap-pg-dump-hot.service",
            inv_h2,
            t + 600,
            "h2",
            json!([{"member": "pg_dump", "member_result": "ok", "reason_code": "ok", "detail": ""}]),
        )),
    );
    let v3 = f.pass_close2();
    assert_eq!(v3["closed"], json!([pk]), "{v3}");
    assert_eq!(f.state()["records"]["pg_dump_hot_pass_cursor"], "h2");
}

// spec: specs/ap/watch.md#R13
#[test]
fn records_deduplicates_identical_pg_dump_failure_signals_across_services() {
    let mut f = F::quiet();
    let t = f.now() - 60;
    let inv_h = "dddd0000000044448888aaaaaaaa0001";
    let inv_d = "eeee0000000044448888aaaaaaaa0001";
    f.journalctl_out.insert(
        "ap-pg-dump-hot.service".into(),
        ok(&j_pass(
            "ap-pg-dump-hot.service",
            inv_h,
            t,
            "dh1",
            json!([{"member": "pg_dump", "member_result": "failed", "reason_code": "pg_dump_failed", "detail": ""}]),
        )),
    );
    f.journalctl_out.insert(
        "ap-pg-dump.service".into(),
        ok(&j_pass(
            "ap-pg-dump.service",
            inv_d,
            t + 5,
            "dd1",
            json!([{"member": "pg_dump", "member_result": "failed", "reason_code": "pg_dump_failed", "detail": ""}]),
        )),
    );
    let v = f.pass();
    let pk = k("records", "pass pg_dump pg_dump_failed");
    assert_eq!(v["opened"], json!([pk]), "{v}");
    assert_eq!(v["detectors"]["records"]["signals"], 1, "{v}");
    assert_eq!(v["failed"], json!([]), "{v}");
}

// spec: specs/ap/watch.md#R10
// spec: specs/ap/watch.md#R13
#[test]
fn ok_pass_clears_vanished_member_keeps_unreachable_spoke_and_never_reopens() {
    let mut f = F::quiet();
    let t = f.now() - 120;

    // Pass 1: a removable member, backup_script, two intermittent spokes, and a retired spoke fail.
    let inv1 = "ffff0000000044448888aaaaaaaa0001";
    let journal1 = [
        j_start("ap-deliver.service", inv1, t, "v1"),
        j_pass(
            "ap-deliver.service",
            inv1,
            t + 2,
            "v2",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "archive_scripts:prune", "member_result": "failed", "reason_code": "write_failed", "detail": ""},
                {"member": "backup_script", "member_result": "failed", "reason_code": "write_failed", "detail": ""},
                {"member": "spoke:cloud", "member_result": "failed", "reason_code": "engine_differs", "detail": ""},
                {"member": "spoke:pc_stage", "member_result": "failed", "reason_code": "engine_differs", "detail": ""},
                {"member": "spoke:retired", "member_result": "failed", "reason_code": "engine_differs", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv1, t + 3, "v3"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal1));
    let v1 = f.pass();
    let ak = k("delivery", "pass archive_scripts:prune write_failed");
    let bsk = k("delivery", "pass backup_script write_failed");
    let ck = k("delivery", "pass spoke:cloud engine_differs");
    let pk = k("delivery", "pass spoke:pc_stage engine_differs");
    let sk = k("delivery", "pass spoke:retired engine_differs");
    let opened: BTreeSet<String> = v1["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        opened,
        BTreeSet::from([ak.clone(), bsk.clone(), ck.clone(), pk.clone(), sk.clone()]),
        "{v1}"
    );
    assert_eq!(
        f.alerts(),
        json!([{"class": "delivery", "unit": "ap-deliver.service", "code": "write_failed"}])
    );

    // Pass 1b: deliver is ok, but backup_script is skipped/busy -> not a clean pass, so nothing clears.
    let inv1b = "ffff0000000044448888aaaaaaaa001b";
    let journal1b = [
        j_start("ap-deliver.service", inv1b, t + 30, "v3a"),
        j_pass(
            "ap-deliver.service",
            inv1b,
            t + 32,
            "v3b",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "backup_script", "member_result": "skipped", "reason_code": "busy", "detail": ""},
                {"member": "spoke:cloud", "member_result": "failed", "reason_code": "cloud_unreachable", "detail": ""},
                {"member": "spoke:pc_stage", "member_result": "expected_offline", "reason_code": "deferred_offline", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv1b, t + 33, "v3c"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal1b));
    let _ = f.pass();
    let v1b = f.pass();
    assert_eq!(v1b["closed"], json!([]), "{v1b}");
    assert_eq!(f.finding(&ak)["state"], "open");
    assert_eq!(f.finding(&bsk)["state"], "open");
    assert_eq!(f.finding(&ck)["state"], "open");
    assert_eq!(f.finding(&pk)["state"], "open");
    assert_eq!(f.finding(&sk)["state"], "open");

    // Pass 2: a clean non-busy pass drops archive_scripts:prune and spoke:retired, reports
    // backup_script ok, while both intermittent spokes cannot be reached. The vanished members
    // and backup_script close, the delivery alert ends, and the two unreachable spokes stay.
    let inv2 = "ffff0000000044448888aaaaaaaa0002";
    let journal2 = [
        j_start("ap-deliver.service", inv2, t + 60, "v4"),
        j_pass(
            "ap-deliver.service",
            inv2,
            t + 62,
            "v5",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "backup_script", "member_result": "ok", "reason_code": "same", "detail": ""},
                {"member": "spoke:cloud", "member_result": "failed", "reason_code": "cloud_unreachable", "detail": ""},
                {"member": "spoke:pc_stage", "member_result": "expected_offline", "reason_code": "deferred_offline", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv2, t + 63, "v6"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal2));
    let v2 = f.pass_close2();
    let closed2: BTreeSet<String> = v2["closed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        closed2,
        BTreeSet::from([ak.clone(), bsk.clone(), sk.clone()]),
        "{v2}"
    );
    assert_eq!(f.finding(&ak)["state"], "closed");
    assert_eq!(f.finding(&bsk)["state"], "closed");
    assert_eq!(f.finding(&sk)["state"], "closed");
    assert_eq!(f.finding(&ck)["state"], "open");
    assert_eq!(f.finding(&pk)["state"], "open");
    assert_eq!(f.alerts(), json!([]));

    // Next pass with a quiet journal must not reopen the closed finding.
    f.journalctl_out.insert("ap-deliver.service".into(), ok(""));
    let v3 = f.pass();
    assert_eq!(v3["reopened"], json!([]), "{v3}");
    assert_eq!(f.finding(&ak)["state"], "closed");
    assert_eq!(f.alerts(), json!([]));

    // Triage-closed case: a member fails, is closed externally, and then vanishes from an ok pass.
    // Neither that pass nor the next may reopen the finding.
    let inv3 = "ffff0000000044448888aaaaaaaa0003";
    let journal3 = [
        j_start("ap-deliver.service", inv3, t + 120, "v7"),
        j_pass(
            "ap-deliver.service",
            inv3,
            t + 122,
            "v8",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "archive_scripts:legacy", "member_result": "failed", "reason_code": "write_failed", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv3, t + 123, "v9"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal3));
    let lk = k("delivery", "pass archive_scripts:legacy write_failed");
    assert_eq!(f.pass()["opened"], json!([lk]));
    f.findings.get_mut(&lk).unwrap()["state"] = json!("closed");

    let inv4 = "ffff0000000044448888aaaaaaaa0004";
    let journal4 = [
        j_start("ap-deliver.service", inv4, t + 180, "v10"),
        j_pass(
            "ap-deliver.service",
            inv4,
            t + 182,
            "v11",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "spoke:cloud", "member_result": "ok", "reason_code": "same", "detail": ""},
                {"member": "spoke:pc_stage", "member_result": "ok", "reason_code": "same", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv4, t + 183, "v12"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal4));
    let v4 = f.pass();
    assert_eq!(v4["reopened"], json!([]), "{v4}");
    assert_eq!(f.finding(&lk)["state"], "closed");
    assert_eq!(f.alerts(), json!([]));
    assert!(f.state()["delivery"].get("pass_active").is_none());

    f.journalctl_out.insert("ap-deliver.service".into(), ok(""));
    let v5 = f.pass();
    assert_eq!(v5["reopened"], json!([]), "{v5}");
    assert_eq!(f.finding(&lk)["state"], "closed");

    // Non-delivery service: a real busy-skipped run (with config=ok) preserves remembered
    // failures including unmentioned later steps (remote_prune); a non-busy clean pass preserves
    // explicitly skipped members while clearing vanished ones, and a full ok pass clears the rest.
    let inv_b1 = "ffff0000000044448888bbbbbbbb0001";
    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&j_pass(
            "ont-backup.service",
            inv_b1,
            t + 200,
            "vb1",
            json!([
                {"member": "config", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "backup", "member_result": "failed", "reason_code": "backup_failed", "detail": ""},
                {"member": "remote_prune", "member_result": "failed", "reason_code": "remote_prune_failed", "detail": ""},
                {"member": "old_step", "member_result": "failed", "reason_code": "old_err", "detail": ""}
            ]),
        )),
    );
    let bk = k("records", "pass backup backup_failed");
    let rpk = k("records", "pass remote_prune remote_prune_failed");
    let rk = k("records", "pass old_step old_err");
    let opened_b1: BTreeSet<String> = f.pass()["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        opened_b1,
        BTreeSet::from([bk.clone(), rpk.clone(), rk.clone()])
    );

    // Real busy member list from scripts/backup-store.sh: config is ok while lock/backup/remote_copy
    // are skipped/busy, and remote_prune is not emitted at all. Nothing may close.
    let inv_b2 = "ffff0000000044448888bbbbbbbb0002";
    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&j_pass(
            "ont-backup.service",
            inv_b2,
            t + 240,
            "vb2",
            json!([
                {"member": "config", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "lock", "member_result": "skipped", "reason_code": "busy", "detail": ""},
                {"member": "backup", "member_result": "skipped", "reason_code": "busy", "detail": ""},
                {"member": "remote_copy", "member_result": "skipped", "reason_code": "busy", "detail": ""}
            ]),
        )),
    );
    let _ = f.pass();
    let vb2 = f.pass();
    assert_eq!(vb2["closed"], json!([]), "{vb2}");
    assert_eq!(f.finding(&bk)["state"], "open");
    assert_eq!(f.finding(&rpk)["state"], "open");
    assert_eq!(f.finding(&rk)["state"], "open");

    // Non-busy clean pass: backup is ok and old_step vanished -> both close, while remote_prune
    // is named skipped (pre_gate_blocked) and must stay open.
    let inv_b3 = "ffff0000000044448888bbbbbbbb0003";
    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&j_pass(
            "ont-backup.service",
            inv_b3,
            t + 300,
            "vb3",
            json!([
                {"member": "config", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "lock", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "backup", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "remote_prune", "member_result": "skipped", "reason_code": "pre_gate_blocked", "detail": ""},
                {"member": "finish", "member_result": "ok", "reason_code": "ok", "detail": ""}
            ]),
        )),
    );
    let vb3 = f.pass_close2();
    let closed_b3: BTreeSet<String> = vb3["closed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(closed_b3, BTreeSet::from([bk.clone(), rk.clone()]), "{vb3}");
    assert_eq!(f.finding(&bk)["state"], "closed");
    assert_eq!(f.finding(&rk)["state"], "closed");
    assert_eq!(f.finding(&rpk)["state"], "open");

    // Full clean pass: remote_prune is ok -> closes, and a quiet journal never reopens anything.
    let inv_b4 = "ffff0000000044448888bbbbbbbb0004";
    f.journalctl_out.insert(
        "ont-backup.service".into(),
        ok(&j_pass(
            "ont-backup.service",
            inv_b4,
            t + 360,
            "vb4",
            json!([
                {"member": "config", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "lock", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "backup", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "remote_prune", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "finish", "member_result": "ok", "reason_code": "ok", "detail": ""}
            ]),
        )),
    );
    let vb4 = f.pass_close2();
    assert_eq!(vb4["closed"], json!([rpk]), "{vb4}");
    assert_eq!(f.finding(&rpk)["state"], "closed");
    f.journalctl_out.insert("ont-backup.service".into(), ok(""));
    let vb5 = f.pass();
    assert_eq!(vb5["reopened"], json!([]), "{vb5}");
    assert_eq!(f.finding(&bk)["state"], "closed");
    assert_eq!(f.finding(&rpk)["state"], "closed");
    assert_eq!(f.finding(&rk)["state"], "closed");
}

// spec: specs/ap/watch.md#R10
#[test]
fn delivery_current_pass_keeps_omitted_install_only_failures() {
    let mut f = F::quiet();
    let t = f.now() - 600;

    // Invocation 1: an install succeeds on the pair, but units (and other install-only members),
    // etc/installer:etc, and a vanished member fail. The second ExecStart of the same invocation
    // finds the pair current and omits install-only members (never emitting fake skipped lines).
    let inv1 = "eeee0000000044448888aaaaaaaa0001";
    let journal1 = [
        j_start("ap-deliver.service", inv1, t, "u1"),
        j_pass(
            "ap-deliver.service",
            inv1,
            t + 20,
            "u2",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "installed", "detail": ""},
                {"member": "installer:ap", "member_result": "failed", "reason_code": "exit_1", "detail": ""},
                {"member": "roles", "member_result": "failed", "reason_code": "roles_check_failed", "detail": ""},
                {"member": "schema", "member_result": "failed", "reason_code": "schema_check_failed", "detail": ""},
                {"member": "units", "member_result": "failed", "reason_code": "units_failed", "detail": "failed=1"},
                {"member": "installer:etc", "member_result": "failed", "reason_code": "guard_failed", "detail": ""},
                {"member": "etc", "member_result": "failed", "reason_code": "guard_failed", "detail": ""},
                {"member": "archive_scripts:old", "member_result": "failed", "reason_code": "write_failed", "detail": ""}
            ]),
        ),
        j_pass(
            "ap-deliver.service",
            inv1,
            t + 30,
            "u3",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "pg_ddl", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "installer:etc-check", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "etc", "member_result": "failed", "reason_code": "guard_failed", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv1, t + 31, "u4"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal1));
    let v1 = f.pass();
    let uk = k("delivery", "pass units units_failed");
    let rk = k("delivery", "pass roles roles_check_failed");
    let sk = k("delivery", "pass schema schema_check_failed");
    let iak = k("delivery", "pass installer:ap exit_1");
    let iek = k("delivery", "pass installer:etc guard_failed");
    let ek = k("delivery", "pass etc guard_failed");
    let ak = k("delivery", "pass archive_scripts:old write_failed");
    let opened1: BTreeSet<String> = v1["opened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        opened1,
        BTreeSet::from([
            uk.clone(),
            rk.clone(),
            sk.clone(),
            iak.clone(),
            iek.clone(),
            ek.clone(),
            ak.clone(),
        ]),
        "{v1}"
    );

    // Invocation 2 (10 minutes later): a separate clean `current` invocation omits units, roles,
    // schema, installer:ap, installer:etc (etc-check exited 0 so installer:etc did not run), and
    // archive_scripts:old. Install-only failures must stay open while etc, installer:etc, and the
    // vanished archive_scripts:old member close.
    let inv2 = "eeee0000000044448888aaaaaaaa0002";
    let journal2 = [
        j_start("ap-deliver.service", inv2, t + 120, "u5"),
        j_pass(
            "ap-deliver.service",
            inv2,
            t + 122,
            "u6",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "pg_ddl", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "installer:etc-check", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "etc", "member_result": "ok", "reason_code": "same", "detail": ""},
                {"member": "backup_script", "member_result": "ok", "reason_code": "same", "detail": ""},
                {"member": "merges", "member_result": "ok", "reason_code": "ok", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv2, t + 123, "u7"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal2));
    let v2 = f.pass_close2();
    let closed2: BTreeSet<String> = v2["closed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        closed2,
        BTreeSet::from([ek.clone(), iek.clone(), ak.clone()]),
        "{v2}"
    );
    assert_eq!(f.finding(&uk)["state"], "open");
    assert_eq!(f.finding(&rk)["state"], "open");
    assert_eq!(f.finding(&sk)["state"], "open");
    assert_eq!(f.finding(&iak)["state"], "open");

    // Invocation 3: a clean `ddl_activated` invocation (also from == tip, no install step) also
    // omits install-only members and must keep them open.
    let inv3 = "eeee0000000044448888aaaaaaaa0003";
    let journal3 = [
        j_start("ap-deliver.service", inv3, t + 240, "u8"),
        j_pass(
            "ap-deliver.service",
            inv3,
            t + 242,
            "u9",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "ddl_activated", "detail": ""},
                {"member": "pg_ddl", "member_result": "ok", "reason_code": "activated", "detail": ""},
                {"member": "installer:etc-check", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "etc", "member_result": "ok", "reason_code": "same", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv3, t + 243, "u10"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal3));
    let _ = f.pass();
    let v3 = f.pass();
    assert_eq!(v3["closed"], json!([]), "{v3}");
    assert_eq!(f.finding(&uk)["state"], "open");
    assert_eq!(f.finding(&rk)["state"], "open");
    assert_eq!(f.finding(&sk)["state"], "open");
    assert_eq!(f.finding(&iak)["state"], "open");

    // Invocation 4: a later install runs those steps and reports them ok (followed by the second
    // ExecStart reporting current and omitting them). All four close and never reopen.
    let inv4 = "eeee0000000044448888aaaaaaaa0004";
    let journal4 = [
        j_start("ap-deliver.service", inv4, t + 360, "u11"),
        j_pass(
            "ap-deliver.service",
            inv4,
            t + 370,
            "u12",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "installed", "detail": ""},
                {"member": "installer:ap", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "roles", "member_result": "ok", "reason_code": "same", "detail": ""},
                {"member": "schema", "member_result": "ok", "reason_code": "migrated", "detail": ""},
                {"member": "units", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "installer:etc-check", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "etc", "member_result": "ok", "reason_code": "same", "detail": ""}
            ]),
        ),
        j_pass(
            "ap-deliver.service",
            inv4,
            t + 375,
            "u13",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "pg_ddl", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "installer:etc-check", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "etc", "member_result": "ok", "reason_code": "same", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv4, t + 376, "u14"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal4));
    let v4 = f.pass_close2();
    let closed4: BTreeSet<String> = v4["closed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        closed4,
        BTreeSet::from([uk.clone(), rk.clone(), sk.clone(), iak.clone()]),
        "{v4}"
    );
    f.journalctl_out.insert("ap-deliver.service".into(), ok(""));
    let v5 = f.pass();
    assert_eq!(v5["reopened"], json!([]), "{v5}");
    assert!(f.state()["delivery"].get("pass_active").is_none());

    // Rollback pass with `etc` skipped must not clear remembered `installer:etc` failures either.
    let inv5 = "eeee0000000044448888aaaaaaaa0005";
    let journal5 = [
        j_start("ap-deliver.service", inv5, t + 420, "u15"),
        j_pass(
            "ap-deliver.service",
            inv5,
            t + 422,
            "u16",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "installer:etc", "member_result": "failed", "reason_code": "guard_failed", "detail": ""},
                {"member": "etc", "member_result": "failed", "reason_code": "guard_failed", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv5, t + 423, "u17"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal5));
    let v6 = f.pass();
    let reopened6: BTreeSet<String> = v6["reopened"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(reopened6, BTreeSet::from([ek.clone(), iek.clone()]), "{v6}");

    let inv6 = "eeee0000000044448888aaaaaaaa0006";
    let journal6 = [
        j_start("ap-deliver.service", inv6, t + 480, "u18"),
        j_pass(
            "ap-deliver.service",
            inv6,
            t + 482,
            "u19",
            json!([
                {"member": "deliver", "member_result": "ok", "reason_code": "installed", "detail": ""},
                {"member": "units", "member_result": "ok", "reason_code": "ok", "detail": ""},
                {"member": "etc", "member_result": "skipped", "reason_code": "rollback", "detail": ""}
            ]),
        ),
        j_finished("ap-deliver.service", inv6, t + 483, "u20"),
    ]
    .join("\n");
    f.journalctl_out
        .insert("ap-deliver.service".into(), ok(&journal6));
    let _ = f.pass();
    let v7 = f.pass();
    assert_eq!(v7["closed"], json!([]), "{v7}");
    assert_eq!(f.finding(&ek)["state"], "open");
    assert_eq!(f.finding(&iek)["state"], "open");
}

// ---- The detector `holds` (R60).

fn hold_fields(effect: &str, until: &str, set_at: u64, status: &str) -> Value {
    json!({
        "effect": effect,
        "until": until,
        "set_at": utc(set_at),
        "status": status,
    })
}

// spec: specs/ap/watch.md#R60
// spec: specs/ap/watch.md#R4
// spec: specs/ap/watch.md#R5
// spec: specs/ap/watch.md#R6
// spec: specs/ap/watch.md#R7
// spec: specs/ap/watch.md#R9
#[test]
fn r60_stale_hold_opens_act_finding_dedupes_and_closes_when_lifted() {
    let mut f = F::quiet();
    let old_key = "act-hold-old-001";
    let fresh_key = "act-hold-fresh-002";
    let edge_key = "act-hold-edge-003";
    let old_set = f.now() - 15 * 86_400;
    let fresh_set = f.now() - 13 * 86_400;
    let edge_set = f.now() - 14 * 86_400;

    let mut old_hold = hold_fields(
        "block delivery of staging unit until audit finishes",
        "owner confirms staging audit ended",
        old_set,
        "active",
    );
    old_hold["scope"] = json!("staging delivery");
    f.holds.insert(old_key.into(), old_hold);
    f.holds.insert(
        fresh_key.into(),
        hold_fields(
            "pause migration until backup completes",
            "backup verified",
            fresh_set,
            "active",
        ),
    );
    f.holds.insert(
        edge_key.into(),
        hold_fields(
            "exact fourteen day hold",
            "owner says go",
            edge_set,
            "active",
        ),
    );

    let fk = k("holds", &format!("hold stale {old_key}"));
    let fresh_fk = k("holds", &format!("hold stale {fresh_key}"));
    let edge_fk = k("holds", &format!("hold stale {edge_key}"));

    // Pass 1: 15-day hold opens one act finding; 13-day and exact 14-day holds open none.
    let v1 = f.pass();
    assert_eq!(
        v1["detectors"]["holds"],
        json!({"state": "ok", "signals": 1}),
        "{v1}"
    );
    assert_eq!(v1["opened"], json!([fk.clone()]), "{v1}");
    assert_eq!(v1["closed"], json!([]), "{v1}");
    assert!(!f.findings.contains_key(&fresh_fk));
    assert!(!f.findings.contains_key(&edge_fk));

    let found = f.finding(&fk).clone();
    assert_eq!(found["detector"], "watch:holds");
    assert_eq!(found["kind"], "incident");
    assert_eq!(found["severity"], "act");
    assert_eq!(found["state"], "open");
    let summary = found["summary"].as_str().unwrap();
    assert!(
        summary.starts_with(&format!("hold stale {old_key}: ")),
        "{summary}"
    );
    assert!(summary.contains("15 days old"), "{summary}");
    assert!(summary.ends_with("): staging delivery"), "{summary}");
    assert!(
        !summary.contains("block delivery of staging unit"),
        "{summary}"
    );
    assert!(summary.len() <= 600, "summary len {}", summary.len());
    let evidence = found["evidence"].as_str().unwrap();
    assert!(
        evidence.contains("owner confirms staging audit ended"),
        "{evidence}"
    );
    assert!(evidence.contains("ont get"), "{evidence}");
    assert!(evidence.contains(old_key), "{evidence}");
    assert!(evidence.len() <= 2_000, "evidence len {}", evidence.len());
    assert_eq!(
        family("holds", summary).as_deref(),
        Some("hold stale"),
        "{summary}"
    );
    // One hold search per pass, and never any lift_hold / set_hold write.
    let hold_searches = f
        .calls
        .borrow()
        .iter()
        .filter(|c| {
            c.0 == "ont"
                && c.1.first().map(String::as_str) == Some("search")
                && c.2["object_type"] == "hold"
        })
        .count();
    assert_eq!(hold_searches, 1, "expected one search of hold");
    assert!(
        f.calls.borrow().iter().all(|c| {
            let act = c.2["action_type"].as_str().unwrap_or("");
            act != "lift_hold" && act != "set_hold"
        }),
        "watch must never modify holds"
    );

    // Pass 2 (5 min later): `old_key` opens no second finding; `edge_key` crosses 14 days and opens.
    f.at(5);
    let v2 = f.pass();
    assert_eq!(v2["opened"], json!([edge_fk.clone()]), "{v2}");
    assert_eq!(v2["seen"], json!([]), "{v2}");
    assert_eq!(v2["closed"], json!([]), "{v2}");
    assert_eq!(f.finding(&fk)["state"], "open");
    assert_eq!(f.finding(&edge_fk)["severity"], "act");
    assert!(!f.findings.contains_key(&fresh_fk));

    // Pass 3 (10 min later): still no second finding for either active stale hold.
    f.at(10);
    let v3 = f.pass();
    assert_eq!(v3["opened"], json!([]), "{v3}");
    assert_eq!(v3["seen"], json!([]), "{v3}");
    assert_eq!(v3["closed"], json!([]), "{v3}");

    // Lift the hold: two clean passes close the finding (R6, R56) while `edge_fk` stays open.
    f.holds.get_mut(old_key).unwrap()["status"] = json!("lifted");
    f.at(15);
    let v4 = f.pass_close2();
    assert_eq!(v4["closed"], json!([fk.clone()]), "{v4}");
    assert_eq!(f.finding(&fk)["state"], "closed");
    assert_eq!(f.finding(&edge_fk)["state"], "open");
    assert!(
        f.finding(&fk)["reason"]
            .as_str()
            .unwrap()
            .starts_with("not seen by ap watch holds at ")
    );
}

// spec: specs/ap/watch.md#R60
// spec: specs/ap/watch.md#R6
// spec: specs/ap/watch.md#R15
// spec: specs/ap/watch.md#R38
#[test]
fn r60_unreadable_hold_store_closes_nothing_and_reads_every_page() {
    let mut f = F::quiet();
    let k1 = "act-hold-page-1";
    let k2 = "act-hold-page-2";
    let old_set = f.now() - 20 * 86_400;
    f.holds.insert(
        k1.into(),
        hold_fields("first page hold", "cond one", old_set, "active"),
    );
    f.holds.insert(
        k2.into(),
        hold_fields("second page hold", "cond two", old_set, "active"),
    );
    f.hold_page_size = Some(1);

    let fk1 = k("holds", &format!("hold stale {k1}"));
    let fk2 = k("holds", &format!("hold stale {k2}"));
    let fu = k("holds", "unreadable");

    let v1 = f.pass();
    assert_eq!(
        v1["detectors"]["holds"],
        json!({"state": "ok", "signals": 2}),
        "{v1}"
    );
    let mut want = vec![fk1.clone(), fk2.clone()];
    want.sort();
    assert_eq!(sorted(&v1["opened"]), want, "{v1}");

    // Unreadable store: detector becomes unreadable, opens `unreadable`, closes nothing.
    f.hold_search_fails = true;
    f.at(5);
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["holds"],
        json!({"state": "unreadable", "signals": 1}),
        "{v2}"
    );
    assert_eq!(v2["opened"], json!([fu.clone()]), "{v2}");
    assert_eq!(v2["closed"], json!([]), "{v2}");
    assert_eq!(f.finding(&fk1)["state"], "open");
    assert_eq!(f.finding(&fk2)["state"], "open");

    f.at(10);
    let v3 = f.pass();
    assert_eq!(
        v3["detectors"]["holds"],
        json!({"state": "unreadable", "signals": 1}),
        "{v3}"
    );
    assert_eq!(v3["closed"], json!([]), "{v3}");
    assert_eq!(f.finding(&fk1)["state"], "open");
    assert_eq!(f.finding(&fk2)["state"], "open");

    // Store readable again: both holds still open, `unreadable` closes after two clean passes.
    f.hold_search_fails = false;
    f.at(15);
    let v4 = f.pass_close2();
    assert_eq!(v4["closed"], json!([fu.clone()]), "{v4}");
    assert_eq!(f.finding(&fk1)["state"], "open");
    assert_eq!(f.finding(&fk2)["state"], "open");
}

// spec: specs/ap/watch.md#R60
// spec: specs/ap/watch.md#R9
#[test]
fn r60_hold_summary_and_evidence_bounds_hold_for_long_utf8_fields() {
    let mut f = F::quiet();
    let hk = format!("act-hold-long-{}", "x".repeat(120));
    let long_effect = "비밀효과가나다 ".repeat(20);
    let long_scope = "가나다라마바사 ".repeat(30);
    let long_until = "조건확인필요 ".repeat(50);
    let mut hold = hold_fields(&long_effect, &long_until, f.now() - 43 * 86_400, "active");
    hold["scope"] = json!(long_scope);
    f.holds.insert(hk.clone(), hold);
    let fk = k("holds", &format!("hold stale {hk}"));
    let v = f.pass();
    assert_eq!(v["opened"], json!([fk.clone()]), "{v}");
    let found = f.finding(&fk);
    let summary = found["summary"].as_str().unwrap();
    let evidence = found["evidence"].as_str().unwrap();
    assert!(summary.contains("43 days old"), "{summary}");
    assert!(!summary.contains("비밀효과"), "{summary}");
    assert!(!evidence.contains("비밀효과"), "{evidence}");
    assert!(summary.len() <= 600, "summary len {}", summary.len());
    assert!(evidence.len() <= 2_000, "evidence len {}", evidence.len());
    assert!(evidence.contains("ont get"), "{evidence}");
}

// spec: specs/ap/watch.md#R60
#[test]
fn r60_restricted_effect_never_reaches_summary_or_evidence() {
    let mut f = F::quiet();
    let old_set = f.now() - 15 * 86_400;
    let set_at_str = utc(old_set);

    let k_scoped = "act-hold-scoped-001";
    let mut scoped = hold_fields(
        "RESTRICTED_EFFECT_MARKER_WITH_SCOPE",
        "audit completes",
        old_set,
        "active",
    );
    scoped["scope"] = json!("  staging\n  delivery  ");
    scoped["lift_reason"] = json!("RESTRICTED_LIFT_REASON_WITH_SCOPE");
    f.holds.insert(k_scoped.into(), scoped);

    let k_unscoped = "act-hold-unscoped-002";
    let mut unscoped = hold_fields(
        "RESTRICTED_EFFECT_MARKER_NO_SCOPE",
        "owner confirms",
        old_set,
        "active",
    );
    unscoped["lift_reason"] = json!("RESTRICTED_LIFT_REASON_NO_SCOPE");
    f.holds.insert(k_unscoped.into(), unscoped);

    let fk_scoped = k("holds", &format!("hold stale {k_scoped}"));
    let fk_unscoped = k("holds", &format!("hold stale {k_unscoped}"));
    let v = f.pass();
    assert_eq!(
        v["detectors"]["holds"],
        json!({"state": "ok", "signals": 2}),
        "{v}"
    );

    let scoped_found = f.finding(&fk_scoped);
    let scoped_summary = scoped_found["summary"].as_str().unwrap();
    let scoped_evidence = scoped_found["evidence"].as_str().unwrap();
    assert_eq!(
        scoped_summary,
        format!("hold stale {k_scoped}: 15 days old (set {set_at_str}): staging delivery")
    );
    assert!(!scoped_summary.contains("RESTRICTED_EFFECT_MARKER_WITH_SCOPE"));
    assert!(!scoped_evidence.contains("RESTRICTED_EFFECT_MARKER_WITH_SCOPE"));
    assert!(!scoped_summary.contains("RESTRICTED_LIFT_REASON_WITH_SCOPE"));
    assert!(!scoped_evidence.contains("RESTRICTED_LIFT_REASON_WITH_SCOPE"));
    assert!(scoped_evidence.contains(k_scoped), "{scoped_evidence}");
    assert!(scoped_evidence.contains(&set_at_str), "{scoped_evidence}");
    assert!(scoped_evidence.contains("age_days=15"), "{scoped_evidence}");
    assert!(
        scoped_evidence.contains("audit completes"),
        "{scoped_evidence}"
    );
    assert!(scoped_evidence.contains("ont get"), "{scoped_evidence}");

    let unscoped_found = f.finding(&fk_unscoped);
    let unscoped_summary = unscoped_found["summary"].as_str().unwrap();
    let unscoped_evidence = unscoped_found["evidence"].as_str().unwrap();
    assert_eq!(
        unscoped_summary,
        format!("hold stale {k_unscoped}: 15 days old (set {set_at_str})")
    );
    assert!(!unscoped_summary.contains("RESTRICTED_EFFECT_MARKER_NO_SCOPE"));
    assert!(!unscoped_evidence.contains("RESTRICTED_EFFECT_MARKER_NO_SCOPE"));
    assert!(!unscoped_summary.contains("RESTRICTED_LIFT_REASON_NO_SCOPE"));
    assert!(!unscoped_evidence.contains("RESTRICTED_LIFT_REASON_NO_SCOPE"));
    assert!(
        unscoped_evidence.contains(k_unscoped),
        "{unscoped_evidence}"
    );
    assert!(
        unscoped_evidence.contains(&set_at_str),
        "{unscoped_evidence}"
    );
    assert!(
        unscoped_evidence.contains("age_days=15"),
        "{unscoped_evidence}"
    );
    assert!(
        unscoped_evidence.contains("owner confirms"),
        "{unscoped_evidence}"
    );
    assert!(unscoped_evidence.contains("ont get"), "{unscoped_evidence}");
}

// ---- ci (R61)

fn ci_run_row(run: u64, at_secs: u64, jobs: &[(&str, u64)]) -> Value {
    let mut map = serde_json::Map::new();
    for (name, secs) in jobs {
        map.insert((*name).to_owned(), json!(*secs));
    }
    json!({"run": run, "at": utc(at_secs), "jobs": map})
}

fn ci_write_levels(f: &F, v: &Value) {
    std::fs::create_dir_all(&f.dir).unwrap();
    let path = f.dir.join("ci-levels.json");
    std::fs::write(&path, format!("{v}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn ci_read_levels(f: &F) -> Value {
    let b = std::fs::read(f.dir.join("ci-levels.json")).unwrap();
    serde_json::from_slice(&b).unwrap()
}

fn ci_levels_with_runs(repo: &str, read_at: u64, runs: Vec<Value>) -> Value {
    json!({
        "version": 1,
        "repositories": {
            repo: {
                "read_at": utc(read_at),
                "generation": 1,
                "runs": runs,
                "levels": {}
            }
        }
    })
}

fn ci_spread_secs(base: u64, i: usize) -> u64 {
    // Spread of +/- 8 % across a repeating 8-step cycle.
    const OFFSETS: [i64; 8] = [-8, -5, -2, 0, 2, 5, 8, 0];
    let pct = OFFSETS[i % OFFSETS.len()];
    ((base as i64 * (100 + pct)) / 100) as u64
}

fn ci_actions_calls(f: &F) -> Vec<Vec<String>> {
    f.calls
        .borrow()
        .iter()
        .filter(|(prog, args, _)| {
            prog == "gh"
                && args.first().map(String::as_str) == Some("api")
                && args.get(1).is_some_and(|e| e.contains("/actions/runs"))
        })
        .map(|(_, args, _)| args.clone())
        .collect()
}

fn ci_set_repo_policy(f: &mut F, repos: &[&str]) {
    let mut map = serde_json::Map::new();
    for r in repos {
        map.insert((*r).to_owned(), json!({"clone": format!("/invented/{r}")}));
    }
    set_policy(f, json!({"repositories": map}));
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_unchanged_runs_with_8pct_spread_open_no_finding() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let mut runs = Vec::new();
    let t0 = f.now() - 300 * 60;
    for i in 0..60 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", ci_spread_secs(200, i))],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let v = f.pass();
    assert_eq!(
        v["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v}"
    );
    assert_eq!(v["opened"], json!([]), "{v}");
    assert_eq!(ci_actions_calls(&f).len(), 0);

    // Feed 220 more unchanged runs (11 batches of 20) within the 55-minute read window.
    for batch in 0..11 {
        let mut levels = ci_read_levels(&f);
        let arr = levels["repositories"][repo]["runs"].as_array_mut().unwrap();
        for j in 0..20 {
            let i = 60 + batch * 20 + j;
            arr.push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/python", ci_spread_secs(200, i))],
            ));
        }
        if arr.len() > 200 {
            let drop = arr.len() - 200;
            arr.drain(..drop);
        }
        ci_write_levels(&f, &levels);
        let v = f.pass();
        assert_eq!(
            v["detectors"]["ci"],
            json!({"state": "ok", "signals": 0}),
            "{v}"
        );
        assert_eq!(v["opened"], json!([]), "{v}");
    }
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_runs_25pct_slower_open_one_finding_within_20_runs() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 200 * 60;
    let mut runs = Vec::new();
    for i in 0..60 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", ci_spread_secs(200, i))],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let v0 = f.pass();
    assert_eq!(
        v0["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v0}"
    );

    let fk = k("ci", &format!("ci level {repo} #1"));
    let mut opened_at = None;
    for j in 0..20 {
        let i = 60 + j;
        let mut levels = ci_read_levels(&f);
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/python", 250)],
            ));
        ci_write_levels(&f, &levels);
        let v = f.pass();
        if !v["opened"].as_array().unwrap().is_empty() {
            assert_eq!(v["opened"], json!([fk.clone()]), "{v}");
            opened_at = Some(j + 1);
            break;
        }
    }
    assert!(
        opened_at.is_some(),
        "finding did not open within 20 slower runs"
    );
    let found = f.finding(&fk).clone();
    assert_eq!(found["detector"], "watch:ci");
    assert_eq!(found["kind"], "incident");
    assert_eq!(found["severity"], "act");
    assert_eq!(found["state"], "open");
    let summary = found["summary"].as_str().unwrap();
    assert!(
        summary.starts_with(&format!("ci level {repo} #1: ci/python 200 s to ")),
        "{summary}"
    );
    assert!(
        summary.contains("(+") && summary.contains(" %)"),
        "{summary}"
    );
    let evidence = found["evidence"].as_str().unwrap();
    assert!(
        evidence.starts_with("to accept the new level dismiss this finding with the reason; to undo it, change the job: the finding closes by itself; "),
        "{evidence}"
    );
    assert!(evidence.contains("ci/python"), "{evidence}");

    // Next pass opens no second finding.
    let v_next = f.pass();
    assert_eq!(v_next["opened"], json!([]), "{v_next}");
    assert_eq!(
        v_next["detectors"]["ci"],
        json!({"state": "ok", "signals": 1}),
        "{v_next}"
    );
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_two_jobs_over_emit_one_finding_naming_both() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 200 * 60;
    let mut runs = Vec::new();
    for i in 0..60 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 200), ("ci/rust", 300)],
        ));
    }
    for j in 0..20 {
        let i = 60 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 260), ("ci/rust", 450)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let fk = k("ci", &format!("ci level {repo} #1"));
    let v = f.pass();
    assert_eq!(
        v["detectors"]["ci"],
        json!({"state": "ok", "signals": 1}),
        "{v}"
    );
    assert_eq!(v["opened"], json!([fk.clone()]), "{v}");
    let summary = f.finding(&fk)["summary"].as_str().unwrap();
    // Largest rise first: ci/rust +50 %, ci/python +30 %.
    let p_rust = summary
        .find("ci/rust 300 s to 450 s (+50 %)")
        .unwrap_or_else(|| panic!("{summary}"));
    let p_py = summary
        .find("ci/python 200 s to 260 s (+30 %)")
        .unwrap_or_else(|| panic!("{summary}"));
    assert!(p_rust < p_py, "expected largest rise first: {summary}");
    let evidence = f.finding(&fk)["evidence"].as_str().unwrap();
    assert!(
        evidence.contains("ci/rust") && evidence.contains("ci/python"),
        "{evidence}"
    );
    assert!(
        evidence.contains("78") && evidence.contains("79") && evidence.contains("80"),
        "{evidence}"
    );
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_hysteresis_between_1_1_and_1_2_and_closes_under_1_1() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 200 * 60;
    let mut runs = Vec::new();
    for i in 0..60 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 200)],
        ));
    }
    // Not over, m20 = 230 (between 1.1x = 220 and 1.2x = 240): stays not over.
    for j in 0..20 {
        let i = 60 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 230)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let v1 = f.pass();
    assert_eq!(
        v1["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v1}"
    );
    assert_eq!(
        ci_read_levels(&f)["repositories"][repo]["levels"]["ci/python"]["over"],
        false
    );

    // Go over: m20 = 250 (>= 1.2x = 240, diff >= 30, q25 > 1.05x = 210).
    let mut levels = ci_read_levels(&f);
    for j in 0..20 {
        let i = 80 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/python", 250)],
            ));
    }
    ci_write_levels(&f, &levels);
    let fk = k("ci", &format!("ci level {repo} #1"));
    let v2 = f.pass();
    assert_eq!(v2["opened"], json!([fk.clone()]), "{v2}");

    // Drop to 230 (between 1.1x = 220 and 1.2x = 240): stays over.
    let mut levels = ci_read_levels(&f);
    for j in 0..20 {
        let i = 100 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/python", 230)],
            ));
    }
    ci_write_levels(&f, &levels);
    let v3 = f.pass();
    assert_eq!(
        v3["detectors"]["ci"],
        json!({"state": "ok", "signals": 1}),
        "{v3}"
    );
    assert_eq!(
        ci_read_levels(&f)["repositories"][repo]["levels"]["ci/python"]["over"],
        true
    );
    assert_eq!(f.finding(&fk)["state"], "open");

    // Drop to 219 (< 1.1x = 220): ends and closes after 2 clean passes (R56).
    let mut levels = ci_read_levels(&f);
    for j in 0..20 {
        let i = 120 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/python", 219)],
            ));
    }
    ci_write_levels(&f, &levels);
    let v4 = f.pass_close2();
    assert_eq!(v4["closed"], json!([fk.clone()]), "{v4}");
    assert_eq!(f.finding(&fk)["state"], "closed");
    assert_eq!(
        ci_read_levels(&f)["repositories"][repo]["levels"]["ci/python"]["over"],
        false
    );
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_dismissed_finding_accepts_new_base_and_bumps_generation() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 300 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 200)],
        ));
    }
    for j in 0..20 {
        let i = 40 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 260)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let fk1 = k("ci", &format!("ci level {repo} #1"));
    let v1 = f.pass();
    assert_eq!(v1["opened"], json!([fk1.clone()]), "{v1}");

    // Dismiss #1: no signal, base becomes 260, over becomes false, generation becomes 2.
    f.findings.get_mut(&fk1).unwrap()["state"] = json!("dismissed");
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v2}"
    );
    let after = ci_read_levels(&f);
    assert_eq!(after["repositories"][repo]["generation"], 2);
    assert_eq!(
        after["repositories"][repo]["levels"]["ci/python"]["base"],
        260
    );
    assert_eq!(
        after["repositories"][repo]["levels"]["ci/python"]["over"],
        false
    );

    // Repeating the pass on the same rows keeps the accepted level (no regression back to 200).
    let v2b = f.pass();
    assert_eq!(
        v2b["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v2b}"
    );
    let after2 = ci_read_levels(&f);
    assert_eq!(after2["repositories"][repo]["generation"], 2);
    assert_eq!(
        after2["repositories"][repo]["levels"]["ci/python"]["base"],
        260
    );
    assert_eq!(
        after2["repositories"][repo]["levels"]["ci/python"]["over"],
        false
    );

    // Further 25 % rise (260 -> 325): opens a new finding #2.
    let mut levels = after;
    for j in 0..20 {
        let i = 60 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/python", 325)],
            ));
    }
    ci_write_levels(&f, &levels);
    let fk2 = k("ci", &format!("ci level {repo} #2"));
    let v3 = f.pass();
    assert_eq!(v3["opened"], json!([fk2.clone()]), "{v3}");
    assert!(
        f.finding(&fk2)["summary"]
            .as_str()
            .unwrap()
            .contains("260 s to 325 s (+25 %)")
    );
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_dismissed_after_job_falls_back_bumps_generation_for_next_job() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 300 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/a", 200), ("ci/b", 200)],
        ));
    }
    for j in 0..20 {
        let i = 40 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/a", 260), ("ci/b", 200)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let fk1 = k("ci", &format!("ci level {repo} #1"));
    let v1 = f.pass();
    assert_eq!(v1["opened"], json!([fk1.clone()]), "{v1}");

    // Job A falls back under 1.1 x base before #1 is dismissed: A.over turns false.
    let mut levels = ci_read_levels(&f);
    for j in 0..20 {
        let i = 60 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/a", 200), ("ci/b", 200)],
            ));
    }
    ci_write_levels(&f, &levels);
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v2}"
    );
    assert_eq!(
        ci_read_levels(&f)["repositories"][repo]["levels"]["ci/a"]["over"],
        false
    );

    // Owner dismisses #1 while no job is over.
    f.findings.get_mut(&fk1).unwrap()["state"] = json!("dismissed");
    let v3 = f.pass();
    assert_eq!(
        v3["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v3}"
    );
    let after = ci_read_levels(&f);
    assert_eq!(after["repositories"][repo]["generation"], 2, "{after}");
    assert_eq!(after["repositories"][repo]["asked"], false, "{after}");

    // Job B later grows: opens a NEW finding #2 instead of asking for dismissed #1.
    let mut levels = after;
    for j in 0..20 {
        let i = 80 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/a", 200), ("ci/b", 260)],
            ));
    }
    ci_write_levels(&f, &levels);
    let fk2 = k("ci", &format!("ci level {repo} #2"));
    let v4 = f.pass();
    assert_eq!(v4["opened"], json!([fk2.clone()]), "{v4}");
    assert_eq!(f.finding(&fk2)["state"], "open");
    assert_eq!(f.finding(&fk1)["state"], "dismissed");
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_dismissed_after_job_leaves_40_rows_bumps_generation_for_next_job() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 300 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/a", 200), ("ci/b", 200)],
        ));
    }
    for j in 0..20 {
        let i = 40 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/a", 260), ("ci/b", 200)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let fk1 = k("ci", &format!("ci level {repo} #1"));
    let v1 = f.pass();
    assert_eq!(v1["opened"], json!([fk1.clone()]), "{v1}");

    // Owner dismisses #1 and 40 rows arrive without job A before the next pass.
    f.findings.get_mut(&fk1).unwrap()["state"] = json!("dismissed");
    let mut levels = ci_read_levels(&f);
    for j in 0..40 {
        let i = 60 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/b", 200)],
            ));
    }
    ci_write_levels(&f, &levels);
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v2}"
    );
    let after = ci_read_levels(&f);
    assert!(
        after["repositories"][repo]["levels"].get("ci/a").is_none(),
        "{after}"
    );
    assert_eq!(after["repositories"][repo]["generation"], 2, "{after}");
    assert_eq!(after["repositories"][repo]["asked"], false, "{after}");

    // Job B later grows: opens a NEW finding #2 instead of asking for dismissed #1.
    let mut levels = after;
    for j in 0..20 {
        let i = 100 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/b", 260)],
            ));
    }
    ci_write_levels(&f, &levels);
    let fk2 = k("ci", &format!("ci level {repo} #2"));
    let v3 = f.pass();
    assert_eq!(v3["opened"], json!([fk2.clone()]), "{v3}");
    assert_eq!(f.finding(&fk2)["state"], "open");
    assert_eq!(f.finding(&fk1)["state"], "dismissed");
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_half_of_longest_rule_suppresses_small_job() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 200 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/small", 40), ("ci/big", 300)],
        ));
    }
    for j in 0..20 {
        let i = 40 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/small", 80), ("ci/big", 300)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let v = f.pass();
    assert_eq!(
        v["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v}"
    );
    assert_eq!(v["opened"], json!([]), "{v}");
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_renamed_job_drops_old_level_and_closes_finding() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 200 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 200)],
        ));
    }
    for j in 0..20 {
        let i = 40 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 260)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let fk = k("ci", &format!("ci level {repo} #1"));
    let v1 = f.pass();
    assert_eq!(v1["opened"], json!([fk.clone()]), "{v1}");

    // 40 new runs with only `ci/python (1)`: old level drops, finding closes.
    let mut levels = ci_read_levels(&f);
    for j in 0..40 {
        let i = 60 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/python (1)", 200)],
            ));
    }
    ci_write_levels(&f, &levels);
    let v2 = f.pass_close2();
    assert_eq!(v2["closed"], json!([fk.clone()]), "{v2}");
    let after = ci_read_levels(&f);
    assert!(
        after["repositories"][repo]["levels"]
            .get("ci/python")
            .is_none(),
        "{after}"
    );
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_read_interval_55min_and_killed_pass_repeats_identically() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let run_at = f.now() - 1000;
    f.gh_actions_runs.insert(
        repo.into(),
        json_reply(
            true,
            &json!([{"id": 101, "run_attempt": 1, "created_at": utc(run_at), "name": "ci"}]),
        ),
    );
    f.gh_run_jobs.insert(
        (repo.into(), 101),
        json_reply(
            true,
            &json!([{"name": "python", "conclusion": "success", "started_at": utc(run_at), "completed_at": utc(run_at + 180)}]),
        ),
    );

    // Simulate a write failure (pass killed before replacing ci-levels.json).
    std::fs::create_dir_all(f.dir.join(".ci-levels.json.tmp")).unwrap();
    let v_fail = f.pass();
    assert_eq!(
        v_fail["detectors"]["ci"],
        json!({"state": "unreadable", "signals": 1}),
        "{v_fail}"
    );
    assert!(!f.dir.join("ci-levels.json").exists());
    let calls_first = ci_actions_calls(&f);
    assert_eq!(calls_first.len(), 2, "{calls_first:?}");

    // Remove blocker and repeat: reads the exact same gh calls and writes ci-levels.json (0600).
    std::fs::remove_dir_all(f.dir.join(".ci-levels.json.tmp")).unwrap();
    f.reset();
    let v1 = f.pass();
    assert_eq!(
        v1["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v1}"
    );
    let calls_retry = ci_actions_calls(&f);
    assert_eq!(calls_retry, calls_first);
    let mode = std::fs::metadata(f.dir.join("ci-levels.json"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(
        ci_read_levels(&f)["repositories"][repo]["runs"][0]["jobs"]["ci/python"],
        180
    );

    // Second pass 54 minutes later: NO gh call.
    f.reset();
    f.at(54);
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v2}"
    );
    assert_eq!(ci_actions_calls(&f).len(), 0);
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_future_read_at_is_due_immediately() {
    let mut f = F::quiet();
    let (repo, t) = ("example-owner/app", f.now() - 1000);
    ci_set_repo_policy(&mut f, &[repo]);
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now() + 86_400, vec![]));
    let runs = json!([{"id": 202, "run_attempt": 1, "created_at": utc(t), "name": "ci"}]);
    let jobs = json!([{"name": "python", "conclusion": "success", "started_at": utc(t), "completed_at": utc(t + 180)}]);
    f.gh_actions_runs
        .insert(repo.into(), json_reply(true, &runs));
    f.gh_run_jobs
        .insert((repo.into(), 202), json_reply(true, &jobs));
    let v = f.pass();
    assert_eq!(v["detectors"]["ci"], json!({"state": "ok", "signals": 0}));
    assert_eq!(ci_actions_calls(&f).len(), 2);
    let lv = ci_read_levels(&f);
    assert_eq!(lv["repositories"][repo]["read_at"], utc(f.now()));
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_unreadable_cases_preserve_file_bytes_and_other_repos() {
    let repo_a = "example-owner/aaa";
    let repo_b = "example-owner/bbb";

    // 1. Two due repositories: pass 1 reads repo_a, pass 2 (300 s later) fails on repo_b
    // while keeping what pass 1 read for repo_a and leaving repo_b untouched.
    let mut f = F::quiet();
    ci_set_repo_policy(&mut f, &[repo_a, repo_b]);
    let old_read = f.now() - 3600;
    let run_a_at = f.now() - 300;
    let initial = json!({
        "version": 1,
        "repositories": {
            repo_a: {"read_at": utc(old_read), "generation": 1, "runs": [], "levels": {}},
            repo_b: {"read_at": utc(old_read), "generation": 1, "runs": [ci_run_row(7, old_read - 60, &[("ci/x", 100)])], "levels": {"ci/x": {"base": 100, "since": utc(old_read - 60), "over": false}}}
        }
    });
    ci_write_levels(&f, &initial);
    f.gh_actions_runs.insert(
        repo_a.into(),
        json_reply(
            true,
            &json!([{"id": 11, "run_attempt": 1, "created_at": utc(run_a_at), "name": "ci"}]),
        ),
    );
    f.gh_run_jobs.insert(
        (repo_a.into(), 11),
        json_reply(true, &json!([{"name": "okjob", "conclusion": "success", "started_at": utc(run_a_at), "completed_at": utc(run_a_at + 90)}])),
    );
    f.gh_actions_runs
        .insert(repo_b.into(), exited(1, "", "boom"));
    let v0 = f.pass();
    assert_eq!(
        v0["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v0}"
    );
    let read_a_at = utc(f.now());
    let saved_a = ci_read_levels(&f);
    assert_eq!(
        saved_a["repositories"][repo_a]["runs"][0]["jobs"]["ci/okjob"],
        90
    );
    assert_eq!(saved_a["repositories"][repo_a]["read_at"], read_a_at);
    let mut expected_b = initial["repositories"][repo_b].clone();
    expected_b["asked"] = json!(false);
    assert_eq!(saved_a["repositories"][repo_b], expected_b);

    f.at(5);
    let v1 = f.pass();
    assert_eq!(
        v1["detectors"]["ci"],
        json!({"state": "unreadable", "signals": 1}),
        "{v1}"
    );
    let fu = k("ci", "unreadable");
    let ev = f.finding(&fu)["evidence"].as_str().unwrap();
    assert!(ev.contains(&format!("repos/{repo_b}/actions/runs")), "{ev}");
    assert!(ev.contains("exit 1"), "{ev}");
    let saved = ci_read_levels(&f);
    assert_eq!(
        saved["repositories"][repo_a]["runs"][0]["jobs"]["ci/okjob"],
        90
    );
    assert_eq!(saved["repositories"][repo_a]["read_at"], read_a_at);
    assert_eq!(saved["repositories"][repo_b], expected_b);

    // 2. gh answers malformed JSON for the second repository.
    f.gh_actions_runs.insert(repo_b.into(), ok("{not-array"));
    f.at(10);
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["ci"],
        json!({"state": "unreadable", "signals": 1}),
        "{v2}"
    );
    assert_eq!(ci_read_levels(&f)["repositories"][repo_b], expected_b);

    // 3. File is garbage: not overwritten, byte for byte identical.
    let garbage = b"{not valid json at all";
    std::fs::write(f.dir.join("ci-levels.json"), garbage).unwrap();
    f.at(15);
    let v3 = f.pass();
    assert_eq!(
        v3["detectors"]["ci"],
        json!({"state": "unreadable", "signals": 1}),
        "{v3}"
    );
    assert_eq!(
        std::fs::read(f.dir.join("ci-levels.json")).unwrap(),
        garbage
    );

    // 4. File version is 2: not overwritten, byte for byte identical.
    let v2_bytes = b"{\"version\":2,\"repositories\":{}}\n";
    std::fs::write(f.dir.join("ci-levels.json"), v2_bytes).unwrap();
    f.at(20);
    let v4 = f.pass();
    assert_eq!(
        v4["detectors"]["ci"],
        json!({"state": "unreadable", "signals": 1}),
        "{v4}"
    );
    assert_eq!(
        std::fs::read(f.dir.join("ci-levels.json")).unwrap(),
        v2_bytes
    );

    // 5. Store cannot be read while a job is over: unreadable, file bytes unchanged.
    let t0 = f.now() - 200 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 200)],
        ));
    }
    for j in 0..20 {
        let i = 40 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/python", 260)],
        ));
    }
    let over_file = json!({
        "version": 1,
        "repositories": {
            repo_a: {
                "read_at": utc(f.now()),
                "generation": 1,
                "runs": runs,
                "levels": {"ci/python": {"base": 200, "since": utc(t0 + 39 * 60), "over": true}}
            }
        }
    });
    ci_set_repo_policy(&mut f, &[repo_a]);
    let over_bytes = format!("{over_file}\n").into_bytes();
    std::fs::write(f.dir.join("ci-levels.json"), &over_bytes).unwrap();
    f.refuse.insert("get".into(), "store_down".into());
    f.at(25);
    let v5 = f.pass();
    assert_eq!(
        v5["detectors"]["ci"],
        json!({"state": "unreadable", "signals": 1}),
        "{v5}"
    );
    assert_eq!(
        std::fs::read(f.dir.join("ci-levels.json")).unwrap(),
        over_bytes
    );
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_filters_attempts_and_jobs_caps_15_per_pass_and_keeps_200_rows() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 500 * 60;

    // 19 runs with run_attempt 1 + 1 run with run_attempt 2.
    let mut list = Vec::new();
    for i in 1..=19u64 {
        list.push(json!({"id": i, "run_attempt": 1, "created_at": utc(t0 + i * 60), "name": "ci"}));
        let jobs = if i == 1 {
            json!([
                {"name": "good", "conclusion": "success", "started_at": utc(t0 + i * 60), "completed_at": utc(t0 + i * 60 + 120)},
                {"name": "skip", "conclusion": "skipped", "started_at": utc(t0 + i * 60), "completed_at": utc(t0 + i * 60 + 5)},
                {"name": "fail", "conclusion": "failure", "started_at": utc(t0 + i * 60), "completed_at": utc(t0 + i * 60 + 30)},
                {"name": "zero", "conclusion": "success", "started_at": utc(t0 + i * 60), "completed_at": utc(t0 + i * 60)},
                {"name": "back", "conclusion": "success", "started_at": utc(t0 + i * 60 + 10), "completed_at": utc(t0 + i * 60)}
            ])
        } else if i == 2 {
            // Only non-counting jobs: row kept with empty jobs object.
            json!([{"name": "skip", "conclusion": "skipped", "started_at": null, "completed_at": null}])
        } else {
            json!([{"name": "good", "conclusion": "success", "started_at": utc(t0 + i * 60), "completed_at": utc(t0 + i * 60 + 100)}])
        };
        f.gh_run_jobs
            .insert((repo.into(), i), json_reply(true, &jobs));
    }
    list.push(json!({"id": 999, "run_attempt": 2, "created_at": utc(t0 + 25 * 60), "name": "ci"}));
    f.gh_actions_runs
        .insert(repo.into(), json_reply(true, &Value::Array(list)));

    let v1 = f.pass();
    assert_eq!(
        v1["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v1}"
    );
    let job_calls: Vec<String> = ci_actions_calls(&f)
        .into_iter()
        .filter(|a| a[1].contains("/jobs?"))
        .map(|a| a[1].clone())
        .collect();
    assert_eq!(job_calls.len(), 15, "{job_calls:?}");
    assert!(
        job_calls.iter().all(|c| !c.contains("/999/")),
        "{job_calls:?}"
    );
    let saved = ci_read_levels(&f);
    assert_eq!(saved["repositories"][repo]["read_at"], utc(f.now()));
    let runs = saved["repositories"][repo]["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 15);
    assert_eq!(runs[0]["jobs"], json!({"ci/good": 120}));
    assert_eq!(runs[1]["jobs"], json!({}));

    // 200 rows cap and skipping runs older than the oldest row.
    let mut full_runs = Vec::new();
    for i in 100..300u64 {
        full_runs.push(ci_run_row(i, t0 + i * 60, &[("ci/good", 100)]));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now() - 3600, full_runs));
    f.gh_actions_runs.insert(
        repo.into(),
        json_reply(
            true,
            &json!([
                {"id": 50, "run_attempt": 1, "created_at": utc(t0 + 50 * 60), "name": "ci"},
                {"id": 300, "run_attempt": 1, "created_at": utc(t0 + 300 * 60), "name": "ci"}
            ]),
        ),
    );
    f.gh_run_jobs.insert(
        (repo.into(), 300),
        json_reply(
            true,
            &json!([{"name": "good", "conclusion": "success", "started_at": utc(t0 + 300 * 60), "completed_at": utc(t0 + 300 * 60 + 105)}]),
        ),
    );
    f.reset();
    let v2 = f.pass();
    assert_eq!(
        v2["detectors"]["ci"],
        json!({"state": "ok", "signals": 0}),
        "{v2}"
    );
    let job_calls2: Vec<String> = ci_actions_calls(&f)
        .into_iter()
        .filter(|a| a[1].contains("/jobs?"))
        .map(|a| a[1].clone())
        .collect();
    assert_eq!(job_calls2.len(), 1, "{job_calls2:?}");
    assert!(job_calls2[0].contains("/300/"), "{job_calls2:?}");
    let runs2 = ci_read_levels(&f)["repositories"][repo]["runs"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(runs2.len(), 200);
    assert_eq!(runs2[0]["run"], 101);
    assert_eq!(runs2[199]["run"], 300);
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_one_repo_per_pass_four_due_read_in_four_passes() {
    let mut f = F::quiet();
    let repos = [
        "example-owner/r0",
        "example-owner/r1",
        "example-owner/r2",
        "example-owner/r3",
    ];
    ci_set_repo_policy(&mut f, &repos);
    let run_at = f.now() - 1000;
    for (i, repo) in repos.iter().enumerate() {
        let id = 100 + i as u64;
        f.gh_actions_runs.insert(
            (*repo).into(),
            json_reply(
                true,
                &json!([{"id": id, "run_attempt": 1, "created_at": utc(run_at), "name": "ci"}]),
            ),
        );
        f.gh_run_jobs.insert(
            ((*repo).into(), id),
            json_reply(
                true,
                &json!([{"name": "build", "conclusion": "success", "started_at": utc(run_at), "completed_at": utc(run_at + 60)}]),
            ),
        );
    }

    let mut read_order = Vec::new();
    for step in 0..4u64 {
        f.reset();
        f.at(step * 5); // 300 s apart
        let v = f.pass();
        assert_eq!(
            v["detectors"]["ci"],
            json!({"state": "ok", "signals": 0}),
            "step {step}: {v}"
        );
        let calls = ci_actions_calls(&f);
        let queried: BTreeSet<String> = calls
            .iter()
            .filter_map(|a| {
                a[1].strip_prefix("repos/")
                    .and_then(|rest| rest.split_once("/actions/runs"))
                    .map(|(r, _)| r.to_owned())
            })
            .collect();
        assert_eq!(
            queried.len(),
            1,
            "step {step}: expected exactly 1 repo queried, got {queried:?} ({calls:?})"
        );
        read_order.extend(queried);
    }
    let unique: BTreeSet<&str> = read_order.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), 4, "expected all 4 repos read: {read_order:?}");
    let saved = ci_read_levels(&f);
    for repo in repos {
        assert_eq!(
            saved["repositories"][repo]["runs"][0]["jobs"]["ci/build"], 60,
            "missing repo {repo}: {saved}"
        );
    }
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_failing_repo_does_not_starve_other_three() {
    let mut f = F::quiet();
    let bad = "example-owner/r0";
    let good = ["example-owner/r1", "example-owner/r2", "example-owner/r3"];
    let all = [bad, good[0], good[1], good[2]];
    ci_set_repo_policy(&mut f, &all);

    let old_read = f.now() - 3600;
    let initial = json!({
        "version": 1,
        "repositories": {
            bad: {
                "read_at": utc(old_read),
                "generation": 1,
                "runs": [ci_run_row(7, old_read - 60, &[("ci/old", 90)])],
                "levels": {"ci/old": {"base": 90, "since": utc(old_read - 60), "over": false}}
            }
        }
    });
    ci_write_levels(&f, &initial);

    let run_at = f.now() - 1000;
    f.gh_actions_runs.insert(bad.into(), exited(1, "", "boom"));
    for (i, repo) in good.iter().enumerate() {
        let id = 200 + i as u64;
        f.gh_actions_runs.insert(
            (*repo).into(),
            json_reply(
                true,
                &json!([{"id": id, "run_attempt": 1, "created_at": utc(run_at), "name": "ci"}]),
            ),
        );
        f.gh_run_jobs.insert(
            ((*repo).into(), id),
            json_reply(
                true,
                &json!([{"name": "build", "conclusion": "success", "started_at": utc(run_at), "completed_at": utc(run_at + 75)}]),
            ),
        );
    }

    // With 4 due repos and 1 always failing, slot rotation reads all 3 healthy repos within 6 passes.
    let mut bad_failures = 0;
    for step in 0..6u64 {
        f.reset();
        f.at(step * 5);
        let v = f.pass();
        if v["detectors"]["ci"]["state"] == "unreadable" {
            bad_failures += 1;
        }
        let calls = ci_actions_calls(&f);
        let queried: BTreeSet<String> = calls
            .iter()
            .filter_map(|a| {
                a[1].strip_prefix("repos/")
                    .and_then(|rest| rest.split_once("/actions/runs"))
                    .map(|(r, _)| r.to_owned())
            })
            .collect();
        assert_eq!(
            queried.len(),
            1,
            "step {step}: expected 1 repo queried, got {queried:?}"
        );
    }
    assert!(bad_failures >= 1, "expected failing repo to be attempted");

    let saved = ci_read_levels(&f);
    for repo in good {
        assert_eq!(
            saved["repositories"][repo]["runs"][0]["jobs"]["ci/build"], 75,
            "healthy repo {repo} was not read: {saved}"
        );
    }
    let mut expected_bad = initial["repositories"][bad].clone();
    expected_bad["asked"] = json!(false);
    assert_eq!(
        saved["repositories"][bad], expected_bad,
        "failing repo state must stay untouched"
    );
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_self_closed_finding_reopens_same_generation() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 300 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/a", 200), ("ci/b", 200)],
        ));
    }
    for j in 0..20 {
        let i = 40 + j;
        runs.push(ci_run_row(
            i as u64 + 1,
            t0 + i as u64 * 60,
            &[("ci/a", 260), ("ci/b", 200)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let fk1 = k("ci", &format!("ci level {repo} #1"));
    let v1 = f.pass();
    assert_eq!(v1["opened"], json!([fk1.clone()]), "{v1}");

    // Job A falls back and #1 closes by itself (not dismissed).
    let mut levels = ci_read_levels(&f);
    for j in 0..20 {
        let i = 60 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/a", 200), ("ci/b", 200)],
            ));
    }
    ci_write_levels(&f, &levels);
    let v2 = f.pass_close2();
    assert_eq!(v2["closed"], json!([fk1.clone()]), "{v2}");
    assert_eq!(f.finding(&fk1)["state"], "closed");
    let after = ci_read_levels(&f);
    assert_eq!(after["repositories"][repo]["generation"], 1, "{after}");
    assert_eq!(after["repositories"][repo]["asked"], true, "{after}");

    // Job B later grows: #1 is emitted again and reopened, as before.
    let mut levels = after;
    for j in 0..20 {
        let i = 80 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/a", 200), ("ci/b", 260)],
            ));
    }
    ci_write_levels(&f, &levels);
    let v3 = f.pass();
    assert_eq!(v3["reopened"], json!([fk1.clone()]), "{v3}");
    assert_eq!(f.finding(&fk1)["state"], "open");
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_open_finding_stays_open_when_ci_fails_while_others_open_and_close() {
    let repo = "example-owner/app";
    for case in ["broken_file", "gh_fails", "ont_get_fails"] {
        let mut f = F::quiet();
        ci_set_repo_policy(&mut f, &[repo]);
        let t0 = f.now() - 300 * 60;
        let mut runs = Vec::new();
        for i in 0..40 {
            runs.push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/a", 200)],
            ));
        }
        for j in 0..20 {
            let i = 40 + j;
            runs.push(ci_run_row(
                i as u64 + 1,
                t0 + i as u64 * 60,
                &[("ci/a", 260)],
            ));
        }
        ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
        let fk_ci = k("ci", &format!("ci level {repo} #1"));

        // Open another detector's finding (`services`) and `ci level` (`services` runs before `ci`).
        probe(&mut f, "closing.service");
        let fk_close = k("services", "failed closing.service");
        let v1 = f.pass();
        assert_eq!(
            v1["opened"],
            json!([fk_close.clone(), fk_ci.clone()]),
            "{case}: {v1}"
        );

        // Clear `closing.service` and run one clean pass so the next pass closes it (R56).
        f.failed_units.clear();
        let v2 = f.pass();
        assert_eq!(v2["closed"], json!([]), "{case}: {v2}");
        assert_eq!(f.finding(&fk_close)["state"], "open", "{case}");
        assert_eq!(f.finding(&fk_ci)["state"], "open", "{case}");

        // Introduce the `ci` failure and a new `services` failure for the same pass.
        probe(&mut f, "opening.service");
        let fk_open = k("services", "failed opening.service");
        match case {
            "broken_file" => {
                std::fs::write(f.dir.join("ci-levels.json"), b"{not valid json").unwrap();
            }
            "gh_fails" => {
                f.gh_actions_runs.insert(repo.into(), exited(1, "", "boom"));
                f.at(60);
            }
            "ont_get_fails" => {
                f.refuse.insert("get".into(), "store_down".into());
            }
            _ => unreachable!(),
        }

        let v3 = f.pass();
        assert_eq!(
            v3["detectors"]["ci"],
            json!({"state": "unreadable", "signals": 1}),
            "{case}: {v3}"
        );
        let opened = v3["opened"].as_array().unwrap();
        let closed = v3["closed"].as_array().unwrap();
        assert!(
            opened.contains(&json!(fk_open.clone())),
            "{case}: other finding did not open: {v3}"
        );
        assert_eq!(f.finding(&fk_open)["state"], "open", "{case}");
        assert_eq!(
            closed,
            &vec![json!(fk_close.clone())],
            "{case}: expected only {fk_close} to close: {v3}"
        );
        assert_eq!(f.finding(&fk_close)["state"], "closed", "{case}");
        assert_eq!(f.finding(&fk_ci)["state"], "open", "{case}");
    }
}

fn ci_seed_over(repo: &str) -> (F, Value) {
    let mut f = F::quiet();
    ci_set_repo_policy(&mut f, &[repo]);
    let (now, t0) = (f.now(), f.now() - 18_000);
    let runs = (0..60)
        .map(|i| {
            ci_run_row(
                i + 1,
                t0 + i * 60,
                &[("ci/a", if i < 40 { 200 } else { 260 })],
            )
        })
        .collect();
    let lv = ci_levels_with_runs(repo, now, runs);
    ci_write_levels(&f, &lv);
    (f, lv)
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_lost_file_skips_dismissed_generations_and_keeps_base() {
    let repo = "example-owner/app";
    let fk = |g| k("ci", &format!("ci level {repo} #{g}"));
    let rec = |g, st, now| json!({"detector": "watch:ci", "kind": "incident", "severity": "act", "state": st, "summary": format!("ci level {repo} #{g}: ci/a 200 s to 260 s (+30 %)"), "evidence": "old", "last_seen_at": utc(now - 86400)});
    let lvl = |f: &F| ci_read_levels(f)["repositories"][repo]["levels"]["ci/a"]["base"].clone();
    let (mut f, _) = ci_seed_over(repo);
    for g in [1, 2] {
        f.plant(&fk(g), rec(g, "dismissed", f.now()));
    }
    assert_eq!(f.pass()["opened"], json!([fk(3)]));
    assert_eq!(lvl(&f), 200);
    assert_eq!(f.pass()["opened"], json!([]));
    assert_eq!(f.finding(&fk(3))["state"], "open");
    assert_eq!(lvl(&f), 200);
    f.findings.get_mut(&fk(3)).unwrap()["state"] = json!("dismissed");
    assert_eq!(f.pass()["detectors"]["ci"]["state"], "ok");
    assert_eq!(lvl(&f), 260);
    let (mut fc, _) = ci_seed_over(repo);
    fc.plant(&fk(1), rec(1, "closed", fc.now()));
    assert_eq!(fc.pass()["reopened"], json!([fk(1)]));
    assert_eq!(fc.finding(&fk(1))["state"], "open");
    let (mut fl, lv) = ci_seed_over(repo);
    (1..=101).for_each(|g| fl.plant(&fk(g), rec(g, "dismissed", fl.now())));
    std::fs::write(fl.dir.join("ci-levels.json"), format!("{lv}\n")).unwrap();
    assert_eq!(fl.pass()["opened"], json!([]));
    assert_eq!(ci_read_levels(&fl)["repositories"][repo]["generation"], 101);
    assert_eq!(fl.pass()["opened"], json!([fk(102)]));
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_missing_policy_or_repositories_keeps_open_finding() {
    let repo = "example-owner/app";
    for has_policy in [false, true] {
        let (mut f, _) = ci_seed_over(repo);
        let fk = k("ci", &format!("ci level {repo} #1"));
        assert_eq!(f.pass()["opened"], json!([fk.clone()]));
        if has_policy {
            set_policy(&mut f, json!({}));
        } else {
            f.policy = None;
        }
        for _ in 0..2 {
            assert_eq!(f.pass()["closed"], json!([]));
            assert_eq!(f.finding(&fk)["state"], "open");
        }
    }
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_missing_levels_and_short_over_keep_finding_open() {
    let (a, b) = ("example-owner/a", "example-owner/b");
    let fk = |r| k("ci", &format!("ci level {r} #1"));
    let empty = || json_reply(true, &json!([]));
    let (mut f, _) = ci_seed_over(a);
    let t0 = f.now() - 18_000;
    let runs = |n, s| {
        (0..n)
            .map(|i: u64| ci_run_row(i + 1, t0 + i * 60, &[("ci/a", s)]))
            .collect::<Vec<_>>()
    };
    f.gh_actions_runs.insert(a.into(), empty());
    assert_eq!(f.pass()["opened"], json!([fk(a)]));
    std::fs::remove_file(f.dir.join("ci-levels.json")).unwrap();
    for _ in 0..5 {
        assert_eq!(f.pass()["closed"], json!([]));
        assert_eq!(f.finding(&fk(a))["state"], "open");
    }
    ci_write_levels(&f, &ci_levels_with_runs(a, f.now(), runs(40, 200)));
    assert_eq!(f.pass_close2()["closed"], json!([fk(a)]));
    let (mut f2, mut lv) = ci_seed_over(a);
    lv["repositories"][b] = lv["repositories"][a].clone();
    ci_set_repo_policy(&mut f2, &[a, b]);
    ci_write_levels(&f2, &lv);
    assert_eq!(f2.pass()["opened"].as_array().unwrap().len(), 2);
    lv = ci_read_levels(&f2);
    lv["repositories"][a]["runs"] = json!(runs(40, 200));
    lv["repositories"].as_object_mut().unwrap().remove(b);
    f2.gh_actions_runs.insert(b.into(), empty());
    ci_write_levels(&f2, &lv);
    assert_eq!(f2.pass_close2()["closed"], json!([fk(a)]));
    assert_eq!(f2.finding(&fk(b))["state"], "open");
    let (mut f3, _) = ci_seed_over(a);
    assert_eq!(f3.pass()["opened"], json!([fk(a)]));
    let mut lv3 = ci_read_levels(&f3);
    lv3["repositories"][a]["runs"] = json!(runs(19, 200));
    ci_write_levels(&f3, &lv3);
    for _ in 0..2 {
        assert_eq!(f3.pass()["closed"], json!([]));
        assert_eq!(f3.finding(&fk(a))["state"], "open");
    }
}

// spec: specs/ap/watch.md#R61
#[test]
fn r61_new_job_without_level_keeps_finding_open_under_200_rows() {
    let repo = "example-owner/app";
    let fk = k("ci", &format!("ci level {repo} #1"));
    let (mut f, _) = ci_seed_over(repo);
    let t0 = f.now() - 18_000;
    let ab = [("ci/a", 260), ("ci/b", 200)];
    let rare = [("ci/b", 200), ("ci/rare", 200)];
    let row = |i: u64, j: &[(&str, u64)]| ci_run_row(i + 1, t0 + i * 60, j);
    assert_eq!(f.pass()["opened"], json!([fk.clone()]));
    std::fs::remove_file(f.dir.join("ci-levels.json")).unwrap();
    let mut rows: Vec<_> = (0..40)
        .map(|i| row(i, if i == 0 { &ab[1..] } else { &ab }))
        .collect();
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), rows.clone()));
    for _ in 0..2 {
        assert_eq!(f.pass()["closed"], json!([]));
        assert_eq!(f.finding(&fk)["state"], "open");
    }
    rows.push(row(40, &ab));
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), rows));
    assert_eq!(f.pass_close2()["closed"], json!([fk.clone()]));
    let (mut f2, _) = ci_seed_over(repo);
    assert_eq!(f2.pass()["opened"], json!([fk.clone()]));
    let r200 = (0..200)
        .map(|i| row(i, if i == 199 { &rare } else { &ab[1..] }))
        .collect();
    ci_write_levels(&f2, &ci_levels_with_runs(repo, f2.now(), r200));
    assert_eq!(f2.pass_close2()["closed"], json!([fk]));
}

// spec: specs/ap/watch.md#R5
#[test]
fn r5_summary_refreshes_on_see_again_for_open_and_planned_after_57m_only() {
    let mut f = F::quiet();
    let r1 = "example-owner/alpha";
    set_policy(&mut f, json!({"repositories": {r1: {}}}));
    f.files.insert(
        GITHUB_REPOSITORIES.into(),
        json!({
            "rulesets": [],
            "repositories": [{"repository": r1, "vulnerability_alerts": true}]
        })
        .to_string()
        .into_bytes(),
    );
    f.gh_alerts.insert(
        r1.into(),
        json_reply(true, &json!([{"severity": "medium"}])),
    );
    let kd = k("checks", &format!("dependabot {r1}"));
    assert_eq!(f.pass()["opened"], json!([kd.clone()]));
    let first_seen = f.finding(&kd)["first_seen_at"].clone();
    assert_eq!(
        f.finding(&kd)["summary"],
        format!("dependabot {r1}: 1 open, highest medium")
    );
    assert_eq!(
        f.finding(&kd)["evidence"],
        "open alerts: 1, highest severity: medium"
    );

    // Reading changes within 57 minutes: no write.
    f.gh_alerts.insert(
        r1.into(),
        json_reply(
            true,
            &json!([{"severity": "medium"}, {"severity": "critical"}]),
        ),
    );
    f.at(30);
    f.reset();
    f.pass();
    assert!(f.actions().is_empty());
    assert_eq!(
        f.finding(&kd)["summary"],
        format!("dependabot {r1}: 1 open, highest medium")
    );

    // After 57 minutes: see_finding_again refreshes both summary and evidence; key & first_seen_at stay.
    f.at(60);
    f.reset();
    f.pass();
    assert_eq!(f.actions(), [("see_finding_again".to_owned(), kd.clone())]);
    assert_eq!(
        f.bodies()[0]["parameters"]["summary"],
        format!("dependabot {r1}: 2 open, highest critical")
    );
    assert_eq!(
        f.finding(&kd)["summary"],
        format!("dependabot {r1}: 2 open, highest critical")
    );
    assert_eq!(
        f.finding(&kd)["evidence"],
        "open alerts: 2, highest severity: critical"
    );
    assert_eq!(f.finding(&kd)["first_seen_at"], first_seen);

    // Planned finding also refreshes summary and evidence on see_finding_again.
    f.findings.get_mut(&kd).unwrap()["state"] = json!("planned");
    f.gh_alerts.insert(
        r1.into(),
        json_reply(
            true,
            &json!([{"severity": "low"}, {"severity": "high"}, {"severity": "high"}]),
        ),
    );
    f.at(120);
    f.reset();
    f.pass();
    assert_eq!(f.actions(), [("see_finding_again".to_owned(), kd.clone())]);
    assert_eq!(f.finding(&kd)["state"], "planned");
    assert_eq!(
        f.finding(&kd)["summary"],
        format!("dependabot {r1}: 3 open, highest high")
    );
    assert_eq!(
        f.finding(&kd)["evidence"],
        "open alerts: 3, highest severity: high"
    );
    assert_eq!(f.finding(&kd)["first_seen_at"], first_seen);
}

// spec: specs/ap/watch.md#R5
#[test]
fn r5_summary_refreshes_on_reopen_with_and_without_severity_change() {
    let mut f = F::quiet();
    let r1 = "example-owner/alpha";
    set_policy(&mut f, json!({"repositories": {r1: {}}}));
    f.files.insert(
        GITHUB_REPOSITORIES.into(),
        json!({
            "rulesets": [],
            "repositories": [{"repository": r1, "vulnerability_alerts": true}]
        })
        .to_string()
        .into_bytes(),
    );
    let kd = k("checks", &format!("dependabot {r1}"));
    // 1. Reopen without severity change: reopen_finding carries refreshed summary.
    f.plant(
        &kd,
        stored(
            "checks",
            &format!("dependabot {r1}: 1 open, highest medium"),
            "act",
            "closed",
            BASE - 7_200,
        ),
    );
    f.gh_alerts.insert(
        r1.into(),
        json_reply(true, &json!([{"severity": "medium"}, {"severity": "high"}])),
    );
    f.reset();
    let v = f.pass();
    assert_eq!(v["reopened"], json!([kd.clone()]));
    assert_eq!(f.actions(), [("reopen_finding".to_owned(), kd.clone())]);
    assert_eq!(
        f.bodies()[0]["parameters"]["summary"],
        format!("dependabot {r1}: 2 open, highest high")
    );
    assert_eq!(
        f.finding(&kd)["summary"],
        format!("dependabot {r1}: 2 open, highest high")
    );
    assert_eq!(
        f.finding(&kd)["evidence"],
        "open alerts: 2, highest severity: high"
    );

    // 2. Reopen with severity change: both reopen_finding and follow-up see_finding_again carry summary.
    f.findings.get_mut(&kd).unwrap()["state"] = json!("closed");
    f.findings.get_mut(&kd).unwrap()["severity"] = json!("info");
    f.findings.get_mut(&kd).unwrap()["summary"] =
        json!(format!("dependabot {r1}: stale old summary"));
    f.gh_alerts.insert(
        r1.into(),
        json_reply(
            true,
            &json!([{"severity": "critical"}, {"severity": "critical"}, {"severity": "high"}]),
        ),
    );
    f.at(5);
    f.reset();
    let v = f.pass();
    assert_eq!(v["reopened"], json!([kd.clone()]));
    assert_eq!(v["seen"], json!([]));
    assert_eq!(
        f.actions(),
        [
            ("reopen_finding".to_owned(), kd.clone()),
            ("see_finding_again".to_owned(), kd.clone()),
        ]
    );
    let want_summary = format!("dependabot {r1}: 3 open, highest critical");
    assert_eq!(f.bodies()[0]["parameters"]["summary"], want_summary);
    assert_eq!(f.bodies()[1]["parameters"]["summary"], want_summary);
    assert_eq!(f.bodies()[1]["parameters"]["severity"], "act");
    assert_eq!(f.finding(&kd)["summary"], want_summary);
    assert_eq!(
        f.finding(&kd)["evidence"],
        "open alerts: 3, highest severity: critical"
    );
}

// spec: specs/ap/watch.md#R5
#[test]
fn r61_ci_summary_refreshes_when_second_slow_job_appears() {
    let mut f = F::quiet();
    let repo = "example-owner/app";
    ci_set_repo_policy(&mut f, &[repo]);
    let t0 = f.now() - 200 * 60;
    let mut runs = Vec::new();
    for i in 0..40 {
        runs.push(ci_run_row(
            i + 1,
            t0 + i * 60,
            &[("ci/a", 200), ("ci/b", 300)],
        ));
    }
    for i in 40..60 {
        runs.push(ci_run_row(
            i + 1,
            t0 + i * 60,
            &[("ci/a", 260), ("ci/b", 300)],
        ));
    }
    ci_write_levels(&f, &ci_levels_with_runs(repo, f.now(), runs));
    let fk = k("ci", &format!("ci level {repo} #1"));
    assert_eq!(f.pass()["opened"], json!([fk.clone()]));
    let s1 = f.finding(&fk)["summary"].as_str().unwrap().to_owned();
    assert!(s1.contains("ci/a") && !s1.contains("ci/b"), "{s1}");

    let mut levels = ci_read_levels(&f);
    for j in 0..20 {
        let i = 60 + j;
        levels["repositories"][repo]["runs"]
            .as_array_mut()
            .unwrap()
            .push(ci_run_row(
                i + 1,
                t0 + i * 60,
                &[("ci/a", 260), ("ci/b", 450)],
            ));
    }
    ci_write_levels(&f, &levels);
    // Within 57 minutes: no extra write.
    f.at(30);
    f.reset();
    f.pass();
    assert!(f.actions().is_empty());

    // After 57 minutes: summary updates to name both slow jobs (largest rise first).
    f.at(60);
    f.reset();
    f.pass();
    assert_eq!(f.actions(), [("see_finding_again".to_owned(), fk.clone())]);
    let s2 = f.finding(&fk)["summary"].as_str().unwrap().to_owned();
    assert!(s2.contains("ci/b") && s2.contains("ci/a"), "{s2}");
    let p_b = s2.find("ci/b").unwrap();
    let p_a = s2.find("ci/a").unwrap();
    assert!(p_b < p_a, "{s2}");
}

// spec: specs/ap/watch.md#R54
#[test]
fn r54_triage_summary_refreshes_on_see_again_and_reopen() {
    let mut f = F::quiet();
    let now = f.now();
    let secret = github_secret();
    let line = format!("{{\"type\":\"user\",\"message\":{{\"content\":\"use {secret} now\"}}}}");
    put_record(
        &f,
        ".claude/projects/-root-work/s1.jsonl",
        &format!("{line}\n"),
        now - 60,
    );
    f.at(5);
    assert_eq!(f.pass()["opened"].as_array().unwrap().len(), 1);
    f.files
        .insert("/proc/self/status".into(), b"Uid:\t0\t0\t0\t0\n".to_vec());
    let creds = credentials_dir(&f);
    let cred_path = creds.join("github-token");
    put_file(&cred_path, &format!("{secret}\n"));
    let label = cred_path.display().to_string();
    let kt = k("triage", &label);

    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 0, "{v}");
    assert_eq!(
        f.finding(&kt)["summary"],
        format!("credential match {label}: rotation owed (1 hits in 1 records)")
    );

    // Second record appears -> see_finding_again refreshes summary and evidence.
    put_record(
        &f,
        ".claude/projects/-root-work/s2.jsonl",
        &format!("{line}\n"),
        now - 30,
    );
    f.at(10);
    f.pass();
    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 0, "{v}");
    let want_2 = format!("credential match {label}: rotation owed (2 hits in 2 records)");
    let batch2 = f.batches.borrow()[1]["actions"][0].clone();
    assert_eq!(batch2["action_type"], "see_finding_again");
    assert_eq!(batch2["parameters"]["summary"], want_2);
    assert_eq!(f.finding(&kt)["summary"], want_2);

    // Closed with non-urgent severity -> reopen_finding and follow-up see_finding_again both carry summary.
    put_record(
        &f,
        ".claude/projects/-root-work/s3.jsonl",
        &format!("{line}\n"),
        now - 20,
    );
    f.at(15);
    f.pass();
    f.findings.get_mut(&kt).unwrap()["state"] = json!("closed");
    f.findings.get_mut(&kt).unwrap()["severity"] = json!("act");
    f.findings.get_mut(&kt).unwrap()["summary"] = json!("stale triage summary");
    f.reset();
    let (v, exit) = triage(&mut f, &creds);
    assert_eq!(exit, 0, "{v}");
    let want_3 = format!("credential match {label}: rotation owed (3 hits in 3 records)");
    let actions = f.batches.borrow()[2]["actions"].as_array().unwrap().clone();
    assert_eq!(actions.len(), 2, "{actions:?}");
    assert_eq!(actions[0]["action_type"], "reopen_finding");
    assert_eq!(actions[0]["parameters"]["summary"], want_3);
    assert_eq!(actions[1]["action_type"], "see_finding_again");
    assert_eq!(actions[1]["parameters"]["summary"], want_3);
    assert_eq!(f.finding(&kt)["summary"], want_3);
    assert_eq!(f.finding(&kt)["state"], "open");
    assert_eq!(f.finding(&kt)["severity"], "urgent");
}
