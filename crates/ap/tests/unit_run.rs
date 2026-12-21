//! `ap unit run` (`specs/ap/unit-run.md`) against fakes: a fake of `ont` that answers the reads and the
//! actions of the run, of `ap run` and of the page as the engine does (submission criteria, request ids
//! replayed as `already_applied` or refused `request_id_reused`, the key of a start derived from the
//! agent and the request id, the view `reviews_of_unit` and the search of `hold`); a fake hosting service
//! that reads a pull request's head from a bare origin; the fake `claude` of
//! tests/fixtures/fake-claude.sh in mode `script` with the stages of tests/fixtures/unit_run/stage.sh;
//! `systemctl` and the unit launcher replaced as in tests/unit_review.rs, a check's `systemd-run`
//! answered by running its command here. The policy file, the units and the reviews directory are under
//! a temporary directory: no test starts a unit of the service manager or reaches the host's store,
//! policy file, units, reviews, a clone of the host or the hosting service.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
#[path = "fixtures/work/forks.rs"]
mod forks;
use ap::host::{Answer, Failure, Host, Reply, System};
use ap::unit::drive::{Refusal, approve_key_form, arguments, decide, execute};
use ap::unit::render::page_digest;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod roles_file;
static NEXT: AtomicU32 = AtomicU32::new(0);
const FAKE: &str = include_str!("fixtures/fake-claude.sh");
const STAGE: &str = include_str!("fixtures/unit_run/stage.sh");
const FIXER: &str = include_str!("../src/unit/frames/fixer.md");
const SECOND_LOOK: &str = include_str!("../src/unit/frames/second-look.md");
const CONTINUE: &str = include_str!("../src/unit/frames/continue.md");
const STORE: &str = "/invented/scratch/store";
const BWRAP: &str = "/usr/bin/bwrap";
/// The words of the driver's Git calls before the command word (R39).
const SAFE: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];
const KEY: &str = "widgets-list";
/// The fixed script of the App's signature (R42).
const SIGN: &str = r#"printf %s "$1" | openssl dgst -sha256 -sign "$2" -binary"#;
/// Wrapper `drive.rs` uses to run `ap check <wt>` with output redirected to a file (R17).
const LOCAL_CHECK: &str = r#"o=$1; shift; exec "$@" >"$o" 2>&1"#;
/// The rerun's and the base check's `ap check <dir>`, its two streams in two files (R56, R57).
const SPLIT_CHECK: &str = r#"o=$1 e=$2; shift 2; exec "$@" >"$o" 2>"$e""#;
/// What the fake `openssl` signs with, the installation the fake service names and the installation
/// token it makes: all invented.
const SIGNATURE: &[u8] = b"invented-signature-bytes";
const INSTALLATION: u64 = 77;
const INSTALLATION_TOKEN: &str = "ghs_InventedInstallation42";
/// The App id of the tests' policy: invented.
const APP_ID: u64 = 424_242;
type EnvCall = (String, Vec<String>, Value, Vec<(String, String)>);

fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://invented","account":"root"},"native_key":key})
}
/// A failed call of `gh` that says `text` on its standard error.
fn said(text: &str) -> Answer {
    Ok(Reply {
        success: false,
        exit: None,
        bytes: text.as_bytes().to_vec(),
        stdout: vec![],
    })
}
fn reply(success: bool, v: &Value) -> Answer {
    let bytes = serde_json::to_vec(v).unwrap();
    Ok(Reply {
        success,
        exit: None,
        stdout: bytes.clone(),
        bytes,
    })
}
/// UTC RFC 3339 to the second, as the engine and `ap run` write a time.
fn stamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (h, mi, s) = (rem / 3600, rem % 3600 / 60, rem % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}
fn now() -> String {
    stamp(SystemTime::now())
}
/// Waits until the UTC wall-clock second strictly exceeds `floor` (RFC 3339 seconds),
/// returning the new timestamp. Prevents same-second races when monotonic sleep and wall
/// clock align on a second boundary or drift slightly under load.
fn next_second_after(floor: &str) -> String {
    loop {
        let cur = now();
        if cur.as_str() > floor {
            return cur;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
fn git(dir: &Path, words: &[&str]) -> String {
    let out = forks::forking(|| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(words)
            .env("GIT_AUTHOR_NAME", "Invented")
            .env("GIT_AUTHOR_EMAIL", "invented@example.invalid")
            .env("GIT_COMMITTER_NAME", "Invented")
            .env("GIT_COMMITTER_EMAIL", "invented@example.invalid")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
    })
    .unwrap();
    assert!(out.status.success(), "git {words:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
fn kill_group(pgid: u32) {
    let _ = forks::forking(|| {
        Command::new("kill")
            .args(["-KILL", "--", &format!("-{pgid}")])
            .stderr(std::process::Stdio::null())
            .status()
    });
}
type Key = (String, String);
fn k(kind: &str, key: &str) -> Key {
    (kind.to_owned(), key.to_owned())
}

/// The fake store, hosting service and host.
struct F {
    t: PathBuf,
    objects: BTreeMap<Key, Value>,
    revisions: BTreeMap<Key, u64>,
    applied: BTreeMap<String, (Value, Value)>,
    /// Every call of a program through the port: the program, its arguments and its input.
    calls: Vec<(String, Vec<String>, Value)>,
    groups: BTreeMap<String, u32>,
    alive: BTreeSet<String>,
    env: Vec<(String, String)>,
    /// The answer of the function `capacity` (`None`: the call fails), and the number of its calls.
    capacity: Option<Value>,
    capacity_calls: usize,
    clock: Duration,
    /// Every pause the run asked for.
    pauses: Vec<Duration>,
    /// The next `pr view` calls fail, each with the next message.
    gh_flaky: Vec<&'static str>,
    launches: usize,
    /// At this launch the store dies: every later call of `ont` fails and no stage launches.
    die_at_launch: Option<usize>,
    /// After this action is applied, the store dies.
    die_after: Option<&'static str>,
    dead: bool,
    /// The store refuses this action with this code.
    refuse: Option<(&'static str, &'static str)>,
    pr_state: &'static str,
    /// Whether the pull request is currently a draft (starts true; `gh pr ready` clears it).
    pr_draft: bool,
    /// Every `gh pr ready` call's argument list.
    readies: Vec<Vec<String>>,
    /// When true, `gh pr ready` fails.
    ready_fails: bool,
    /// Count of GraphQL statusCheckRollup polls made by `ap gate`.
    gate_polls: usize,
    /// Further pull requests the list reports: a fork's of the same branch, or a second one.
    extra_prs: Vec<Value>,
    check: &'static str,
    /// Optional per-head sequence of check conclusions popped once per distinct head when ready.
    check_queue: Vec<&'static str>,
    /// Settled check conclusion per head (cleared on `gh run rerun`).
    check_for_head: BTreeMap<String, &'static str>,
    /// Exit status returned by the fake `ap check <wt>` call (default 0).
    local_check_exit: i32,
    /// Output written when the fake `ap check <wt>` fails.
    local_check_output: &'static str,
    /// Heads for which `ap unit run` ran its own `ap check <wt>`.
    local_checks: Vec<String>,
    /// The command of each of those calls: the words after `--`, else `./check`.
    local_commands: Vec<Vec<String>>,
    /// The ends of the next of those calls, in order: the exit and the output; without one the
    /// call ends with `local_check_exit` and `local_check_output`.
    local_check_ends: Vec<(i32, &'static str)>,
    /// The ends of the next `ap check <dir> -- <command>` calls of the runs alone on the head and on
    /// the base (R56, R57), in order:
    /// the exit, the standard output, the standard error; without one the call passes.
    split_checks: Vec<(i32, String, String)>,
    /// The directory of each `ap check` of the rerun and the base check, in order.
    split_dirs: Vec<String>,
    /// The words after `--` of each `ap check` of the rerun and the base check, in order.
    split_commands: Vec<Vec<String>>,
    /// The answer of the read of the base's check runs (R57); `None`: the read fails.
    base_ci: Option<Value>,
    /// Optional check name for the required check (defaults to `"rust"`).
    check_name: Option<String>,
    /// Optional workflow run URL for the required check (defaults to `https://example.invalid/1`).
    check_run_url: Option<String>,
    /// Optional REST jobs reply for `repos/.../actions/runs/<id>/jobs?per_page=100`.
    check_jobs: Option<Value>,
    /// Optional reply for `gh run view <id> --repo <repo> --log-failed` (defaults to synthetic log).
    failed_log: Option<Result<String, &'static str>>,
    /// Optional per-job logs for `repos/.../actions/jobs/<id>/logs`.
    job_logs: std::collections::BTreeMap<u64, String>,
    /// Recorded `gh run view --log-failed` and `gh api .../actions/jobs/.../logs` argument lists.
    log_calls: Vec<Vec<String>>,
    /// What `self.check` becomes after a `gh run rerun <id> --failed` call (if `Some`).
    check_after_rerun: Option<&'static str>,
    /// Recorded `gh run rerun ...` argument lists.
    reruns: Vec<Vec<String>>,
    threads: Vec<Value>,
    /// The processes that stand for a cut stage's unit, reaped at the end.
    sleepers: Vec<Child>,
    /// The walk: the real engine on a scratch store, instead of the fake store.
    engine: Option<String>,
    /// The merge of the pull request on the hosting service: its head and its merge commit.
    merged: Option<(String, String)>,
    /// What the fake merge train does for each new `request_merge`: `ok` (lands + applies
    /// `merge_unit`), `stay_open` (stays queued forever), or any closed merge outcome (`conflict`,
    /// `check_failed`, `needs_approval`, `review_missing`, `held`, `base_moved`, `head_moved`,
    /// `failed`, `withdrawn`).
    merge_mode: &'static str,
    /// Per-request sequence of outcomes for the fake merge train (pops front before `merge_mode`).
    train_queue: Vec<&'static str>,
    /// Number of `get("merge", ...)` polls before the fake train closes a merge.
    train_polls: usize,
    /// Delay (in `get("unit", KEY)` reads after `landed`) before the fake train applies `merge_unit`;
    /// `Some(usize::MAX)` simulates a refused `merge_unit` that never marks the unit `merged`.
    train_unit_delay: Option<usize>,
    /// Whether `systemctl start --no-block ap-merge.service` fails (`worker: not_started`).
    worker_not_started: bool,
    /// Pending simulated train transitions: `merge_key -> (polls_remaining, outcome)`.
    pending_train: BTreeMap<String, (usize, &'static str)>,
    /// Pending simulated `merge_unit` after `landed`: `(unit_gets_remaining, commit)`.
    pending_unit_merge: Option<(usize, String)>,
    /// Monotonic counter so multiple merges in one test get distinct `queued_at` / `closed_at`.
    merge_seq: u64,
    /// Every status posted: the head, the state, the description.
    statuses: Vec<(String, String, String)>,
    /// The head branch the pull request names.
    head_ref: String,
    /// The base branch the pull request names.
    base_ref: String,
    /// At the run's push, the store dies and the push fails.
    die_at_push: bool,
    /// After `landed` (or external `merge_unit`), the unit is dropped by another call.
    drop_after_validate: bool,
    /// The next fetches of `main` fail, each with the next message of Git.
    fetch_fails: Vec<&'static str>,
    /// What a failed `gh` call of the fake says (`pr view` with `gh-down`, `pr merge`).
    gh_says: &'static str,
    /// The state `lead-review` reads on the head, in place of the newest status posted on it.
    lead_review: Option<&'static str>,
    /// The `bwrap … --` of each launch, dropped before the fake CLI starts (R38).
    wraps: Vec<Vec<String>>,
    /// The environment of each launch.
    launch_envs: Vec<Vec<(String, String)>>,
    /// The `bwrap … --` of each check's command, dropped before it runs (`run-limits.md` R12).
    check_wraps: Vec<Vec<String>>,
    /// From this launch on, the host has no units (a check runs by plain `sh`).
    no_units_after: Option<usize>,
    /// The body of the pull request (`pr view --json body`); `None`: an answer without `body`.
    body: Option<String>,
    /// The read of the body fails.
    body_fails: bool,
    /// Every `gh pr comment`: its words.
    comments: Vec<Vec<String>>,
    /// Every `gh pr comment` fails.
    comment_fails: bool,
    /// Every `gh pr create`: its words and the text of its `--body-file` (R59).
    creates: Vec<(Vec<String>, String)>,
    /// The step of the App's status that fails (R42): `openssl`, `installation`, `access_tokens`,
    /// `status`; with `-missing` after it, the answer lacks its member.
    app_fails: Option<&'static str>,
    /// The `GH_TOKEN` env value of each status posted via `call_env`, when it had one.
    status_tokens: Vec<Option<String>>,
    /// Every `call_env` call: `(program, args, input, env)`.
    env_calls: Vec<EnvCall>,
    /// The port's wall clock, when the test fixes it.
    wall: Option<SystemTime>,
    /// Monotonic UTC second clock for the in-memory fake store, immune to host clock steps.
    store_epoch: u64,
}
impl F {
    fn new() -> Self {
        forks::gap();
        let t = std::env::temp_dir().join(format!(
            "ap-unit-run-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&t);
        for d in ["bin", "a1", "a2", "a3", "seed", "secrets"] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        let t = std::fs::canonicalize(&t).unwrap();
        let fake = t.join("bin/claude");
        std::fs::write(&fake, FAKE).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        for account in ["a1", "a2", "a3"] {
            std::fs::write(t.join(format!("bin/mode-{account}")), "script").unwrap();
            std::fs::write(t.join(format!("bin/script-{account}.sh")), STAGE).unwrap();
        }
        std::fs::write(t.join("bin/branch"), format!("unit/{KEY}")).unwrap();
        git(
            &t,
            &["init", "--quiet", "--bare", "-b", "main", "origin.git"],
        );
        let seed = t.join("seed");
        git(&seed, &["init", "--quiet", "-b", "main"]);
        std::fs::write(seed.join("AGENTS.md"), "# Invented widgets\n").unwrap();
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "--quiet", "-m", "invented base"]);
        let origin = t.join("origin.git");
        git(
            &seed,
            &["push", "--quiet", origin.to_str().unwrap(), "main"],
        );
        git(&t, &["clone", "--quiet", origin.to_str().unwrap(), "clone"]);
        let checks_log = t.join("checks.jsonl").to_string_lossy().into_owned();
        let mut f = Self {
            t,
            objects: BTreeMap::new(),
            revisions: BTreeMap::new(),
            applied: BTreeMap::new(),
            calls: vec![],
            groups: BTreeMap::new(),
            alive: BTreeSet::new(),
            env: vec![
                ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
                ("HOME".into(), "/root".into()),
                ("LANG".into(), "C.UTF-8".into()),
                ("AP_CHECKS_LOG".into(), checks_log),
            ],
            capacity: None,
            capacity_calls: 0,
            clock: Duration::ZERO,
            pauses: vec![],
            gh_flaky: vec![],
            launches: 0,
            die_at_launch: None,
            die_after: None,
            dead: false,
            refuse: None,
            pr_state: "OPEN",
            pr_draft: true,
            readies: vec![],
            ready_fails: false,
            gate_polls: 0,
            extra_prs: vec![],
            check: "SUCCESS",
            check_queue: vec![],
            check_for_head: BTreeMap::new(),
            local_check_exit: 0,
            local_check_output: "invented local check failure\n",
            local_checks: vec![],
            local_commands: vec![],
            local_check_ends: vec![],
            split_checks: vec![],
            split_dirs: vec![],
            split_commands: vec![],
            base_ci: None,
            check_name: None,
            check_run_url: None,
            check_jobs: None,
            failed_log: None,
            job_logs: std::collections::BTreeMap::new(),
            log_calls: vec![],
            check_after_rerun: None,
            reruns: vec![],
            threads: vec![],
            sleepers: vec![],
            engine: None,
            merged: None,
            merge_mode: "ok",
            train_queue: vec![],
            train_polls: 0,
            train_unit_delay: None,
            worker_not_started: false,
            pending_train: BTreeMap::new(),
            pending_unit_merge: None,
            merge_seq: 0,
            statuses: vec![],
            head_ref: format!("unit/{KEY}"),
            base_ref: "main".into(),
            die_at_push: false,
            drop_after_validate: false,
            fetch_fails: vec![],
            gh_says: "{}",
            lead_review: None,
            wraps: vec![],
            launch_envs: vec![],
            check_wraps: vec![],
            no_units_after: None,
            body: Some("An invented description of the change.\n".into()),
            body_fails: false,
            comments: vec![],
            comment_fails: false,
            creates: vec![],
            app_fails: None,
            status_tokens: vec![],
            env_calls: vec![],
            wall: None,
            store_epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        };
        f.policy(json!({}));
        f.put("task", "invented-task", json!({"status": "open"}));
        f.put("intent", "widgets", json!({"status": "confirmed", "lead_session": "lead-1",
            "outcome": "Every invented widget is listed once.", "first_user": "An invented reader."}));
        let earlier = stamp(SystemTime::now() - Duration::from_secs(100));
        f.put("unit", KEY, json!({"lane": "objective", "class": "plain",
            "intent": oid("intent", "widgets"), "objective": "The invented widget list shows each widget once.",
            "repository": "invented/widgets", "write_set": ["src/**"],
            "acceptance": [{"check": "test -f src/widgets.rs", "kind": "fails_on_base"}],
            "implementer": {"runtime": "claude", "model": "opus", "effort": "high"},
            "verifier": {"runtime": "claude", "model": "opus", "effort": "xhigh"},
            "state": "ready", "writers": [], "rounds": 0, "added_at": earlier, "amended_at": earlier}));
        let main_sha = git(&f.t.join("origin.git"), &["rev-parse", "refs/heads/main"]);
        f.put(
            "trunk",
            "invented/widgets:main",
            json!({"repository": "invented/widgets", "branch": "main", "tip": main_sha}),
        );
        f
    }
    fn store_epoch(&mut self) -> u64 {
        let real = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        if real > self.store_epoch {
            self.store_epoch = real;
        }
        self.store_epoch
    }
    fn store_now(&mut self) -> String {
        stamp(UNIX_EPOCH + Duration::from_secs(self.store_epoch()))
    }
    /// The time of a merge's queueing or closing, or of a review's closing: the fake store's
    /// monotonic clock `merge_seq` seconds ahead (the caller has just advanced `merge_seq`), so
    /// that a later one never sorts before an earlier one when the host's wall clock steps back.
    fn seq_stamp(&mut self) -> String {
        stamp(UNIX_EPOCH + Duration::from_secs(self.store_epoch() + self.merge_seq))
    }
    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_string_lossy().into_owned()
    }
    fn home(&self) -> PathBuf {
        self.t.join("units").join(KEY)
    }
    fn wt(&self) -> PathBuf {
        self.home().join("wt")
    }
    /// The policy file: `models`, `accounts`, `repositories`, `reviews` and `units`, with `extra`'s
    /// members over them (a null member left out).
    fn policy(&self, extra: Value) {
        let mut policy = json!({"models": {"allowed": ["opus", "sonnet"], "never": []},
            "accounts": {"claude/implementer": [self.p("a1")], "claude/fixer": [self.p("a1"), self.p("a3")],
                "claude/reviewer": [self.p("a2")], "claude": [self.p("a3")]},
            "repositories": {"invented/widgets": {"clone": self.p("clone")}},
            "reviews": {"task": "invented-task", "directory": self.p("reviews")},
            "units": {"directory": self.p("units"), "github": self.github(None)}});
        for (key, v) in extra.as_object().unwrap() {
            match v {
                Value::Null => {
                    policy.as_object_mut().unwrap().remove(key);
                }
                v => policy[key] = v.clone(),
            }
        }
        std::fs::write(self.t.join("policy.json"), policy.to_string()).unwrap();
    }
    /// `units.github`: the Lead's App (an invented id and key path), and `stage_tokens` when given.
    fn github(&self, tokens: Option<Value>) -> Value {
        let mut g = json!({"lead_app": {"id": APP_ID, "key": self.p("secrets/app.pem")}});
        if let Some(t) = tokens {
            g["stage_tokens"] = t;
        }
        g
    }
    /// The stage token of `invented/widgets` in its own file, named by `units.github.stage_tokens`.
    fn token(&self, text: &str) -> String {
        let path = self.p("secrets/widgets.token");
        std::fs::write(&path, text).unwrap();
        let tokens = json!({"invented/widgets": path});
        let units = json!({"directory": self.p("units"), "github": self.github(Some(tokens))});
        self.policy(json!({"units": units}));
        path
    }
    fn steps(&self, steps: &[&str]) {
        std::fs::write(self.t.join("bin/steps"), steps.join("\n") + "\n").unwrap();
    }
    fn put(&mut self, kind: &str, key: &str, o: Value) {
        self.objects.insert(k(kind, key), o);
        *self.revisions.entry(k(kind, key)).or_insert(0) += 1;
    }
    fn modify(&mut self, kind: &str, key: &str, set: Value) {
        let o = self.objects.get_mut(&k(kind, key)).unwrap();
        for (name, v) in set.as_object().unwrap() {
            o[name] = v.clone();
        }
        *self.revisions.get_mut(&k(kind, key)).unwrap() += 1;
    }
    fn unit(&self) -> Value {
        if self.engine.is_some() {
            return self.fields("unit", KEY);
        }
        self.objects[&k("unit", KEY)].clone()
    }
    fn set_unit(&mut self, set: Value) {
        self.modify("unit", KEY, set);
    }
    fn run(&mut self) -> Result<(Value, u8), Box<Refusal>> {
        forks::settled();
        execute(self, Some(STORE), KEY)
    }
    fn ok(&mut self) -> (Value, u8) {
        self.run().unwrap_or_else(|e| panic!("refused: {e:?}"))
    }
    fn refusal(&mut self) -> Refusal {
        match self.run() {
            Err(e) => *e,
            Ok(v) => panic!("expected a refusal, got {v:?}"),
        }
    }
    /// The answer of a call that ended `stopped`, with its cause.
    fn stopped(&mut self, cause: &str) -> Value {
        let (a, code) = self.ok();
        assert_eq!((a["state"].as_str(), code), (Some("stopped"), 3), "{a}");
        assert_eq!(a["stop_cause"], cause, "{a}");
        a
    }
    /// The actions applied, by type, in order.
    fn actions(&self) -> Vec<String> {
        let applies = self
            .calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1[..2] == ["action", "apply"]);
        applies
            .map(|c| c.2["action_type"].as_str().unwrap().to_owned())
            .collect()
    }
    fn bodies(&self, action: &str) -> Vec<Value> {
        let applies = self
            .calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1[..2] == ["action", "apply"]);
        applies
            .filter(|c| c.2["action_type"] == action)
            .map(|c| c.2.clone())
            .collect()
    }
    fn packets(&self) -> Vec<(String, Value)> {
        if self.engine.is_some() {
            let view = self.engine_call(
                &["render"],
                &json!({"view": "reviews_of_unit", "args": {"unit": KEY}}),
            );
            let keys = view["markdown"]
                .as_str()
                .unwrap()
                .lines()
                .skip_while(|l| !l.starts_with("| --- |"))
                .skip(1)
                .take_while(|l| l.starts_with("| "));
            let keys: Vec<String> = keys
                .map(|l| l[2..].split(' ').next().unwrap().to_owned())
                .collect();
            let mut list: Vec<(String, Value)> = keys
                .into_iter()
                .map(|k| {
                    let v = self.fields("review", &k);
                    (k, v)
                })
                .collect();
            list.retain(|(_, v)| v["kind"] == "packet");
            list.sort_by_key(|(k, v)| (v["started_at"].as_str().unwrap().to_owned(), k.clone()));
            return list;
        }
        let mut list: Vec<(String, Value)> = self
            .objects
            .iter()
            .filter(|((t, _), v)| t == "review" && v["kind"] == "packet")
            .map(|((_, k), v)| (k.clone(), v.clone()))
            .collect();
        list.sort_by_key(|(k, v)| (v["started_at"].as_str().unwrap().to_owned(), k.clone()));
        list
    }
    /// The arguments of launch `n` and the prompt it was given.
    fn launch(&self, n: usize) -> (String, String) {
        let log = std::fs::read_to_string(self.t.join("bin/calls.log")).unwrap();
        let line = log.lines().nth(n - 1).unwrap().to_owned();
        (
            line,
            std::fs::read_to_string(self.t.join(format!("bin/prompt.{n}"))).unwrap(),
        )
    }
    fn session_of(&self, n: usize) -> String {
        let (line, _) = self.launch(n);
        let words: Vec<&str> = line.split(' ').collect();
        let at = words
            .iter()
            .position(|w| *w == "--session-id" || *w == "--resume")
            .unwrap();
        words[at + 1].to_owned()
    }
    fn origin_head(&self) -> Option<String> {
        let out = forks::forking(|| {
            Command::new("git")
                .arg("-C")
                .arg(self.t.join("origin.git"))
                .args([
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/unit/{KEY}"),
                ])
                .output()
        })
        .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8(out.stdout).unwrap().trim().to_owned())
    }
    /// A commit pushed to `branch` of the origin from a clone that is not the run's.
    fn push_from_elsewhere(&self, branch: &str, file: &str) -> String {
        let other = self.t.join("other");
        if !other.exists() {
            git(
                &self.t,
                &[
                    "clone",
                    "--quiet",
                    self.t.join("origin.git").to_str().unwrap(),
                    "other",
                ],
            );
        }
        git(&other, &["fetch", "--quiet", "origin"]);
        let theirs = format!("refs/remotes/origin/{branch}");
        let known = forks::forking(|| {
            Command::new("git")
                .arg("-C")
                .arg(&other)
                .args(["rev-parse", "--verify", "--quiet", &theirs])
                .output()
        })
        .unwrap();
        let from = match known.status.success() {
            true => theirs,
            false => "refs/remotes/origin/main".to_owned(),
        };
        git(&other, &["checkout", "--quiet", "-B", "work", &from]);
        if let Some(parent) = other.join(file).parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(other.join(file), format!("{file} from elsewhere\n")).unwrap();
        git(&other, &["add", "-A"]);
        git(&other, &["commit", "--quiet", "-m", "from elsewhere"]);
        git(
            &other,
            &[
                "push",
                "--quiet",
                "origin",
                &format!("HEAD:refs/heads/{branch}"),
            ],
        );
        git(&other, &["rev-parse", "HEAD"])
    }
    /// The state a call killed during the stage of `record` leaves: the record says `running`, the
    /// stage's unit still lives, the unit and the run are `running` in the store.
    fn cut(&mut self, record: &Path) {
        let mut rec: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
        rec["state"] = json!("running");
        rec["end"] = Value::Null;
        std::fs::write(record, rec.to_string()).unwrap();
        let unit = rec["unit"].as_str().unwrap().to_owned();
        let child =
            forks::forking(|| Command::new("sleep").arg("600").process_group(0).spawn()).unwrap();
        self.groups.insert(unit.clone(), child.id());
        self.sleepers.push(child);
        self.alive.insert(unit);
        (self.dead, self.die_at_launch, self.die_after) = (false, None, None);
    }
    /// `ap unit approve` or `reject` by the session `session`: the answer, or the refusal and `after`.
    fn decide(
        &mut self,
        op: &str,
        session: &str,
        mut r: Value,
    ) -> Result<Value, (Failure, Option<String>)> {
        for (k, v) in [
            ("agent", json!("lead")),
            ("session", json!(session)),
            ("unit", json!(KEY)),
        ] {
            if r.get(k).is_none() {
                r[k] = v;
            }
        }
        let mut after = None;
        forks::settled();
        decide(self, Some(STORE), op, &r, &mut after).map_err(|f| (f, after))
    }
    /// The index of the first call that `found` matches.
    fn first(&self, found: impl Fn(&(String, Vec<String>, Value)) -> bool) -> Option<usize> {
        self.calls.iter().position(found)
    }
    /// The merges: `gh pr merge` calls, and the update's own merges.
    fn merges(&self) -> (usize, usize) {
        let gh = self
            .calls
            .iter()
            .filter(|c| c.0 == "gh" && c.1[..2] == ["pr", "merge"]);
        let own = self
            .calls
            .iter()
            .filter(|c| c.0 == "env" && c.1.iter().any(|a| a == "merge"));
        (gh.count(), own.count())
    }
    /// The number of `request_merge` actions applied.
    fn merge_requests(&self) -> usize {
        self.bodies("request_merge").len()
    }
    /// Simulates the train closing `merge_key` with `outcome` (and landing in `origin.git` +
    /// applying `merge_unit` for `"ok"`).
    fn finish_fake_train(&mut self, merge_key: &str, outcome: &str) {
        let Some(m) = self.objects.get(&k("merge", merge_key)).cloned() else {
            return;
        };
        if m["status"] == "closed" {
            return;
        }
        self.merge_seq += 1;
        let closed_at = self.seq_stamp();
        let head = m["head"].as_str().unwrap_or_default().to_owned();
        if outcome == "ok" {
            let origin = self.t.join("origin.git");
            let main = git(&origin, &["rev-parse", "refs/heads/main"]);
            let ancestor = forks::forking(|| {
                Command::new("git")
                    .arg("-C")
                    .arg(&origin)
                    .args(["merge-base", "--is-ancestor", &main, &head])
                    .status()
            })
            .unwrap()
            .success();
            let tree = if ancestor {
                format!("{head}^{{tree}}")
            } else {
                let mt = forks::forking(|| {
                    Command::new("git")
                        .arg("-C")
                        .arg(&origin)
                        .args(["merge-tree", "--write-tree", &main, &head])
                        .output()
                })
                .unwrap();
                if !mt.status.success() {
                    self.modify(
                        "merge",
                        merge_key,
                        json!({"status": "closed", "outcome": "conflict", "closed_at": closed_at}),
                    );
                    return;
                }
                String::from_utf8(mt.stdout)
                    .unwrap()
                    .lines()
                    .next()
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            let commit = git(
                &origin,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &main,
                    "-p",
                    &head,
                    "-m",
                    "Merge pull request #7 from invented/unit/widgets-list",
                ],
            );
            git(&origin, &["update-ref", "refs/heads/main", &commit]);
            self.merged = Some((head, commit.clone()));
            self.modify(
                "merge",
                merge_key,
                json!({"status": "closed", "outcome": "landed", "merged_commit": commit, "closed_at": closed_at}),
            );
            if self.drop_after_validate {
                self.set_unit(json!({"state": "dropped", "drop_reason": "an invented drop"}));
            } else if let Some(delay) = self.train_unit_delay {
                self.pending_unit_merge = Some((delay, commit));
            } else {
                self.set_unit(
                    json!({"state": "merged", "merged_commit": commit, "ended_at": closed_at}),
                );
            }
        } else {
            self.modify(
                "merge",
                merge_key,
                json!({"status": "closed", "outcome": outcome, "closed_at": closed_at}),
            );
        }
    }
    fn origin(&self, words: &[&str]) -> String {
        git(&self.t.join("origin.git"), words)
    }
    /// The run made a stage's check after call `from`.
    fn checks_since(&self, from: usize) -> usize {
        self.calls[from..]
            .iter()
            .filter(|c| c.0 == "systemd-run")
            .count()
    }
    fn record(&self, rel: &str) -> Value {
        serde_json::from_slice(&std::fs::read(self.home().join(rel)).unwrap()).unwrap()
    }

    /// The walk's fixture: the store of `AP_UNIT_RUN_TEMPLATE` copied, its task in the policy.
    fn engine() -> Self {
        let mut f = Self::new();
        let template =
            PathBuf::from(std::env::var("AP_UNIT_RUN_TEMPLATE").expect("AP_UNIT_RUN_TEMPLATE"));
        std::fs::create_dir(f.t.join("store")).unwrap();
        for name in ["store.sqlite", "edits.jsonl"] {
            std::fs::copy(template.join(name), f.t.join("store").join(name)).unwrap();
        }
        // The roles file beside the copied store: this uid may act as every role of the grants.
        roles_file::put(
            &f.t.join("store"),
            &serde_json::from_str(include_str!("../../../ontology/work.schema.json")).unwrap(),
        );
        f.engine = Some(f.p("store/store.sqlite"));
        f.policy(
            json!({"reviews": {"task": "ontology-operational-base", "directory": f.p("reviews")}}),
        );
        f
    }
    fn engine_call(&self, args: &[&str], body: &Value) -> Value {
        let store = self.engine.as_deref().unwrap();
        let out = forks::forking(|| {
            Command::new("ont")
                .arg("--store")
                .arg(store)
                .args(args)
                .env_remove("ONT_ROLE")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
        })
        .unwrap();
        let mut out = out;
        std::io::Write::write_all(out.stdin.as_mut().unwrap(), body.to_string().as_bytes())
            .unwrap();
        let out = out.wait_with_output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v.get("result").cloned().unwrap_or(v)
    }
    /// An id of the walk's store: its namespace is the engine's.
    fn eid(&self, kind: &str, key: &str) -> Value {
        let units = json!({"object_type": "unit", "where": {"all": [{"in": ["lane", ["small", "objective"]]}]}, "limit": 1});
        let found = self.engine_call(&["search"], &units);
        json!({"object_type": kind, "namespace": found["objects"][0]["id"]["namespace"], "native_key": key})
    }
    fn fields(&self, kind: &str, key: &str) -> Value {
        let v = self.engine_call(&["get"], &json!({"id": self.eid(kind, key)}));
        let o = &v["objects"][0]["observations"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["fields"];
        o.as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v["value"].clone()))
            .collect()
    }
    /// An action of the Lead's side of the walk (another agent and session than the run's), applied.
    fn engine_apply(&mut self, action: &str, mut p: Value) -> Value {
        for k in ["unit", "task", "subject"] {
            if let Some(key) = p[k]["native_key"].as_str().map(str::to_owned) {
                // A subject carries its own type.
                let kind = p[k]["object_type"]
                    .as_str()
                    .filter(|_| k == "subject")
                    .unwrap_or(k);
                p[k] = self.eid(kind, &key);
            }
        }
        let rid = format!("walk-{}", NEXT.fetch_add(1, Ordering::SeqCst));
        let body = json!({"action_type": action, "request_id": rid, "agent": "walk", "session": "walk-1", "role": "lead", "parameters": p});
        let v = self.engine_call(&["action", "apply", "--client", "walk"], &body);
        assert_eq!(v["outcome"], "applied", "{action}: {v}");
        v
    }
    /// `ready_unit` on the walk's unit, with its intent when it has one.
    fn engine_ready(&mut self) {
        let mut p = json!({"unit": oid("unit", KEY)});
        if let Some(i) = self.unit().get("intent").filter(|i| !i.is_null()) {
            p["intent"] = i.clone();
        }
        self.engine_apply("ready_unit", p);
    }
    fn wrap(fields: &Value) -> Value {
        let o = fields.as_object().unwrap().iter();
        o.map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
            .collect()
    }
    fn table(header: &str, rows: &[String]) -> Answer {
        let n = header.matches(" | ").count() + 1;
        let mut t = format!("<!-- ont:render -->\n{header}\n|{}\n", " --- |".repeat(n));
        for r in rows {
            t.push_str(r);
            t.push('\n');
        }
        reply(
            true,
            &json!({"status": "ok", "markdown": t, "rows": rows.len(), "truncated": false}),
        )
    }
    fn ont(&mut self, args: &[String], input: &Value) -> Answer {
        assert_eq!(args[args.len() - 2..], ["--store", STORE], "{args:?}");
        if self.dead {
            return Err(Failure {
                code: "process_failed",
                field: "ont".into(),
                detail: Value::Null,
            });
        }
        if let Some(store) = &self.engine {
            let mut a = args.to_vec();
            *a.last_mut().unwrap() = store.clone();
            return forks::forking(|| Host.call("ont", &a, input, 60_000));
        }
        let epoch = self.store_epoch();
        match args[0].as_str() {
            "fn" if args[1] == "capacity" => {
                self.capacity_calls += 1;
                match self.capacity.clone() {
                    Some(answer) => reply(
                        true,
                        &json!({"function": "capacity", "domain": "work", "answer": answer, "elapsed_ms": 1}),
                    ),
                    None => reply(false, &json!({"status": "refused", "code": "not_granted"})),
                }
            }
            "get" => {
                let id = &input["id"];
                let kind = id["object_type"].as_str().unwrap();
                let native = id["native_key"].as_str().unwrap();
                if kind == "merge"
                    && let Some((rem, outcome)) = self.pending_train.get(native).copied()
                {
                    if rem == 0 {
                        if outcome != "stay_open" {
                            self.pending_train.remove(native);
                            self.finish_fake_train(native, outcome);
                        }
                    } else {
                        self.pending_train
                            .insert(native.to_owned(), (rem - 1, outcome));
                        if rem == 1 {
                            self.modify("merge", native, json!({"status": "started"}));
                        }
                    }
                }
                if kind == "unit"
                    && native == KEY
                    && let Some((rem, commit)) = self.pending_unit_merge.clone()
                {
                    if rem == 0 {
                        self.pending_unit_merge = None;
                        let ended_at = self.store_now();
                        self.set_unit(
                            json!({"state": "merged", "merged_commit": commit, "ended_at": ended_at}),
                        );
                    } else if rem < usize::MAX {
                        self.pending_unit_merge = Some((rem - 1, commit));
                    }
                }
                let key = k(kind, native);
                let Some(o) = self.objects.get(&key) else {
                    return reply(false, &json!({"status": "refused", "code": "unavailable"}));
                };
                let revision = format!("r#{}", self.revisions[&key]);
                let object = json!({"id": id, "head": revision, "observations": [
                    {"revision": revision, "fields": Self::wrap(o)}]});
                reply(
                    true,
                    &json!({"status": "ok", "now": epoch, "result": {"objects": [object]}}),
                )
            }
            "render" if input["view"] == "reviews_of_unit" => {
                let rows: Vec<String> = self
                    .objects
                    .iter()
                    .filter(|((t, _), v)| {
                        t == "review" && v["unit"]["native_key"] == input["args"]["unit"]
                    })
                    .map(|((_, key), r)| {
                        format!(
                            "| {key} | {} | {} | {} | {} | {} | |",
                            r["kind"], r["head"], r["round"], r["status"], r["verdict"]
                        )
                    })
                    .collect();
                Self::table(
                    "| Key | Kind | Head | Round | Status | Verdict | Closed at |",
                    &rows,
                )
            }
            // Schema 24: the take-over reads the active holds by one search of `hold` by `status`.
            "search" if input["object_type"] == "hold" => {
                assert_eq!(
                    input["where"],
                    json!({"all": [{"eq": ["status", "active"]}]})
                );
                let found: Vec<Value> = (self.objects.iter())
                    .filter(|((t, _), v)| t == "hold" && v["status"] == "active")
                    .map(|((_, key), h)| json!({"id": oid("hold", key), "head": {"fields": Self::wrap(h)}}))
                    .collect();
                reply(
                    true,
                    &json!({"status": "ok", "now": epoch, "result": {"basis": {"qualified": true}, "objects": found, "continuation": null}}),
                )
            }
            "search"
                if matches!(
                    input["object_type"].as_str(),
                    Some("run" | "finding" | "trunk" | "review" | "merge" | "wave")
                ) =>
            {
                let kind = input["object_type"].as_str().unwrap();
                let all = input["where"]["all"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                let same = |a: &Value, b: &Value| {
                    if a == b {
                        return true;
                    }
                    // Compare object references by (object_type, native_key) across namespaces.
                    a["object_type"].is_string()
                        && a["object_type"] == b["object_type"]
                        && a["native_key"] == b["native_key"]
                };
                let found: Vec<Value> = self
                    .objects
                    .iter()
                    .filter(|((t, _), v)| {
                        t == kind
                            && all.iter().all(|c| {
                                if let Some(eq) = c.get("eq") {
                                    same(&v[eq[0].as_str().unwrap()], &eq[1])
                                } else if let Some(inc) = c.get("in") {
                                    let field = &v[inc[0].as_str().unwrap()];
                                    inc[1]
                                        .as_array()
                                        .is_some_and(|arr| arr.iter().any(|x| same(field, x)))
                                } else {
                                    let ge = &c["ge"];
                                    v[ge[0].as_str().unwrap()].as_str() >= ge[1].as_str()
                                }
                            })
                    })
                    .map(|((_, key), v)| {
                        json!({"id": oid(kind, key), "head": {"fields": Self::wrap(v)}})
                    })
                    .collect();
                reply(
                    true,
                    &json!({"status": "ok", "now": epoch, "result": {"basis": {"qualified": true}, "objects": found, "continuation": null}}),
                )
            }
            // Schema 25: the sample of R48 counts the units the policy approved that merged.
            "search" if input["object_type"] == "unit" => {
                let want = json!({"all": [{"eq": ["approved_by", "policy"]},
                    {"in": ["state", ["merged", "done"]]}]});
                assert_eq!(input["where"], want);
                let found: Vec<Value> = (self.objects.iter())
                    .filter(|((t, _), v)| {
                        t == "unit"
                            && v["approved_by"] == "policy"
                            && (v["state"] == "merged" || v["state"] == "done")
                    })
                    .map(|((_, key), u)| json!({"id": oid("unit", key), "head": {"fields": Self::wrap(u)}}))
                    .collect();
                reply(
                    true,
                    &json!({"status": "ok", "now": epoch, "result": {"basis": {"qualified": true}, "objects": found, "continuation": null}}),
                )
            }
            "action" if args[1] == "validate" => self.validate(input),
            "action" => self.apply(input),
            other => panic!("ont {other} {input}"),
        }
    }
    fn made_key(agent: &str, rid: &str) -> String {
        format!(
            "act-rq-{}",
            &format!("{:x}", Sha256::digest(format!("ap/{agent}/{rid}")))[..32]
        )
    }
    fn validate(&mut self, body: &Value) -> Answer {
        if body["action_type"] == "merge_unit" {
            let failed = self.merge_failed(&body["parameters"]);
            let criteria: Vec<Value> = [
                "unit_not_accepted",
                "head_differs",
                "head_not_reviewed",
                "intent_parameter_required",
                "held",
                "not_approved",
            ]
            .iter()
            .map(|c| json!({"code": c, "passed": !failed.contains(c)}))
            .collect();
            if self.drop_after_validate {
                self.set_unit(json!({"state": "dropped", "drop_reason": "an invented drop"}));
            }
            return reply(
                true,
                &json!({"status": "ok", "result": {"valid": failed.is_empty(), "criteria": criteria, "edits": []}}),
            );
        }
        assert_eq!(body["action_type"], "start_unit_review");
        let known = body["parameters"]
            .get("unit")
            .and_then(|u| u["native_key"].as_str())
            .is_none_or(|key| self.objects.contains_key(&k("unit", key)));
        let key = Self::made_key(
            body["agent"].as_str().unwrap(),
            body["request_id"].as_str().unwrap(),
        );
        let edits = if known {
            json!([{"change": "initial", "id": oid("review", &key)}])
        } else {
            json!([])
        };
        reply(
            true,
            &json!({"status": "ok", "result": {"valid": known,
            "criteria": [{"code": "unknown_unit", "passed": known}], "edits": edits}}),
        )
    }
    /// The criteria of `merge_unit` that fail.
    fn merge_failed(&self, p: &Value) -> Vec<&'static str> {
        let u = self.unit();
        let mut failed = vec![];
        if u["state"] != "accepted" {
            failed.push("unit_not_accepted");
        }
        if p["head"] != u["head"] {
            failed.push("head_differs");
        }
        if !self.reviewed(&p["head"], &u) {
            failed.push("head_not_reviewed");
        }
        if u["lane"] == "objective" && p["intent"].is_null() {
            failed.push("intent_parameter_required");
        }
        if self.held(&u) {
            failed.push("held");
        }
        if (u["class"] == "contract" || u["class"] == "effect") && u["approved_head"] != p["head"] {
            failed.push("not_approved");
        }
        failed
    }
    fn reviewed(&self, head: &Value, u: &Value) -> bool {
        self.packets().iter().any(|(_, r)| {
            r["head"] == *head
                && r["status"] == "closed"
                && r["verdict"] == "accept"
                && r["started_at"].as_str() > u["amended_at"].as_str()
        })
    }
    fn held(&self, u: &Value) -> bool {
        self.objects.iter().any(|((t, _), h)| {
            t == "hold"
                && h["status"] == "active"
                && (h["subject"] == oid("unit", KEY) || h["subject"] == u["intent"])
        })
    }
    fn apply(&mut self, body: &Value) -> Answer {
        let (action, p) = (
            body["action_type"].as_str().unwrap().to_owned(),
            &body["parameters"],
        );
        let derived = format!(
            "{}/{}",
            body["agent"].as_str().unwrap(),
            body["request_id"].as_str().unwrap()
        );
        let content = json!([action, p]);
        if let Some((first, edits)) = self.applied.get(&derived) {
            return match *first == content {
                true => reply(
                    true,
                    &json!({"status": "ok", "result": {"outcome": "already_applied", "edits": edits}}),
                ),
                false => reply(
                    false,
                    &json!({"status": "refused", "code": "request_id_reused"}),
                ),
            };
        }
        let criteria = |failed: Vec<&str>| json!({"status": "refused", "code": "submission_criteria", "failed": failed});
        if let Some((a, code)) = self.refuse
            && a == action
        {
            return reply(false, &criteria(vec![code]));
        }
        let now = self.store_now();
        let u = self.unit();
        let unit_key = p["unit"]["native_key"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let state = u["state"].as_str().unwrap_or_default().to_owned();
        let mut failed = vec![];
        let edits = match action.as_str() {
            "start_unit" | "resume_unit" => {
                let from = if action == "start_unit" {
                    "ready"
                } else {
                    "stopped"
                };
                if state != from {
                    failed.push(if from == "ready" {
                        "unit_not_ready"
                    } else {
                        "unit_not_stopped"
                    });
                }
                if p["intent"] != u["intent"] {
                    failed.push("intent_differs");
                }
                if self.held(&u) {
                    failed.push("held");
                }
                if failed.is_empty() {
                    self.set_unit(json!({"state": "running", "started_at": now}));
                }
                json!([{"change": "update", "id": oid("unit", KEY)}])
            }
            "record_head" | "stop_unit" | "accept_unit" => {
                let ok = state == "running" || (action == "record_head" && state == "stopped");
                if !ok {
                    failed.push("unit_not_running");
                }
                if action == "accept_unit" {
                    if p["head"] != u["head"] {
                        failed.push("head_differs");
                    }
                    if !self.reviewed(&p["head"], &u) {
                        failed.push("head_not_reviewed");
                    }
                }
                if failed.is_empty() {
                    // The engine sets `guarded` to the parameter, and an absent one leaves none.
                    if action == "record_head" {
                        let o = self.objects.get_mut(&k("unit", KEY)).unwrap();
                        match p.get("guarded").filter(|g| g.is_boolean()) {
                            Some(g) => o["guarded"] = g.clone(),
                            None => {
                                o.as_object_mut().unwrap().remove("guarded");
                            }
                        }
                    }
                    let set = match action.as_str() {
                        "record_head" => json!({"head": p["head"], "writers": p["writers"],
                            "pull_request": p["pull_request"], "rounds": p["rounds"]}),
                        "stop_unit" => json!({"state": "stopped", "stop_cause": p["cause"],
                            "stop_detail": p["detail"], "ended_at": now}),
                        _ => json!({"state": "accepted"}),
                    };
                    self.set_unit(set);
                }
                json!([{"change": "update", "id": oid("unit", &unit_key)}])
            }
            "reopen_unit" => {
                if state != "accepted" {
                    failed.push("unit_not_accepted");
                }
                if p["intent"] != u["intent"] {
                    failed.push("intent_differs");
                }
                if self.held(&u) {
                    failed.push("held");
                }
                if failed.is_empty() {
                    self.set_unit(json!({"state": "running"}));
                }
                json!([{"change": "update", "id": oid("unit", KEY)}])
            }
            "merge_unit" => {
                failed = self.merge_failed(p);
                if failed.is_empty() {
                    self.set_unit(
                        json!({"state": "merged", "merged_commit": p["merged_commit"],
                        "ended_at": now}),
                    );
                }
                json!([{"change": "update", "id": oid("unit", KEY)}])
            }
            "approve_unit" => {
                if state != "accepted" {
                    failed.push("unit_not_accepted");
                }
                if body["role"] != "lead" {
                    failed.push("not_the_lead");
                }
                if p["head"] != u["head"] {
                    failed.push("head_differs");
                }
                let expected = &body["expected"][0];
                let intent = k(
                    "intent",
                    expected["id"]["native_key"].as_str().unwrap_or_default(),
                );
                let revision = self.revisions.get(&intent).map(|r| format!("r#{r}"));
                if revision.as_deref() != expected["revision"].as_str() {
                    return reply(
                        false,
                        &json!({"status": "refused", "code": "revision_conflict"}),
                    );
                }
                if failed.is_empty() {
                    self.set_unit(json!({"approved_head": p["head"]}));
                }
                json!([{"change": "update", "id": oid("unit", KEY)}])
            }
            // Schema 25: the criteria of `approve_unit_by_policy` in their order.
            "approve_unit_by_policy" => {
                if state != "accepted" {
                    failed.push("unit_not_accepted");
                }
                if p["head"] != u["head"] {
                    failed.push("head_differs");
                }
                if u["class"] != "contract" {
                    failed.push("class_not_contract");
                }
                if u["guarded"] != false {
                    failed.push("guarded");
                }
                if body["role"] != "dispatch" {
                    failed.push("not_dispatch");
                }
                if failed.is_empty() {
                    self.set_unit(json!({"approved_head": p["head"], "approved_by": "policy"}));
                }
                json!([{"change": "update", "id": oid("unit", KEY)}])
            }
            // Schema 47: the criteria of `record_approval_packet` in their order.
            "record_approval_packet" => {
                if state != "accepted" {
                    failed.push("unit_not_accepted");
                }
                if body["role"] != "lead" {
                    failed.push("not_the_lead");
                }
                if failed.is_empty() {
                    self.set_unit(
                        json!({"approval_packet_at": now, "approval_packet_digest": p["digest"]}),
                    );
                }
                json!([{"change": "update", "id": oid("unit", KEY)}])
            }
            "open_finding" => {
                let key = p["finding"]["native_key"].as_str().unwrap().to_owned();
                let mut o = p.clone();
                o["state"] = json!("open");
                self.put("finding", &key, o);
                json!([{"change": "initial", "id": oid("finding", &key)}])
            }
            "start_unit_review" => {
                let key = Self::made_key(
                    body["agent"].as_str().unwrap(),
                    body["request_id"].as_str().unwrap(),
                );
                let mut r = p.clone();
                (r["status"], r["started_at"]) = (json!("running"), json!(now));
                self.put("review", &key, r);
                json!([{"change": "initial", "id": oid("review", &key)}])
            }
            "close_unit_review" => {
                let key = p["review"]["native_key"].as_str().unwrap().to_owned();
                let r = self.objects[&k("review", &key)].clone();
                if r["status"] != "running" {
                    failed.push("review_not_running");
                }
                if r["unit"] != p["unit"] {
                    failed.push("unit_differs");
                }
                if p["session"].is_null() {
                    failed.push("session_required");
                }
                if u["writers"].as_array().unwrap().contains(&p["session"]) {
                    failed.push("writer_cannot_review");
                }
                if failed.is_empty() {
                    self.merge_seq += 1;
                    let closed = self.seq_stamp();
                    let mut set = json!({"status": "closed", "closed_at": closed});
                    for m in ["verdict", "report", "report_sha256", "account", "session"] {
                        set[m] = p.get(m).cloned().unwrap_or(Value::Null);
                    }
                    self.modify("review", &key, set);
                }
                json!([{"change": "update", "id": oid("review", &key)}])
            }
            "carry_review" => {
                let from = p["review"]["native_key"].as_str().unwrap().to_owned();
                let r = self.objects[&k("review", &from)].clone();
                let accepting =
                    r["status"] == "closed" && r["verdict"] == "accept" && r["kind"] == "packet";
                if !accepting {
                    failed.push("review_not_accepting");
                }
                let members = ["repository", "unit", "report", "report_sha256"];
                if members.iter().any(|m| r[*m].is_null()) {
                    failed.push("review_incomplete");
                }
                if r["started_at"].as_str() <= u["amended_at"].as_str() {
                    failed.push("review_older_than_amendment");
                }
                if r["unit"] != p["unit"] {
                    failed.push("unit_differs");
                }
                if r["head"] == p["head"] {
                    failed.push("head_unchanged");
                }
                // work@37: the parameter true only when the carried review holds it true.
                if p["same_family_admitted"] == true && r["same_family_admitted"] != true {
                    failed.push("carried_admission_not_on_review");
                }
                let key = Self::made_key(
                    body["agent"].as_str().unwrap(),
                    body["request_id"].as_str().unwrap(),
                );
                if failed.is_empty() {
                    let copied = [
                        "model",
                        "effort",
                        "prompt",
                        "prompt_sha256",
                        "repository",
                        "unit",
                        "report",
                        "report_sha256",
                        "pull_request",
                        "family",
                        "author_family",
                        "runtime",
                        "author_run",
                    ];
                    for m in copied {
                        if r[m].is_null() {
                            return reply(
                                false,
                                &json!({
                                    "status": "refused",
                                    "code": "rule_value_unavailable",
                                    "parameter": "review",
                                    "property": m,
                                }),
                            );
                        }
                    }
                    let mut c = json!({"kind": "packet", "head": p["head"], "status": "closed",
                        "verdict": "accept", "started_at": now, "closed_at": now, "carried_from": p["review"]});
                    for m in copied {
                        c[m] = r[m].clone();
                    }
                    if let Some(admitted) = p.get("same_family_admitted") {
                        c["same_family_admitted"] = admitted.clone();
                    }
                    self.put("review", &key, c);
                }
                json!([{"change": "initial", "id": oid("review", &key)}])
            }
            "start_run" => {
                assert_eq!(body["agent"], "ap-run");
                let key = format!(
                    "run-{}",
                    self.objects.keys().filter(|(t, _)| t == "run").count() + 1
                );
                let mut r = p.clone();
                (r["status"], r["started_at"], r["role"]) =
                    (json!("running"), json!(now), p["role"].clone());
                self.put("run", &key, r);
                json!([{"change": "initial", "id": oid("run", &key)}])
            }
            // The PC's reading of a probe that answered (run.md R76).
            "record_host_readings" => {
                self.put("host", "pc", p.clone());
                json!([{"change": "initial", "id": oid("host", "pc")}])
            }
            "request_merge" => {
                let tk = p["trunk"]["native_key"].as_str().unwrap_or_default();
                let trunk = self.objects.get(&k("trunk", tk));
                if trunk.is_none_or(|t| t["repository"] != p["repository"]) {
                    failed.push("unknown_trunk");
                }
                let rk = p["review"]["native_key"].as_str().unwrap_or_default();
                let rev = self.objects.get(&k("review", rk));
                if rev.is_none_or(|r| {
                    r["status"] != "closed"
                        || r["verdict"] != "accept"
                        || r["kind"] != "packet"
                        || r["repository"] != p["repository"]
                        || r["head"] != p["head"]
                        || r["pull_request"] != p["pull_request"]
                }) {
                    failed.push("review_not_accepting");
                }
                let trunk_held = self.objects.iter().any(|((t, _), h)| {
                    t == "hold"
                        && h["status"] == "active"
                        && h["subject"]["object_type"] == "trunk"
                        && h["subject"]["native_key"] == tk
                });
                if trunk_held {
                    failed.push("held");
                }
                if !p["unit"].is_null() && self.held(&u) {
                    failed.push("unit_held");
                }
                let already_landed = self.objects.iter().any(|((t, _), m)| {
                    t == "merge"
                        && m["trunk"]["native_key"] == tk
                        && m["pull_request"] == p["pull_request"]
                        && m["head"] == p["head"]
                        && m["outcome"] == "landed"
                });
                if already_landed {
                    failed.push("already_landed");
                }
                if !p["unit"].is_null() {
                    if (u["class"] == "contract" || u["class"] == "effect")
                        && u["approved_head"] != p["head"]
                    {
                        failed.push("not_approved");
                    }
                    if rev.is_some_and(|r| r["started_at"].as_str() <= u["amended_at"].as_str()) {
                        failed.push("head_not_reviewed");
                    }
                    if u["lane"] == "objective"
                        && p["intent"]["native_key"] != u["intent"]["native_key"]
                    {
                        failed.push("unit_intent_required");
                    }
                    if u["state"] != "accepted" || u["head"] != p["head"] {
                        failed.push("unit_not_accepted");
                    }
                }
                let merge_open = self.objects.iter().any(|((t, _), m)| {
                    t == "merge"
                        && m["trunk"]["native_key"] == tk
                        && m["pull_request"] == p["pull_request"]
                        && matches!(m["status"].as_str(), Some("queued" | "started"))
                });
                if merge_open {
                    failed.push("merge_open");
                }
                let key = Self::made_key(
                    body["agent"].as_str().unwrap(),
                    body["request_id"].as_str().unwrap(),
                );
                if failed.is_empty() {
                    self.merge_seq += 1;
                    let queued_at = self.seq_stamp();
                    let mut m = p.clone();
                    m["status"] = json!("queued");
                    m["outcome"] = json!("pending");
                    m["queued_at"] = json!(queued_at);
                    self.put("merge", &key, m);
                    let mode = if self.train_queue.is_empty() {
                        self.merge_mode
                    } else {
                        self.train_queue.remove(0)
                    };
                    self.pending_train
                        .insert(key.clone(), (self.train_polls, mode));
                }
                json!([{"change": "initial", "id": oid("merge", &key)}])
            }
            "close_run" => {
                let key = p["run"]["native_key"].as_str().unwrap().to_owned();
                if self.objects[&k("run", &key)]["status"] != "running" {
                    failed.push("run_not_running");
                } else {
                    self.modify(
                        "run",
                        &key,
                        json!({"status": "closed", "state": p["state"], "closed_by": body["role"]}),
                    );
                }
                json!([{"change": "update", "id": oid("run", &key)}])
            }
            other => panic!("action {other}"),
        };
        if !failed.is_empty() {
            return reply(false, &criteria(failed));
        }
        self.applied.insert(derived, (content, edits.clone()));
        if self.die_after == Some(action.as_str()) {
            self.dead = true;
        }
        reply(
            true,
            &json!({"status": "ok", "result": {"outcome": "applied", "edits": edits}}),
        )
    }
    /// The hosting service: the pull request of the branch is open once the implementer opened it.
    fn gh(&mut self, a: &[String]) -> Answer {
        let ok = |v: Value| reply(true, &v);
        let head = self.origin_head();
        let opened = self.t.join("bin/pr-open").exists() && head.is_some();
        match (a[0].as_str(), a[1].as_str()) {
            ("pr", "list") => {
                let branch = self.unit()["branch"].as_str().map(str::to_owned);
                let branch = branch.unwrap_or_else(|| format!("unit/{KEY}"));
                assert!(
                    a.windows(2).any(|w| w[0] == "--head" && w[1] == branch),
                    "{a:?}"
                );
                let mut list = vec![];
                if opened && self.pr_state == "OPEN" {
                    list.push(json!({"number": 7, "headRefOid": head, "headRefName": format!("unit/{KEY}"),
                        "baseRefName": "main", "isCrossRepository": false,
                        "headRepositoryOwner": {"login": "invented"}, "headRepository": {"name": "widgets"}}));
                }
                if opened {
                    list.extend(self.extra_prs.iter().cloned());
                }
                ok(json!(list))
            }
            ("pr", "view") => {
                assert_eq!(a[2], "7");
                if !self.gh_flaky.is_empty() {
                    return said(self.gh_flaky.remove(0));
                }
                if self.t.join("bin/gh-down").exists() {
                    return said(self.gh_says);
                }
                // The description a verifier round reads (R19).
                if a[3..] == ["--repo", "invented/widgets", "--json", "body"] {
                    if self.body_fails {
                        return said(self.gh_says);
                    }
                    return ok(match &self.body {
                        Some(b) => json!({"body": b}),
                        None => json!({"title": "An invented title."}),
                    });
                }
                let (state, head, commit) = match &self.merged {
                    Some((h, c)) => ("MERGED", json!(h), json!({"oid": c})),
                    None if self.t.join("bin/pr-closed").exists() => {
                        ("CLOSED", json!(head), Value::Null)
                    }
                    None => (self.pr_state, json!(head), Value::Null),
                };
                ok(
                    json!({"state": state, "baseRefName": self.base_ref, "headRefOid": head, "headRefName": self.head_ref,
                    "isCrossRepository": false, "headRepositoryOwner": {"login": "invented"},
                    "headRepository": {"name": "widgets"}, "mergeCommit": commit}),
                )
            }
            ("pr", "merge") => {
                let pinned = a
                    .windows(2)
                    .find(|w| w[0] == "--match-head-commit")
                    .unwrap()[1]
                    .clone();
                match self.merge_mode {
                    "fail" => return said(self.gh_says),
                    "fail_once" => {
                        self.merge_mode = "ok";
                        return said(self.gh_says);
                    }
                    "unconfirmed" => return ok(json!({})),
                    "main_moves" => {
                        self.push_from_elsewhere("main", "notes-main.md");
                        self.merge_mode = "ok";
                    }
                    _ => {}
                }
                let origin = self.t.join("origin.git");
                let main = git(&origin, &["rev-parse", "refs/heads/main"]);
                let behind = !forks::forking(|| {
                    Command::new("git")
                        .arg("-C")
                        .arg(&origin)
                        .args(["merge-base", "--is-ancestor", &main, &pinned])
                        .status()
                })
                .unwrap()
                .success();
                if head.as_deref() != Some(pinned.as_str()) || behind || self.merged.is_some() {
                    return reply(false, &json!({}));
                }
                let tree = format!("{pinned}^{{tree}}");
                let commit = git(
                    &origin,
                    &[
                        "commit-tree",
                        &tree,
                        "-p",
                        &main,
                        "-p",
                        &pinned,
                        "-m",
                        "Merge pull request #7",
                    ],
                );
                git(&origin, &["update-ref", "refs/heads/main", &commit]);
                self.merged = Some((pinned, commit));
                if self.merge_mode == "cut" {
                    self.dead = true;
                }
                ok(json!({}))
            }
            // The read of the head's statuses: the newest `lead-review` posted on it.
            ("api", path) if path.ends_with("/status") => {
                assert_eq!(a.len(), 2, "a read posts nothing: {a:?}");
                let head = path.split('/').nth(4).unwrap();
                let posted = self.statuses.iter().rev().find(|st| st.0 == head);
                let state = self.lead_review.or(posted.map(|st| st.1.as_str()));
                let list: Vec<Value> = state
                    .map(|st| json!({"context": "lead-review", "state": st}))
                    .into_iter()
                    .collect();
                ok(json!({"state": "success", "statuses": list}))
            }
            // The draft pull request the run opens for an author that asked for the PC (R59).
            ("pr", "create") => {
                let file = a.windows(2).find(|w| w[0] == "--body-file").unwrap()[1].clone();
                let body = std::fs::read_to_string(file).unwrap();
                self.creates.push((a.to_vec(), body));
                std::fs::write(self.t.join("bin/pr-open"), "").unwrap();
                ok(json!({}))
            }
            // The report as a comment (R43).
            ("pr", "comment") => {
                self.comments.push(a.to_vec());
                match self.comment_fails {
                    true => said("HTTP 502: an invented failure"),
                    false => ok(json!({})),
                }
            }
            // Status POST when called through `call` directly (unmapped fallback).
            ("api", "--method") if !a.iter().any(|w| w == "graphql") => self.gh_status(a, None),
            ("pr", "ready") => {
                self.readies.push(a.to_vec());
                if self.ready_fails {
                    return said("ready failed");
                }
                self.pr_draft = a.iter().any(|w| w == "--undo");
                ok(json!({}))
            }
            ("api", "graphql") => {
                let query = a.last().unwrap();
                if query.contains("reviewThreads") {
                    return ok(
                        json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                        "pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":self.threads}}}}}),
                    );
                }
                self.gate_polls += 1;
                let nodes = if self.pr_draft {
                    vec![]
                } else {
                    let conclusion = if let Some(h) = head.as_deref() {
                        if let Some(&c) = self.check_for_head.get(h) {
                            c
                        } else {
                            let c = if self.check_queue.is_empty() {
                                self.check
                            } else {
                                self.check_queue.remove(0)
                            };
                            self.check_for_head.insert(h.to_owned(), c);
                            c
                        }
                    } else {
                        self.check
                    };
                    let url = self
                        .check_run_url
                        .as_deref()
                        .unwrap_or("https://example.invalid/1");
                    let check_name = self.check_name.as_deref().unwrap_or("rust");
                    vec![
                        json!({"__typename":"CheckRun","name":check_name,"status":"COMPLETED",
                        "conclusion":conclusion,"isRequired":true,"checkSuite":{"workflowRun":{"url":url}}}),
                    ]
                };
                ok(
                    json!({"data":{"repository":{"pullRequest":{"state":self.pr_state,"isDraft":self.pr_draft,
                    "headRefOid":head,"commits":{"nodes":[{"commit":{"oid":head,
                    "statusCheckRollup":{"contexts":{"nodes":nodes}}}}]},"comments":{"nodes":[]}}}}}),
                )
            }
            // The read of the base's check runs after a failed base check (R57).
            ("api", path) if path.ends_with("/check-runs?per_page=100") => {
                assert_eq!(a.len(), 2, "a read posts nothing: {a:?}");
                match &self.base_ci {
                    Some(v) => ok(v.clone()),
                    None => said("HTTP 404: an invented failure"),
                }
            }
            ("api", path) if path.contains("/actions/runs/") && path.contains("/jobs") => {
                match &self.check_jobs {
                    Some(v) => ok(v.clone()),
                    None => Ok(Reply {
                        success: false,
                        exit: None,
                        bytes: b"not found".to_vec(),
                        stdout: vec![],
                    }),
                }
            }
            ("api", path) if path.contains("/actions/jobs/") && path.ends_with("/logs") => {
                self.log_calls.push(a.to_vec());
                let job_id = path
                    .split("/actions/jobs/")
                    .nth(1)
                    .and_then(|s| s.strip_suffix("/logs"))
                    .and_then(|s| s.parse::<u64>().ok());
                match job_id.and_then(|id| self.job_logs.get(&id)) {
                    Some(text) => {
                        let bytes = text.as_bytes().to_vec();
                        Ok(Reply {
                            success: true,
                            exit: Some(0),
                            stdout: bytes.clone(),
                            bytes,
                        })
                    }
                    None => said("HTTP 404: job log not found"),
                }
            }
            ("run", "view") if a.iter().any(|w| w == "--log-failed") => {
                self.log_calls.push(a.to_vec());
                match &self.failed_log {
                    Some(Ok(text)) => {
                        let bytes = text.as_bytes().to_vec();
                        Ok(Reply {
                            success: true,
                            exit: Some(0),
                            stdout: bytes.clone(),
                            bytes,
                        })
                    }
                    Some(Err(err)) => said(err),
                    None => {
                        let bytes = b"error: synthetic required check failure\n".to_vec();
                        Ok(Reply {
                            success: true,
                            exit: Some(0),
                            stdout: bytes.clone(),
                            bytes,
                        })
                    }
                }
            }
            ("run", "rerun") => {
                self.reruns.push(a.to_vec());
                if let Some(next) = self.check_after_rerun {
                    self.check = next;
                    self.check_for_head.clear();
                }
                ok(json!({}))
            }
            _ => panic!("unexpected gh call {a:?}"),
        }
    }
    /// Handles App JWT fd-3 curl calls (`installation` GET and `access_tokens` POST, R42).
    fn app_curl(&mut self, a: &[String], input: &Value, env: &[(String, String)]) -> Answer {
        let ok = |v: Value| reply(true, &v);
        let script = &a[1];
        let url = &a[3];
        assert!(script.contains("/dev/fd/3"), "{script}");
        assert!(script.contains("AP_APP_JWT"), "{script}");
        let jwt = env
            .iter()
            .find(|(k, _)| k == "AP_APP_JWT")
            .map(|(_, v)| v.as_str())
            .expect("AP_APP_JWT in env");
        assert!(
            !a.iter().any(|w| w.contains(jwt)),
            "JWT leaked into argv: {a:?}"
        );
        let fails = |step: &str| self.app_fails == Some(step);
        let missing = |step: &str| {
            self.app_fails
                .is_some_and(|f| f == format!("{step}-missing"))
        };
        if url.ends_with("/installation") {
            assert!(!script.contains("--data-binary"), "{script}");
            assert!(input.is_null(), "{input}");
            return match () {
                _ if fails("installation") => said(self.gh_says),
                _ if missing("installation") => ok(json!({"message": "invented"})),
                _ => ok(json!({"id": INSTALLATION, "app_id": APP_ID})),
            };
        }
        if url.contains("/app/installations/") && url.ends_with("/access_tokens") {
            assert!(script.contains("--data-binary @-"), "{script}");
            return match () {
                _ if fails("access_tokens") => said(self.gh_says),
                _ if missing("access_tokens") => ok(json!({"token": ""})),
                _ => ok(json!({"token": INSTALLATION_TOKEN, "expires_at": "2099-01-01T00:00:00Z"})),
            };
        }
        panic!("unexpected app curl url: {url}");
    }
    /// Handles `gh api --method POST repos/.../statuses/...` (R42).
    fn gh_status(&mut self, a: &[String], gh_token: Option<String>) -> Answer {
        let ok = |v: Value| reply(true, &v);
        assert!(
            !a.iter().any(|w| w == "-H"),
            "status POST must not pass token via -H in argv: {a:?}"
        );
        if let Some(tok) = &gh_token {
            assert!(
                !a.iter().any(|w| w.contains(tok)),
                "status POST leaked token in argv: {a:?}"
            );
        }
        if self.app_fails == Some("status") {
            return said(self.gh_says);
        }
        let path = a.iter().find(|w| w.starts_with("repos/")).unwrap().clone();
        let head = path.rsplit('/').next().unwrap().to_owned();
        let field = |k: &str| {
            let f = a.iter().find_map(|w| w.strip_prefix(&format!("{k}=")));
            f.unwrap().to_owned()
        };
        self.statuses
            .push((head, field("state"), field("description")));
        self.status_tokens.push(gh_token);
        ok(json!({}))
    }
}
impl Drop for F {
    fn drop(&mut self) {
        for pgid in self.groups.values() {
            kill_group(*pgid);
        }
        for child in &mut self.sleepers {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.t);
    }
}
impl System for F {
    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        let pairs: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        self.env_calls
            .push((program.into(), args.to_vec(), input.clone(), pairs.clone()));
        if program == "sh"
            && args.len() == 4
            && args[0] == "-c"
            && args[2] == "sh"
            && args[1].contains("/dev/fd/3")
        {
            self.calls
                .push((program.into(), args.to_vec(), input.clone()));
            return self.app_curl(args, input, &pairs);
        }
        if program == "gh"
            && args.first().map(String::as_str) == Some("api")
            && args.iter().any(|w| w.contains("/statuses/"))
        {
            let gh_token = pairs
                .iter()
                .find(|(k, _)| k == "GH_TOKEN")
                .map(|(_, v)| v.clone());
            self.calls
                .push((program.into(), args.to_vec(), input.clone()));
            return self.gh_status(args, gh_token);
        }
        self.call(program, args, input, ms)
    }
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        self.calls
            .push((program.into(), args.to_vec(), input.clone()));
        match program {
            "ont" => self.ont(args, input),
            "gh" => self.gh(args),
            "git"
                if !self.fetch_fails.is_empty()
                    && args.iter().any(|a| a == "fetch")
                    && args.last().is_some_and(|a| a == "main") =>
            {
                let says = self.fetch_fails.remove(0).as_bytes().to_vec();
                Ok(Reply {
                    success: false,
                    exit: None,
                    bytes: says,
                    stdout: vec![],
                })
            }
            "git" if self.die_at_push && args.iter().any(|a| a == "push") => {
                self.dead = true;
                Ok(Reply {
                    success: false,
                    exit: None,
                    bytes: vec![],
                    stdout: vec![],
                })
            }
            // The rerun and the base check through `ap check <dir>` (R56, R57).
            "sh" if args.get(1).map(String::as_str) == Some(SPLIT_CHECK) => {
                assert_eq!(&args[5..7], ["ap", "check"], "{args:?}");
                let dir = args[7].clone();
                let head = git(Path::new(&dir), &["rev-parse", "HEAD"]);
                self.split_dirs.push(dir);
                assert_eq!(args.get(8).map(String::as_str), Some("--"), "{args:?}");
                let command = args[9..].to_vec();
                assert!(!command.is_empty() && command[0] != "./check", "{args:?}");
                self.split_commands.push(command.clone());
                let (exit, stdout, stderr) = match self.split_checks.is_empty() {
                    true => (0, "check: ok\n".to_owned(), String::new()),
                    false => self.split_checks.remove(0),
                };
                std::fs::write(&args[3], &stdout).unwrap();
                std::fs::write(&args[4], &stderr).unwrap();
                let line = json!({"repository": "invented/widgets", "head": head,
                    "command": command, "exit": exit});
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.t.join("checks.jsonl"))
                    .unwrap();
                std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
                Ok(Reply {
                    success: exit == 0,
                    exit: Some(exit),
                    bytes: stderr.into_bytes(),
                    stdout: stdout.into_bytes(),
                })
            }
            // `ap unit run`'s own local check through `ap check <wt>` (R17, `specs/ap/ci.md` R7).
            "sh" if args.get(1).map(String::as_str) == Some(LOCAL_CHECK) => {
                assert_eq!(
                    &args[4..6],
                    ["ap", "check"],
                    "local check must run through ap check: {args:?}"
                );
                let wt = &args[6];
                let head = git(Path::new(wt), &["rev-parse", "HEAD"]);
                self.local_checks.push(head.clone());
                let command = match args.get(7).map(String::as_str) {
                    Some("--") => args[8..].to_vec(),
                    other => {
                        assert_eq!(other, None, "{args:?}");
                        vec!["./check".to_owned()]
                    }
                };
                self.local_commands.push(command.clone());
                let output_path = &args[3];
                let (exit, output) = match self.local_check_ends.is_empty() {
                    true => (self.local_check_exit, self.local_check_output),
                    false => self.local_check_ends.remove(0),
                };
                if exit != 0 {
                    let _ = std::fs::write(output_path, output);
                }
                let line = json!({
                    "repository": "invented/widgets",
                    "head": head,
                    "command": command,
                    "exit": exit,
                });
                if let Ok(mut file) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.t.join("checks.jsonl"))
                {
                    let _ = std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes());
                }
                Ok(Reply {
                    success: exit == 0,
                    exit: Some(exit),
                    bytes: if exit == 0 {
                        vec![]
                    } else {
                        output.as_bytes().to_vec()
                    },
                    stdout: vec![],
                })
            }
            // The App's signature (R42): the fake `openssl` signs with invented bytes.
            "sh" if args.get(1).map(String::as_str) == Some(SIGN) => {
                let fails = self.app_fails == Some("openssl");
                let empty = self.app_fails == Some("openssl-missing");
                let stdout = match fails || empty {
                    true => vec![],
                    false => SIGNATURE.to_vec(),
                };
                let bytes = match fails {
                    true => b"invented: unable to load key".to_vec(),
                    false => stdout.clone(),
                };
                Ok(Reply {
                    success: !fails,
                    exit: None,
                    bytes,
                    stdout,
                })
            }
            "systemctl" => {
                let unit = args.last().unwrap();
                let (success, stdout) = match args[0].as_str() {
                    "start" => (!self.worker_not_started, vec![]),
                    "stop" => {
                        if let Some(pgid) = self.groups.remove(unit) {
                            kill_group(pgid);
                        }
                        self.alive.remove(unit);
                        (true, vec![])
                    }
                    "is-active" if self.alive.contains(unit) => (true, b"active\n".to_vec()),
                    "is-active" => (false, b"inactive\n".to_vec()),
                    _ => (false, vec![]),
                };
                Ok(Reply {
                    success,
                    exit: None,
                    bytes: stdout.clone(),
                    stdout,
                })
            }
            // A check's unit: the command after `--`, run here (no unit is started), its view
            // (`bwrap … --`) kept for the tests and dropped.
            "systemd-run" => {
                let at = args.iter().position(|a| a == "--").unwrap();
                let mut command = args[at + 1..].to_vec();
                let mut wrap = vec![];
                if let Some(from) = command.iter().position(|a| a == BWRAP) {
                    let to = from + command[from..].iter().position(|a| a == "--").unwrap();
                    wrap = command.drain(from..=to).collect();
                }
                self.check_wraps.push(wrap);
                forks::forking(|| Host.call(&command[0], &command[1..], input, ms.max(60_000)))
            }
            // The probe of `limits`: no `bwrap` of the host is called.
            BWRAP => {
                assert_eq!(args, ["--version"]);
                Ok(Reply {
                    success: true,
                    exit: None,
                    bytes: vec![],
                    stdout: b"bubblewrap 0.0.0\n".to_vec(),
                })
            }
            "tailscale" if args.first().map(String::as_str) == Some("ssh") => {
                self.capacity_calls += 1;
                let pc_free = self
                    .capacity
                    .as_ref()
                    .and_then(|v| v["hosts"].as_array())
                    .and_then(|hs| hs.iter().find(|h| h["host"] == "pc"))
                    .and_then(|h| h["free"].as_bool());
                match pc_free {
                    Some(true) => Ok(Reply {
                        success: true,
                        exit: None,
                        bytes: b"0.10\n".to_vec(),
                        stdout: b"0.10\n".to_vec(),
                    }),
                    Some(false) => Ok(Reply {
                        success: true,
                        exit: None,
                        bytes: b"2.00\n".to_vec(),
                        stdout: b"2.00\n".to_vec(),
                    }),
                    None => Ok(Reply {
                        success: false,
                        exit: None,
                        bytes: vec![],
                        stdout: vec![],
                    }),
                }
            }
            _ => forks::forking(|| Host.call(program, args, input, ms.max(60_000))),
        }
    }
    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        if self.dead {
            return Err(std::io::ErrorKind::Other.into());
        }
        self.launches += 1;
        if self.die_at_launch == Some(self.launches) {
            self.dead = true;
        }
        let at = argv.iter().position(|a| a == "--").unwrap();
        let unit = argv[..at]
            .iter()
            .find_map(|a| a.strip_prefix("--unit="))
            .unwrap()
            .to_owned();
        // `bwrap … --` in front of the CLI is kept for the tests and dropped here (R38).
        let mut at = at;
        let mut wrap = vec![];
        if argv[at + 1] == BWRAP {
            let end = at + 1 + argv[at + 1..].iter().position(|a| a == "--").unwrap();
            wrap = argv[at + 1..=end].to_vec();
            at = end;
        }
        self.wraps.push(wrap);
        self.launch_envs.push(env.to_vec());
        let (stdin, stdout, stderr) = (
            files[0].try_clone()?,
            files[1].try_clone()?,
            files[2].try_clone()?,
        );
        let child = forks::forking(|| {
            Command::new(self.t.join("bin").join(&argv[at + 1]))
                .args(&argv[at + 2..])
                .env_clear()
                .envs(env.iter().map(|(k, v)| (k, v)))
                // What the fake stage runs itself is told apart from what the run runs (R39).
                .env("AP_FAKE_STAGE", "1")
                .current_dir(cwd)
                .stdin(stdin)
                .stdout(stdout)
                .stderr(stderr)
                .process_group(0)
                .spawn()
        })?;
        self.groups.insert(unit.clone(), child.id());
        self.alive.insert(unit);
        Ok(child)
    }
    fn now(&self) -> Instant {
        Instant::now() + self.clock
    }
    /// The clock of a wait moves without the wait; the one second before a review's start (against
    /// the store's strict comparison of times) advances past the current second: on the real engine
    /// by waiting for the UTC wall clock, and on the in-memory fake store by advancing its
    /// monotonic epoch so backward host wall-clock steps cannot break store second ordering.
    fn pause(&mut self, duration: Duration) {
        self.clock += duration;
        self.pauses.push(duration);
        if duration == Duration::from_secs(1) {
            if self.engine.is_some() {
                let floor = now();
                let _ = next_second_after(&floor);
            } else {
                let next = self.store_epoch() + 1;
                self.store_epoch = next;
            }
        } else {
            std::thread::sleep(duration.min(Duration::from_millis(20)));
        }
    }
    fn units(&self) -> bool {
        self.no_units_after.is_none_or(|n| self.launches < n)
    }
    fn policy_file(&self) -> Option<PathBuf> {
        Some(self.t.join("policy.json"))
    }
    fn wall(&self) -> SystemTime {
        self.wall.unwrap_or_else(SystemTime::now)
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path == "/proc/loadavg" {
            if let Some(cap) = &self.capacity {
                let local = cap["hosts"]
                    .as_array()
                    .and_then(|hs| hs.iter().find(|h| h["host"] == "local"));
                if let Some(load) = local.and_then(|h| h["load_x100"].as_u64()) {
                    return Ok(
                        format!("{:.2} 0.00 0.00 1/100 1\n", load as f64 / 100.0).into_bytes()
                    );
                }
                return Ok(b"not-a-load\n".to_vec());
            }
            return Err(std::io::ErrorKind::NotFound.into());
        }
        if path == "/proc/stat" {
            let cpus = self
                .capacity
                .as_ref()
                .and_then(|v| v["hosts"].as_array())
                .and_then(|hs| hs.iter().find(|h| h["host"] == "local"))
                .and_then(|h| h["cpus"].as_u64())
                .unwrap_or(2);
            let mut s = String::from("cpu  0 0 0 0\n");
            for i in 0..cpus {
                s.push_str(&format!("cpu{i} 0 0 0 0\n"));
            }
            return Ok(s.into_bytes());
        }
        Host.read(path)
    }
}
/// The code of a refusal of `decide`: the store's first failed criterion, else the code itself.
fn store_code(f: &Failure) -> String {
    match f.code {
        "store_refused" => f.detail["failed"][0]
            .as_str()
            .or(f.detail["code"].as_str())
            .unwrap()
            .to_owned(),
        code => code.to_owned(),
    }
}
fn code(e: &Refusal) -> (&str, &str, u8) {
    (e.code.as_str(), e.field.as_str(), e.status)
}

// spec: specs/ap/unit-run.md#R1
#[test]
fn r1_the_form_the_role_and_the_actor_of_every_apply() {
    let words = |w: &[&str]| w.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(arguments(&words(&["u1"])).unwrap(), ("u1".into(), None));
    let with = arguments(&words(&["u1", "--store", "/s"])).unwrap();
    assert_eq!(with, ("u1".into(), Some("/s".into())));
    for bad in [
        &[][..],
        &["--store", "/s"],
        &["u1", "--store", "s"],
        &["u1", "x"],
        &["-u"],
    ] {
        assert_eq!(arguments(&words(bad)).unwrap_err().code, "usage", "{bad:?}");
    }
    // The binary: `usage` on standard error with exit 2; the present forms answer as before.
    let ap = |args: &[&str]| {
        forks::forking(|| {
            Command::new(env!("CARGO_BIN_EXE_ap"))
                .args(args)
                .env_remove("ONT_ROLE")
                .stdin(std::process::Stdio::null())
                .output()
        })
        .unwrap()
    };
    let out = ap(&["unit", "run"]);
    assert_eq!(out.status.code(), Some(2));
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (&e["error"]["code"], &e["error"]["field"]),
        (&json!("usage"), &json!("args"))
    );
    assert_eq!(ap(&["unit", "run", "a", "b"]).status.code(), Some(2));
    let help = String::from_utf8(ap(&["unit", "--help"]).stdout).unwrap();
    assert!(
        help.contains("ap unit run <key> [--store <path>]"),
        "{help}"
    );
    let help = String::from_utf8(ap(&["--help"]).stdout).unwrap();
    assert!(help.contains("unit run <key> [--store <path>]"), "{help}");
    assert_eq!(ap(&["unit", "page"]).status.code(), Some(2));
    let mut f = F::new();
    f.env.push(("ONT_ROLE".into(), "lead".into()));
    assert_eq!(code(&f.refusal()), ("role_in_environment", "ONT_ROLE", 2));
    assert!(f.calls.is_empty(), "{:?}", f.calls);
    f.env.pop();
    f.steps(&["implement", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    let ours: Vec<Value> = f
        .calls
        .iter()
        .filter(|c| c.0 == "ont" && c.1[0] == "action" && c.2["agent"] == "ap-unit")
        .map(|c| c.2.clone())
        .collect();
    assert!(ours.len() >= 5, "{ours:?}");
    let prefix = ours[0]["request_id"]
        .as_str()
        .unwrap()
        .rsplit_once('-')
        .unwrap()
        .0
        .to_owned();
    assert!(
        prefix.len() == 19
            && prefix.starts_with("ur-")
            && prefix[3..].bytes().all(|c| c.is_ascii_hexdigit()),
        "{prefix}"
    );
    for b in &ours {
        assert_eq!(
            (&b["session"], b.get("role")),
            (&json!(format!("u-{KEY}")), Some(&json!("dispatch"))),
            "{b}"
        );
        let rid = b["request_id"].as_str().unwrap();
        assert!(rid.starts_with(&format!("{prefix}-")), "{rid}");
    }
    // Each apply has its own request id; the validate of a start has its apply's.
    let rids = |verb: &str| -> Vec<&str> {
        let of = ours.iter().zip(
            f.calls
                .iter()
                .filter(|c| c.0 == "ont" && c.1[0] == "action" && c.2["agent"] == "ap-unit"),
        );
        of.filter(|(_, c)| c.1[1] == verb)
            .map(|(b, _)| b["request_id"].as_str().unwrap())
            .collect()
    };
    let applies = rids("apply");
    assert_eq!(applies.iter().collect::<BTreeSet<_>>().len(), applies.len());
    assert!(rids("validate").iter().all(|r| applies.contains(r)));
}

// spec: specs/ap/unit-run.md#R2
#[test]
fn r2_every_check_before_anything_is_made_or_applied() {
    type Case = (&'static str, Value, Value, (&'static str, &'static str));
    let cases: Vec<Case> = vec![
        ("Bad", json!({}), json!({}), ("invalid_input", "unit")),
        ("absent", json!({}), json!({}), ("unknown_unit", "unit")),
        (
            KEY,
            json!({"repository": null}),
            json!({}),
            ("no_repository", "unit"),
        ),
        (
            KEY,
            json!({"branch": "main"}),
            json!({}),
            ("invalid_branch", "branch"),
        ),
        (
            KEY,
            json!({"branch": "origin/main"}),
            json!({}),
            ("invalid_branch", "branch"),
        ),
        (
            KEY,
            json!({"branch": "-f"}),
            json!({}),
            ("invalid_branch", "branch"),
        ),
        (
            KEY,
            json!({"branch": "a b"}),
            json!({}),
            ("invalid_branch", "branch"),
        ),
        (
            KEY,
            json!({"branch": "a/.x"}),
            json!({}),
            ("invalid_branch", "branch"),
        ),
        (
            KEY,
            json!({}),
            json!({"repositories": {}}),
            ("repository_not_mapped", "repository"),
        ),
        (
            KEY,
            json!({"verifier": {"runtime": "muse", "model": "o", "effort": "high"}}),
            json!({}),
            ("tier_not_supported", "verifier"),
        ),
        // Muse stays refused (R2); `agy` is admitted (`r4_an_agy_tier_...`).
        (
            KEY,
            json!({"implementer": {"runtime": "muse", "model": "m", "effort": "high"}}),
            json!({}),
            ("tier_not_supported", "implementer"),
        ),
        (
            KEY,
            json!({}),
            json!({"accounts": {"claude/reviewer": ["/a"]}}),
            ("account_not_mapped", "implementer"),
        ),
        (
            KEY,
            json!({"verifier": {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"}}),
            json!({"accounts": {"claude": ["/a"], "agy/implementer": ["/b"]}}),
            ("account_not_mapped", "verifier"),
        ),
    ];
    for (key, unit, policy, want) in cases {
        let mut f = F::new();
        f.set_unit(unit.clone());
        f.policy(policy.clone());
        forks::settled();
        let e = match execute(&mut f, Some(STORE), key) {
            Err(e) => *e,
            Ok(v) => panic!("{v:?}"),
        };
        assert_eq!(code(&e), (want.0, want.1, 2), "{key} {unit} {policy}");
        assert!(
            f.actions().is_empty() && !f.t.join("units").exists(),
            "{unit}"
        );
    }
}

// spec: specs/ap/unit-run.md#R3
// spec: specs/ap/unit-run.md#R24
#[test]
fn r3_the_units_member_and_where_a_run_keeps_its_files() {
    for (units, member) in [
        (json!([]), "units"),
        (json!({"directory": "relative"}), "units.directory"),
        (json!({"directory": "/a b"}), "units.directory"),
        (
            json!({"timeouts": {"implementer": 0}}),
            "units.timeouts.implementer",
        ),
        (json!({"timeouts": {"lead": 5}}), "units.timeouts.lead"),
        (json!({"other": 1}), "units.other"),
    ] {
        let mut f = F::new();
        f.policy(json!({"units": units}));
        let e = f.refusal();
        assert_eq!(code(&e), ("policy_invalid", "policy", 2), "{units}");
        assert!(e.detail.as_str().unwrap().starts_with(member), "{e:?}");
    }
    let mut f = F::new();
    // The directory through a link is resolved once: the worktree is under the resolved path.
    std::os::unix::fs::symlink(f.t.join("real-units"), f.t.join("units-link")).unwrap();
    std::fs::create_dir(f.t.join("real-units")).unwrap();
    f.policy(
        json!({"units": {"directory": f.p("units-link"), "timeouts": {"verifier": 600},
        "github": f.github(None)}}),
    );
    f.steps(&["implement", "repair", "fix", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    let home = f.t.join("real-units").join(KEY);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&home), 0o700);
    let entries: BTreeSet<String> = std::fs::read_dir(&home)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    for name in [
        "lock",
        "1.implementer.md",
        "1.implementer.prompt.md",
        "1.implementer.md.run.json",
        "2.verifier.prompt.md",
        "3.fixer.md",
        "3.fixer.prompt.md",
        "4.verifier.prompt.md",
    ] {
        assert!(entries.contains(name), "{name}: {entries:?}");
    }
    // The worktree was there, and is removed after the merge (R32).
    assert!(!entries.contains("wt"), "{entries:?}");
    let worktrees = git(&f.t.join("clone"), &["worktree", "list", "--porcelain"]);
    assert!(!worktrees.contains(home.to_str().unwrap()), "{worktrees}");
    // The reports are where `ap unit review` puts them; the verifier's bound is the policy's.
    for (key, r) in f.packets() {
        assert_eq!(r["report"], f.p(&format!("reviews/{key}.md")));
        let rec: Value = serde_json::from_slice(
            &std::fs::read(f.p(&format!("reviews/{key}.md.run.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(rec["cwd"], home.join("wt").to_str().unwrap());
    }
    let start = f.bodies("start_unit_review");
    assert_eq!(
        start[0]["parameters"]["prompt"],
        home.join("2.verifier.prompt.md").to_str().unwrap()
    );
    // R24: the frames byte for byte after the page.
    let (_, fixer) = f.launch(3);
    assert!(
        fixer.contains(&format!("\n{FIXER}\n## The round\n\n")),
        "{fixer}"
    );
    // The fixer names the door's one command in the words of the implementer's frame.
    let door = include_str!("../src/unit/frames/implementer.md")
        .lines()
        .find(|l| l.starts_with("- One command leaves your view"))
        .unwrap();
    assert!(FIXER.lines().any(|l| l == door) && door.contains("`ap check <worktree>`"));
    assert!(!FIXER.contains("ap fn"));
    let (_, second) = f.launch(4);
    assert!(
        second.contains(&format!("\n{SECOND_LOOK}\n## The round\n\n")),
        "{second}"
    );
}

// spec: specs/ap/unit-run.md#R19
#[test]
fn r19_a_verifier_runs_the_whole_check_only_for_a_doubt_of_the_gate() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    let verifier = include_str!("../src/unit/frames/verifier.md");
    let item = verifier
        .lines()
        .find(|l| l.starts_with("- The repository's local check (`ap check`) passed on this head"))
        .unwrap();
    for words in [
        "`ap check <worktree> -- <command>`",
        "a command without a shell",
        "in the foreground",
        "Never call the build tool directly",
        "Check your own questions with the scoped call `ap check <worktree> -- python3 -I -B crates/ap/src/check/scoped.py` or a partial mode",
        "CI and the driver run the whole suite, not you",
        "as `whole_suite_refused`, with or without a reason, so name a doubt of the gate's result in the report instead.",
    ] {
        assert!(item.contains(words), "{words}: {item}");
    }
    assert!(
        !verifier.contains("for the repository's own check"),
        "{verifier}"
    );
    // A fresh verifier round and a second look each carry the rule.
    let (_, first) = f.launch(2);
    assert!(first.contains(item), "{first}");
    let (_, second) = f.launch(4);
    assert!(
        second.contains(item)
            && SECOND_LOOK.contains("on the local check holds for this look too")
            && second.contains(SECOND_LOOK),
        "{second}"
    );
    // An author runs the scoped call, never the whole suite.
    let implementer = include_str!("../src/unit/frames/implementer.md");
    assert!(
        implementer.contains(
            "check your own change with the scoped call `ap check <worktree> -- python3 -I -B crates/ap/src/check/scoped.py`, once a head"
        ) && implementer.contains("CI and the driver run the whole suite, not you")
    );
    assert!(!implementer.contains("`ap check <worktree>` runs `./check`"));
    assert!(FIXER.contains(
        "the scoped call `ap check <worktree> -- python3 -I -B crates/ap/src/check/scoped.py`, once a head"
    ));
}

// spec: specs/ap/unit-run.md#R24
#[test]
fn r24_an_author_runs_one_full_check_a_head_and_after_a_clean_merge_the_shared_files_tests() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    let implementer = include_str!("../src/unit/frames/implementer.md");
    // In this order: the whole check once a head, the merge, the shared files' tests after a clean
    // merge or the whole check after a conflict, then the acceptance checks.
    let order = [
        "On your committed head with a clean worktree, check your own change with the scoped call `ap check <worktree> -- python3 -I -B crates/ap/src/check/scoped.py`, once a head; run it again only after a commit that changed the head, until it passes.",
        "`git fetch origin`; when `origin/main` is not an ancestor of your head, `git merge origin/main` (no rebase).",
        "After a merge without a conflict, not the whole check (the gate's CI checks the merged head) but `ap check <worktree> -- cargo test --locked <the tests of the files changed on both sides>`",
        "After a merge with a conflict, the scoped call `ap check <worktree> -- python3 -I -B crates/ap/src/check/scoped.py` again on the committed merge.",
        "- Then each acceptance check of the page, run in the worktree as `AP_BASE=$(git merge-base origin/main HEAD) AP_HEAD=$(git rev-parse HEAD) bash -c '<the check>'`, ends as the page says.",
    ];
    let at: Vec<usize> = order
        .iter()
        .map(|w| {
            implementer
                .find(w)
                .unwrap_or_else(|| panic!("{w}: {implementer}"))
        })
        .collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "{at:?}");
    assert!(!implementer.contains("and the repository's check again"));
    assert!(!implementer.contains("the repository's check until it passes"));
    // The build item keeps every build in `ap check`.
    let build = implementer
        .lines()
        .find(|l| l.starts_with("- Build: "))
        .unwrap();
    for words in [
        "every cargo build or test go through `ap check <worktree>`",
        "Never call cargo outside `ap check`.",
    ] {
        assert!(build.contains(words), "{words}: {build}");
    }
    // The fixer's in-order item takes the same rule, in the same order.
    let item = FIXER
        .lines()
        .find(|l| l.starts_with("- Then, in this order: "))
        .unwrap();
    let order = [
        "on your committed head with a clean worktree, the scoped call `ap check <worktree> -- python3 -I -B crates/ap/src/check/scoped.py`, once a head",
        "run it again only after a commit that changed the head, until it passes;",
        "`git fetch origin`, and when `origin/main` is not an ancestor of your head, `git merge origin/main`;",
        "after a merge without a conflict, not the whole check (the gate's CI checks the merged head) but `ap check <worktree> -- cargo test --locked <the tests of the files changed on both sides>`",
        "after a merge with a conflict, the scoped call `ap check <worktree> -- python3 -I -B crates/ap/src/check/scoped.py` again on the committed merge;",
        "each acceptance check of the page as before;",
        "`git push origin HEAD` as one command of its own;",
    ];
    let at: Vec<usize> = order
        .iter()
        .map(|w| item.find(w).unwrap_or_else(|| panic!("{w}: {item}")))
        .collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "{at:?}");
    assert!(
        !FIXER.contains("the repository's check through `ap check <worktree>` until it passes")
    );
    // The stages read the rule: the implementer's prompt holds its frame, the fixer's its item.
    let (_, first) = f.launch(1);
    assert!(first.contains(implementer), "{first}");
    let (_, fixer) = f.launch(3);
    assert!(fixer.contains(item), "{fixer}");
}

// spec: specs/ap/unit-run.md#R4
#[test]
fn r4_the_accounts_of_each_stage_by_the_policy_order() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    // The account of a stage's home of the launch (`specs/ap/run-limits.md` R14).
    let account = |field: &str| field.split("/homes/").next().unwrap().to_owned();
    let dir = |n: usize| account(f.launch(n).0.split('|').next().unwrap());
    // `claude/implementer` before `claude`; the fixer has the implementer's accounts and resumes on
    // the record's; `claude/reviewer` for the verifier.
    assert_eq!(
        (dir(1), dir(2), dir(3), dir(4)),
        (f.p("a1"), f.p("a2"), f.p("a1"), f.p("a2"))
    );
    let rec = f.record("1.implementer.md.run.json");
    assert_eq!(rec["account"], f.p("a1"));
    let mut f = F::new();
    f.policy(json!({"accounts": {"claude/opus": [f.p("a3")], "claude/fixer": [f.p("a3")]}}));
    f.steps(&["implement", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    assert_eq!(account(f.launch(1).0.split('|').next().unwrap()), f.p("a3"));
}

impl F {
    /// The units of the walk on `agy`: the fake `agy` at `bin/agy` runs the stage script on the
    /// accounts `a4` (the implementer's, with a second path `a5` the stage never gets) and `a5`
    /// (the verifier's), each holding the login token.
    fn agy_tiers(&mut self) {
        let fake = self.t.join("bin/agy");
        std::fs::write(&fake, include_str!("fixtures/fake-agy.sh")).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(self.t.join("token"), "not-a-token").unwrap();
        for account in ["a4", "a5"] {
            let dir = self.t.join(account).join(".gemini/antigravity-cli");
            std::fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink(self.t.join("token"), dir.join("antigravity-oauth-token"))
                .unwrap();
            std::fs::write(self.t.join(format!("bin/mode-{account}")), "script").unwrap();
            std::fs::write(self.t.join(format!("bin/script-{account}.sh")), STAGE).unwrap();
        }
        let accounts = json!({"agy/implementer": [self.p("a4"), self.p("a5")],
            "agy/reviewer": [self.p("a5")]});
        let models = json!({"allowed": ["opus", "gemini-4-neon-high", "gemini-4-neon-medium"],
            "never": []});
        self.policy(json!({"accounts": accounts, "models": models}));
        let tier = |level: &str| {
            json!({"runtime": "agy", "model": format!("gemini-4-neon-{level}"),
            "effort": level})
        };
        self.set_unit(json!({"implementer": tier("high"), "verifier": tier("medium")}));
        forks::settled();
    }
}

// spec: specs/ap/unit-run.md#R2
// spec: specs/ap/unit-run.md#R4
// spec: specs/ap/unit-run.md#R38
// spec: specs/ap/unit-run.md#R43
#[test]
fn r4_an_agy_tier_runs_on_its_one_account_never_on_auto_and_the_verifier_has_no_login() {
    let mut f = F::new();
    f.agy_tiers();
    f.steps(&["implement", "accept"]);
    let (v, _) = f.ok();
    assert_eq!(v["state"], "merged", "{v}");
    let author = f.record("1.implementer.md.run.json");
    let key = by_round(&f)[0].0.clone();
    let look: Value = serde_json::from_slice(
        &std::fs::read(f.t.join(format!("reviews/{key}.md.run.json"))).unwrap(),
    )
    .unwrap();
    for (rec, account, role) in [(&author, "a4", "implementer"), (&look, "a5", "reviewer")] {
        assert_eq!(
            (&rec["runtime"], &rec["role"]),
            (&json!("agy"), &json!(role)),
            "{rec}"
        );
        assert_eq!(rec["state"], "ok", "{rec}");
        assert_eq!(rec["account"], json!(f.p(account)));
        let home = rec["home"].as_str().unwrap();
        assert!(
            home.starts_with(&format!("{}/homes/", f.p(account))),
            "{home}"
        );
        assert_eq!(rec["limits"]["writable"][0], json!(home));
    }
    // The author keeps the host's login (`show`) and the Cargo home; its stage names the toolchain.
    assert_eq!(author["limits"]["show"], json!(["~/.config/gh"]));
    assert_eq!(
        author["limits"]["egress"]["names"]
            .as_array()
            .unwrap()
            .len(),
        8
    );
    assert!(env_of(&f, 0, "CARGO_HOME").is_some());
    assert!(env_of(&f, 0, "RUSTUP_HOME").unwrap().ends_with("/.rustup"));
    assert!(
        env_of(&f, 0, "GH_CONFIG_DIR")
            .unwrap()
            .ends_with("/.config/gh")
    );
    // The verifier is shown no state of `gh` and gets no variable for it, no token.
    assert!(look["limits"].get("show").is_none(), "{look}");
    for name in ["GH_CONFIG_DIR", "GH_TOKEN"] {
        assert_eq!(env_of(&f, 1, name), None, "{name}");
    }
    assert!(
        env_of(&f, 1, "GIT_CONFIG_GLOBAL")
            .unwrap()
            .ends_with("/.gitconfig")
    );
    assert_eq!(
        look["limits"]["egress"]["names"].as_array().unwrap().len(),
        8
    );
    // A Claude tier of the same walk is unchanged: `auto`, its other accounts.
    let mut g = F::new();
    g.steps(&["implement", "accept"]);
    assert_eq!(g.ok().0["state"], "merged");
    let claude = g.record("1.implementer.md.run.json");
    assert_eq!(claude["runtime"], "claude");
    assert_eq!(
        claude["limits"]["egress"]["names"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
}

// spec: specs/ap/unit-run.md#R4
// spec: specs/ap/unit-run.md#R11
// spec: specs/ap/unit-run.md#R19
// spec: specs/ap/unit-run.md#R21
#[test]
fn codex_unit_routes_authors_and_verifiers_and_reopens_repairs_fresh() {
    let mut f = F::new();
    let account = f.t.join("codex-account");
    std::fs::create_dir(&account).unwrap();
    std::fs::write(
        account.join("auth.json"),
        br#"{"auth_mode":"chatgpt","tokens":{"access_token":"synthetic","refresh_token":"synthetic"}}"#,
    )
    .unwrap();
    let cli = f.t.join("bin/codex");
    std::fs::write(
        &cli,
        r#"#!/bin/sh
set -eu
here=$(dirname "$0")
printf '%s\n' "$*" >> "$here/calls.log"
n=$(wc -l < "$here/calls.log")
cat > "$here/prompt.$n"
printf '%s\n' "$n" > "$here/count"
sh "$here/codex-stage.sh" > "$here/codex-answer.$n"
python3 - "$n" "$here/codex-answer.$n" <<'PYTHON'
import json, sys
n, answer = sys.argv[1:]
print(json.dumps({"type":"thread.started","thread_id":"stage-"+n}))
print(json.dumps({"type":"turn.started"}))
print(json.dumps({"type":"item.completed","item":{"type":"command_execution","command":"true","exit_code":0}}))
print(json.dumps({"type":"item.completed","item":{"type":"agent_message","text":open(answer).read()}}))
print(json.dumps({"type":"turn.completed"}))
PYTHON
"#,
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(f.t.join("bin/codex-stage.sh"), STAGE).unwrap();
    let tier = json!({"runtime":"codex", "model":"gpt-6.2-sol", "effort":"low"});
    f.policy(
        json!({"accounts":{"codex":[account]}, "models":{"allowed":["gpt-6.2-sol"],"never":[]}}),
    );
    f.set_unit(json!({"implementer":tier,"verifier":tier}));
    f.steps(&["implement", "repair", "fix", "accept"]);

    let (result, _) = f.ok();
    assert_eq!(result["state"], "merged", "{result}");
    let [author, look, fixer, final_look]: [Value; 4] = four_records(&f).try_into().unwrap();
    for record in [&author, &look, &fixer, &final_look] {
        assert_eq!(record["runtime"], "codex");
        assert_eq!(record["state"], "ok", "{record}");
        assert!(record["resumes"].is_null(), "{record}");
    }
    assert_eq!(author["role"], "implementer");
    assert_eq!(fixer["role"], "fixer");
    assert_ne!(author["session"], fixer["session"]);
    assert_ne!(look["session"], final_look["session"]);
    assert!(f.launch(3).1.contains("This is a fresh Codex session."));
}

// spec: specs/ap/unit-run.md#R11
#[test]
fn agy_author_uses_a_fresh_session_after_the_selected_account_changes() {
    let mut f = F::new();
    f.agy_tiers();
    f.steps(&["nopr", "implement", "accept"]);
    let (stopped, _) = f.ok();
    assert_eq!(stopped["state"], "stopped", "{stopped}");
    assert_eq!(f.record("1.implementer.md.run.json")["account"], f.p("a4"));
    let policy_path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&policy_path).unwrap()).unwrap();
    policy["accounts"]["agy/implementer"] = json!([f.p("a5"), f.p("a4")]);
    std::fs::write(policy_path, policy.to_string()).unwrap();

    let (result, _) = f.ok();
    assert_eq!(result["state"], "merged", "{result}");
    let resumed = f.record("2.implementer.md.run.json");
    assert_eq!(resumed["account"], f.p("a5"));
    assert!(resumed["resumes"].is_null());
    assert!(
        f.launch(2)
            .1
            .contains("This is a fresh AGY session on the selected account.")
    );
}

// spec: specs/ap/unit-run.md#R11
// spec: specs/ap/routing.md#R8
#[test]
fn claude_author_starts_fresh_on_the_selected_model_when_the_previous_one_is_barred() {
    let mut f = F::new();
    f.steps(&["nopr", "settle", "accept"]);
    f.stopped("no_pull_request");
    let first = f.record("1.implementer.md.run.json");
    assert_eq!(first["model"], "opus");
    std::fs::create_dir(f.wt().join("src")).unwrap();
    std::fs::write(f.wt().join("src/widgets.rs"), "work left by the author\n").unwrap();

    let tiers = json!({"implementer": ["claude", "sonnet"], "verifier": ["claude", "sonnet"]});
    f.policy(json!({
        "accounts": {"claude/opus": [f.p("a1")], "claude/sonnet": [f.p("a2")]},
        "routing": {"order": [["claude", "sonnet"], ["claude", "opus"]], "large_lines": 500,
            "map": {"default": {"small": tiers, "large": tiers}},
            "bar": {"rate": 0.25, "window_days": 7, "min_merged": 2}},
        "quota_routing": {"tiers": {"large": [
            {"runtime": "claude", "model": "opus", "effort": "high"},
            {"runtime": "claude", "model": "sonnet", "effort": "high"}
        ]}}
    }));
    f.set_unit(json!({"kind": "rust"}));
    f.put(
        "finding",
        "routing-bar-claude-opus-rust",
        json!({"detector": "ap-routing", "state": "open"}),
    );
    for (account, used) in [("a1", 0.10), ("a2", 0.40)] {
        let at = now();
        f.put(
            "run",
            &format!("quota-{account}"),
            json!({"runtime": "claude", "account": account,
            "started_at": at, "ended_at": at,
            "limit": json!({"window": "five_hour", "utilization": used}).to_string()}),
        );
    }

    let (result, _) = f.ok();
    assert_eq!(result["state"], "merged", "{result}");
    let second = f.record("2.implementer.md.run.json");
    assert_eq!(second["model"], "sonnet");
    assert_eq!(second["account"], f.p("a2"));
    assert!(second["resumes"].is_null(), "{second}");
    assert_ne!(second["session"], first["session"]);
    let (args, prompt) = f.launch(2);
    assert!(
        args.contains("--model sonnet") && !args.contains("--resume"),
        "{args}"
    );
    assert!(prompt.contains("This is a fresh Claude session on the selected model."));
}

/// `units` of the default policy with the compaction members.
fn compaction_units(f: &F) -> Value {
    json!({"directory": f.p("units"), "github": f.github(None),
        "compact_window": 500_000, "compact_percent": 90})
}
fn compaction_of(rec: &Value) -> (Value, Value) {
    (
        rec["compact_window"].clone(),
        rec["compact_percent"].clone(),
    )
}

// spec: specs/ap/unit-run.md#R3
// spec: specs/ap/unit-run.md#R4
#[test]
fn units_compaction_reaches_every_claude_stage() {
    let want = (json!(500_000), json!(90));
    // The implementer, both looks and the fixer, all on Claude.
    let mut f = F::new();
    f.policy(json!({"units": compaction_units(&f)}));
    f.steps(&["implement", "repair", "fix", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    for rec in four_records(&f) {
        assert_eq!(rec["runtime"], "claude", "{rec}");
        assert_eq!(compaction_of(&rec), want, "{rec}");
    }
    for rec in [
        f.record("1.implementer.md.run.json"),
        f.record("3.fixer.md.run.json"),
    ] {
        assert_eq!(compaction_of(&rec), want, "{rec}");
    }
    let looks = look_records(&f);
    assert_eq!(looks.len(), 2);
    for rec in &looks {
        assert_eq!(compaction_of(rec), want, "{rec}");
    }
    // A resumed Claude author keeps them.
    let mut f = F::new();
    f.policy(json!({"units": compaction_units(&f)}));
    f.steps(&["dirty", "settle", "accept"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    let record = f.home().join("1.implementer.md.run.json");
    f.cut(&record);
    assert_eq!(f.ok().0["state"], "merged");
    let resumed = f.record("2.implementer.md.run.json");
    assert!(!resumed["resumes"].is_null(), "{resumed}");
    assert_eq!(compaction_of(&resumed), want, "{resumed}");
    // An `agy` verifier gets neither: null in its record and no warning beside its report; the
    // Claude implementer of the same unit gets both.
    let mut f = F::new();
    f.agy_tiers();
    let accounts = json!({"claude/implementer": [f.p("a1")], "claude/fixer": [f.p("a1")],
        "claude": [f.p("a3")], "agy/reviewer": [f.p("a5")]});
    let models = json!({"allowed": ["opus", "gemini-4-neon-medium"], "never": []});
    f.policy(json!({"accounts": accounts, "models": models, "units": compaction_units(&f)}));
    let claude = json!({"runtime": "claude", "model": "opus", "effort": "high"});
    f.set_unit(json!({ "implementer": claude }));
    f.steps(&["implement", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    assert_eq!(compaction_of(&f.record("1.implementer.md.run.json")), want);
    let key = by_round(&f)[0].0.clone();
    let look = look_records(&f).remove(0);
    assert_eq!(look["runtime"], "agy", "{look}");
    assert_eq!(compaction_of(&look), (Value::Null, Value::Null), "{look}");
    let err =
        std::fs::read_to_string(f.t.join(format!("reviews/{key}.md.err"))).unwrap_or_default();
    assert!(!err.contains("ignored"), "{err}");
}

// spec: specs/ap/unit-run.md#R3
#[test]
fn units_compaction_out_of_range_is_policy_invalid() {
    for (member, value, detail) in [
        ("compact_window", json!(99_999), "units.compact_window"),
        ("compact_window", json!(1_000_001), "units.compact_window"),
        ("compact_percent", json!(0), "units.compact_percent"),
        ("compact_percent", json!(101), "units.compact_percent"),
        ("compact_percent", json!("90"), "units.compact_percent"),
    ] {
        let mut f = F::new();
        let mut units = json!({"directory": f.p("units"), "github": f.github(None)});
        units[member] = value.clone();
        f.policy(json!({ "units": units }));
        let e = f.refusal();
        assert_eq!(
            code(&e),
            ("policy_invalid", "policy", 2),
            "{member} {value}"
        );
        assert!(e.detail.as_str().unwrap().starts_with(detail), "{e:?}");
        assert!(
            f.actions().is_empty() && !f.t.join("units").exists(),
            "{member} {value}"
        );
    }
}

// spec: specs/ap/unit-run.md#R5
#[test]
fn r5_one_run_per_unit_by_an_advisory_lock() {
    let mut f = F::new();
    std::fs::create_dir_all(f.home()).unwrap();
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.home().join("lock"))
        .unwrap();
    held.try_lock().unwrap();
    assert_eq!(code(&f.refusal()), ("unit_run_active", "unit", 2));
    assert!(f.actions().is_empty());
    drop(held);
    // A link at the unit's directory is no directory of its own.
    let mut g = F::new();
    std::fs::create_dir_all(g.t.join("units")).unwrap();
    std::os::unix::fs::symlink(g.t.join("seed"), g.home()).unwrap();
    assert_eq!(code(&g.refusal()), ("worktree_failed", "directory", 2));
    f.steps(&["implement", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
}

// spec: specs/ap/unit-run.md#R6
#[test]
fn r6_a_hold_on_the_unit_refuses_the_take_over() {
    // A cut run (`running`) is taken over without an apply; the active holds are read by one search of `hold`.
    let mut f = F::new();
    f.set_unit(json!({"state": "running"}));
    let hold = |f: &mut F, key: &str, status: &str, subject: Value| {
        let mut h = json!({"status": status, "effect": "no work", "task": oid("task", "walk")});
        if !subject.is_null() {
            h["subject"] = subject;
        }
        f.put("hold", key, h);
    };
    // The subject is the unit: refused `held`, the detail the hold's key; the intent of the unit: the same.
    hold(&mut f, "h-unit", "active", oid("unit", KEY));
    let e = f.refusal();
    assert_eq!(
        (code(&e), &e.detail),
        (("held", "unit", 2), &json!("h-unit"))
    );
    let searches: Vec<_> = f.calls.iter().filter(|c| c.1[0] == "search").collect();
    assert_eq!(searches.len(), 1);
    assert_eq!(searches[0].2["object_type"], "hold");
    assert_eq!(
        searches[0].2["where"],
        json!({"all": [{"eq": ["status", "active"]}]})
    );
    f.objects.remove(&k("hold", "h-unit"));
    let intent = f.unit()["intent"].clone();
    hold(&mut f, "h-intent", "active", intent);
    let e = f.refusal();
    assert_eq!(
        (code(&e), &e.detail),
        (("held", "unit", 2), &json!("h-intent"))
    );
    f.objects.remove(&k("hold", "h-intent"));
    assert!(f.actions().is_empty(), "the refusals applied nothing");
    // A hold on another unit, on a host or a finding, a lifted one, one on a task alone, and one written before
    // schema 24 (`unit` and no `subject`) refuse nothing.
    hold(&mut f, "h-other", "active", oid("unit", "another-unit"));
    hold(&mut f, "h-host", "active", oid("host", "pc"));
    hold(&mut f, "h-finding", "active", oid("finding", "f"));
    hold(&mut f, "h-lifted", "lifted", oid("unit", KEY));
    hold(&mut f, "h-task", "active", Value::Null);
    f.put(
        "hold",
        "h-old",
        json!({"status": "active", "effect": "old", "unit": oid("unit", KEY)}),
    );
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_ne!(a["refused"], "held", "{a}");
}
// spec: specs/ap/unit-run.md#R6
#[test]
fn r6_what_the_state_read_decides() {
    let mut f = F::new();
    f.put(
        "hold",
        "h1",
        json!({"status": "active", "effect": "no starts", "subject": oid("intent", "widgets")}),
    );
    assert_eq!(code(&f.refusal()), ("held", "start_unit", 2));
    assert_eq!(
        f.bodies("start_unit")[0]["parameters"]["intent"],
        oid("intent", "widgets")
    );
    // A cut run is taken over without an apply: an active hold on the unit refuses it.
    f.objects.remove(&k("hold", "h1"));
    f.set_unit(json!({"state": "running"}));
    f.put(
        "hold",
        "h2",
        json!({"status": "active", "effect": "no work", "subject": oid("unit", KEY)}),
    );
    let e = f.refusal();
    assert_eq!(code(&e), ("held", "unit", 2));
    assert_eq!(e.detail, json!("h2"));
    f.objects.remove(&k("hold", "h2"));
    for state in ["draft", "done"] {
        f.set_unit(json!({"state": state}));
        assert_eq!(code(&f.refusal()), ("unit_not_runnable", "unit", 2));
    }
    // Stopped by the Lead's rejection: answered as it is, nothing applied (exit 3).
    f.set_unit(json!({"state": "stopped", "stop_cause": "lead_rejected", "stop_detail": "an invented reason"}));
    let calls = f.actions().len();
    let a = f.stopped("lead_rejected");
    assert_eq!(a["stop_detail"], "an invented reason");
    assert_eq!((f.actions().len(), f.launches), (calls, 0));
    // A merged or dropped unit: its cleanup only, nothing applied.
    for state in ["merged", "dropped"] {
        f.set_unit(json!({"state": state}));
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some(state), 0), "{a}");
        assert_eq!(
            a["cleanup"],
            json!({"worktree": "nothing", "branch": "nothing"})
        );
        assert_eq!(f.actions().len(), calls);
    }
    // An accepted unit of class `contract` waits for the Lead's approval: nothing applied.
    f.set_unit(json!({"state": "ready", "class": "contract", "stop_cause": null}));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0),
        "{a}"
    );
    let calls = f.actions().len();
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0)
    );
    assert_eq!(f.actions().len(), calls);
    let mut f = F::new();
    f.set_unit(json!({"state": "stopped", "head": null}));
    f.steps(&["implement", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    assert_eq!(f.bodies("resume_unit").len(), 1);
}

// spec: specs/ap/unit-run.md#R7
// spec: specs/ap/unit-run.md#R11
#[test]
fn r7_a_call_killed_during_the_implementer_before_its_pull_request() {
    let mut f = F::new();
    f.steps(&["local", "settle", "accept"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    let record = f.home().join("1.implementer.md.run.json");
    f.cut(&record);
    let rec: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    let scope = rec["unit"].as_str().unwrap().to_owned();
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert!(
        f.calls
            .iter()
            .any(|c| c.0 == "systemctl" && c.1 == ["stop", &scope])
    );
    let run = &f.objects[&k("run", "run-1")];
    assert_eq!(
        (&run["status"], &run["state"], &run["closed_by"]),
        (&json!("closed"), &json!("killed"), &json!("dispatch"))
    );
    // The implementer's session resumed with `continue.md`.
    let (line, prompt) = f.launch(2);
    assert!(
        line.contains(&format!("--resume {}", rec["session"].as_str().unwrap())),
        "{line}"
    );
    assert!(prompt.ends_with(CONTINUE), "{prompt}");
}

// spec: specs/ap/unit-run.md#R7
#[test]
fn r7_a_stage_unit_of_another_name_is_not_stopped_and_refuses() {
    let mut f = F::new();
    f.steps(&["local"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    let record = f.home().join("1.implementer.md.run.json");
    f.cut(&record);
    let mut rec: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    rec["unit"] = json!("ssh.service");
    std::fs::write(&record, rec.to_string()).unwrap();
    let before = f.calls.len();
    let e = f.refusal();
    assert_eq!(code(&e), ("run_still_active", "record", 2));
    assert!(
        !f.calls[before..]
            .iter()
            .any(|c| c.0 == "systemctl" && c.1[0] == "stop")
    );
}

// spec: specs/ap/unit-run.md#R7
// spec: specs/ap/unit-run.md#R12
#[test]
fn r7_a_call_killed_after_the_implementer_opened_its_pull_request() {
    let mut f = F::new();
    f.steps(&["dirty", "settle", "accept"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    f.cut(&f.home().join("1.implementer.md.run.json"));
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let (line, prompt) = f.launch(2);
    assert!(
        line.contains("--resume") && prompt.ends_with(CONTINUE),
        "{line}"
    );
    assert_eq!(f.unit()["head"], json!(f.origin_head()));
}

// spec: specs/ap/unit-run.md#R7
// spec: specs/ap/unit-run.md#R12
// spec: specs/ap/unit-run.md#R19
#[test]
fn r7_a_call_killed_during_the_fixer_resumes_the_repair() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "local", "settle", "accept"]);
    f.die_at_launch = Some(3);
    assert_eq!(f.refusal().status, 3);
    f.cut(&f.home().join("3.fixer.md.run.json"));
    let fixer = f.session_of(3);
    let (a, _) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            a["repairs"].as_u64(),
            a["rounds"].as_u64()
        ),
        (Some("merged"), Some(1), Some(2)),
        "{a}"
    );
    let (line, prompt) = f.launch(4);
    assert!(
        line.contains(&format!("--resume {fixer}")) && prompt.contains(FIXER),
        "{line}"
    );
    // This call's own fixer moved the head: the verifier who judged it looks again.
    let (line, prompt) = f.launch(5);
    assert!(
        line.contains(&format!("--resume {}", f.session_of(2))) && prompt.contains(SECOND_LOOK),
        "{line}"
    );
}

// spec: specs/ap/unit-run.md#R7
// spec: specs/ap/unit-run.md#R19
#[test]
fn r7_a_call_killed_during_the_verifier_abandons_its_review() {
    let mut f = F::new();
    f.steps(&["implement", "accept", "accept"]);
    f.die_at_launch = Some(2);
    assert_eq!(f.refusal().status, 3);
    let (key, _) = f.packets()[0].clone();
    let record = f.t.join(format!("reviews/{key}.md.run.json"));
    f.cut(&record);
    let session = f.session_of(2);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let first = &f.objects[&k("review", &key)];
    assert_eq!(
        (&first["verdict"], &first["session"]),
        (&json!("abandoned"), &json!(session))
    );
    assert_eq!(f.objects[&k("run", "run-2")]["state"], "killed");
    // The next round is a new session.
    assert!(f.launch(3).0.contains("--session-id"));
    assert_eq!(a["reviews"].as_array().unwrap().len(), 2);
}

// spec: specs/ap/unit-run.md#R7
#[test]
fn r7_a_review_started_and_never_run_closes_with_the_recovery_session() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    f.die_after = Some("start_unit_review");
    assert_eq!(f.refusal().status, 3);
    (f.dead, f.die_after) = (false, None);
    let (key, _) = f.packets()[0].clone();
    std::fs::remove_file(f.t.join(format!("reviews/{key}.md.run.json"))).unwrap();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    assert_eq!(
        f.objects[&k("review", &key)]["session"],
        format!("u-{KEY}:recovery")
    );
}

// spec: specs/ap/unit-run.md#R7
#[test]
fn r7_a_call_killed_between_two_applies_goes_on() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    f.die_after = Some("record_head");
    assert_eq!(f.refusal().status, 3);
    (f.dead, f.die_after) = (false, None);
    assert_eq!(f.unit()["state"], "running");
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), f.launches),
        (Some("merged"), 2),
        "{a}"
    );
    assert_eq!(f.bodies("record_head").len(), 1);
}

// spec: specs/ap/unit-run.md#R8
#[test]
fn r8_the_base_is_one_commit_and_the_worktree_is_guarded() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged");
    // The base of the round is the commit `main` was when the run merged into it.
    let merged = a["merged_commit"].as_str().unwrap();
    let base = git(
        &f.t.join("origin.git"),
        &["rev-parse", &format!("{merged}^1")],
    );
    assert_eq!(f.bodies("start_unit_review")[0]["parameters"]["base"], base);
    // No git command of the run names `origin/main`.
    let named = f
        .calls
        .iter()
        .filter(|c| c.0 == "git")
        .any(|c| c.1.iter().any(|a| a == "origin/main"));
    assert!(!named);
    // A worktree that became a link is not used.
    let mut g = F::new();
    g.steps(&["implement", "repair", "nothing"]);
    g.stopped("repair_refused");
    let wt = g.wt();
    std::fs::rename(&wt, g.t.join("moved")).unwrap();
    std::os::unix::fs::symlink(g.t.join("moved"), &wt).unwrap();
    g.set_unit(json!({"state": "stopped"}));
    assert_eq!(
        g.stopped("worktree_failed")["stop_detail"],
        "not a directory"
    );
}

// spec: specs/ap/unit-run.md#R9
#[test]
fn r9_the_read_of_the_hosting_service() {
    // A fork's pull request of the same branch name does not count.
    let mut f = F::new();
    f.extra_prs.push(json!({"number": 9, "headRefOid": "b".repeat(40), "headRefName": format!("unit/{KEY}"),
        "baseRefName": "main", "isCrossRepository": true, "headRepositoryOwner": {"login": "someone"},
        "headRepository": {"name": "widgets"}}));
    f.steps(&["implement", "accept"]);
    assert_eq!(f.ok().0["pull_request"], 7);
    // A pull request of the branch the unit did not make.
    let mut f = F::new();
    f.push_from_elsewhere(&format!("unit/{KEY}"), "src/elsewhere.rs");
    std::fs::write(f.t.join("bin/pr-open"), "").unwrap();
    assert!(
        f.stopped("branch_in_use")["stop_detail"]
            .as_str()
            .unwrap()
            .contains("7")
    );
    // Two of the branch from the repository itself.
    let mut f = F::new();
    f.extra_prs.push(json!({"number": 8, "headRefOid": "b".repeat(40), "headRefName": format!("unit/{KEY}"),
        "baseRefName": "main", "isCrossRepository": false, "headRepositoryOwner": {"login": "invented"},
        "headRepository": {"name": "widgets"}}));
    f.steps(&["implement"]);
    f.stopped("pull_request_ambiguous");
    // A pull request closed under a running unit starts no stage.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    let launches = f.launches;
    f.pr_state = "CLOSED";
    f.set_unit(json!({"state": "stopped"}));
    f.stopped("pull_request_not_open");
    assert_eq!(f.launches, launches);
}

// spec: specs/ap/unit-run.md#R10
#[test]
fn r10_an_existing_branch_must_be_the_units_own() {
    let mut f = F::new();
    let clone = f.t.join("clone");
    git(&clone, &["branch", &format!("unit/{KEY}"), "main"]);
    f.stopped("branch_in_use");
    assert!(!f.wt().exists());
}

// spec: specs/ap/unit-run.md#R11
// spec: specs/ap/unit-run.md#R22
#[test]
fn r11_a_worker_that_opens_no_pull_request_and_a_dirty_worktree() {
    let mut f = F::new();
    let answer = "Ä".repeat(1500);
    std::fs::write(f.t.join("bin/nopr-answer"), &answer).unwrap();
    f.steps(&["nopr"]);
    let a = f.stopped("no_pull_request");
    let detail = a["stop_detail"].as_str().unwrap();
    assert!(
        detail.starts_with("ok: ÄÄ") && detail.len() <= 1000 && detail.len() >= 998,
        "{}",
        detail.len()
    );
    assert_eq!(f.unit()["stop_detail"], detail);
    // The next call resumes the implementer's session; a worktree left dirty without a session is not
    // given to a fresh implementer.
    let mut g = F::new();
    g.steps(&["nopr"]);
    g.stopped("no_pull_request");
    std::fs::remove_file(g.home().join("1.implementer.md.run.json")).unwrap();
    std::fs::write(g.wt().join("stray.txt"), "x").unwrap();
    g.set_unit(json!({"state": "stopped"}));
    let a = g.stopped("worktree_dirty");
    assert!(
        a["stop_detail"].as_str().unwrap().contains("\"changed\":1"),
        "{a}"
    );
    assert_eq!(g.launches, 1);
}

// spec: specs/ap/unit-run.md#R58
// spec: specs/ap/unit-run.md#R11
#[test]
fn r58_an_implementer_that_cannot_hold_its_page_stops_page_cannot_hold() {
    // A fresh implementer whose answer's first line names the point.
    let mut f = F::new();
    let point = format!("the rule \"R9\" cannot hold: {}", "Ä".repeat(130));
    assert!(point.len() <= 300);
    let answer = format!("Stop: page_cannot_hold: {point}\r\nThe reason, at length.\n");
    std::fs::write(f.t.join("bin/nopr-answer"), &answer).unwrap();
    f.steps(&["nopr", "nopr"]);
    let a = f.stopped("page_cannot_hold");
    let detail: Value = serde_json::from_str(a["stop_detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail, json!({"point": point}), "{a}");
    assert_eq!(f.unit()["stop_cause"], "page_cannot_hold");
    assert_eq!(f.unit()["stop_detail"], a["stop_detail"]);
    // The resumed implementer stops so too.
    let a = f.stopped("page_cannot_hold");
    assert_eq!(a["stop_detail"], detail.to_string(), "{a}");
    assert_eq!(f.launches, 2);
    // Any other answer is `no_pull_request` with the detail of R11: an empty point, a point of 301
    // bytes, a point with a control character, the line not first, another prefix.
    for answer in [
        "Stop: page_cannot_hold: \nmore".to_owned(),
        format!("Stop: page_cannot_hold: {}", "x".repeat(301)),
        "Stop: page_cannot_hold: a\ttab".to_owned(),
        "Done.\nStop: page_cannot_hold: the point".to_owned(),
        "stop: page_cannot_hold: the point".to_owned(),
    ] {
        let mut f = F::new();
        std::fs::write(f.t.join("bin/nopr-answer"), &answer).unwrap();
        f.steps(&["nopr"]);
        let a = f.stopped("no_pull_request");
        let detail = a["stop_detail"].as_str().unwrap();
        assert!(detail.starts_with("ok: "), "{detail}");
    }
}

// spec: specs/ap/unit-run.md#R12
// spec: specs/ap/unit-run.md#R21
#[test]
fn r12_a_head_pushed_from_another_clone_is_fast_forwarded_and_judged_anew() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing", "accept"]);
    let a = f.stopped("repair_refused");
    assert!(
        a["stop_detail"]
            .as_str()
            .unwrap()
            .starts_with("ok: Not changed"),
        "{a}"
    );
    let pushed = f.push_from_elsewhere(&format!("unit/{KEY}"), "src/widgets.rs");
    f.set_unit(json!({"state": "stopped"}));
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["head"].as_str()),
        (Some("merged"), Some(pushed.as_str())),
        "{a}"
    );
    let merged = a["merged_commit"].as_str().unwrap();
    assert_eq!(
        git(
            &f.t.join("origin.git"),
            &["rev-parse", &format!("{merged}^2")]
        ),
        pushed
    );
    assert!(f.calls.iter().any(|c| c.0 == "git"
        && c.1.ends_with(&[
            "merge".into(),
            "--ff-only".into(),
            "--quiet".into(),
            pushed.clone()
        ])));
    let (line, prompt) = f.launch(4);
    assert!(
        line.contains("--session-id") && !prompt.contains(SECOND_LOOK),
        "{line}"
    );
}

// spec: specs/ap/unit-run.md#R13
// spec: specs/ap/unit-run.md#R16
#[test]
fn r13_a_stop_amended_and_run_again_gives_the_author_one_turn() {
    let mut f = F::new();
    f.set_unit(json!({"acceptance": [{"check": "grep -q amended src/widgets.rs", "kind": "fails_on_base"}]}));
    f.steps(&["implement", "fix", "accept"]);
    let a = f.stopped("acceptance_failed");
    assert!(
        a["stop_detail"].as_str().unwrap().contains("\"index\":1"),
        "{a}"
    );
    // The Lead amends the page and makes the unit ready again.
    let amended = f.backdated_amendment();
    f.set_unit(
        json!({"acceptance": [{"check": "test -f src/widgets.rs", "kind": "fails_on_base"}],
        "amended_at": amended, "state": "ready"}),
    );
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["rounds"].as_u64()),
        (Some("merged"), Some(1)),
        "{a}"
    );
    let (line, prompt) = f.launch(2);
    assert!(
        line.contains(&format!("--resume {}", f.session_of(1))) && prompt.ends_with(CONTINUE),
        "{line}"
    );
    assert_eq!(f.launches, 3);
}

/// The line before the frame of an author stage that starts fresh on the page's runtime (R11).
const NEW_SESSION: &str = "This is a new session on another runtime, not a resumption; this line overrides every statement of the frame below that this is your own earlier, resumed session. Read git status and git log origin/main..HEAD in the worktree to see what the earlier stage left.";

impl F {
    /// Backdates existing `*.run.json` stage timestamps in `self.home()` to `T - 60s` and returns
    /// `T - 30s` as `amended_at`. Placing both safely in the past guarantees
    /// `earlier_stage.start < amended_at < next_stage.start` (and `< store_now()`) even if the
    /// host wall clock steps backwards between the amendment and the next stage launch.
    fn backdated_amendment(&self) -> String {
        let now_sys = SystemTime::now();
        let before = stamp(now_sys - Duration::from_secs(60));
        let amended = stamp(now_sys - Duration::from_secs(30));
        if let Ok(entries) = std::fs::read_dir(self.home()) {
            for entry in entries.flatten() {
                let path = entry.path();
                if entry.file_name().to_string_lossy().ends_with(".run.json")
                    && let Ok(bytes) = std::fs::read(&path)
                    && let Ok(mut rec) = serde_json::from_slice::<Value>(&bytes)
                {
                    if let Some(obj) = rec.as_object_mut() {
                        obj.insert("start".into(), json!(before));
                        if obj.get("end").and_then(Value::as_str).is_some() {
                            obj.insert("end".into(), json!(before));
                        }
                    }
                    std::fs::write(&path, serde_json::to_vec(&rec).unwrap()).unwrap();
                }
            }
        }
        amended
    }
    /// The Lead moves the page's implementer from `agy` to Claude: the policy maps
    /// `claude/implementer` beside the `agy` accounts, and the page is amended.
    fn amend_to_claude(&mut self) {
        let accounts = json!({"agy/implementer": [self.p("a4"), self.p("a5")],
            "agy/reviewer": [self.p("a5")], "claude/implementer": [self.p("a1")]});
        let models = json!({"allowed": ["opus", "gemini-4-neon-high", "gemini-4-neon-medium"],
            "never": []});
        self.policy(json!({"accounts": accounts, "models": models}));
        let amended = self.backdated_amendment();
        let tier = json!({"runtime": "claude", "model": "opus", "effort": "high"});
        self.set_unit(json!({"implementer": tier, "amended_at": amended}));
    }
    /// Launch `n` started fresh on Claude with `auto`, after the page the new-session line, then
    /// `continue.md`.
    fn fresh_on_claude(&self, n: usize, rel: &str) -> Value {
        let (line, prompt) = self.launch(n);
        assert!(
            line.starts_with(&format!("{}/homes/", self.p("a1"))),
            "{line}"
        );
        assert!(line.contains("--permission-mode auto"), "{line}");
        assert!(
            line.contains("--session-id") && !line.contains("--resume"),
            "{line}"
        );
        assert!(
            prompt.ends_with(&format!("\n{NEW_SESSION}\n\n{CONTINUE}")),
            "{prompt}"
        );
        let rec = self.record(rel);
        assert_eq!(
            (&rec["runtime"], &rec["permission_denials"]),
            (&json!("claude"), &json!([])),
            "{rec}"
        );
        assert_eq!(rec["resumes"], Value::Null, "{rec}");
        assert_eq!(rec["account"], json!(self.p("a1")), "{rec}");
        rec
    }
}

// spec: specs/ap/unit-run.md#R11
// spec: specs/ap/unit-run.md#R12
// spec: specs/ap/unit-run.md#R13
// spec: specs/ap/run.md#R9
#[test]
fn resume_follows_the_page_runtime() {
    // (a) A cut `agy` implementer leaves the worktree dirty; the page moves to Claude. The next
    // stage starts fresh on Claude (`auto`, no resume, `continue_dirty`: the worktree is not
    // clean) with the new-session line, under the same read-only paths.
    let mut f = F::new();
    f.agy_tiers();
    f.steps(&["dirty", "settle", "accept"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    let record = f.home().join("1.implementer.md.run.json");
    f.cut(&record);
    let cut: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    assert_eq!(cut["runtime"], "agy");
    assert!(!git(&f.wt(), &["status", "--porcelain"]).is_empty());
    f.amend_to_claude();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let rec = f.fresh_on_claude(2, "2.implementer.md.run.json");
    assert_ne!(rec["session"], cut["session"]);
    assert_eq!(rec["limits"]["read_only"], cut["limits"]["read_only"]);
    assert!(rec["limits"]["read_only"].is_array(), "{rec}");
    // What the cut stage left was kept and settled by the fresh stage.
    let head = a["head"].as_str().unwrap();
    assert_eq!(f.origin(&["show", &format!("{head}:src/left.rs")]), "left");
    assert_eq!(f.launches, 3);
    // The same without a pull request: a dirty worktree is no `worktree_dirty` stop.
    let mut f = F::new();
    f.agy_tiers();
    f.steps(&["local", "settle", "accept"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    let record = f.home().join("1.implementer.md.run.json");
    f.cut(&record);
    let cut: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    std::fs::write(f.wt().join("src/left.rs"), "left\n").unwrap();
    f.amend_to_claude();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let rec = f.fresh_on_claude(2, "2.implementer.md.run.json");
    assert_eq!(rec["limits"]["read_only"], cut["limits"]["read_only"]);

    // (b) The turn of R13: the `agy` stage ended clean at its pushed head with a session; the page
    // is amended to Claude; the turn starts fresh on Claude with the line.
    let mut f = F::new();
    f.agy_tiers();
    f.set_unit(json!({"acceptance": [{"check": "grep -q amended src/widgets.rs", "kind": "fails_on_base"}]}));
    f.steps(&["implement", "fix", "accept"]);
    f.stopped("acceptance_failed");
    let first = f.record("1.implementer.md.run.json");
    assert_eq!(
        (&first["runtime"], &first["state"]),
        (&json!("agy"), &json!("ok"))
    );
    assert!(first["session"].is_string(), "{first}");
    f.amend_to_claude();
    f.set_unit(
        json!({"acceptance": [{"check": "test -f src/widgets.rs", "kind": "fails_on_base"}],
        "state": "ready"}),
    );
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let rec = f.fresh_on_claude(2, "2.implementer.md.run.json");
    assert_eq!(rec["limits"]["read_only"], first["limits"]["read_only"]);
    assert_eq!(f.launches, 3);

    // (c) A cut Claude record with a Claude page is still resumed, without the line.
    let mut f = F::new();
    f.steps(&["dirty", "settle", "accept"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    let record = f.home().join("1.implementer.md.run.json");
    f.cut(&record);
    let cut: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let (line, prompt) = f.launch(2);
    assert!(
        line.contains(&format!("--resume {}", cut["session"].as_str().unwrap())),
        "{line}"
    );
    assert!(
        prompt.ends_with(CONTINUE) && !prompt.contains(NEW_SESSION),
        "{prompt}"
    );
    assert!(!f.record("2.implementer.md.run.json")["resumes"].is_null());
}

// spec: specs/ap/unit-run.md#R14
#[test]
fn r14_the_writers_hold_every_session_of_every_author_attempt() {
    let mut f = F::new();
    // The implementer's first account is cut by a usage limit after work; the stage moves to the next.
    f.policy(json!({"accounts": {"claude/implementer": [f.p("a1"), f.p("a3")], "claude/fixer": [f.p("a1"), f.p("a3")], "claude/reviewer": [f.p("a2")]}}));
    std::fs::write(f.t.join("bin/mode-a1"), "limit45").unwrap();
    f.steps(&["", "implement", "repair", "fix", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let rec = f.record("1.implementer.md.run.json");
    let sessions: Vec<Value> = rec["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["session"].clone())
        .collect();
    assert_eq!(sessions.len(), 2);
    let writers = f.unit()["writers"].clone();
    for s in &sessions {
        assert!(writers.as_array().unwrap().contains(s), "{writers} {s}");
    }
    let heads = f.bodies("record_head");
    assert_eq!(heads.len(), 2);
    assert_eq!(heads[1]["parameters"]["rounds"], 1);
    // No session of a writer closed a review of the unit.
    for (_, r) in f.packets() {
        assert!(!writers.as_array().unwrap().contains(&r["session"]), "{r}");
    }
}

// spec: specs/ap/unit-run.md#R15
// spec: specs/ap/unit-run.md#R26
// spec: specs/ap/unit-run.md#R28
// spec: specs/ap/unit-run.md#R23
#[test]
fn r15_a_head_behind_main_is_updated_by_the_runs_own_merge() {
    let mut f = F::new();
    f.steps(&["implementmain", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["updates"].as_u64(), status),
        (Some("merged"), Some(1), 0),
        "{a}"
    );
    let head = a["head"].as_str().unwrap();
    // The update's merge: the implementer's head first, the base second, by the run's own name.
    let implemented = f.bodies("record_head")[0]["parameters"]["head"].clone();
    assert_eq!(
        json!(f.origin(&["rev-parse", &format!("{head}^1")])),
        implemented
    );
    let shown = f.origin(&["log", "-1", "--format=%s|%an <%ae>|%cn <%ce>", head]);
    assert_eq!(
        shown,
        format!(
            "Merge origin/main into unit/{KEY} (ap unit run)|ap unit run <ap-unit@agents.invalid>|ap unit run <ap-unit@agents.invalid>"
        )
    );
    // R28: the writers gain the update's word before the push, recorded with the head it merged.
    let word = json!(format!("u-{KEY}:update"));
    let worded = |b: &Value| {
        b["action_type"] == "record_head"
            && b["parameters"]["writers"]
                .as_array()
                .unwrap()
                .contains(&word)
    };
    let heads = f.bodies("record_head");
    let with = heads.iter().find(|b| worded(b)).expect("the update's word");
    assert_eq!(with["parameters"]["head"], implemented);
    let recorded = f.first(|c| c.0 == "ont" && worded(&c.2)).unwrap();
    let push = f
        .first(|c| c.0 == "git" && c.1.iter().any(|w| w == "push"))
        .unwrap();
    assert!(recorded < push);
    let to = format!("HEAD:refs/heads/unit/{KEY}");
    assert_eq!(f.calls[push].1[3..7], SAFE);
    assert_eq!(
        f.calls[push].1[7..],
        ["push", "--quiet", "origin", to.as_str()]
    );
    // The new head has no verdict: a round in a new session.
    assert!(f.launch(2).0.contains("--session-id"));
    assert_eq!(f.merges(), (0, 1));
    assert_eq!(f.merge_requests(), 1);
}

// spec: specs/ap/unit-run.md#R26
// spec: specs/ap/unit-run.md#R30
#[test]
fn r26_a_conflict_with_main_stops_and_the_updates_are_bounded() {
    let mut f = F::new();
    f.steps(&["implementclash", "accept"]);
    let a = f.stopped("merge_conflict");
    assert!(
        a["stop_detail"]
            .as_str()
            .unwrap()
            .contains("src/widgets.rs"),
        "{a}"
    );
    assert_eq!(git(&f.wt(), &["status", "--porcelain"]), "");
    assert!(f.packets().is_empty());
    // The same stop on the next call, until the Lead amends the unit or drops it.
    f.set_unit(json!({"state": "stopped"}));
    f.stopped("merge_conflict");
    assert_eq!(f.launches, 1);
    // `main` moved under each look and the train closed `conflict`: five updates, then `update_limit`.
    let mut f = F::new();
    f.merge_mode = "conflict";
    let mut steps = vec!["implement"];
    steps.extend(["acceptmain"; 6]);
    f.steps(&steps);
    let a = f.stopped("update_limit");
    assert_eq!((a["updates"].as_u64(), f.launches), (Some(5), 7), "{a}");
    let causes: Vec<Value> = f
        .bodies("reopen_unit")
        .iter()
        .map(|b| b["parameters"]["cause"].clone())
        .collect();
    assert_eq!(causes, vec![json!("merge_conflict"); 6]);
    // Each look after an update is the same verifier's, the round naming the merge.
    for n in 3..=7 {
        let (line, prompt) = f.launch(n);
        assert!(
            line.contains(&format!("--resume {}", f.session_of(2))),
            "{n}: {line}"
        );
        assert!(
            prompt.contains("What moved it: a merge of origin/main\n"),
            "{prompt}"
        );
    }
    assert_eq!(f.merges(), (0, 5));
}

// spec: specs/ap/unit-run.md#R12
// spec: specs/ap/unit-run.md#R27
#[test]
fn r27_a_call_cut_between_its_merge_and_its_push_is_continued() {
    let mut f = F::new();
    f.steps(&["implementmain", "accept"]);
    f.die_at_push = true;
    assert_eq!(f.refusal().status, 3);
    (f.dead, f.die_at_push) = (false, false);
    assert_eq!(f.unit()["state"], "running");
    let left = git(&f.wt(), &["rev-parse", "HEAD"]);
    assert_ne!(json!(left), json!(f.origin_head()));
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["updates"].as_u64()),
        (Some("merged"), Some(1)),
        "{a}"
    );
    // The merge the cut call left is pushed, not made again.
    assert_eq!(a["head"], left);
    assert_eq!(f.merges(), (0, 1));
    assert_eq!(f.merge_requests(), 1);
    // A merge commit of another message (one made by hand) is its author's to settle.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing", "settle", "accept"]);
    f.stopped("repair_refused");
    f.push_from_elsewhere("main", "src/main-moved.rs");
    git(&f.t.join("clone"), &["fetch", "--quiet", "origin"]);
    git(
        &f.wt(),
        &[
            "merge",
            "--no-ff",
            "--quiet",
            "-m",
            "A merge by hand",
            "refs/remotes/origin/main",
        ],
    );
    f.set_unit(json!({"state": "stopped"}));
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["updates"].as_u64()),
        (Some("merged"), Some(0)),
        "{a}"
    );
    let (line, prompt) = f.launch(4);
    assert!(
        line.contains("--resume") && prompt.ends_with(CONTINUE),
        "{line}"
    );
    assert_eq!(f.merges(), (0, 0));
    assert_eq!(f.merge_requests(), 1);
}

// spec: specs/ap/unit-run.md#R29
// spec: specs/ap/unit-run.md#R19
#[test]
fn r29_a_head_judged_repair_goes_to_its_author_before_the_update() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing", "fix", "accept"]);
    f.stopped("repair_refused");
    f.push_from_elsewhere("main", "src/main-moved.rs");
    f.set_unit(json!({"state": "stopped"}));
    let from = f.calls.len();
    let (a, _) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            a["updates"].as_u64(),
            a["rounds"].as_u64()
        ),
        (Some("merged"), Some(1), Some(2)),
        "{a}"
    );
    // The fixer first; the update merges the fixer's head; the check ran only on the new head.
    let (line, prompt) = f.launch(4);
    assert!(
        line.contains("--resume") && prompt.contains(FIXER),
        "{line}"
    );
    let head = a["head"].as_str().unwrap();
    assert_eq!(
        f.origin(&["log", "-1", "--format=%s", &format!("{head}^1")]),
        "fix 4"
    );
    assert_eq!(f.checks_since(from), 1);
    // The verifier who asked for the repair looks again, the round naming both moves.
    let (line, prompt) = f.launch(5);
    assert!(
        line.contains(&format!("--resume {}", f.session_of(2))),
        "{line}"
    );
    assert!(
        prompt.contains("What moved it: the author's repair and a merge of origin/main\n"),
        "{prompt}"
    );
}

// spec: specs/ap/unit-run.md#R16
#[test]
fn r16_the_write_set_and_the_checks_on_the_head() {
    let mut f = F::new();
    f.steps(&["outside"]);
    let a = f.stopped("path_outside_write_set");
    assert!(
        a["stop_detail"].as_str().unwrap().contains("notes.md"),
        "{a}"
    );
    assert!(f.packets().is_empty());
    // The checks see the merge base and the head; one that writes leaves the worktree dirty.
    let check = "test \"$AP_HEAD\" = \"$(git rev-parse HEAD)\" && git merge-base --is-ancestor \"$AP_BASE\" \"$AP_HEAD\" && test \"$AP_BASE\" != \"$AP_HEAD\"";
    let mut f = F::new();
    f.set_unit(json!({"acceptance": [{"check": check, "kind": "fails_on_base"}, {"check": "touch written", "kind": "invariant"}]}));
    f.steps(&["implement"]);
    f.stopped("worktree_dirty");
    for (check, cause) in [
        ("exit 124", "acceptance_timeout"),
        ("exit 3", "acceptance_failed"),
    ] {
        let mut f = F::new();
        f.set_unit(json!({"acceptance": [{"check": check, "kind": "invariant"}]}));
        f.steps(&["implement"]);
        f.stopped(cause);
    }
}

impl F {
    /// A commit on the origin's `main` that adds the file `rel`, before any call.
    fn seed_main(&self, rel: &str) {
        self.seed_text(rel, "invented\n");
    }
    /// A commit on the origin's `main` that writes `text` to the file `rel`, before any call.
    fn seed_text(&self, rel: &str, text: &str) {
        let seed = self.t.join("seed");
        std::fs::create_dir_all(seed.join(rel).parent().unwrap()).unwrap();
        std::fs::write(seed.join(rel), text).unwrap();
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "--quiet", "-m", "invented seed"]);
        let origin = self.t.join("origin.git");
        git(
            &seed,
            &["push", "--quiet", origin.to_str().unwrap(), "main"],
        );
    }
    /// One call of a unit whose author runs the shell lines `edit` in the worktree and commits.
    fn edit(&mut self, class: &str, write_set: Value, seed: &[&str], edit: &str) -> (Value, u8) {
        self.set_unit(json!({"class": class, "write_set": write_set, "acceptance": []}));
        for rel in seed {
            self.seed_main(rel);
        }
        std::fs::write(self.t.join("bin/edit.sh"), edit).unwrap();
        self.steps(&["edit", "accept"]);
        self.ok()
    }
}

// spec: specs/ap/unit-run.md#R36
#[test]
fn r36_a_plain_unit_stops_on_a_protected_path_and_a_contract_unit_goes_on() {
    let stops: [(&str, &str, &[&str], &str); 13] = [
        ("ci/**", "ci/x", &[], "mkdir ci; echo x > ci/x"),
        // A name compared without case, and a root directory of the host's files.
        ("CI/**", "CI/x", &[], "mkdir CI; echo x > CI/x"),
        (
            "deploy/**",
            "deploy/x.service",
            &[],
            "mkdir deploy; echo x > deploy/x.service",
        ),
        (
            "specs/**",
            "specs/ap/unit.md",
            &[],
            "mkdir -p specs/ap; echo x > specs/ap/unit.md",
        ),
        (
            ".github/**",
            ".github/workflows/rust.yml",
            &[],
            "mkdir -p .github/workflows; echo x > .github/workflows/rust.yml",
        ),
        ("check", "check", &[], "echo x > check"),
        (
            "crates/**",
            "crates/x/clippy.toml",
            &[],
            "mkdir -p crates/x; echo x > crates/x/clippy.toml",
        ),
        (
            "rust-toolchain",
            "rust-toolchain",
            &[],
            "echo x > rust-toolchain",
        ),
        (".cargo", ".cargo", &[], "ln -s elsewhere .cargo"),
        (
            "ontology/**",
            "ontology/notes.md",
            &[],
            "mkdir ontology; echo x > ontology/notes.md",
        ),
        // Trees that delivery runs or installs as root: a changed file, and a file added beside
        // `ontology/migrate` that Python would load in its place.
        (
            "content/**",
            "content/SHA256SUMS",
            &[],
            "mkdir content; echo x > content/SHA256SUMS",
        ),
        (
            "ontology/**",
            "ontology/json.py",
            &[],
            "mkdir ontology; echo x > ontology/json.py",
        ),
        // Without rename detection the old path of a file moved away is a changed path.
        (
            "tools/**",
            "ci/checker.py",
            &["ci/checker.py"],
            "mkdir tools; git mv ci/checker.py tools/checker.py",
        ),
    ];
    for (set, path, seed, edit) in stops {
        let mut f = F::new();
        let write_set = if path == "ci/checker.py" {
            json!(["ci/**", "tools/**"])
        } else {
            json!([set])
        };
        let (a, status) = f.edit("plain", write_set, seed, edit);
        assert_eq!(
            (a["state"].as_str(), status),
            (Some("stopped"), 3),
            "{path}: {a}"
        );
        assert_eq!(a["stop_cause"], "protected_path_changed", "{path}: {a}");
        assert!(
            a["stop_detail"].as_str().unwrap().contains(path),
            "{path}: {a}"
        );
        assert!(f.packets().is_empty(), "{path}");
        assert_eq!(f.merges(), (0, 0), "{path}");
    }
    // Neighbours by name are not protected: the unit is judged, accepted and merged.
    for (set, edit) in [
        ("checks/**", "mkdir checks; echo x > checks/x"),
        ("docs/**", "mkdir -p docs/specs; echo x > docs/specs/x"),
    ] {
        let mut f = F::new();
        let (a, status) = f.edit("plain", json!([set]), &[], edit);
        assert_eq!(
            (a["state"].as_str(), status),
            (Some("merged"), 0),
            "{set}: {a}"
        );
    }
    // The same change in a unit of class `contract` whose write set names the path goes on.
    let mut f = F::new();
    let (a, status) = f.edit("contract", json!(["ci/**"]), &[], "mkdir ci; echo x > ci/x");
    assert_eq!((a["state"].as_str(), status), (Some("accepted"), 0), "{a}");
    assert_eq!(a["waits_for"], "approve", "{a}");
}

// spec: specs/ap/unit-run.md#R16
#[test]
fn r16_a_stored_text_outside_the_grammar_is_read_as_on_the_base() {
    // A unit stored with `src/*` (the verbs refuse it, another client of the store may write it): the
    // text is the path named `src/*` and nothing else, so a change of `src/a.rs` is outside the set.
    let mut f = F::new();
    let (a, status) = f.edit(
        "plain",
        json!(["src/*"]),
        &[],
        "mkdir src; echo x > src/a.rs",
    );
    assert_eq!((a["state"].as_str(), status), (Some("stopped"), 3), "{a}");
    assert_eq!(a["stop_cause"], "path_outside_write_set", "{a}");
    assert!(
        a["stop_detail"].as_str().unwrap().contains("src/a.rs"),
        "{a}"
    );
    // A final `/**` covers the descendants of the literal text before it, a bracket included.
    let mut f = F::new();
    let edit = "mkdir -p 'a/[b]'; echo x > 'a/[b]/x.rs'";
    let (a, status) = f.edit("plain", json!(["a/[b]/**"]), &[], edit);
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    // And the same text is no cover for a path of another name.
    let mut f = F::new();
    let edit = "mkdir -p a/b; echo x > a/b/x.rs";
    let (a, status) = f.edit("plain", json!(["a/[b]/**"]), &[], edit);
    assert_eq!((a["state"].as_str(), status), (Some("stopped"), 3), "{a}");
    assert_eq!(a["stop_cause"], "path_outside_write_set", "{a}");
}

// spec: specs/ap/unit-run.md#R17
// spec: specs/ap/ci.md#R7
#[test]
fn r17_the_required_check_and_the_review_threads() {
    // A local check failure stops `check_failed` before any verifier round or gate call.
    let mut f = F::new();
    f.local_check_exit = 1;
    f.steps(&["implement"]);
    let a = f.stopped("check_failed");
    assert!(
        a["stop_detail"]
            .as_str()
            .unwrap()
            .contains("invented local check failure"),
        "{a}"
    );
    assert!(
        f.packets().is_empty(),
        "no verifier round after local check failure"
    );
    assert_eq!(f.launches, 1, "only implementer launched");
    assert_eq!(f.local_checks.len(), 1);
    assert!(f.readies.is_empty(), "draft not marked ready");
    assert_eq!(f.gate_polls, 0, "gate never waited before verifier");

    // Unresolved review threads stop `unresolved_threads` at the gate after the verifier accepts,
    // before `accept_unit` is applied.
    let mut f = F::new();
    f.threads.push(json!({"id": "T1", "isResolved": false, "path": "src/widgets.rs", "line": 1,
        "first": {"totalCount": 1, "nodes": [{"author": {"login": "someone"}, "originalCommit": {"oid": "x"}}]},
        "last": {"nodes": [{"author": {"login": "someone"}}]}}));
    f.steps(&["implement", "accept"]);
    assert!(
        f.stopped("unresolved_threads")["stop_detail"]
            .as_str()
            .unwrap()
            .contains("T1")
    );
    assert_eq!(f.packets().len(), 1);
    assert!(f.bodies("accept_unit").is_empty());
}

/// Replay of `gate-check-not-started-is-check-failed`: a 0-step workflow job stops the unit with
/// `check_not_started` (no automatic rerun on first stop), and resuming triggers one automatic
/// `gh run rerun <id> --failed` before either continuing to merge or stopping again if it still fails.
#[test]
fn gate_check_not_started_stops_then_reruns_once_on_resume() {
    let repo = "invented/widgets";
    // 1. First stop classifies `check_not_started` with `run_id`, then resume reruns once and merges
    //    without starting a second verifier round.
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/555123"));
    f.check_jobs = Some(json!({"jobs": [{"name": "rust", "conclusion": "failure", "steps": []}]}));
    f.steps(&["implement", "accept"]);
    let stopped = f.stopped("check_not_started");
    assert!(
        stopped["stop_detail"].as_str().unwrap().contains("555123"),
        "{stopped}"
    );
    assert!(f.reruns.is_empty(), "first stop does not rerun");
    assert_eq!(f.launches, 2, "implementer + verifier ran");

    // Resume: rerun switches check to SUCCESS, so the resumed run passes the gate and merges
    // without launching another verifier round or calling `gh pr ready` again.
    f.check_after_rerun = Some("SUCCESS");
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.launches, 2, "no second verifier round on resume");
    assert_eq!(f.readies.len(), 1, "ready mark made once");
    assert_eq!(
        f.reruns,
        vec![vec!["run", "rerun", "555123", "--failed", "--repo", repo]]
    );

    // 2. Resume where the rerun STILL ends 0-step stops cleanly after at most one rerun (no loop).
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/555124"));
    f.check_jobs = Some(json!({"jobs": [{"name": "rust", "conclusion": "failure", "steps": []}]}));
    f.steps(&["implement", "accept"]);
    f.stopped("check_not_started");
    assert!(f.reruns.is_empty());
    let again = f.stopped("check_not_started");
    assert_eq!(again["stop_cause"], "check_not_started");
    assert_eq!(
        f.reruns.len(),
        1,
        "at most one automatic rerun per resume: {:?}",
        f.reruns
    );
}

/// The check-repair reports a unit's directory holds.
fn check_repair_reports(f: &F) -> Vec<String> {
    let dir = f.t.join("units").join(KEY);
    let mut found: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .ends_with(".check-repair.md")
        })
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    found.sort();
    found
}

// spec: specs/ap/unit-run.md#R65
// spec: specs/ap/unit-run.md#R17
#[test]
fn gate_failed_required_check_is_rerun_once_and_a_pass_goes_on() {
    let repo = "invented/widgets";
    // 1. The check fails, its failed jobs are rerun once, the gate passes: an incident finding,
    //    no fixer, no repair counted, no report, and the unit merges.
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777001"));
    f.check_after_rerun = Some("SUCCESS");
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), status, a["repairs"].as_u64()),
        (Some("merged"), 0, Some(0)),
        "{a}"
    );
    assert_eq!(f.launches, 2, "implementer and verifier only");
    assert_eq!(
        f.reruns,
        vec![vec!["run", "rerun", "777001", "--failed", "--repo", repo]]
    );
    assert!(check_repair_reports(&f).is_empty());
    let key = format!("flaky-ci-{}-{KEY}", hex12(&format!("{repo}\nrust")));
    let opened = f.bodies("open_finding");
    assert_eq!(opened.len(), 1, "{opened:?}");
    let p = &opened[0]["parameters"];
    assert_eq!(p["finding"]["native_key"], key);
    assert_eq!(
        (&p["kind"], &p["detector"], &p["severity"]),
        (&json!("incident"), &json!("ap-unit"), &json!("act"))
    );
    assert_eq!(
        (&p["subject"]["object_type"], &p["subject"]["native_key"]),
        (&json!("unit"), &json!(KEY))
    );
    assert_eq!(
        p["summary"],
        format!(
            "flaky CI: rust failed once and passed on the rerun of its failed jobs, unit {KEY}"
        )
    );
    let actions = f.actions();
    assert!(
        !actions
            .iter()
            .any(|a| a.ends_with("_finding") && a != "open_finding"),
        "{actions:?}"
    );

    // 2. A key the store already holds is no stop.
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777002"));
    f.check_after_rerun = Some("SUCCESS");
    f.refuse = Some(("open_finding", "revision_conflict"));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.reruns.len(), 1);
}

// spec: specs/ap/unit-run.md#R65
// spec: specs/ap/unit-run.md#R21
#[test]
fn gate_failed_again_after_the_rerun_goes_to_the_fixer_attributed_diff() {
    let repo = "invented/widgets";
    let mut f = F::new();
    f.check_queue = vec!["FAILURE", "SUCCESS"];
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777003"));
    f.steps(&["implement", "accept", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), status, a["repairs"].as_u64()),
        (Some("merged"), 0, Some(1)),
        "{a}"
    );
    // One rerun for the first head; the repaired head passed with none.
    assert_eq!(
        f.reruns,
        vec![vec!["run", "rerun", "777003", "--failed", "--repo", repo]]
    );
    let reports = check_repair_reports(&f);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0].contains("\nAttribution: diff\n"),
        "{}",
        reports[0]
    );
    assert!(f.bodies("open_finding").is_empty());
    assert_eq!(f.launches, 4, "implementer, verifier, fixer, verifier");

    // The same head never reruns twice: a head whose check keeps failing goes to the fixer once.
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777004"));
    f.steps(&["implement", "accept", "fix", "accept", "fix", "accept"]);
    f.stopped("repair_limit");
    assert_eq!(f.reruns.len(), 3, "one rerun for each of three heads");
}

// spec: specs/ap/unit-run.md#R65
// spec: specs/ap/unit-run.md#R21
#[test]
fn gate_failed_check_without_a_run_goes_to_the_fixer_attributed_unknown() {
    // No run of the failed check: no rerun, the report says `unknown`.
    let mut f = F::new();
    f.check_queue = vec!["FAILURE", "SUCCESS"];
    f.steps(&["implement", "accept", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), status, a["repairs"].as_u64()),
        (Some("merged"), 0, Some(1)),
        "{a}"
    );
    assert!(f.reruns.is_empty(), "{:?}", f.reruns);
    let reports = check_repair_reports(&f);
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert!(
        reports[0].contains("\nAttribution: unknown\n"),
        "{}",
        reports[0]
    );
    assert!(f.bodies("open_finding").is_empty());
}

/// The `*.failure.log` paths a unit's directory holds, sorted.
fn failure_log_paths(f: &F) -> Vec<PathBuf> {
    let dir = f.t.join("units").join(KEY);
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".failure.log"))
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

// spec: specs/ap/unit-run.md#R21
#[test]
fn r21_check_repair_materializes_redacted_failure_log_0600_and_mounts_ro() {
    use std::os::unix::fs::PermissionsExt;
    let repo = "invented/widgets";
    let pat = format!("github_pat_{}", "a".repeat(30));
    let ghs = format!("ghs_{}", "b".repeat(36));
    let jwt = format!(
        "eyJ{}.eyJ{}.{}",
        "c".repeat(20),
        "d".repeat(20),
        "e".repeat(20)
    );
    let mut f = F::new();
    f.check_queue = vec!["FAILURE", "SUCCESS"];
    f.check_name = Some(format!("rust {pat}"));
    f.check_run_url = Some(format!(
        "https://github.com/{repo}/actions/runs/777101?token={ghs}"
    ));
    let big_body = format!("{} {jwt}\nFINAL_ERR_LINE\n", "한글".repeat(12_000));
    f.failed_log = Some(Ok(big_body));
    f.steps(&["implement", "accept", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), status, a["repairs"].as_u64()),
        (Some("merged"), 0, Some(1)),
        "{a}"
    );
    assert_eq!(f.launches, 4);
    assert_eq!(
        f.log_calls,
        vec![vec![
            "run",
            "view",
            "777101",
            "--repo",
            repo,
            "--log-failed"
        ]]
    );
    let logs = failure_log_paths(&f);
    assert_eq!(logs.len(), 1, "{logs:?}");
    let log_path = logs[0].to_string_lossy().into_owned();
    let meta = std::fs::symlink_metadata(&logs[0]).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let content = std::fs::read_to_string(&logs[0]).unwrap();
    assert!(content.len() <= 65_536, "len={}", content.len());
    assert!(content.starts_with("Check: rust <redacted>\nState: FAILURE\n"));
    assert!(content.ends_with("FINAL_ERR_LINE\n"));
    for secret in [&pat, &ghs, &jwt] {
        assert!(!content.contains(secret), "secret leaked in failure.log");
    }
    let reports = check_repair_reports(&f);
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0].contains(&format!("\nFailure log: {log_path}\n")),
        "{}",
        reports[0]
    );
    for secret in [&pat, &ghs, &jwt] {
        assert!(
            !reports[0].contains(secret),
            "secret leaked in check-repair.md"
        );
    }
    let report_name = logs[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .replace(".failure.log", ".check-repair.md");
    let log_name = logs[0].file_name().unwrap().to_string_lossy().into_owned();
    let n = report_name.strip_suffix(".check-repair.md").unwrap();
    let repair_dir = logs[0].with_file_name(format!("{n}.repair"));
    let mounted_report = repair_dir.join(&report_name);
    let mounted_log = repair_dir.join(&log_name);
    assert_eq!(
        std::fs::symlink_metadata(&repair_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::symlink_metadata(&mounted_log)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let (_, fixer_prompt) = f.launch(3);
    assert!(fixer_prompt.contains(FIXER));
    assert!(fixer_prompt.contains(&format!("Failure log: {}\n", mounted_log.display())));
    assert!(fixer_prompt.contains(&format!("Check report: {}\n", mounted_report.display())));
    let fixer_rec_path = std::fs::read_dir(f.home())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".fixer.md.run.json"))
        .unwrap();
    let fixer_rec: Value = serde_json::from_slice(&std::fs::read(fixer_rec_path).unwrap()).unwrap();
    let ro = fixer_rec["limits"]["read_only"].as_array().unwrap();
    assert_eq!(ro.len(), 8, "{ro:?}");
    assert!(
        ro.contains(&json!(repair_dir.to_string_lossy().into_owned())),
        "{ro:?}"
    );
}

// spec: specs/ap/unit-run.md#R21
#[test]
fn r21_check_repair_falls_back_to_jobs_api_when_run_view_fails_or_empty() {
    use std::os::unix::fs::PermissionsExt;
    let repo = "invented/widgets";
    for failed_log in [Err("HTTP 500: unavailable"), Ok("   \n")] {
        let mut f = F::new();
        f.check_queue = vec!["FAILURE", "SUCCESS"];
        f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777102"));
        f.failed_log = Some(failed_log.map(str::to_owned));
        f.check_jobs = Some(json!({
            "jobs": [
                {"id": 9000, "name": "lint", "conclusion": "success"},
                {"id": 9001, "name": "rust", "conclusion": "failure"},
            ]
        }));
        f.job_logs
            .insert(9001, "job fallback log line\n".to_owned());
        f.steps(&["implement", "accept", "fix", "accept"]);
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        assert_eq!(
            f.log_calls,
            vec![
                vec![
                    "run".to_owned(),
                    "view".to_owned(),
                    "777102".to_owned(),
                    "--repo".to_owned(),
                    repo.to_owned(),
                    "--log-failed".to_owned(),
                ],
                vec![
                    "api".to_owned(),
                    format!("repos/{repo}/actions/jobs/9001/logs"),
                ],
            ]
        );
        let logs = failure_log_paths(&f);
        assert_eq!(logs.len(), 1);
        let meta = std::fs::symlink_metadata(&logs[0]).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let content = std::fs::read_to_string(&logs[0]).unwrap();
        assert!(content.contains("job fallback log line\n"), "{content}");
    }
}

// spec: specs/ap/unit-run.md#R21
#[test]
fn r21_check_repair_stops_unavailable_before_launching_fixer() {
    let repo = "invented/widgets";

    // 1. Invalid workflow run id stops before launching fixer.
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!(
        "https://github.com/{repo}/actions/runs/not-a-number"
    ));
    f.steps(&["implement", "accept"]);
    f.stopped("fixer_failure_log_unavailable");
    assert_eq!(f.launches, 2, "no fixer launched");
    assert!(failure_log_paths(&f).is_empty());
    assert!(check_repair_reports(&f).is_empty());

    // 2. Both primary and fallback log fetch fail.
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777103"));
    f.failed_log = Some(Err("HTTP 404: not found"));
    f.check_jobs = None;
    f.steps(&["implement", "accept"]);
    f.stopped("fixer_failure_log_unavailable");
    assert_eq!(f.launches, 2, "no fixer launched");
    assert!(failure_log_paths(&f).is_empty());

    // 3. Empty/whitespace logs from both primary and fallback.
    let mut f = F::new();
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777104"));
    f.failed_log = Some(Ok(String::new()));
    f.check_jobs = Some(json!({
        "jobs": [{"id": 9002, "name": "rust", "conclusion": "failure"}]
    }));
    f.job_logs.insert(9002, "  \n\t ".to_owned());
    f.steps(&["implement", "accept"]);
    f.stopped("fixer_failure_log_unavailable");
    assert_eq!(f.launches, 2, "no fixer launched");
    assert!(failure_log_paths(&f).is_empty());
}

// spec: specs/ap/unit-run.md#R21
#[test]
fn r21_check_repair_resume_rematerializes_missing_failure_log() {
    use std::os::unix::fs::PermissionsExt;
    let repo = "invented/widgets";
    let mut f = F::new();
    f.check_queue = vec!["FAILURE", "SUCCESS"];
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777105"));
    f.steps(&["implement", "accept", "local", "settle", "accept"]);
    f.die_at_launch = Some(3);
    assert_eq!(f.refusal().status, 3);
    let fixer_rec_path = std::fs::read_dir(f.home())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".fixer.md.run.json"))
        .unwrap();
    f.cut(&fixer_rec_path);
    let logs = failure_log_paths(&f);
    assert_eq!(logs.len(), 1, "{logs:?}");
    let log_path = logs[0].clone();
    std::fs::remove_file(&log_path).unwrap();
    assert!(!log_path.exists());
    f.log_calls.clear();
    f.failed_log = Some(Ok("rematerialized log line\n".to_owned()));
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), status, a["repairs"].as_u64()),
        (Some("merged"), 0, Some(1)),
        "{a}"
    );
    assert_eq!(
        f.log_calls,
        vec![vec![
            "run",
            "view",
            "777105",
            "--repo",
            repo,
            "--log-failed"
        ]]
    );
    let meta = std::fs::symlink_metadata(&log_path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("rematerialized log line\n"), "{content}");
    let log_name = log_path.file_name().unwrap().to_string_lossy();
    let n = log_name.strip_suffix(".failure.log").unwrap();
    let repair_dir = log_path.with_file_name(format!("{n}.repair"));
    let mounted_log = repair_dir.join(log_name.as_ref());
    assert!(
        std::fs::read_to_string(&mounted_log)
            .unwrap()
            .contains("rematerialized log line\n")
    );
    let mut fixer_recs: Vec<_> = std::fs::read_dir(f.home())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.to_string_lossy().ends_with(".fixer.md.run.json"))
        .collect();
    fixer_recs.sort();
    let resumed_rec: Value =
        serde_json::from_slice(&std::fs::read(fixer_recs.last().unwrap()).unwrap()).unwrap();
    let ro = resumed_rec["limits"]["read_only"].as_array().unwrap();
    assert_eq!(ro.len(), 8, "{ro:?}");
    assert!(
        ro.contains(&json!(repair_dir.to_string_lossy().into_owned())),
        "{ro:?}"
    );
}

// spec: specs/ap/unit-run.md#R18
// spec: specs/ap/unit-run.md#R21
#[test]
fn r18_two_repairs_inside_one_call_and_the_third_is_the_limit() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "repair", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            status,
            a["rounds"].as_u64(),
            a["repairs"].as_u64()
        ),
        (Some("merged"), 0, Some(3), Some(2)),
        "{a}"
    );
    let rounds: Vec<u64> = a["reviews"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["round"].as_u64().unwrap())
        .collect();
    assert_eq!(rounds, [1, 2, 3]);
    let accepted = f.bodies("accept_unit");
    assert_eq!(accepted[0]["parameters"]["head"], json!(f.origin_head()));
    let mut f = F::new();
    f.steps(&[
        "implement",
        "repair",
        "fix",
        "repair",
        "fix",
        "repair",
        "fix",
    ]);
    let a = f.stopped("repair_limit");
    assert_eq!((a["repairs"].as_u64(), f.launches), (Some(3), 6), "{a}");
}

// spec: specs/ap/unit-run.md#R19
#[test]
fn r19_a_report_without_the_form_abandons_the_review() {
    let mut f = F::new();
    // The verifier answers without the form, and again when `ap run` asks it again once.
    f.steps(&["implement", "noform", "noform", "accept"]);
    f.stopped("verifier_failed");
    assert_eq!(f.packets()[0].1["verdict"], "abandoned");
    f.set_unit(json!({"state": "stopped"}));
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged");
    // The abandoned review's session is not asked again: launch 4 is a new session.
    assert!(f.launch(4).0.contains("--session-id"));
    let start = f.bodies("start_unit_review");
    let p = &start[1]["parameters"];
    assert_eq!(
        (
            &p["kind"],
            &p["round"],
            &p["pull_request"],
            &p["repository"]
        ),
        (
            &json!("packet"),
            &json!(1),
            &json!(7),
            &json!("invented/widgets")
        )
    );
    assert!(p.get("task").is_none());
}

// spec: specs/ap/unit-run.md#R20
// spec: specs/ap/unit-run.md#R23
#[test]
fn r20_a_verifier_that_pushes_becomes_a_writer_and_never_accepts() {
    let mut f = F::new();
    f.steps(&["implement", "push"]);
    let a = f.stopped("verifier_wrote");
    let verifier = f.session_of(2);
    assert!(
        f.unit()["writers"]
            .as_array()
            .unwrap()
            .contains(&json!(verifier))
    );
    assert_eq!(f.unit()["head"], json!(f.origin_head()));
    assert_eq!(f.packets()[0].1["verdict"], "abandoned", "{a}");
    let order: Vec<String> = f
        .actions()
        .into_iter()
        .filter(|a| a != "start_run" && a != "close_run")
        .collect();
    assert_eq!(
        order[order.len() - 3..],
        ["close_unit_review", "record_head", "stop_unit"]
    );
    // One that writes in the worktree without a push.
    let mut f = F::new();
    f.steps(&["implement", "write"]);
    f.stopped("verifier_wrote");
    // R23: nothing approved, merged or pushed by the run itself.
    for a in f.actions() {
        assert!(!["approve_unit", "merge_unit"].contains(&a.as_str()));
    }
    assert!(
        !f.calls
            .iter()
            .any(|c| c.0 == "git" && c.1.iter().any(|a| a == "push"))
    );
    assert!(!f.calls.iter().any(|c| c.0 == "gh" && c.1[1] == "merge"));
}

// spec: specs/ap/unit-run.md#R20
#[test]
fn r20_a_fixer_head_that_never_shows_on_the_hosting_service() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "unpushed"]);
    f.stopped("head_not_seen");
    assert!(f.clock >= Duration::from_secs(120));
}

// spec: specs/ap/unit-run.md#R22
#[test]
fn r22_a_refusal_of_the_store_in_the_middle_ends_the_call() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    f.refuse = Some(("record_head", "unit_not_running"));
    let e = f.refusal();
    assert_eq!((e.code.as_str(), e.status), ("store_refused", 3), "{e:?}");
    assert_eq!(e.detail["failed"], json!(["unit_not_running"]));
    assert!(!f.actions().contains(&"stop_unit".to_owned()));
    assert_eq!(f.launches, 1);
}

// spec: specs/ap/unit-run.md#R25
#[test]
fn r25_the_answer() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(status, 0);
    let keys: BTreeSet<&str> = a.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "unit",
            "state",
            "head",
            "pull_request",
            "rounds",
            "repairs",
            "reviews",
            "updates",
            "merged_commit",
            "cleanup",
            "credentials"
        ])
    );
    let host = json!([{"stage": 1, "role": "implementer", "credential": "host"}]);
    assert_eq!(a["credentials"], host);
    assert_eq!(
        (
            a["state"].as_str(),
            a["head"].clone(),
            a["updates"].as_u64()
        ),
        (Some("merged"), json!(f.origin_head()), Some(0))
    );
    assert_eq!(
        a["merged_commit"],
        f.origin(&["rev-parse", "refs/heads/main"])
    );
    let r = &a["reviews"][0];
    assert_eq!(
        (&r["round"], &r["head"], &r["verdict"]),
        (&json!(1), &a["head"], &json!("accept"))
    );
    assert_eq!(f.unit()["state"], "merged");
    // A unit of class `effect` waits for the approval: `waits_for`, exit 0.
    let mut f = F::new();
    f.set_unit(json!({"class": "effect"}));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0)
    );
    assert!(a.get("cleanup").is_none() && a.get("refused").is_none());
    assert!(a["merged_commit"].is_null());
    // A refusal that leaves the unit accepted: `refused`, exit 3, no `waits_for`.
    f.pr_state = "CLOSED";
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["refused"].as_str(), status),
        (Some("accepted"), Some("pull_request_not_open"), 3)
    );
    assert!(a.get("waits_for").is_none());
    // The binary prints a refusal with the key.
    let out = forks::forking(|| {
        Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["unit", "run", "Bad"])
            .env_remove("ONT_ROLE")
            .stdin(std::process::Stdio::null())
            .output()
    })
    .unwrap();
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), &e["error"]["code"], &e["error"]["unit"]),
        (Some(2), &json!("invalid_input"), &json!("Bad"))
    );
}

// spec: specs/ap/unit-run.md#R23
#[test]
fn r23_the_run_stops_only_units_of_a_stage_its_records_name() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    f.die_at_launch = Some(2);
    assert_eq!(f.refusal().status, 3);
    let (key, _) = f.packets()[0].clone();
    f.cut(&f.t.join(format!("reviews/{key}.md.run.json")));
    let names = f.alive.clone();
    let before = f.calls.len();
    f.steps(&["implement", "accept", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    let stopped: Vec<&String> = f.calls[before..]
        .iter()
        .filter(|c| c.0 == "systemctl" && c.1[0] == "stop")
        .map(|c| &c.1[1])
        .collect();
    // The cut verifier's unit, the units `ap run` stops at each stage's end and a check's own unit
    // stopped by its runner: each of the form its runner gives.
    assert!(stopped.iter().any(|s| names.contains(*s)), "{stopped:?}");
    for s in stopped {
        let stage = s.starts_with("ap-run-") && s.ends_with(".scope");
        assert!(stage || s.starts_with("ap-check-"), "{s}");
    }
    // The run removes nothing: every prompt and record of every stage is still there.
    assert!(
        f.home().join("1.implementer.md").exists()
            && f.home().join("2.verifier.prompt.md").exists()
    );
}

// spec: specs/ap/unit-run.md#R18
// spec: specs/ap/unit-run.md#R30
// spec: specs/ap/unit-run.md#R31
// spec: specs/ap/unit-run.md#R32
#[test]
fn r30_a_plain_unit_is_merged_in_the_call_that_accepts_it() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    let (head, merged) = (
        a["head"].as_str().unwrap(),
        a["merged_commit"].as_str().unwrap(),
    );
    assert_eq!(f.unit()["merged_commit"], merged);
    // What delivery needs: two parents, the tree of the second, a closed accepting review of it
    // with the repository and a report whose digest it holds.
    let parents = f.origin(&["rev-list", "--parents", "-n", "1", merged]);
    assert_eq!(parents.split(' ').count(), 3);
    assert_eq!(f.origin(&["rev-parse", &format!("{merged}^2")]), head);
    assert_eq!(
        f.origin(&["rev-parse", &format!("{merged}^{{tree}}")]),
        f.origin(&["rev-parse", &format!("{head}^{{tree}}")])
    );
    let (key, r) = f.packets().pop().unwrap();
    assert_eq!(
        (&r["status"], &r["verdict"], &r["head"], &r["repository"]),
        (
            &json!("closed"),
            &json!("accept"),
            &json!(head),
            &json!("invented/widgets")
        )
    );
    let report = std::fs::read(r["report"].as_str().unwrap()).unwrap();
    assert_eq!(r["report_sha256"], format!("{:x}", Sha256::digest(&report)));
    // R31: `request_merge` applied as `dispatch`, `ap-merge.service` started, no `gh pr merge`,
    // no `lead-review` status posted, and `ap unit run` never applies `merge_unit` itself.
    let req_idx = f
        .first(|c| c.0 == "ont" && c.1[1] == "apply" && c.2["action_type"] == "request_merge")
        .unwrap();
    let start_svc = f
        .first(|c| c.0 == "systemctl" && c.1 == ["start", "--no-block", "ap-merge.service"])
        .unwrap();
    assert!(req_idx < start_svc);
    let req_body = &f.calls[req_idx].2;
    assert_eq!(
        (
            &req_body["agent"],
            &req_body["session"],
            &req_body["role"],
            &req_body["parameters"]["unit"]["native_key"],
            &req_body["parameters"]["intent"]["native_key"],
            &req_body["parameters"]["head"],
            &req_body["parameters"]["review"]["native_key"],
        ),
        (
            &json!("ap-unit"),
            &json!(format!("u-{KEY}")),
            &json!("dispatch"),
            &json!(KEY),
            &json!("widgets"),
            &json!(head),
            &json!(key),
        )
    );
    assert_eq!(f.merges(), (0, 0));
    assert!(f.statuses.is_empty());
    assert!(!f.actions().contains(&"merge_unit".to_owned()));
    // R32: the one worktree and the one branch.
    assert_eq!(
        a["cleanup"],
        json!({"worktree": "removed", "branch": "removed"})
    );
    assert!(!f.wt().exists() && f.home().join("1.implementer.md").exists());
    let branches = git(&f.t.join("clone"), &["branch", "--list"]);
    assert!(!branches.contains(KEY), "{branches}");
    assert!(!f.actions().contains(&"approve_unit".to_owned()));
    // A second call on the merged unit finds nothing more to remove.
    let (a, status) = f.ok();
    assert_eq!(
        (a["cleanup"].clone(), status),
        (json!({"worktree": "nothing", "branch": "nothing"}), 0)
    );
}

// spec: specs/ap/unit-run.md#R63
#[test]
fn r63_a_lease_ahead_on_the_wave_admits_only_its_session_to_approve_and_reject() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    let head = a["head"].clone();
    // The unit's wave is held by another session than the intent's Lead, far ahead.
    let lease = |until: &str| {
        json!({"intent": oid("intent", "widgets"), "number": 2, "state": "running",
            "lead_session": "s-holder", "lead_lease_until": until})
    };
    f.put("wave", "w-1", lease("2099-01-01T00:00:00Z"));
    f.set_unit(json!({"wave_ref": oid("wave", "w-1")}));
    let calls = f.actions().len();
    let approve = json!({"request_id": "ap-1", "head": head, "reason": "Read the diff."});
    let reject = json!({"request_id": "rj-1", "reason": "Not this way."});
    for (op, r) in [("approve", &approve), ("reject", &reject)] {
        let (e, after) = f.decide(op, "lead-1", r.clone()).unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str(), &e.detail, after),
            ("not_the_lead", "session", &json!("s-holder"), None),
            "{op}"
        );
    }
    assert_eq!(f.actions().len(), calls);
    // The lease ended: the intent's Lead alone, as without a wave.
    f.put("wave", "w-1", lease("2000-01-01T00:00:00Z"));
    let (e, _) = f
        .decide("approve", "s-holder", approve.clone())
        .unwrap_err();
    assert_eq!((e.code, &e.detail), ("not_the_lead", &json!("lead-1")));
    assert_eq!(f.actions().len(), calls);
    // The lease ahead again: its holder approves, though it is not the intent's Lead.
    f.put("wave", "w-1", lease("2099-01-01T00:00:00Z"));
    let answer = f.decide("approve", "s-holder", approve).unwrap();
    assert_eq!(answer["outcome"], "applied", "{answer}");
    let body = f.bodies("approve_unit")[0].clone();
    assert_eq!(body["session"], "s-holder");
}

// spec: specs/ap/unit-run.md#R30
// spec: specs/ap/unit-run.md#R33
#[test]
fn r30_a_contract_unit_waits_for_the_approval_of_the_lead() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    let head = a["head"].clone();
    // Another session than the intent's Lead: refused before any apply.
    let calls = f.actions().len();
    let r = json!({"request_id": "ap-1", "head": head, "reason": "Read the diff."});
    let (e, after) = f.decide("approve", "someone-else", r.clone()).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail, after),
        ("not_the_lead", "session", &json!("lead-1"), None)
    );
    assert_eq!(f.actions().len(), calls);
    let answer = f.decide("approve", "lead-1", r).unwrap();
    assert_eq!(
        (&answer["outcome"], &answer["approved_head"]),
        (&json!("applied"), &head)
    );
    let body = f.bodies("approve_unit")[0].clone();
    assert_eq!(
        (&body["role"], &body["request_id"], &body["session"]),
        (&json!("lead"), &json!("ap-1-approve"), &json!("lead-1"))
    );
    assert_eq!(body["expected"][0]["id"]["native_key"], "widgets");
    // The merge by the next call, through the train.
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.merges(), (0, 0));
    assert_eq!(f.merge_requests(), 1);
}

// spec: specs/ap/unit-run.md#R30
#[test]
fn r30_a_call_cut_between_the_merge_and_merge_unit_merges_once() {
    // External merge outside the train (no `landed` merge object in the store): `ap unit run`
    // applies `merge_unit` with GitHub's merge commit and runs cleanup (Decision 7).
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let head = a["head"].as_str().unwrap().to_owned();
    let r = json!({"request_id": "ap-ext", "head": head, "reason": "Read."});
    f.decide("approve", "lead-1", r).unwrap();
    let origin = f.t.join("origin.git");
    let main = git(&origin, &["rev-parse", "refs/heads/main"]);
    let ext_commit = git(
        &origin,
        &[
            "commit-tree",
            &format!("{head}^{{tree}}"),
            "-p",
            &main,
            "-p",
            &head,
            "-m",
            "External merge #7",
        ],
    );
    git(&origin, &["update-ref", "refs/heads/main", &ext_commit]);
    f.merged = Some((head.clone(), ext_commit.clone()));
    let (b, status) = f.ok();
    assert_eq!((b["state"].as_str(), status), (Some("merged"), 0), "{b}");
    assert_eq!(b["merged_commit"], ext_commit);
    assert_eq!(b["cleanup"]["worktree"], "removed");
    assert_eq!(f.merge_requests(), 0);
    assert_eq!(f.merges(), (0, 0));

    // Merged by hand on another head, or closed: nothing applied, the unit stays accepted.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let calls = f.actions().len();
    f.merged = Some(("c".repeat(40), "d".repeat(40)));
    let (b, status) = f.ok();
    assert_eq!(
        (b["state"].as_str(), b["refused"].as_str(), status),
        (Some("accepted"), Some("pull_request_not_open"), 3)
    );
    // Merged by hand with the head, without the approval: `merge_unit` is refused.
    f.merged = Some((a["head"].as_str().unwrap().into(), "d".repeat(40)));
    let (b, status) = f.ok();
    assert_eq!(
        (b["state"].as_str(), b["refused"].as_str(), status),
        (Some("accepted"), Some("not_approved"), 3),
        "{b}"
    );
    assert_eq!(f.actions()[calls..], ["merge_unit"]);
    assert!(f.statuses.is_empty() && f.wt().exists());

    // Decision (7): store holds a `landed` merge at `head` while the unit is still `accepted`
    // (the train's `merge_unit` was refused): answers `refused merge_unconfirmed` and applies nothing.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let head = a["head"].as_str().unwrap().to_owned();
    let commit = "e".repeat(40);
    f.merged = Some((head.clone(), commit.clone()));
    f.put(
        "merge",
        "m-landed-unmerged",
        json!({
            "trunk": oid("trunk", "invented/widgets:main"),
            "repository": "invented/widgets",
            "pull_request": 7,
            "head": head,
            "unit": oid("unit", KEY),
            "status": "closed",
            "outcome": "landed",
            "merged_commit": commit,
            "queued_at": now(),
            "closed_at": now(),
        }),
    );
    let calls = f.actions().len();
    let (b, status) = f.ok();
    assert_eq!(
        (b["state"].as_str(), b["refused"].as_str(), status),
        (Some("accepted"), Some("merge_unconfirmed"), 3),
        "{b}"
    );
    assert_eq!(f.actions().len(), calls);
    assert!(b.get("cleanup").is_none() && f.wt().exists());
}

// spec: specs/ap/unit-run.md#R30
// spec: specs/ap/unit-run.md#R31
#[test]
fn r30_a_pull_request_moved_off_main_is_neither_merged_nor_recorded_merged() {
    // An approved unit whose pull request's base is then set to another branch.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let r = json!({"request_id": "ap-1", "head": a["head"], "reason": "Read."});
    f.decide("approve", "lead-1", r).unwrap();
    f.base_ref = "release".into();
    let calls = f.actions().len();
    let (b, status) = f.ok();
    assert_eq!(
        (b["state"].as_str(), b["refused"].as_str(), status),
        (Some("accepted"), Some("pull_request_not_open"), 3),
        "{b}"
    );
    assert!(f.statuses.is_empty() && f.merges() == (0, 0) && f.merge_requests() == 0);
    assert_eq!(f.actions().len(), calls);
    // A merge the read shows made into another branch: nothing is recorded.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    f.merged = Some((a["head"].as_str().unwrap().into(), "d".repeat(40)));
    f.base_ref = "release".into();
    let calls = f.actions().len();
    let (b, status) = f.ok();
    assert_eq!(
        (b["state"].as_str(), b["refused"].as_str(), status),
        (Some("accepted"), Some("pull_request_not_open"), 3),
        "{b}"
    );
    assert_eq!(f.actions().len(), calls);
    assert!(b.get("cleanup").is_none() && f.wt().exists());
}

// spec: specs/ap/unit-run.md#R30
// spec: specs/ap/unit-run.md#R31
// spec: specs/ap/unit-run.md#R19
#[test]
fn r30_a_head_or_main_moved_under_an_accepted_unit() {
    // A head pushed from outside: reopened `head_moved`, judged anew by a new session.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept", "accept"]);
    assert_eq!(f.ok().0["waits_for"], "approve");
    let pushed = f.push_from_elsewhere(&format!("unit/{KEY}"), "src/widgets.rs");
    let (a, _) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            a["head"].as_str(),
            a["rounds"].as_u64()
        ),
        (Some("accepted"), Some(pushed.as_str()), Some(2)),
        "{a}"
    );
    assert_eq!(
        f.bodies("reopen_unit")[0]["parameters"]["cause"],
        "head_moved"
    );
    assert!(f.launch(3).0.contains("--session-id"));

    // `main` moved under an accepted unit (no conflict): NO reopen and NO re-level; the train
    // lands the machine merge directly (Objective, R30).
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let head = a["head"].as_str().unwrap().to_owned();
    let r = json!({"request_id": "ap-main", "head": head, "reason": "Read."});
    f.decide("approve", "lead-1", r).unwrap();
    f.push_from_elsewhere("main", "docs/other-main.md");
    let (b, status) = f.ok();
    assert_eq!(
        (b["state"].as_str(), b["updates"].as_u64(), status),
        (Some("merged"), Some(0), 0),
        "{b}"
    );
    assert!(f.bodies("reopen_unit").is_empty());
    assert_eq!(f.merge_requests(), 1);
    assert_eq!(f.merges(), (0, 0));

    // When the train closes `conflict`, the unit IS reopened and updated; if a hold is active,
    // `reopen_unit` is refused `held` and the unit stays accepted.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept", "accept"]);
    let (a, _) = f.ok();
    let head = a["head"].as_str().unwrap().to_owned();
    let r = json!({"request_id": "ap-conf", "head": head, "reason": "Read."});
    f.decide("approve", "lead-1", r).unwrap();
    f.push_from_elsewhere("main", "src/main-moved.rs");
    f.merge_mode = "conflict";
    let (b, _) = f.ok();
    assert_eq!(
        (b["state"].as_str(), b["updates"].as_u64()),
        (Some("accepted"), Some(1)),
        "{b}"
    );
    assert_eq!(
        f.bodies("reopen_unit")[0]["parameters"]["cause"],
        "merge_conflict"
    );
    let (line, prompt) = f.launch(3);
    assert!(
        line.contains(&format!("--resume {}", f.session_of(2))),
        "{line}"
    );
    let round = format!("Head judged before: {head}\nWhat moved it: a merge of origin/main\n");
    assert!(prompt.contains(&round), "{prompt}");

    // A conflict on a held unit: `reopen_unit` is refused `held`, unit stays accepted.
    let head2 = b["head"].as_str().unwrap().to_owned();
    let r2 = json!({"request_id": "ap-conf-2", "head": head2, "reason": "Read."});
    f.decide("approve", "lead-1", r2).unwrap();
    f.put(
        "merge",
        "m-conflict-held",
        json!({
            "trunk": oid("trunk", "invented/widgets:main"),
            "repository": "invented/widgets",
            "pull_request": 7,
            "head": head2,
            "unit": oid("unit", KEY),
            "status": "closed",
            "outcome": "conflict",
            "queued_at": now(),
            "closed_at": now(),
        }),
    );
    f.put(
        "hold",
        "h1",
        json!({"status": "active", "effect": "no work", "subject": oid("unit", KEY)}),
    );
    let (c, status) = f.ok();
    assert_eq!(
        (c["state"].as_str(), c["refused"].as_str(), status),
        (Some("accepted"), Some("held"), 3)
    );
}

// spec: specs/ap/unit-run.md#R31
// spec: specs/ap/unit-run.md#R22
// spec: specs/ap/merge.md#R15
#[test]
fn r31_a_merge_refused_at_the_validate_or_not_made() {
    // A hold on the intent (or unit) set after approval: no `request_merge` called, unit stays accepted.
    for subject in [oid("intent", "widgets"), oid("unit", KEY)] {
        let mut f = F::new();
        f.set_unit(json!({"class": "contract"}));
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        let r = json!({"request_id": "ap-2", "head": a["head"], "reason": "Read."});
        f.decide("approve", "lead-1", r).unwrap();
        f.put(
            "hold",
            "h1",
            json!({"status": "active", "effect": "no merge", "subject": subject}),
        );
        let (b, status) = f.ok();
        assert_eq!(
            (b["state"].as_str(), b["refused"].as_str(), status),
            (Some("accepted"), Some("held"), 3),
            "{b}"
        );
        assert!(f.statuses.is_empty() && f.merges() == (0, 0) && f.merge_requests() == 0);
        assert!(!f.actions().contains(&"merge_unit".to_owned()));
    }

    // A hold on the trunk: `request_merge` refused `held`, unit stays accepted.
    let mut f = F::new();
    f.put(
        "hold",
        "h-trunk",
        json!({"status": "active", "effect": "no merge", "subject": oid("trunk", "invented/widgets:main")}),
    );
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["refused"].as_str(), status),
        (Some("accepted"), Some("held"), 3),
        "{a}"
    );
    assert!(f.statuses.is_empty() && f.merges() == (0, 0));

    // Non-landed closed outcomes leave the unit accepted with `refused merge_<outcome>`
    // (`merge_failed` for `failed` and `withdrawn`), and a repeat call requests nothing (Decision 1, 2, 6).
    for (outcome, expected) in [
        ("check_failed", "merge_check_failed"),
        ("needs_approval", "merge_needs_approval"),
        ("review_missing", "merge_review_missing"),
        ("held", "merge_held"),
        ("failed", "merge_failed"),
        ("withdrawn", "merge_failed"),
    ] {
        let mut f = F::new();
        f.merge_mode = outcome;
        f.steps(&["implement", "accept"]);
        let (a, status) = f.ok();
        assert_eq!(
            (a["state"].as_str(), a["refused"].as_str(), status),
            (Some("accepted"), Some(expected), 3),
            "{outcome}: {a}"
        );
        assert_eq!(f.merge_requests(), 1, "{outcome}");
        assert!(f.statuses.is_empty() && f.merges() == (0, 0), "{outcome}");
        assert!(a.get("detail").is_none(), "{outcome}: {a}");

        // Repeat call (as `ap work` runs every pass): same refusal, ZERO new `request_merge`.
        let (b, status) = f.ok();
        assert_eq!(
            (b["state"].as_str(), b["refused"].as_str(), status),
            (Some("accepted"), Some(expected), 3),
            "{outcome} repeat: {b}"
        );
        assert_eq!(
            f.merge_requests(),
            1,
            "{outcome} repeat must not re-request"
        );

        // Recovery via `ap merge approve` (for `needs_approval`) or Lead's `ap merge request`
        // (for `check_failed`): a new queued merge at the same head is waited on and lands.
        if matches!(outcome, "needs_approval" | "check_failed") {
            let head = a["head"].as_str().unwrap().to_owned();
            f.merge_seq += 1;
            let q = f.seq_stamp();
            let key = format!("m-lead-{outcome}");
            f.put(
                "merge",
                &key,
                json!({
                    "trunk": oid("trunk", "invented/widgets:main"),
                    "repository": "invented/widgets",
                    "pull_request": 7,
                    "head": head,
                    "unit": oid("unit", KEY),
                    "status": "queued",
                    "outcome": "pending",
                    "queued_at": q,
                }),
            );
            f.pending_train.insert(key, (1, "ok"));
            let (c, status) = f.ok();
            assert_eq!(
                (c["state"].as_str(), status),
                (Some("merged"), 0),
                "{outcome} recovery: {c}"
            );
            assert_eq!(
                f.merge_requests(),
                1,
                "{outcome} recovery waited without re-requesting"
            );
        }
    }
}

// spec: specs/ap/unit-run.md#R35
// spec: specs/ap/unit-run.md#R32
#[test]
fn r35_a_drop_between_the_validate_and_merge_unit() {
    let mut f = F::new();
    f.drop_after_validate = true;
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["refused"].as_str(), status),
        (Some("dropped"), Some("merge_unconfirmed"), 3),
        "{a}"
    );
    assert!(a.get("cleanup").is_none() && f.wt().exists());
    // The next call does the cleanup of the dropped unit: its branch is in `main`.
    f.drop_after_validate = false;
    let (a, status) = f.ok();
    assert_eq!(
        (a["cleanup"].clone(), status),
        (json!({"worktree": "removed", "branch": "removed"}), 0)
    );
}

// spec: specs/ap/unit-run.md#R32
#[test]
fn r32_the_cleanup_of_a_dropped_unit_and_of_a_worktree_that_is_not_clean() {
    // Dropped with uncommitted work: the worktree goes with the drop; the branch is not in `main`.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    std::fs::write(f.wt().join("stray.txt"), "x").unwrap();
    f.set_unit(json!({"state": "dropped"}));
    let calls = f.actions().len();
    let (a, status) = f.ok();
    assert_eq!(status, 0);
    assert_eq!(
        a["cleanup"],
        json!({"worktree": "removed", "branch": "kept", "branch_reason": "not merged into main",
            "pull_request_open": 7})
    );
    assert_eq!(f.actions().len(), calls);
    let branches = git(&f.t.join("clone"), &["branch", "--list"]);
    assert!(branches.contains(KEY), "{branches}");
    assert!(
        f.calls
            .iter()
            .any(|c| c.0 == "git" && c.1.contains(&"--force".to_owned()))
    );
    // Merged, with a worktree that is not clean: it stays, and so does its branch.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    std::fs::write(f.wt().join("stray.txt"), "x").unwrap();
    f.set_unit(json!({"state": "merged"}));
    let (a, status) = f.ok();
    assert_eq!(
        (a["cleanup"]["worktree"].as_str(), status),
        (Some("worktree_kept"), 0)
    );
    assert_eq!(a["cleanup"]["branch"], "kept");
    assert!(a["cleanup"].get("pull_request_open").is_none());
    assert!(f.wt().join("stray.txt").exists());
    // A link at the worktree's path is not followed: nothing behind it is removed.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    std::fs::rename(f.wt(), f.t.join("moved")).unwrap();
    std::os::unix::fs::symlink(f.t.join("moved"), f.wt()).unwrap();
    f.set_unit(json!({"state": "dropped"}));
    let (a, _) = f.ok();
    assert_eq!(
        (&a["cleanup"]["worktree"], &a["cleanup"]["worktree_reason"]),
        (&json!("worktree_kept"), &json!("not a directory"))
    );
    assert!(f.t.join("moved/src/widgets.rs").exists());
}

// spec: specs/ap/unit-run.md#R33
// spec: specs/ap/unit-run.md#R35
#[test]
fn r33_approve_checks_its_request_the_lead_and_the_lock() {
    let mut f = F::new();
    let head = "a".repeat(40);
    for (r, field) in [
        (
            json!({"request_id": "x", "head": head, "reason": "r", "extra": 1}),
            "extra",
        ),
        (
            json!({"request_id": "x", "head": "HEAD", "reason": "r"}),
            "head",
        ),
        (
            json!({"request_id": "x", "head": head, "reason": "r", "unit": "../b"}),
            "unit",
        ),
        (
            json!({"request_id": "x y", "head": head, "reason": "r"}),
            "request_id",
        ),
        (
            json!({"request_id": "x", "head": head, "reason": "r".repeat(601)}),
            "reason",
        ),
    ] {
        let (e, _) = f.decide("approve", "lead-1", r).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("invalid_input", field));
    }
    assert!(f.calls.is_empty() && !f.t.join("units").exists());
    // The lock of a run refuses it; a unit of the lane `small` has no intent.
    std::fs::create_dir_all(f.home()).unwrap();
    let held = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.home().join("lock"))
        .unwrap();
    held.try_lock().unwrap();
    let r = json!({"request_id": "x", "head": head, "reason": "r"});
    let (e, _) = f.decide("approve", "lead-1", r.clone()).unwrap_err();
    assert_eq!(e.code, "unit_run_active");
    drop(held);
    f.set_unit(json!({"lane": "small", "intent": null}));
    let (e, _) = f.decide("approve", "lead-1", r.clone()).unwrap_err();
    assert_eq!(e.code, "no_intent");
    let (e, _) = f
        .decide(
            "reject",
            "lead-1",
            json!({"request_id": "x", "reason": "r"}),
        )
        .unwrap_err();
    assert_eq!(e.code, "no_intent");
    assert!(f.actions().is_empty());
    // The store's refusal passes on: a unit that is not accepted.
    f.set_unit(json!({"lane": "objective", "intent": oid("intent", "widgets")}));
    let (e, after) = f.decide("approve", "lead-1", r).unwrap_err();
    assert_eq!((store_code(&e), after), ("unit_not_accepted".into(), None));
    // The binary: `usage` for another argument, the refusal with `after` and `unit`.
    let out = forks::forking(|| {
        Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["unit", "approve", "x"])
            .env_remove("ONT_ROLE")
            .stdin(std::process::Stdio::null())
            .output()
    })
    .unwrap();
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), &e["error"]["code"]),
        (Some(2), &json!("usage"))
    );
}

// spec: specs/ap/unit-run.md#R34
// spec: specs/ap/unit-run.md#R6
#[test]
fn r34_reject_reopens_and_stops_the_unit_and_revokes_the_status() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let reason = "The list shows a widget twice.";
    // Checked before anything: a reason over 1,000 bytes; the role in the environment.
    let long = json!({"request_id": "rj", "reason": "x".repeat(1001)});
    let (e, _) = f.decide("reject", "lead-1", long).unwrap_err();
    assert_eq!((e.code, e.field.as_str()), ("invalid_input", "reason"));
    f.env.push(("ONT_ROLE".into(), "lead".into()));
    let r = json!({"request_id": "rj", "reason": reason});
    let (e, _) = f.decide("reject", "lead-1", r.clone()).unwrap_err();
    assert_eq!(e.code, "role_in_environment");
    f.env.pop();
    let (e, _) = f.decide("reject", "lead-2", r.clone()).unwrap_err();
    assert_eq!(e.code, "not_the_lead");
    // A call cut between its two applies is completed by its repeat.
    f.refuse = Some(("stop_unit", "unit_not_running"));
    let (e, after) = f.decide("reject", "lead-1", r.clone()).unwrap_err();
    assert_eq!(
        (store_code(&e), after.as_deref()),
        ("unit_not_running".into(), Some("reopen"))
    );
    assert_eq!(f.unit()["state"], "running");
    f.refuse = None;
    let answer = f.decide("reject", "lead-1", r).unwrap();
    assert_eq!(
        (&answer["state"], &answer["lead_review"]),
        (&json!("stopped"), &json!("failure"))
    );
    let reopen = f.bodies("reopen_unit");
    assert_eq!(reopen.len(), 2);
    assert_eq!(
        (&reopen[0]["request_id"], &reopen[0]["parameters"]["cause"]),
        (&json!("rj-reopen"), &json!("rejected by the Lead"))
    );
    let stop = f.bodies("stop_unit").pop().unwrap();
    assert_eq!(
        (
            &stop["request_id"],
            &stop["parameters"]["cause"],
            &stop["parameters"]["detail"]
        ),
        (&json!("rj-stop"), &json!("lead_rejected"), &json!(reason))
    );
    assert_eq!(stop["role"], "lead");
    let last = f.statuses.last().unwrap();
    assert_eq!(
        (json!(last.0), last.1.as_str()),
        (a["head"].clone(), "failure")
    );
    // R6: the run takes no rejected unit up again.
    let (calls, launches) = (f.actions().len(), f.launches);
    let b = f.stopped("lead_rejected");
    assert_eq!(b["stop_detail"], reason);
    assert_eq!((f.actions().len(), f.launches), (calls, launches));
    // An approved head is not rejected.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let r = json!({"request_id": "ok", "head": a["head"], "reason": "Read."});
    f.decide("approve", "lead-1", r).unwrap();
    let (e, _) = f
        .decide(
            "reject",
            "lead-1",
            json!({"request_id": "rj", "reason": "No."}),
        )
        .unwrap_err();
    assert_eq!(e.code, "approved");
    assert!(f.bodies("reopen_unit").is_empty());
}

// spec: specs/ap/unit-run.md#R35
#[test]
fn r35_approve_and_reject_refuse_an_invalid_policy_before_the_lock() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    f.ok();
    let before = f.unit();
    let approve = json!({"request_id": "pi", "head": "a".repeat(40), "reason": "r"});
    let reject = json!({"request_id": "pi", "reason": "r"});
    for text in ["{", "[]"] {
        std::fs::write(f.t.join("policy.json"), text).unwrap();
        let n = f.calls.len();
        for (op, r) in [("approve", &approve), ("reject", &reject)] {
            let (e, after) = f.decide(op, "lead-1", r.clone()).unwrap_err();
            assert_eq!(
                (e.code, e.field.as_str(), after),
                ("policy_invalid", "policy", None),
                "{op} {text}"
            );
            assert!(
                e.detail.as_str().is_some_and(|d| d.starts_with("file")),
                "{op} {text}: {}",
                e.detail
            );
        }
        assert_eq!(f.calls.len(), n, "{text}");
        assert_eq!(f.unit(), before, "{text}");
    }
    // The policy was the only cause.
    f.policy(json!({}));
    let answer = f.decide("reject", "lead-1", reject).unwrap();
    assert_eq!(answer["state"], json!("stopped"));
}

// spec: specs/ap/unit-run.md#R10
#[test]
fn r10_a_branch_taken_by_its_pull_request_must_be_that_ones_head_branch() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing", "fix", "accept"]);
    f.stopped("repair_refused");
    let wt = f.p(&format!("units/{KEY}/wt"));
    git(&f.t.join("clone"), &["worktree", "remove", "--force", &wt]);
    f.head_ref = "someone/else".into();
    f.set_unit(json!({"state": "stopped"}));
    f.stopped("branch_in_use");
    assert!(!f.wt().exists());
    f.head_ref = format!("unit/{KEY}");
    f.set_unit(json!({"state": "stopped"}));
    assert_eq!(f.ok().0["state"], "merged");
}

// spec: specs/ap/unit-run.md#R20
#[test]
fn r20_the_read_after_a_verifier_includes_the_state_and_its_failure_closes_the_review() {
    let mut f = F::new();
    f.steps(&["implement", "close"]);
    f.stopped("verifier_wrote");
    assert_eq!(f.packets()[0].1["verdict"], "abandoned");
    let mut f = F::new();
    f.steps(&["implement", "ghdown"]);
    f.stopped("github_unreadable");
    let r = &f.packets()[0].1;
    assert_eq!(
        (&r["verdict"], &r["session"]),
        (&json!("abandoned"), &json!(f.session_of(2)))
    );
}

/// One walk by the real engine of `engine/` on a scratch store, the fake CLI and the fakes of
/// the hosting service above: `AP_UNIT_RUN_TEMPLATE` names a directory whose `store.sqlite` holds the
/// schema of this repository, installed from a copy redirected as `ontology/rehearsal.sh` redirects it,
/// and the `ready` unit `widgets-list` (of the lane `objective`, class `plain`, under a confirmed intent
/// whose plan is reviewed and whose Lead session is `lead-1`). Each walk prints one line.
#[test]
#[ignore = "the walk: needs the engine of engine/ and a scratch store named by AP_UNIT_RUN_TEMPLATE"]
fn walk_with_the_real_engine() {
    let line = |name: &str, f: &F, a: &Value| {
        let stopped: Vec<String> = f
            .calls
            .iter()
            .filter(|c| c.0 == "systemctl" && c.1[0] == "stop")
            .map(|c| c.1[1].clone())
            .collect();
        println!(
            "walk {name}: state={} cause={} rounds={} repairs={} launches={} pull_request={} reviews={} stops={}",
            a["state"],
            a["stop_cause"],
            a["rounds"],
            a["repairs"],
            f.launches,
            a["pull_request"],
            a["reviews"].as_array().map_or(0, Vec::len),
            stopped.len()
        );
    };
    let walk = |name: &str, steps: &[&str]| {
        let mut f = F::engine();
        f.steps(steps);
        let (a, _) = f.ok();
        line(name, &f, &a);
        (f, a)
    };
    let (_, a) = walk("one-repair", &["implement", "repair", "fix", "accept"]);
    assert_eq!(
        (a["state"].as_str(), a["repairs"].as_u64()),
        (Some("merged"), Some(1)),
        "{a}"
    );
    let (_, a) = walk(
        "two-repairs",
        &["implement", "repair", "fix", "repair", "fix", "accept"],
    );
    assert_eq!(
        (a["state"].as_str(), a["repairs"].as_u64()),
        (Some("merged"), Some(2)),
        "{a}"
    );
    let (_, a) = walk(
        "third-repair",
        &["implement", "repair", "fix", "repair", "fix", "repair"],
    );
    assert_eq!(a["stop_cause"], "repair_limit", "{a}");
    let (_, a) = walk("no-pull-request", &["nopr"]);
    assert_eq!(a["stop_cause"], "no_pull_request", "{a}");
    // A fixer that changes nothing, then a head pushed from another clone.
    let (mut f, a) = walk(
        "fixer-changes-nothing",
        &["implement", "repair", "nothing", "accept"],
    );
    assert_eq!(a["stop_cause"], "repair_refused", "{a}");
    f.push_from_elsewhere(&format!("unit/{KEY}"), "src/widgets.rs");
    let (a, _) = f.ok();
    line("pushed-elsewhere", &f, &a);
    assert_eq!(a["state"], "merged", "{a}");
    assert!(f.launch(4).0.contains("--session-id"));
    // Stopped `acceptance_failed`, amended, made ready and run again. The plan review of the template's intent
    // started after its unit was added, so it counts for the unit (schema version 16, `plan_not_reviewed`); an
    // amendment gives the digest of its page (`page_digest`, required), which a plain unit is not judged by.
    let mut f = F::engine();
    let failing = json!([{"check": "grep -q amended src/widgets.rs", "kind": "fails_on_base"}]);
    f.engine_apply(
        "amend_unit",
        json!({"unit": oid("unit", KEY), "acceptance": failing, "page_digest": "d".repeat(64)}),
    );
    f.engine_ready();
    f.steps(&["implement", "fix", "accept"]);
    let (a, _) = f.ok();
    line("acceptance-failed", &f, &a);
    assert_eq!(a["stop_cause"], "acceptance_failed", "{a}");
    std::thread::sleep(Duration::from_millis(1100));
    let passing = json!([{"check": "test -f src/widgets.rs", "kind": "fails_on_base"}]);
    f.engine_apply(
        "amend_unit",
        json!({"unit": oid("unit", KEY), "acceptance": passing, "page_digest": "d".repeat(64)}),
    );
    f.engine_ready();
    let (a, _) = f.ok();
    line("amended-and-run-again", &f, &a);
    assert_eq!(a["state"], "merged", "{a}");
    assert!(f.launch(2).1.ends_with(CONTINUE));
    // Calls killed during a stage, each followed by a call that goes on.
    for (name, steps, at, record) in [
        (
            "killed-in-implementer",
            vec!["local", "settle", "accept"],
            1,
            "1.implementer.md.run.json",
        ),
        (
            "killed-after-pull-request",
            vec!["dirty", "settle", "accept"],
            1,
            "1.implementer.md.run.json",
        ),
        (
            "killed-in-fixer",
            vec!["implement", "repair", "local", "settle", "accept"],
            3,
            "3.fixer.md.run.json",
        ),
        (
            "killed-in-verifier",
            vec!["implement", "accept", "accept"],
            2,
            "",
        ),
    ] {
        let mut f = F::engine();
        f.steps(&steps);
        f.die_at_launch = Some(at);
        let first = f.refusal();
        let path = match record {
            "" => {
                f.t.join(format!("reviews/{}.md.run.json", f.packets()[0].0))
            }
            r => f.home().join(r),
        };
        f.cut(&path);
        let (a, _) = f.ok();
        line(name, &f, &a);
        let runs = f.engine_call(&["search"], &json!({"object_type": "run", "where": {"all": [{"eq": ["state", "killed"]}]}, "limit": 15}));
        println!(
            "walk {name}: first call {} {}; killed runs {}; reviews {:?}",
            first.code,
            first.status,
            runs["objects"].as_array().map_or(0, Vec::len),
            f.packets()
                .iter()
                .map(|(_, r)| (r["verdict"].clone(), r["session"].clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(a["state"], "merged", "{name} {a}");
    }
    // A take-over refused by a hold; a branch named `main`; a pull request closed under a running unit.
    let mut f = F::engine();
    f.steps(&["local"]);
    f.die_at_launch = Some(1);
    let _ = f.refusal();
    f.cut(&f.home().join("1.implementer.md.run.json"));
    let hold = f.engine_apply(
        "set_hold",
        json!({"effect": "no walk", "until": "the walk ends", "subject": oid("unit", KEY)}),
    );
    let e = f.refusal();
    println!(
        "walk held: hold {} refusal {} {}",
        hold["outcome"], e.code, e.status
    );
    assert_eq!(e.code, "held");
    let mut f = F::engine();
    f.engine_apply(
        "amend_unit",
        json!({"unit": oid("unit", KEY), "branch": "main", "page_digest": "d".repeat(64)}),
    );
    f.engine_ready();
    let e = f.refusal();
    println!(
        "walk branch-main: refusal {} {} store state {}",
        e.code,
        e.status,
        f.unit()["state"]
    );
    assert_eq!(e.code, "invalid_branch");
    let (mut f, _) = walk("before-close", &["implement", "repair", "nothing"]);
    f.pr_state = "CLOSED";
    let launches = f.launches;
    let (a, _) = f.ok();
    line("pull-request-closed", &f, &a);
    assert_eq!(
        (a["stop_cause"].as_str(), f.launches),
        (Some("pull_request_not_open"), launches)
    );
}

/// The walk of the update, the merge, `approve`, `reject` and the cleanup by the real engine on the
/// scratch store of `walk_with_the_real_engine` (its unit of the lane `objective`, class `plain`, under
/// an intent whose Lead session is `lead-1`). Each walk prints one line.
#[test]
#[ignore = "the walk: needs the engine of engine/ and a scratch store named by AP_UNIT_RUN_TEMPLATE"]
fn walk_the_merge_with_the_real_engine() {
    let line = |name: &str, f: &F, a: &Value, status: u8| {
        println!(
            "walk {name}: state={} exit={status} updates={} merged_commit={} refused={} waits_for={} cause={} cleanup={} launches={} merges={:?}",
            a["state"],
            a["updates"],
            a["merged_commit"].as_str().map_or("null", |c| &c[..7]),
            a["refused"],
            a["waits_for"],
            a["stop_cause"],
            a["cleanup"],
            f.launches,
            f.merges()
        );
    };
    let run = |name: &str, f: &mut F| {
        let (a, status) = f.ok();
        line(name, f, &a, status);
        a
    };
    // A unit of class `contract` made ready again: amended, its page reviewed, ready.
    let contract = |f: &mut F| {
        f.engine_apply(
            "amend_unit",
            json!({"unit": oid("unit", KEY), "class": "contract", "page_digest": "e".repeat(64)}),
        );
        std::thread::sleep(Duration::from_millis(1100));
        let p = json!({"kind": "page", "head": "e".repeat(64),
            "model": "walk", "effort": "high", "prompt": f.p("PROMPT.md"), "prompt_sha256": "b".repeat(64),
            "unit": oid("unit", KEY)});
        let started = f.engine_apply("start_unit_review", p);
        let review = started["edits"][0]["id"].clone();
        f.engine_apply("close_unit_review", json!({"review": review, "verdict": "accept",
            "session": "walk-page-reviewer", "report": f.p("REPORT.md"), "unit": oid("unit", KEY), "report_sha256": "c".repeat(64)}));
        let intent = f.unit()["intent"].clone();
        f.engine_apply(
            "ready_unit",
            json!({"unit": oid("unit", KEY), "intent": intent}),
        );
    };
    // A plain unit merged in one call, its worktree gone.
    let mut f = F::engine();
    f.steps(&["implement", "accept"]);
    let a = run("plain-merged", &mut f);
    assert_eq!(
        (a["state"].as_str(), f.wt().exists()),
        (Some("merged"), false)
    );
    let m = a["merged_commit"].as_str().unwrap();
    let head = a["head"].as_str().unwrap();
    assert_eq!(f.origin(&["rev-parse", &format!("{m}^2")]), head);
    assert_eq!(
        f.origin(&["rev-parse", &format!("{m}^{{tree}}")]),
        f.origin(&["rev-parse", &format!("{head}^{{tree}}")])
    );
    // A contract unit that waits, an approval by another session refused, the Lead's, the merge.
    let mut f = F::engine();
    contract(&mut f);
    f.steps(&["implement", "accept"]);
    let a = run("contract-waits", &mut f);
    assert_eq!(a["waits_for"], "approve");
    let r = json!({"request_id": "walk-approve", "head": a["head"], "reason": "Read the diff."});
    let (e, _) = f.decide("approve", "someone-else", r.clone()).unwrap_err();
    println!("walk approve-by-another: {} {}", e.code, e.detail);
    assert_eq!(e.code, "not_the_lead");
    let answer = f.decide("approve", "lead-1", r).unwrap();
    println!("walk approve-by-the-lead: {answer}");
    let a = run("contract-merged", &mut f);
    assert_eq!(a["state"], "merged");
    // `main` moved under a running unit.
    let mut f = F::engine();
    f.steps(&["implementmain", "accept"]);
    let a = run("main-moved-running", &mut f);
    assert_eq!(
        (a["state"].as_str(), a["updates"].as_u64()),
        (Some("merged"), Some(1))
    );
    // `main` moved, then a head pushed from outside, under an accepted unit.
    let mut f = F::engine();
    contract(&mut f);
    f.steps(&["implement", "accept", "accept", "accept"]);
    run("before-main-moves", &mut f);
    f.push_from_elsewhere("main", "src/main-moved.rs");
    let a = run("main-moved-accepted", &mut f);
    assert_eq!(
        (a["state"].as_str(), a["updates"].as_u64()),
        (Some("accepted"), Some(1))
    );
    assert!(f.launch(3).0.contains("--resume"));
    f.push_from_elsewhere(&format!("unit/{KEY}"), "src/widgets.rs");
    let a = run("head-pushed-accepted", &mut f);
    assert_eq!(a["state"], "accepted");
    assert!(f.launch(4).0.contains("--session-id"));
    // A call cut between the merge on the hosting service and `merge_unit`.
    let mut f = F::engine();
    f.merge_mode = "cut";
    f.steps(&["implement", "accept"]);
    let e = f.refusal();
    println!("walk cut-after-merge: first call {} {}", e.code, e.status);
    (f.dead, f.merge_mode) = (false, "ok");
    let a = run("cut-after-merge", &mut f);
    assert_eq!((a["state"].as_str(), f.merges()), (Some("merged"), (1, 0)));
    // A call cut between the run's merge and its push.
    let mut f = F::engine();
    f.die_at_push = true;
    f.steps(&["implementmain", "accept"]);
    let e = f.refusal();
    println!("walk cut-before-push: first call {} {}", e.code, e.status);
    (f.dead, f.die_at_push) = (false, false);
    let a = run("cut-before-push", &mut f);
    assert_eq!((a["state"].as_str(), f.merges()), (Some("merged"), (1, 1)));
    // A merge refused by a hold at the validate.
    let mut f = F::engine();
    contract(&mut f);
    f.steps(&["implement", "accept"]);
    let a = run("hold-before", &mut f);
    let r = json!({"request_id": "walk-approve-2", "head": a["head"], "reason": "Read."});
    f.decide("approve", "lead-1", r).unwrap();
    f.engine_apply(
        "set_hold",
        json!({"effect": "no merge", "until": "the walk ends", "subject": oid("unit", KEY)}),
    );
    let a = run("hold-at-validate", &mut f);
    assert_eq!(a["refused"], "held");
    assert!(f.statuses.is_empty() && f.merges() == (0, 0));
    // `reject`, then a run that takes nothing up.
    let mut f = F::engine();
    contract(&mut f);
    f.steps(&["implement", "accept"]);
    run("reject-before", &mut f);
    let r = json!({"request_id": "walk-reject", "reason": "The list shows a widget twice."});
    let answer = f.decide("reject", "lead-1", r).unwrap();
    println!("walk reject: {answer}");
    let a = run("rejected-run", &mut f);
    assert_eq!(a["stop_cause"], "lead_rejected");
    // The cleanup of a dropped unit with uncommitted work, and of a worktree that is not clean.
    let mut f = F::engine();
    f.steps(&["implement", "repair", "nothing"]);
    run("drop-before", &mut f);
    std::fs::write(f.wt().join("stray.txt"), "x").unwrap();
    f.engine_apply(
        "drop_unit",
        json!({"unit": oid("unit", KEY), "reason": "The walk drops it."}),
    );
    let a = run("dropped-cleanup", &mut f);
    assert_eq!(a["cleanup"]["worktree"], "removed");
    let mut f = F::engine();
    f.merge_mode = "cut";
    f.steps(&["implement", "accept"]);
    let _ = f.refusal();
    (f.dead, f.merge_mode) = (false, "ok");
    std::fs::write(f.wt().join("stray.txt"), "x").unwrap();
    let a = run("not-clean-cleanup", &mut f);
    assert_eq!(
        (a["state"].as_str(), a["cleanup"]["worktree"].as_str()),
        (Some("merged"), Some("worktree_kept"))
    );
}

/// A failed `gh` call that names credentials: each must leave a detail redacted.
const LEAKY: &str = "HTTP 401: Bad credentials GH_TOKEN=ghp_Secret0001 \"token\": \"tok-secret-2\" Authorization: Bearer brr-secret-3 https://someone:pw-secret-4@github.com/x github_pat_11Secret_5 gho_Secret6";
const SECRETS: [&str; 6] = [
    "Secret0001",
    "tok-secret-2",
    "brr-secret-3",
    "pw-secret-4",
    "github_pat_11Secret_5",
    "gho_Secret6",
];
fn redacted(detail: &str) {
    assert!(detail.contains("<redacted>"), "{detail}");
    for secret in SECRETS {
        assert!(!detail.contains(secret), "{secret} in {detail}");
    }
}

// spec: specs/ap/unit-run.md#R22
#[test]
fn r22_a_failed_gh_call_of_a_running_unit_keeps_its_reply_redacted_in_the_stop() {
    let mut f = F::new();
    f.gh_says = LEAKY;
    f.steps(&["implement", "ghdown"]);
    let a = f.stopped("github_unreadable");
    let detail = a["stop_detail"].as_str().unwrap();
    redacted(detail);
    let d: Value = serde_json::from_str(detail).unwrap();
    assert_eq!(d["call"], "pr view");
    assert!(
        d["reply"]
            .as_str()
            .unwrap()
            .starts_with("HTTP 401: Bad credentials")
    );
    assert_eq!(f.unit()["stop_detail"], a["stop_detail"]);
    // A long reply keeps its last 200 bytes, cut at a character boundary.
    let mut f = F::new();
    let long: &'static str = Box::leak(format!("{}é end", "é".repeat(300)).into_boxed_str());
    f.gh_says = long;
    f.steps(&["implement", "ghdown"]);
    let a = f.stopped("github_unreadable");
    let d: Value = serde_json::from_str(a["stop_detail"].as_str().unwrap()).unwrap();
    let reply = d["reply"].as_str().unwrap();
    assert!(
        reply.len() <= 200 && reply.len() >= 199 && reply.ends_with("é end"),
        "{reply}"
    );
}

// spec: specs/ap/unit-run.md#R31
// spec: specs/ap/merge.md#R15
#[test]
fn r31_base_moved_retries_once_on_next_call_then_refuses_without_requesting() {
    // First `base_moved`: Call 1 refuses `merge_base_moved`; Call 2 makes one new request and lands.
    let mut f = F::new();
    f.train_queue = vec!["base_moved", "ok"];
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["refused"].as_str(), status),
        (Some("accepted"), Some("merge_base_moved"), 3),
        "{a}"
    );
    assert_eq!(f.merge_requests(), 1);
    let (b, status) = f.ok();
    assert_eq!((b["state"].as_str(), status), (Some("merged"), 0), "{b}");
    assert_eq!(f.merge_requests(), 2);

    // Second `base_moved` at the same head: Call 2 retries once and gets `merge_base_moved`;
    // Call 3 counts two `base_moved` merges in the store and refuses without requesting (Decision 2, 6).
    for outcome in ["base_moved", "head_moved"] {
        let mut f = F::new();
        f.train_queue = vec![outcome, outcome, "ok"];
        f.steps(&["implement", "accept"]);
        let (a, status) = f.ok();
        assert_eq!(
            (a["state"].as_str(), a["refused"].as_str(), status),
            (Some("accepted"), Some("merge_base_moved"), 3),
            "{outcome} call 1: {a}"
        );
        assert_eq!(f.merge_requests(), 1);
        let (b, status) = f.ok();
        assert_eq!(
            (b["state"].as_str(), b["refused"].as_str(), status),
            (Some("accepted"), Some("merge_base_moved"), 3),
            "{outcome} call 2: {b}"
        );
        assert_eq!(f.merge_requests(), 2);
        let (c, status) = f.ok();
        assert_eq!(
            (c["state"].as_str(), c["refused"].as_str(), status),
            (Some("accepted"), Some("merge_base_moved"), 3),
            "{outcome} call 3: {c}"
        );
        assert_eq!(
            f.merge_requests(),
            2,
            "{outcome} call 3 must not request a third time"
        );
    }
}

// spec: specs/ap/unit-run.md#R31
// spec: specs/ap/merge.md#R15
#[test]
fn r31_wait_polls_open_merge_respects_timeout_worker_not_started_and_landed_wait() {
    let thirty = Duration::from_secs(30);

    // `worker: not_started` is waited on like any other, polling every 30 s until `landed`.
    let mut f = F::new();
    f.worker_not_started = true;
    f.train_polls = 2;
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.merge_requests(), 1);
    let poll_count = f.pauses.iter().filter(|d| **d == thirty).count();
    assert_eq!(poll_count, 2, "{:?}", f.pauses);

    // A later call that finds an already-`queued` or `started` merge waits on it and requests nothing.
    for open_status in ["queued", "started"] {
        let mut f = F::new();
        f.set_unit(json!({"class": "contract"}));
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        let head = a["head"].as_str().unwrap().to_owned();
        let r = json!({"request_id": "ap-open", "head": head, "reason": "Read."});
        f.decide("approve", "lead-1", r).unwrap();
        let key = format!("m-already-{open_status}");
        f.put(
            "merge",
            &key,
            json!({
                "trunk": oid("trunk", "invented/widgets:main"),
                "repository": "invented/widgets",
                "pull_request": 7,
                "head": head,
                "unit": oid("unit", KEY),
                "status": open_status,
                "outcome": "pending",
                "queued_at": now(),
            }),
        );
        f.pending_train.insert(key, (1, "ok"));
        let (b, status) = f.ok();
        assert_eq!(
            (b["state"].as_str(), status),
            (Some("merged"), 0),
            "{open_status}: {b}"
        );
        assert_eq!(
            f.merge_requests(),
            0,
            "{open_status} must not call request_merge"
        );
    }

    // Overall wait bound: `merge.check_minutes` + 30 minutes, polling every 30 s; at the bound
    // `refused merge_unconfirmed` and R5's lock is released.
    let mut f = F::new();
    f.policy(json!({"merge": {"check_minutes": 1}}));
    f.merge_mode = "stay_open";
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["refused"].as_str(), status),
        (Some("accepted"), Some("merge_unconfirmed"), 3),
        "{a}"
    );
    let waited: Duration = f.pauses.iter().filter(|d| **d == thirty).copied().sum();
    assert_eq!(waited, Duration::from_secs(31 * 60));
    // Lock released: a later call takes the lock and sees the open merge without re-requesting.
    let m_key = f
        .objects
        .keys()
        .find(|(t, _)| t == "merge")
        .unwrap()
        .1
        .clone();
    f.pending_train.insert(m_key, (0, "ok"));
    let (b, status) = f.ok();
    assert_eq!((b["state"].as_str(), status), (Some("merged"), 0), "{b}");
    assert_eq!(f.merge_requests(), 1);

    // `landed` wait: train applies `merge_unit` after 2 polls (within 5 min) -> `merged`.
    let mut f = F::new();
    f.train_unit_delay = Some(2);
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.pauses.iter().filter(|d| **d == thirty).count(), 2);
    assert!(!f.actions().contains(&"merge_unit".to_owned()));

    // `landed` wait: train's `merge_unit` never arrives within 5 min -> `refused merge_unconfirmed`,
    // unit stays `accepted`, `ap unit run` never applies `merge_unit`.
    let mut f = F::new();
    f.train_unit_delay = Some(usize::MAX);
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["refused"].as_str(), status),
        (Some("accepted"), Some("merge_unconfirmed"), 3),
        "{a}"
    );
    let waited: Duration = f.pauses.iter().filter(|d| **d == thirty).copied().sum();
    assert_eq!(waited, Duration::from_secs(5 * 60));
    assert!(!f.actions().contains(&"merge_unit".to_owned()));
}

// spec: specs/ap/unit-run.md#R8
#[test]
fn r8_a_fetch_that_raced_another_is_tried_once_more() {
    let racing = "error: cannot lock ref 'refs/remotes/origin/main': is at 1 but expected 2";
    let fetches = |f: &F| {
        let calls = f.calls.iter().filter(|c| c.0 == "git");
        calls
            .filter(|c| c.1.iter().any(|a| a == "fetch") && c.1.last().unwrap() == "main")
            .count()
    };
    let mut f = F::new();
    f.fetch_fails = vec![racing];
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert!(f.fetch_fails.is_empty());
    // Twice in a row: once more only, then `fetch_failed`.
    let mut f = F::new();
    f.fetch_fails = vec![racing, racing];
    f.stopped("fetch_failed");
    assert_eq!(fetches(&f), 2);
    // Any other failure stops at once.
    let mut f = F::new();
    f.fetch_fails = vec!["fatal: unable to access the remote"];
    f.stopped("fetch_failed");
    assert_eq!(fetches(&f), 1);
}

impl F {
    /// The files `<n>.update.md` under the unit's directory.
    fn update_files(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.home()).unwrap().flatten();
        let names = entries.map(|e| e.file_name().to_string_lossy().into_owned());
        let mut names: Vec<String> = names.filter(|n| n.ends_with(".update.md")).collect();
        names.sort();
        names
    }
}

// spec: specs/ap/unit-run.md#R37
// spec: specs/ap/unit-run.md#R18
// spec: specs/ap/unit-run.md#R25
#[test]
fn an_update_outside_the_write_set_keeps_the_accept() {
    // `main` moves outside the write set while the verifier looks, and the unit is reopened for an
    // update: the update's head is checked and the accept carried to it, with no second verifier stage.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "acceptoutside"]);
    let (first_ans, _) = f.ok();
    assert_eq!(first_ans["waits_for"], "approve", "{first_ans}");
    f.set_unit(json!({"state": "running"}));
    let (a, status) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            a["updates"].as_u64(),
            a["rounds"].as_u64(),
            status
        ),
        (Some("accepted"), Some(1), Some(1), 0),
        "{a}"
    );
    assert_eq!(f.launches, 2, "no verifier stage after the update");
    assert_eq!(f.bodies("start_unit_review").len(), 1);
    let packets = f.packets();
    assert_eq!(packets.len(), 2);
    let (first, judged) = (packets[0].0.clone(), packets[0].1["head"].clone());
    let head = a["head"].as_str().unwrap().to_owned();
    assert_eq!(
        json!(f.origin(&["rev-parse", &format!("{head}^1")])),
        judged
    );
    // `carry_review` with the accepting review of the head moved from and the new head, then the accept.
    let carried = f.bodies("carry_review");
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0]["parameters"]["review"]["native_key"], *first);
    assert_eq!(carried[0]["parameters"]["head"], *head);
    let actions = f.actions();
    let at = actions.iter().position(|x| x == "carry_review").unwrap();
    assert_eq!(actions[at + 1], "accept_unit");
    let (made, r) = &packets[1];
    assert_eq!(
        (r["head"].as_str(), r["verdict"].as_str()),
        (Some(head.as_str()), Some("accept"))
    );
    assert_eq!(r["carried_from"]["native_key"], *first);
    assert!(r["round"].is_null(), "{r}");
    // The answer names the carry; the review list holds both, the carried one without a round.
    assert_eq!(a["carried"]["review"], *made, "{a}");
    assert_eq!(a["carried"]["from"], *first, "{a}");
    assert_eq!(a["reviews"].as_array().unwrap().len(), 2);
    assert_eq!(f.update_files().len(), 1);
    let file = a["carried"]["file"].as_str().unwrap();
    assert_eq!(
        Path::new(file),
        f.home().join(&f.update_files()[0]).as_path()
    );
    let text = std::fs::read_to_string(file).unwrap();
    for part in [
        judged.as_str().unwrap(),
        head.as_str(),
        first.as_str(),
        made.as_str(),
        "- docs/other.md\n",
        "None of these paths meets the unit's write set.",
        "The unit's patch is unchanged",
        &format!("R16 on {head}: passed"),
        &format!("R17 on {head}: passed"),
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(f.merges(), (0, 1));

    // A carry the store refuses stops nothing: the head goes to a verifier round instead.
    let mut f = F::new();
    f.refuse = Some(("carry_review", "head_unchanged"));
    f.train_queue = vec!["conflict", "ok"];
    f.steps(&["implement", "acceptoutside", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["rounds"].as_u64(), f.launches),
        (Some("merged"), Some(2), 3),
        "{a}"
    );
    assert!(a.get("carried").is_none(), "{a}");
    assert!(f.update_files().is_empty());
    let (line, prompt) = f.launch(3);
    assert!(
        line.contains(&format!("--resume {}", f.session_of(2))),
        "{line}"
    );
    assert!(prompt.contains("What moved it: a merge of origin/main\n"));

    // A carried accept is carried again on the next update; a later verifier counts no carried round
    // and starts a new session, as a carried review names none.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "acceptoutside", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    f.set_unit(json!({"state": "running"}));
    let (b, _) = f.ok();
    assert_eq!(
        (
            b["state"].as_str(),
            b["updates"].as_u64(),
            b["rounds"].as_u64()
        ),
        (Some("accepted"), Some(1), Some(1)),
        "{b}"
    );
    assert_eq!(b["carried"]["from"], a["reviews"][0]["key"], "{b}");
    f.push_from_elsewhere("main", "notes-main.md");
    f.set_unit(json!({"state": "running"}));
    let (c, _) = f.ok();
    assert_eq!(
        (
            c["state"].as_str(),
            c["updates"].as_u64(),
            c["rounds"].as_u64()
        ),
        (Some("accepted"), Some(1), Some(1)),
        "{c}"
    );
    assert_eq!(c["carried"]["from"], b["carried"]["review"], "{c}");
    assert_eq!((f.launches, f.update_files().len()), (2, 2));
    assert!(f.bodies("approve_unit").is_empty());
    f.push_from_elsewhere(&format!("unit/{KEY}"), "src/widgets.rs");
    let (d, _) = f.ok();
    assert_eq!(
        (d["state"].as_str(), d["rounds"].as_u64()),
        (Some("accepted"), Some(2)),
        "{d}"
    );
    assert!(f.launch(3).0.contains("--session-id"));
    let starts = f.bodies("start_unit_review");
    assert_eq!(starts.last().unwrap()["parameters"]["round"], 2);
    assert_eq!(f.bodies("carry_review").len(), 2);
}

// spec: specs/ap/unit-run.md#R37
// spec: specs/ap/unit-run.md#R19
#[test]
fn an_update_inside_the_write_set_goes_to_the_verifier() {
    // `main` changed a path of the write set: the same verifier looks again, nothing is carried.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "acceptmain", "accept"]);
    f.ok();
    f.set_unit(json!({"state": "running"}));
    let (b, _) = f.ok();
    assert_eq!(
        (
            b["state"].as_str(),
            b["updates"].as_u64(),
            b["rounds"].as_u64()
        ),
        (Some("accepted"), Some(1), Some(2)),
        "{b}"
    );
    assert!(f.bodies("carry_review").is_empty());
    assert!(b.get("carried").is_none() && f.update_files().is_empty());
    let (line, prompt) = f.launch(3);
    assert!(
        line.contains(&format!("--resume {}", f.session_of(2))),
        "{line}"
    );
    assert!(prompt.contains("What moved it: a merge of origin/main\n"));
    // The path is matched against the unit's own write set, not a fixed tree.
    let mut f = F::new();
    f.set_unit(json!({"write_set": ["src/**", "docs/**"]}));
    f.train_queue = vec!["conflict", "ok"];
    f.steps(&["implement", "acceptoutside", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["rounds"].as_u64(), f.launches),
        (Some("merged"), Some(2), 3),
        "{a}"
    );
    assert!(f.bodies("carry_review").is_empty());
}

// spec: specs/ap/unit-run.md#R37
// spec: specs/ap/unit-run.md#R12
#[test]
fn an_author_commit_and_an_update_go_to_the_verifier() {
    // An author commit on the branch and `main` moved outside the write set: judged as at the base.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept", "accept"]);
    f.ok();
    let pushed = f.push_from_elsewhere(&format!("unit/{KEY}"), "src/widgets.rs");
    f.push_from_elsewhere("main", "notes-main.md");
    let (b, _) = f.ok();
    assert_eq!(
        (
            b["state"].as_str(),
            b["updates"].as_u64(),
            b["rounds"].as_u64()
        ),
        (Some("accepted"), Some(1), Some(2)),
        "{b}"
    );
    let head = b["head"].as_str().unwrap();
    assert_eq!(f.origin(&["rev-parse", &format!("{head}^1")]), pushed);
    assert!(f.bodies("carry_review").is_empty());
    assert!(f.launch(3).0.contains("--session-id"));
    // A merge with the update's message that also changes the patch: the patch differs, so judged anew.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept", "accept"]);
    f.ok();
    f.push_from_elsewhere("main", "notes-main.md");
    let wt = f.wt();
    git(&wt, &["fetch", "--quiet", "origin"]);
    git(
        &wt,
        &[
            "merge",
            "--no-ff",
            "--no-commit",
            "--quiet",
            "refs/remotes/origin/main",
        ],
    );
    std::fs::write(wt.join("src/extra.rs"), "extra\n").unwrap();
    git(&wt, &["add", "-A"]);
    let message = format!("Merge origin/main into unit/{KEY} (ap unit run)");
    git(&wt, &["commit", "--quiet", "-m", &message]);
    git(
        &wt,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("HEAD:refs/heads/unit/{KEY}"),
        ],
    );
    let (c, _) = f.ok();
    assert_eq!(
        (c["state"].as_str(), c["rounds"].as_u64()),
        (Some("accepted"), Some(2)),
        "{c}"
    );
    assert!(f.bodies("carry_review").is_empty());
    assert_eq!(f.launches, 3);
}

// ---- Every stage under `limits`, the worktree's own Git directory, the driver's Git calls ------

impl F {
    /// The clone's Git directory and the worktree's administrative directory.
    fn git_dirs(&self) -> (PathBuf, PathBuf) {
        let g = self.t.join("clone/.git");
        let admin = g.join("worktrees/wt");
        (g, admin)
    }
    /// The words a stage of account `account` and scratch directory `<home>/scratch/<n>` gets in
    /// front of the hidden paths, from `--dev /dev` on (the view of `specs/ap/run-limits.md` R16
    /// before them depends on the host): an author's with its worktree and its refs, then the
    /// files its prompt names, read-only (R38).
    fn stage_words(&self, account: &str, n: usize, author: bool, files: &[PathBuf]) -> Vec<String> {
        let text = |p: &Path| p.to_str().unwrap().to_owned();
        let (g, admin) = self.git_dirs();
        let (home, wt) = (self.home(), self.wt());
        let (account, scratch) = (self.p(account), text(&home.join(format!("scratch/{n}"))));
        let mut words: Vec<String> = [
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--ro-bind",
            "/proc/sys",
            "/proc/sys",
            "--bind",
            &account,
            &account,
            "--bind",
            &scratch,
            &scratch,
        ]
        .map(str::to_owned)
        .to_vec();
        let mut read_only = vec![];
        if author {
            let pairs = [
                (wt.clone(), wt.clone()),
                (admin.clone(), admin.clone()),
                (home.join("remotes/refs"), g.join("refs/remotes/origin")),
                (
                    home.join("remotes/logs"),
                    g.join("logs/refs/remotes/origin"),
                ),
                (home.join("remotes/tags"), g.join("refs/tags")),
                (home.join("objects"), g.join("objects")),
                (home.join("heads"), g.join("refs/heads/unit")),
                (home.join("logs"), g.join("logs/refs/heads/unit")),
            ];
            for (from, to) in pairs {
                words.extend(["--bind".to_owned(), text(&from), text(&to)]);
            }
            for p in [
                wt.join(".git"),
                admin.join("commondir"),
                admin.join("gitdir"),
                admin.join("config.worktree"),
                admin.join("HEAD"),
            ] {
                read_only.push((p.clone(), p));
            }
            read_only.push((g.join("objects"), home.join("base")));
            read_only.push((home.join("objects/info"), g.join("objects/info")));
        }
        read_only.extend(files.iter().map(|p| (p.clone(), p.clone())));
        for (from, to) in read_only {
            words.extend(["--ro-bind".to_owned(), text(&from), text(&to)]);
        }
        words
    }
    /// Where the words of `stage_words` begin in launch `i`, after the three flags and the view.
    fn dev(&self, i: usize) -> usize {
        let wrap = &self.wraps[i];
        assert_eq!(
            wrap[..4],
            [BWRAP, "--unshare-user", "--disable-userns", "--unshare-pid"].map(str::to_owned)
        );
        wrap.iter().position(|w| w == "--dev").unwrap()
    }
    /// The words of launch `i` (from 0) between those of `stage_words`, which end at `words`, and
    /// `--remount-ro /`: the hidden paths, after the words of the home of the launch (`--tmpfs <a>`
    /// through the last `--remount-ro <a>`, `specs/ap/run-limits.md` R5), which are left out.
    fn stage_hidden(&self, i: usize, words: usize) -> Vec<String> {
        let wrap = &self.wraps[i];
        let mut at = words;
        let mut accounts = vec![];
        while wrap[at] == "--tmpfs" && wrap[at + 2] != "--remount-ro" {
            accounts.push(wrap[at + 1].clone());
            at += 2;
        }
        let ro: Vec<String> = (accounts.iter())
            .flat_map(|a| ["--remount-ro".to_owned(), a.clone()])
            .collect();
        if !ro.is_empty() {
            let end = (at..wrap.len())
                .find(|&j| wrap[j..].starts_with(&ro))
                .unwrap();
            at = end + ro.len();
        }
        assert_eq!(wrap[wrap.len() - 7..wrap.len() - 5], ["--remount-ro", "/"]);
        wrap[at..wrap.len() - 7].to_vec()
    }
    /// The files the prompt of the verifier's stage `n` names: its description file, then the
    /// author's answer its round names (R19, R38).
    fn verifier_files(&self, n: usize) -> Vec<PathBuf> {
        let home = self.home();
        let prompt = std::fs::read_to_string(home.join(format!("{n}.verifier.prompt.md"))).unwrap();
        let mut files = vec![home.join(format!("{n}.description.md"))];
        let answer = prompt
            .lines()
            .find_map(|l| l.strip_prefix("Answer of the author: "))
            .filter(|a| *a != "none");
        files.extend(answer.map(PathBuf::from));
        files
    }
}
/// The mode bits of a path.
fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

// spec: specs/ap/unit-run.md#R38
#[test]
fn r38_every_stage_runs_under_limits_and_an_author_writes_its_worktree_and_its_own_refs() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    // The implementer replaces the name of its view's `origin/main` by a link to a file outside.
    let outside = f.t.join("outside");
    std::fs::write(&outside, "outside\n").unwrap();
    let edit = format!(
        "mkdir -p src; echo widget >> src/widgets.rs; rm -f ../remotes/refs/main; ln -s {} ../remotes/refs/main\n",
        outside.display()
    );
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "repair", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0),
        "{a}"
    );
    let home = f.home();
    let wt = f.wt();
    let reviews: Vec<String> = f.packets().into_iter().map(|(k, _)| k).collect();
    let stages = [
        ("implementer", "a1", true),
        ("verifier", "a2", false),
        ("fixer", "a1", true),
        ("verifier", "a2", false),
    ];
    assert_eq!(f.wraps.len(), 4);
    // The files the prompts name: the verifier's report for the fixer, the description (and, for
    // a second look, the author's answer) for a verifier.
    let report = f.t.join(format!("reviews/{}.md", by_round(&f)[0].0));
    for (i, (role, account, author)) in stages.into_iter().enumerate() {
        let n = i + 1;
        assert!(home.join(format!("{n}.{role}.prompt.md")).exists(), "{n}");
        let files = match role {
            "fixer" => vec![report.clone()],
            "verifier" => f.verifier_files(n),
            _ => vec![],
        };
        let want = f.stage_words(account, n, author, &files);
        let wrap = &f.wraps[i];
        let dev = f.dev(i);
        assert_eq!(wrap[dev..dev + want.len()], want[..], "{role}: {wrap:?}");
        let tail = ["--cap-drop", "ALL", "--chdir", wt.to_str().unwrap(), "--"];
        assert_eq!(wrap[wrap.len() - 5..], tail.map(str::to_owned), "{role}");
        // Only hidden paths after the named ones, and the state of `gh` never hidden from an
        // author with the host's login: its view shows it where the host has it (R16 (j)); a
        // verifier's view does not hold it (R41).
        let hidden = f.stage_hidden(i, dev + want.len());
        assert!(!hidden.iter().any(|w| w == "--bind"), "{hidden:?}");
        let gh = wrap.iter().filter(|w| w.ends_with("/.config/gh")).count();
        assert!(
            !hidden.iter().any(|w| w.ends_with("/.config/gh")),
            "{wrap:?}"
        );
        assert!(gh == 0 || (author && gh == 2), "{role}: {wrap:?}");
        // A Cargo home in the stage's scratch directory, never root's.
        let env = &f.launch_envs[i];
        let cargo: Vec<&String> = env
            .iter()
            .filter(|(k, _)| k == "CARGO_HOME")
            .map(|(_, v)| v)
            .collect();
        assert_eq!(
            cargo,
            [&format!("{}/scratch/{n}/cargo", home.display())],
            "{role}"
        );
        // The record names the limits of the request.
        let read =
            |p: PathBuf| -> Value { serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap() };
        let prompt = format!("/{n}.{role}.prompt.md");
        let rec = match author {
            true => read(home.join(format!("{n}.{role}.md.run.json"))),
            false => (reviews.iter())
                .map(|k| read(f.t.join(format!("reviews/{k}.md.run.json"))))
                .find(|r| r["prompt"]["path"].as_str().unwrap().ends_with(&prompt))
                .unwrap(),
        };
        let limits = &rec["limits"];
        let show = author.then(|| json!(["~/.config/gh"]));
        assert_eq!(limits.get("show").cloned(), show, "{role}: {rec}");
        assert_eq!(
            limits["scratch"],
            json!(format!("{}/scratch/{n}", home.display()))
        );
        assert_eq!(limits.get("over").is_some(), author, "{role}: {limits}");
        let mut read_only: Vec<Value> = match author {
            true => {
                let (g, admin) = f.git_dirs();
                vec![
                    json!(wt.join(".git")),
                    json!(admin.join("commondir")),
                    json!(admin.join("gitdir")),
                    json!(admin.join("config.worktree")),
                    json!(admin.join("HEAD")),
                    json!([g.join("objects"), home.join("base")]),
                    json!([home.join("objects/info"), g.join("objects/info")]),
                ]
            }
            false => vec![],
        };
        read_only.extend(files.iter().map(|p| json!(p)));
        assert_eq!(
            limits.get("read_only").cloned(),
            (!read_only.is_empty()).then(|| json!(read_only)),
            "{role}: {limits}"
        );
        let writable = limits["writable"].as_array().unwrap();
        assert_eq!(writable.len(), if author { 10 } else { 2 }, "{limits}");
    }
    // What the run made for the authors: the ref directories and the targets in the clone, its own
    // remote-tracking directories (mode 0700) and an empty `config.worktree`.
    let (g, admin) = f.git_dirs();
    for d in [
        "refs/heads/unit",
        "logs/refs/heads/unit",
        "refs/remotes/origin",
        "logs/refs/remotes/origin",
        "refs/tags",
    ] {
        assert!(g.join(d).is_dir(), "{d}");
    }
    for d in [
        "scratch",
        "remotes",
        "remotes/refs",
        "remotes/logs",
        "remotes/tags",
    ] {
        assert_eq!(mode(&home.join(d)), 0o700, "{d}");
    }
    let config = std::fs::symlink_metadata(admin.join("config.worktree")).unwrap();
    assert!(config.is_file() && config.len() == 0);
    // Each `ap run` removed its scratch directory.
    assert_eq!(std::fs::read_dir(home.join("scratch")).unwrap().count(), 0);
    // Before the fixer the link was replaced by the base, its target unchanged.
    let main = home.join("remotes/refs/main");
    assert!(std::fs::symlink_metadata(&main).unwrap().is_file());
    let base = f.origin(&["rev-parse", "refs/heads/main"]);
    assert_eq!(std::fs::read_to_string(&main).unwrap(), format!("{base}\n"));
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside\n");
    // A settling stage is an author's too.
    let mut f = F::new();
    f.steps(&["dirty", "settle", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let want = f.stage_words("a1", 2, true, &[]);
    let dev = f.dev(1);
    assert_eq!(
        f.wraps[1][dev..dev + want.len()],
        want[..],
        "{:?}",
        f.wraps[1]
    );
    assert!(f.launch(2).1.ends_with(CONTINUE));
}

// spec: specs/ap/unit-run.md#R38
#[test]
fn r38_a_fixer_and_a_verifier_read_the_files_their_prompts_name() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let home = f.home();
    let records = four_records(&f);
    let (key, _) = by_round(&f).remove(0);
    let report = f.t.join(format!("reviews/{key}.md"));
    // The fixer's round names the verifier's report; the second verifier's names the author's
    // answer, beside each verifier's description file.
    let fixer = std::fs::read_to_string(home.join("3.fixer.prompt.md")).unwrap();
    assert!(fixer.contains(&format!("Verifier report: {}\n", report.display())));
    let second = std::fs::read_to_string(home.join("4.verifier.prompt.md")).unwrap();
    let answer = home.join("3.fixer.md");
    assert!(second.contains(&format!("Answer of the author: {}\n", answer.display())));
    let named: [Vec<PathBuf>; 4] = [
        vec![],
        vec![home.join("2.description.md")],
        vec![report],
        vec![home.join("4.description.md"), answer],
    ];
    for (i, files) in named.iter().enumerate() {
        let read_only = records[i]["limits"]["read_only"].as_array().cloned();
        let read_only = read_only.unwrap_or_default();
        let tail = &read_only[read_only.len() - files.len()..];
        let want: Vec<Value> = files.iter().map(|p| json!(p)).collect();
        assert_eq!(tail, &want[..], "{i}: {}", records[i]["limits"]);
        // The implementer's seven (five paths and the two pairs of R38), the fixer's eight, a
        // verifier's one or two (`specs/ap/run-limits.md` R1: at most 8).
        let count = [7, 1, 8, 2][i];
        assert_eq!(read_only.len(), count, "{i}");
        // Each a read-only bind of the stage's launch.
        for p in files {
            let p = p.to_str().unwrap().to_owned();
            let bind = ["--ro-bind".to_owned(), p.clone(), p];
            assert!(
                f.wraps[i].windows(3).any(|w| w == bind),
                "{i}: {:?}",
                f.wraps[i]
            );
        }
    }
}

// spec: specs/ap/unit-run.md#R38
#[test]
fn r38_a_directory_at_the_name_of_the_views_main_is_removed_and_a_failure_starts_no_stage() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    f.set_unit(json!({"class": "contract"}));
    // A directory with a link in it where the run writes `main`: removed, the link not followed.
    let home = f.home();
    std::fs::create_dir_all(home.join("remotes/refs/main")).unwrap();
    let outside = f.t.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), "kept\n").unwrap();
    std::os::unix::fs::symlink(&outside, home.join("remotes/refs/main/link")).unwrap();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "accepted", "{a}");
    assert!(
        std::fs::symlink_metadata(home.join("remotes/refs/main"))
            .unwrap()
            .is_file()
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("kept")).unwrap(),
        "kept\n"
    );
    // A name the run cannot write: the unit stops `worktree_failed` and no stage starts.
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    std::fs::create_dir_all(f.home()).unwrap();
    std::fs::write(f.home().join("remotes"), "a file").unwrap();
    let a = f.stopped("worktree_failed");
    assert_eq!(a["stop_detail"], "remotes");
    assert_eq!(f.launches, 0);
}

// spec: specs/ap/unit-run.md#R8
#[test]
fn r8_the_worktree_names_its_own_git_directory() {
    use std::os::unix::fs::symlink;
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    let launches = f.launches;
    let (g, admin) = f.git_dirs();
    let dotgit = f.wt().join(".git");
    let kept = std::fs::read_to_string(&dotgit).unwrap();
    assert_eq!(kept, format!("gitdir: {}\n", admin.display()));
    let refused = |f: &mut F| {
        f.set_unit(json!({"state": "stopped"}));
        assert_eq!(f.stopped("worktree_failed")["stop_detail"], "git directory");
    };
    // A `.git` that is a link, though to a file of the same text.
    let copy = f.t.join("dotgit");
    std::fs::write(&copy, &kept).unwrap();
    std::fs::remove_file(&dotgit).unwrap();
    symlink(&copy, &dotgit).unwrap();
    refused(&mut f);
    std::fs::remove_file(&dotgit).unwrap();
    // A `.git` that names another directory: the clone's own, and a copy of the worktree's
    // administrative directory under another repository.
    std::fs::write(&dotgit, format!("gitdir: {}\n", g.display())).unwrap();
    refused(&mut f);
    let other = f.t.join("other.git/worktrees/wt");
    std::fs::create_dir_all(&other).unwrap();
    for name in ["gitdir", "commondir", "HEAD"] {
        std::fs::copy(admin.join(name), other.join(name)).unwrap();
    }
    std::fs::write(&dotgit, format!("gitdir: {}\n", other.display())).unwrap();
    refused(&mut f);
    std::fs::write(&dotgit, &kept).unwrap();
    // A `commondir` that names another directory.
    std::fs::write(admin.join("commondir"), "../../..\n").unwrap();
    refused(&mut f);
    std::fs::write(admin.join("commondir"), "../..\n").unwrap();
    assert_eq!(f.launches, launches, "no stage started");
    // Restored, the worktree is used again.
    f.set_unit(json!({"state": "stopped"}));
    f.stopped("repair_refused");
}

// spec: specs/ap/unit-run.md#R39
#[test]
fn r39_every_git_call_of_the_driver_runs_no_hook_and_enters_no_submodule() {
    // A run with an update that merges and pushes, and one whose update conflicts.
    let mut f = F::new();
    f.steps(&["implementmain", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let mut g = F::new();
    g.steps(&["implementclash"]);
    g.stopped("merge_conflict");
    let mut seen = BTreeSet::new();
    for f in [&f, &g] {
        for (program, args, _) in &f.calls {
            let words: &[String] = match program.as_str() {
                "git" => args,
                // The update's merge and `ap run`'s reads of an implementer's worktree.
                "env" => &args[args.iter().position(|a| a == "git").unwrap() + 1..],
                _ => continue,
            };
            // `check-ref-format` reads no repository.
            if words[0] == "check-ref-format" {
                continue;
            }
            let at = words.iter().position(|w| w == "-C").unwrap() + 2;
            let command = &words[at..];
            // The page's reads of the clone (`ls-tree`, `cat-file`, its `rev-parse` of
            // `origin/main`; `render.rs`) are not the driver's and run no hook.
            let page = command == ["rev-parse", "--verify", "origin/main^{commit}"];
            if page || ["ls-tree", "cat-file"].contains(&command[0].as_str()) {
                continue;
            }
            assert!(command.len() > 4 && command[..4] == SAFE, "{words:?}");
            let word = command[4].as_str();
            let reads_worktree = word == "status"
                || (word == "diff" && command.iter().any(|w| w == "--diff-filter=U"));
            if reads_worktree {
                assert!(
                    command.contains(&"--ignore-submodules=all".to_owned()),
                    "{words:?}"
                );
            }
            seen.insert(word.to_owned());
        }
    }
    for word in [
        "fetch",
        "status",
        "rev-parse",
        "worktree",
        "merge",
        "push",
        "diff",
        "merge-base",
        "branch",
    ] {
        assert!(seen.contains(word), "{word}: {seen:?}");
    }
    // A diff between two commits keeps its options.
    let between = f
        .calls
        .iter()
        .find(|c| c.0 == "git" && c.1.iter().any(|w| w == "diff") && c.1.iter().any(|w| w == "-z"));
    let between = &between.unwrap().1;
    assert!(
        between.contains(&"--ignore-submodules=none".to_owned()),
        "{between:?}"
    );
}

/// A program at `<t>/bin/mark-<name>` that leaves the file `<t>/marks/<name>` when the run runs it,
/// and nothing when a fake stage does (which in a real run would run in its own view).
fn marker(f: &F, name: &str, body: &str) -> String {
    let marks = f.t.join("marks");
    std::fs::create_dir_all(&marks).unwrap();
    let path = f.t.join(format!("bin/mark-{name}"));
    let text = format!(
        "#!/bin/sh\n[ -n \"$AP_FAKE_STAGE\" ] || : > '{}/{name}'\n{body}\n",
        marks.display()
    );
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}
/// The clone with hooks, the stage's edit with a committed submodule whose own configuration names
/// a filter, a `core.fsmonitor` line in the worktree's `config.worktree`, and `main` moved by one
/// commit that sets `moved` (R39).
fn planted(f: &F, moved: &str) {
    git(
        &f.t.join("clone"),
        &["config", "extensions.worktreeConfig", "true"],
    );
    let hooks = f.t.join("clone/.git/hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for hook in [
        "post-merge",
        "pre-push",
        "post-checkout",
        "reference-transaction",
    ] {
        let program = marker(f, hook, "cat > /dev/null 2>&1; exit 0");
        std::fs::copy(&program, hooks.join(hook)).unwrap();
    }
    let filter = marker(f, "filter", "cat");
    let fsmonitor = marker(f, "fsmonitor", "exit 1");
    let edit = format!(
        r#"set -e
mkdir -p src; echo "widget" >> src/widgets.rs
git init -q src/sub
( cd src/sub && printf 'a\n' > f && printf 'f filter=mark\n' > .gitattributes \
  && git config filter.mark.clean '{filter}' && git add -A \
  && git -c user.name=Invented -c user.email=invented@example.invalid commit -qm sub && printf 'a\n' > f )
printf '[core]\n\tfsmonitor = {fsmonitor}\n' >> "$(git rev-parse --git-path config.worktree)"
git fetch -q origin main; base=$(git rev-parse FETCH_HEAD); idx=$(mktemp -u)
GIT_INDEX_FILE=$idx git read-tree "$base"
blob=$(printf 'main\n' | git hash-object -w --stdin)
GIT_INDEX_FILE=$idx git update-index --add --cacheinfo "100644,$blob,{moved}"
tree=$(GIT_INDEX_FILE=$idx git write-tree); rm -f "$idx"
c=$(git -c user.name=Invented -c user.email=invented@example.invalid commit-tree "$tree" -p "$base" -m "main moved")
git push -q origin "$c:refs/heads/main"
"#
    );
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
}
fn marks(f: &F) -> Vec<String> {
    let entries = std::fs::read_dir(f.t.join("marks")).unwrap().flatten();
    entries
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

// spec: specs/ap/unit-run.md#R39
// spec: specs/ap/unit-run.md#R32
#[test]
fn r39_with_the_real_git_no_hook_fsmonitor_or_filter_of_a_stage_runs_in_the_drivers_calls() {
    // The update merges and pushes, the checks run, the unit is merged and cleaned up.
    let mut f = F::new();
    planted(&f, "docs/other.md");
    f.steps(&["edit", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(a["updates"], 1, "{a}");
    assert!(f.merges().1 == 1 && f.checks_since(0) >= 1);
    assert_eq!(marks(&f), Vec::<String>::new());
    // What the stage left was there: a submodule merged into `main`, the fsmonitor line.
    let sub = f.origin(&["ls-tree", "refs/heads/main", "src/sub"]);
    assert!(sub.starts_with("160000 commit "), "{sub}");
    assert!(
        std::fs::read_to_string(f.git_dirs().1.join("config.worktree"))
            .unwrap()
            .contains("fsmonitor")
    );
    // Git refuses to remove a worktree with a committed submodule.
    assert_eq!(a["cleanup"]["worktree"], "worktree_kept", "{a}");
    // The update conflicts: the merge, the conflicting paths, the abort.
    let mut f = F::new();
    planted(&f, "src/widgets.rs");
    f.steps(&["edit"]);
    let a = f.stopped("merge_conflict");
    assert!(
        a["stop_detail"]
            .as_str()
            .unwrap()
            .contains("src/widgets.rs"),
        "{a}"
    );
    assert_eq!(marks(&f), Vec::<String>::new());
}

// spec: specs/ap/run-limits.md#R12
// spec: specs/ap/unit-run.md#R16
#[test]
fn r12_a_check_on_the_head_runs_in_its_view_and_without_units_as_on_the_base() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let wt = f.wt().to_str().unwrap().to_owned();
    let dotgit = format!("{wt}/.git");
    let run = f
        .calls
        .iter()
        .find(|c| c.0 == "systemd-run")
        .unwrap()
        .1
        .clone();
    let at = run.iter().position(|a| a == BWRAP).unwrap();
    assert_eq!(run[..16][13..], ["--", "sh", "-c"].map(str::to_owned));
    assert_eq!(
        run[19..23],
        ["env", "-i", "-C", wt.as_str()].map(str::to_owned)
    );
    assert!(run[at - 1].starts_with("AP_HEAD=") && run[at - 2].starts_with("AP_BASE="));
    assert_eq!(
        run[at..at + 7],
        [
            BWRAP,
            "--unshare-user",
            "--disable-userns",
            "--unshare-pid",
            "--unshare-net",
            "--tmpfs",
            "/tmp",
        ]
        .map(str::to_owned),
        "{run:?}"
    );
    let end = at + run[at..].iter().position(|a| a == "--").unwrap();
    let check_bwrap = &run[at..=end];
    // Allow-list root: NEVER `--ro-bind / /`, and never binds host secret paths.
    assert!(
        !check_bwrap.windows(3).any(|w| w == ["--ro-bind", "/", "/"]),
        "{check_bwrap:?}"
    );
    for secret in [
        "/.ssh",
        "/.claude",
        "/.gemini",
        "/.gnupg",
        "/.google_authenticator",
        "/etc/agent-platform/credentials",
        "/private",
    ] {
        assert!(
            !check_bwrap
                .windows(3)
                .any(|w| (w[0] == "--ro-bind" || w[0] == "--bind") && w[1].ends_with(secret)),
            "secret {secret} must not be bound in R12 check view: {check_bwrap:?}"
        );
    }
    assert!(
        check_bwrap
            .windows(3)
            .any(|w| w == ["--bind", wt.as_str(), wt.as_str()]),
        "{check_bwrap:?}"
    );
    assert!(
        check_bwrap
            .windows(3)
            .any(|w| w == ["--ro-bind", dotgit.as_str(), dotgit.as_str()]),
        "{check_bwrap:?}"
    );
    assert_eq!(
        run[end - 6..=end],
        [
            "--remount-ro",
            "/",
            "--cap-drop",
            "ALL",
            "--chdir",
            &wt,
            "--"
        ]
        .map(str::to_owned)
    );
    assert_eq!(
        run[end + 1..],
        [
            "timeout",
            "-k",
            "10",
            "300",
            "bash",
            "-c",
            "test -f src/widgets.rs"
        ]
        .map(str::to_owned)
    );
    assert_eq!(f.check_wraps[0], run[at..=end]);
    // Without units: the plain `sh` call of the base, no view.
    let mut f = F::new();
    f.no_units_after = Some(1);
    f.steps(&["implement", "accept"]);
    let a = f.stopped("stage_refused");
    let wt = f.wt().to_str().unwrap().to_owned();
    assert!(
        a["stop_detail"]
            .as_str()
            .unwrap()
            .contains("systemd_absent"),
        "{a}"
    );
    let sh = &f.calls.iter().find(|c| c.0 == "sh").unwrap().1;
    assert!(!sh.contains(&BWRAP.to_owned()), "{sh:?}");
    assert_eq!(sh.len(), 19, "{sh:?}");
    assert_eq!(
        sh[4..8],
        ["env", "-i", "-C", wt.as_str()].map(str::to_owned)
    );
    assert_eq!(
        sh[12..18],
        ["timeout", "-k", "10", "300", "bash", "-c"].map(str::to_owned)
    );
    assert!(f.check_wraps.is_empty());
}

// spec: specs/ap/unit-run.md#R7
// spec: specs/ap/unit-run.md#R32
#[test]
fn r7_the_scratch_directories_go_after_the_leftovers_and_r32_the_scratch_and_remotes_go() {
    use std::os::unix::fs::symlink;
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["local", "settle", "accept"]);
    f.die_at_launch = Some(1);
    assert_eq!(f.refusal().status, 3);
    let record = f.home().join("1.implementer.md.run.json");
    f.cut(&record);
    // What a killed `ap run` leaves: its scratch directory, with a link out of it; and a stray file.
    let scratch = f.home().join("scratch");
    let outside = f.t.join("outside");
    std::fs::create_dir_all(scratch.join("1/tmp")).unwrap();
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("kept"), "kept\n").unwrap();
    symlink(&outside, scratch.join("1/tmp/out")).unwrap();
    std::fs::write(scratch.join("stray"), "s").unwrap();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "accepted", "{a}");
    assert!(!scratch.join("1").exists() && !scratch.join("stray").exists());
    assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    assert_eq!(
        std::fs::read_to_string(outside.join("kept")).unwrap(),
        "kept\n"
    );
    // The record of the killed stage still says `running`; its run is closed in the store.
    assert_eq!(f.record("1.implementer.md.run.json")["state"], "running");
    assert_eq!(f.objects[&k("run", "run-1")]["state"], "killed");
    assert!(f.home().join("remotes/refs/main").is_file());
    // The cleanup of a merged unit removes both directories.
    f.set_unit(json!({"state": "merged"}));
    let (a, _) = f.ok();
    assert_eq!(a["cleanup"]["worktree"], "removed", "{a}");
    assert!(!scratch.exists() && !f.home().join("remotes").exists());
    assert!(f.home().join("1.implementer.md.run.json").exists());
    // Links at both names are not followed, by the leftovers nor by the cleanup.
    symlink(&outside, &scratch).unwrap();
    symlink(&outside, f.home().join("remotes")).unwrap();
    f.ok();
    assert_eq!(
        std::fs::read_to_string(outside.join("kept")).unwrap(),
        "kept\n"
    );
    assert!(std::fs::symlink_metadata(&scratch).unwrap().is_symlink());
}

// ---- A link a stage left in the worktree's Git directory or at the unit's ref (R40) ------------

/// The file a test's link points at, outside the worktree and the Git directory: `name` under the
/// test's directory, holding one line.
fn target(f: &F, name: &str) -> PathBuf {
    let path = f.t.join(format!("outside-{name}"));
    std::fs::write(&path, format!("{name} kept\n")).unwrap();
    path
}
/// `link` made a link to `to`, whatever stood there.
fn link_to(link: &Path, to: &Path) {
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(link);
    std::os::unix::fs::symlink(to, link).unwrap();
}
/// A contract unit accepted, its worktree in place, `main` moved and reopened: the next call updates the branch.
fn accepted_and_moved() -> F {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    f.push_from_elsewhere("main", "src/main-moved.rs");
    f.set_unit(json!({"state": "running"}));
    f
}
/// The calls of `git` and `env` made after the `from`-th whose words hold `word` exactly.
fn calls_with(f: &F, from: usize, word: &str) -> usize {
    let words = |c: &&(String, Vec<String>, Value)| c.1.iter().any(|a| a == word);
    let git_or_env = |c: &&(String, Vec<String>, Value)| c.0 == "git" || c.0 == "env";
    f.calls[from..]
        .iter()
        .filter(git_or_env)
        .filter(words)
        .count()
}
fn detail(a: &Value) -> Value {
    serde_json::from_str(a["stop_detail"].as_str().unwrap()).unwrap()
}
fn text(p: &Path) -> String {
    p.to_str().unwrap().to_owned()
}

// spec: specs/ap/unit-run.md#R40
#[test]
fn r40_a_link_at_the_reflog_of_head_stops_the_update_before_its_merge() {
    let mut f = accepted_and_moved();
    let (_, admin) = f.git_dirs();
    let outside = target(&f, "head");
    link_to(&admin.join("logs/HEAD"), &outside);
    let from = f.calls.len();
    let a = f.stopped("git_dir_link");
    assert_eq!(
        detail(&a),
        json!({"paths": [text(&admin.join("logs/HEAD"))], "count": 1}),
        "{a}"
    );
    assert_eq!(a["updates"], 0);
    assert_eq!(calls_with(&f, from, "merge"), 0);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "head kept\n");
    // The stop repeats while the link stays.
    f.set_unit(json!({"state": "stopped"}));
    f.stopped("git_dir_link");
    assert_eq!(calls_with(&f, from, "merge"), 0);
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "head kept\n");
}

// spec: specs/ap/unit-run.md#R40
#[test]
fn r40_two_links_are_named_in_the_order_of_their_bytes() {
    let mut f = accepted_and_moved();
    let (g, admin) = f.git_dirs();
    let (merge_msg, reflog) = (target(&f, "msg"), target(&f, "reflog"));
    link_to(&admin.join("MERGE_MSG"), &merge_msg);
    let branch_log = g.join("logs/refs/heads/unit/widgets-list");
    assert!(branch_log.is_file(), "the branch has a reflog");
    link_to(&branch_log, &reflog);
    let from = f.calls.len();
    let a = f.stopped("git_dir_link");
    assert_eq!(
        detail(&a),
        json!({"paths": [text(&branch_log), text(&admin.join("MERGE_MSG"))], "count": 2}),
        "{a}"
    );
    assert_eq!(calls_with(&f, from, "merge"), 0);
    assert_eq!(std::fs::read_to_string(&merge_msg).unwrap(), "msg kept\n");
    assert_eq!(std::fs::read_to_string(&reflog).unwrap(), "reflog kept\n");
}

// spec: specs/ap/unit-run.md#R40
#[test]
fn r40_a_link_at_the_reflog_of_the_branch_stops_before_the_worktree_is_made() {
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (g, _) = f.git_dirs();
    let outside = target(&f, "branch");
    let branch_log = g.join("logs/refs/heads/unit/widgets-list");
    link_to(&branch_log, &outside);
    let a = f.stopped("git_dir_link");
    assert_eq!(
        detail(&a),
        json!({"paths": [text(&branch_log)], "count": 1}),
        "{a}"
    );
    assert_eq!(calls_with(&f, 0, "add"), 0, "no `git worktree add`");
    assert!(!f.wt().exists());
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "branch kept\n");
    // Without a link the Git directory is asked for once, immediately before the add.
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    f.ok();
    let add = f
        .calls
        .iter()
        .position(|c| {
            c.0 == "git" && c.1.iter().any(|w| w == "add") && c.1.contains(&"worktree".into())
        })
        .unwrap();
    let before = &f.calls[add - 1];
    let clone = f.p("clone");
    let words = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    let at = before.1.iter().position(|w| w == "-C").unwrap();
    assert_eq!(before.0, "git");
    assert_eq!(before.1[at + 1], clone, "{:?}", before.1);
    assert_eq!(before.1[at + 2..at + 6], SAFE, "{:?}", before.1);
    assert_eq!(before.1[at + 6..], words, "{:?}", before.1);
    let asked = f.calls[..add]
        .iter()
        .filter(|c| c.1.iter().any(|w| w == "--git-common-dir"))
        .count();
    assert_eq!(asked, 1);
}

// spec: specs/ap/unit-run.md#R40
// spec: specs/ap/unit-run.md#R32
#[test]
fn r40_the_cleanup_keeps_a_worktree_whose_git_directory_holds_a_link() {
    for state in ["merged", "dropped"] {
        let mut f = F::new();
        f.steps(&["implement", "repair", "nothing"]);
        f.stopped("repair_refused");
        let (_, admin) = f.git_dirs();
        let (dir, file) = (f.t.join("outside-dir"), f.t.join("outside-dir/inner"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, "inner kept\n").unwrap();
        let link = admin.join("a-link");
        link_to(&link, &dir);
        f.set_unit(json!({"state": state}));
        let from = f.calls.len();
        let (a, status) = f.ok();
        assert_eq!(status, 0, "{a}");
        assert_eq!(a["cleanup"]["worktree"], "worktree_kept", "{state}: {a}");
        assert_eq!(
            a["cleanup"]["worktree_reason"],
            format!("link in the git directory: {}", link.display()),
            "{a}"
        );
        assert_eq!(
            calls_with(&f, from, "remove"),
            0,
            "no `git worktree remove`"
        );
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read_link(&link).unwrap(), dir);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "inner kept\n");
        assert!(f.wt().join(".git").is_file());
    }
}

// spec: specs/ap/unit-run.md#R40
#[test]
fn r40_a_link_at_the_ref_of_the_branch_is_not_followed() {
    let mut f = accepted_and_moved();
    let (g, _) = f.git_dirs();
    let main = git(&f.t.join("clone"), &["rev-parse", "refs/heads/main"]);
    let reference = g.join("refs/heads/unit/widgets-list");
    std::fs::remove_file(&reference).unwrap();
    std::os::unix::fs::symlink("refs/heads/main", &reference).unwrap();
    let from = f.calls.len();
    let a = f.stopped("git_dir_link");
    assert_eq!(
        detail(&a),
        json!({"paths": [text(&reference)], "count": 1}),
        "{a}"
    );
    assert_eq!(calls_with(&f, from, "merge"), 0);
    assert_eq!(
        git(&f.t.join("clone"), &["rev-parse", "refs/heads/main"]),
        main
    );
}

// spec: specs/ap/unit-run.md#R40
// spec: specs/ap/unit-run.md#R32
#[test]
fn r40_a_git_directory_of_more_than_ten_thousand_entries_is_unreadable_and_no_link() {
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    let (_, admin) = f.git_dirs();
    let many = admin.join("many");
    std::fs::create_dir_all(&many).unwrap();
    for n in 0..10_001 {
        std::fs::File::create(many.join(format!("e{n}"))).unwrap();
    }
    let unreadable = format!("git directory unreadable: {}", admin.display());
    f.set_unit(json!({"state": "stopped"}));
    let a = f.stopped("worktree_failed");
    assert_eq!(a["stop_detail"], unreadable.as_str(), "{a}");
    // The bound comes before a link, which would answer `git_dir_link` after a whole walk.
    let outside = target(&f, "bound");
    link_to(&admin.join("logs/HEAD"), &outside);
    f.set_unit(json!({"state": "stopped"}));
    let a = f.stopped("worktree_failed");
    assert_eq!(a["stop_detail"], unreadable.as_str(), "{a}");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "bound kept\n");
    // The cleanup of a merged unit keeps the worktree with the same reason.
    f.set_unit(json!({"state": "merged"}));
    let from = f.calls.len();
    let (a, _) = f.ok();
    assert_eq!(a["cleanup"]["worktree"], "worktree_kept", "{a}");
    assert_eq!(a["cleanup"]["worktree_reason"], unreadable.as_str(), "{a}");
    assert_eq!(calls_with(&f, from, "remove"), 0);
    // Exactly the bound is read: 10,000 entries below the Git directory pass.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    let (_, admin) = f.git_dirs();
    let before = walk_count(&admin);
    let many = admin.join("many");
    std::fs::create_dir_all(&many).unwrap();
    for n in 0..(10_000 - before - 1) {
        std::fs::File::create(many.join(format!("e{n}"))).unwrap();
    }
    assert_eq!(walk_count(&admin), 10_000);
    f.set_unit(json!({"state": "stopped"}));
    f.stopped("repair_refused");
}
/// The entries below `dir`, every level.
fn walk_count(dir: &Path) -> usize {
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        n += 1;
        if e.file_type().unwrap().is_dir() {
            n += walk_count(&e.path());
        }
    }
    n
}

// spec: specs/ap/unit-run.md#R40
#[test]
fn r40_the_path_of_a_link_is_written_with_the_replacement_character_for_a_byte_that_is_no_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    let (_, admin) = f.git_dirs();
    let outside = target(&f, "ff");
    let name = std::ffi::OsStr::from_bytes(b"bad\xff");
    link_to(&admin.join(name), &outside);
    f.set_unit(json!({"state": "stopped"}));
    let a = f.stopped("git_dir_link");
    assert_eq!(
        detail(&a),
        json!({"paths": [format!("{}/bad\u{FFFD}", admin.display())], "count": 1}),
        "{a}"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "ff kept\n");
}

// ---- The credential of a stage, the description, the comment, the status as the Lead's App -----

/// Every regular file under `dir`, read; no link followed.
fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = vec![];
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            if m.is_dir() {
                todo.push(p);
            } else if m.is_file() {
                let bytes = std::fs::read(&p).unwrap();
                out.push((p, bytes));
            }
        }
    }
    out
}
/// No byte of `secret` in the answer, a call of `ont` (an action's body, a read), a file under the
/// units directory (prompts, records, answers, the credential and description files) or the reviews.
fn nowhere(f: &F, a: &Value, secret: &str) {
    assert!(!a.to_string().contains(secret), "{a}");
    for c in f.calls.iter().filter(|c| c.0 == "ont") {
        let words = c.1.join(" ") + &c.2.to_string();
        assert!(!words.contains(secret), "{secret} in {c:?}");
    }
    for dir in [f.t.join("units"), f.t.join("reviews")] {
        for (p, bytes) in files(&dir) {
            let found = bytes.windows(secret.len()).any(|w| w == secret.as_bytes());
            assert!(!found, "{secret} in {}", p.display());
        }
    }
}
/// The value of `name` in the environment of launch `i` (from 0).
fn env_of(f: &F, i: usize, name: &str) -> Option<String> {
    let env = &f.launch_envs[i];
    env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}
/// The reviews of kind `packet` by their round (two may start in one second).
fn by_round(f: &F) -> Vec<(String, Value)> {
    let mut list = f.packets();
    list.sort_by_key(|(_, r)| r["round"].as_u64());
    list
}
/// The records of the stages 1 to 4 of `implement, repair, fix, accept`, in order.
fn four_records(f: &F) -> Vec<Value> {
    let read =
        |p: PathBuf| -> Value { serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap() };
    let reviews: Vec<Value> = (by_round(f).into_iter())
        .map(|(k, _)| read(f.t.join(format!("reviews/{k}.md.run.json"))))
        .collect();
    vec![
        read(f.home().join("1.implementer.md.run.json")),
        reviews[0].clone(),
        read(f.home().join("3.fixer.md.run.json")),
        reviews[1].clone(),
    ]
}
/// Base64url without padding, decoded.
fn unb64url(t: &str) -> Vec<u8> {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let (mut bits, mut n, mut out) = (0u32, 0, vec![]);
    for c in t.bytes() {
        let v = A
            .iter()
            .position(|a| *a == c)
            .unwrap_or_else(|| panic!("{t}")) as u32;
        (bits, n) = ((bits << 6) | v, n + 6);
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    out
}
/// The words of the status call of before (R42): no header.
fn status_words(head: &str, state: &str, description: &str) -> Vec<String> {
    [
        "api",
        "--method",
        "POST",
        &format!("repos/invented/widgets/statuses/{head}"),
        "-f",
        &format!("state={state}"),
        "-f",
        "context=lead-review",
        "-f",
        &format!("description={description}"),
    ]
    .map(str::to_owned)
    .to_vec()
}
/// The status calls of `gh`, by their words.
fn status_calls(f: &F) -> Vec<Vec<String>> {
    let posts = f.calls.iter().filter(|c| c.0 == "gh");
    let posts = posts.filter(|c| c.1.iter().any(|w| w.contains("/statuses/")));
    posts.map(|c| c.1.clone()).collect()
}

// spec: specs/ap/unit-run.md#R41
// spec: specs/ap/unit-run.md#R3
#[test]
fn r41_a_policy_without_the_leads_app_is_refused_before_anything() {
    let units = |f: &F, g: Option<Value>| {
        let mut u = json!({"directory": f.p("units")});
        if let Some(g) = g {
            u["github"] = g;
        }
        json!({"units": u})
    };
    let tokens = json!({"invented/widgets": "/invented/widgets.token"});
    for g in [None, Some(json!({})), Some(json!({"stage_tokens": tokens}))] {
        let mut f = F::new();
        f.policy(units(&f, g.clone()));
        let e = f.refusal();
        assert_eq!(code(&e), ("github_not_mapped", "lead_app", 2), "{g:?}");
        assert!(
            f.actions().is_empty() && !f.t.join("units").exists(),
            "{g:?}"
        );
        assert_eq!(f.launches, 0);
    }
    // Each malformed member, named by the reader of `units` (R3), before the check of R41.
    let app = json!({"id": 1, "key": "/invented/app.pem"});
    let many: serde_json::Map<String, Value> = (0..33)
        .map(|i| (format!("invented/r{i}"), json!("/invented/t")))
        .collect();
    let lead = "units.github.lead_app";
    let st = "units.github.stage_tokens";
    for (g, member) in [
        (json!([]), "units.github"),
        (json!({"other": 1}), "units.github.other"),
        (json!({"lead_app": {"id": 0, "key": "/k"}}), lead),
        (
            json!({"lead_app": {"id": 4_294_967_296_u64, "key": "/k"}}),
            lead,
        ),
        (json!({"lead_app": {"id": -1, "key": "/k"}}), lead),
        (json!({"lead_app": {"id": 1.5, "key": "/k"}}), lead),
        (json!({"lead_app": {"id": "1", "key": "/k"}}), lead),
        (json!({"lead_app": {"id": 1}}), lead),
        (json!({"lead_app": {"key": "/k"}}), lead),
        (json!({"lead_app": {"id": 1, "key": "relative"}}), lead),
        (json!({"lead_app": {"id": 1, "key": "/a b"}}), lead),
        (
            json!({"lead_app": {"id": 1, "key": "/k", "other": 1}}),
            lead,
        ),
        (json!({"lead_app": [1, "/k"]}), lead),
        (json!({"lead_app": app, "stage_tokens": {}}), st),
        (json!({"lead_app": app, "stage_tokens": many}), st),
        (json!({"lead_app": app, "stage_tokens": []}), st),
        (
            json!({"lead_app": app, "stage_tokens": {"widgets": "/t"}}),
            st,
        ),
        (
            json!({"lead_app": app, "stage_tokens": {"invented/..": "/t"}}),
            st,
        ),
        (
            json!({"lead_app": app, "stage_tokens": {"in vented/w": "/t"}}),
            st,
        ),
        (
            json!({"lead_app": app, "stage_tokens": {"invented/widgets": "t"}}),
            st,
        ),
        (
            json!({"lead_app": app, "stage_tokens": {"invented/widgets": 1}}),
            st,
        ),
    ] {
        let mut f = F::new();
        f.policy(units(&f, Some(g.clone())));
        let e = f.refusal();
        assert_eq!(code(&e), ("policy_invalid", "policy", 2), "{g}");
        let detail = e.detail.as_str().unwrap();
        assert!(detail.starts_with(member), "{g}: {detail}");
        assert!(f.actions().is_empty() && !f.t.join("units").exists(), "{g}");
    }
    // The bounds themselves pass: the largest id, 32 repositories; no file the member names opened.
    let mut f = F::new();
    let mut tokens: serde_json::Map<String, Value> = (0..31)
        .map(|i| (format!("invented/r{i}"), json!("/invented/absent/t")))
        .collect();
    tokens.insert("in-vented/w.x_y".into(), json!("/invented/absent/u"));
    let g = json!({"lead_app": {"id": 4_294_967_295_u64, "key": "/invented/absent/app.pem"},
        "stage_tokens": tokens});
    f.policy(units(&f, Some(g)));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
}

// spec: specs/ap/unit-run.md#R41
// spec: specs/ap/unit-run.md#R38
// spec: specs/ap/unit-run.md#R25
// spec: specs/ap/unit-run.md#R42
#[test]
fn r41_an_author_of_a_repository_without_a_stage_token_keeps_the_hosts_login() {
    for other in [false, true] {
        let mut f = F::new();
        if other {
            let tokens = json!({"invented/other": f.p("secrets/other.token")});
            let units = json!({"directory": f.p("units"), "github": f.github(Some(tokens))});
            f.policy(json!({"units": units}));
        }
        f.steps(&["implement", "repair", "fix", "accept"]);
        let (a, _) = f.ok();
        assert_eq!(a["state"], "merged", "{a}");
        let want = json!([
            {"stage": 1, "role": "implementer", "credential": "host"},
            {"stage": 3, "role": "fixer", "credential": "host"}
        ]);
        assert_eq!(a["credentials"], want, "{a}");
        let records = four_records(&f);
        for (i, author) in [true, false, true, false].into_iter().enumerate() {
            let n = i + 1;
            assert_eq!(env_of(&f, i, "GH_TOKEN"), None, "{n}");
            let file = f.home().join(format!("{n}.credential"));
            match author {
                true => {
                    assert_eq!(std::fs::read_to_string(&file).unwrap(), "host\n");
                    assert_eq!(mode(&file), 0o600);
                }
                false => assert!(!file.exists(), "{n}"),
            }
            let show = author.then(|| json!(["~/.config/gh"]));
            assert_eq!(records[i]["limits"].get("show").cloned(), show, "{n}");
        }
        // Decision (4): `ap unit run` posts no `lead-review` status (the train posts it).
        assert!(status_calls(&f).is_empty());
        assert!(f.status_tokens.is_empty());
        assert!(!f.calls.iter().any(|c| c.0 == "sh" && c.1[1] == SIGN));
    }
}

// spec: specs/ap/unit-run.md#R41
// spec: specs/ap/unit-run.md#R38
// spec: specs/ap/unit-run.md#R25
#[test]
fn r41_a_stage_token_reaches_each_author_stage_alone_and_is_read_anew() {
    let mut f = F::new();
    let (first, second) = (
        "github_pat_InventedStageToken01",
        "github_pat_InventedStageToken02",
    );
    // A final carriage return and line feed are dropped.
    let path = f.token(&format!("{first}\r\n"));
    // The implementer's stage replaces the token: the fixer reads the new one.
    let edit =
        format!("mkdir -p src; echo widget >> src/widgets.rs; printf '%s\\n' {second} > {path}\n");
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "repair", "fix", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let want = json!([
        {"stage": 1, "role": "implementer", "credential": "token"},
        {"stage": 3, "role": "fixer", "credential": "token"}
    ]);
    assert_eq!(a["credentials"], want, "{a}");
    let tokens = [Some(first), None, Some(second), None];
    let records = four_records(&f);
    for (i, token) in tokens.into_iter().enumerate() {
        let n = i + 1;
        assert_eq!(env_of(&f, i, "GH_TOKEN").as_deref(), token, "{n}");
        // No stage with a token, and no verifier, is shown the state of `gh`.
        assert!(records[i]["limits"].get("show").is_none(), "{n}");
        assert!(records[i]["limits"]["scratch"].is_string(), "{n}");
        let file = f.home().join(format!("{n}.credential"));
        match token {
            Some(_) => assert_eq!(std::fs::read_to_string(&file).unwrap(), "token\n"),
            None => assert!(!file.exists(), "{n}"),
        }
    }
    // The verifier's view: no `GH_TOKEN`, and the Cargo home still there.
    assert!(env_of(&f, 1, "CARGO_HOME").is_some());
    nowhere(&f, &a, first);
    nowhere(&f, &a, second);
    // A settling stage is an author's: it gets the token too.
    let mut f = F::new();
    let token = "github_pat_InventedStageToken03";
    f.token(token);
    f.steps(&["dirty", "settle", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    assert_eq!(
        [0, 1, 2].map(|i| env_of(&f, i, "GH_TOKEN")),
        [Some(token.into()), Some(token.into()), None]
    );
    let want = json!([
        {"stage": 1, "role": "implementer", "credential": "token"},
        {"stage": 2, "role": "implementer", "credential": "token"}
    ]);
    assert_eq!(a["credentials"], want, "{a}");
    nowhere(&f, &a, token);
}

// spec: specs/ap/unit-run.md#R41
// spec: specs/ap/unit-run.md#R22
#[test]
fn r41_a_stage_token_that_cannot_be_read_or_has_another_form_stops_before_any_launch() {
    let long = format!("github_pat_{}", "a".repeat(256));
    let cases: [(Option<&str>, &str); 7] = [
        (None, "read"),
        (Some("gho_InventedLogin1\n"), "form"),
        (Some(""), "form"),
        (Some("\n"), "form"),
        (Some("github_pat_InventedA\ngithub_pat_InventedB\n"), "form"),
        (Some("github_pat_Invented-Dash"), "form"),
        (Some(&long), "form"),
    ];
    for (text, reason) in cases {
        let mut f = F::new();
        let path = f.token(text.unwrap_or_default());
        if text.is_none() {
            std::fs::remove_file(&path).unwrap();
        }
        f.steps(&["implement", "accept"]);
        let a = f.stopped("stage_token_unreadable");
        let detail = json!({"reason": reason}).to_string();
        assert_eq!(a["stop_detail"], detail, "{text:?}");
        assert_eq!(f.unit()["stop_detail"], detail);
        assert_eq!(f.launches, 0, "{text:?}");
        assert!(!f.home().join("1.credential").exists());
        assert!(a.get("credentials").is_none(), "{a}");
        if let Some(t) = text.map(str::trim_end).filter(|t| !t.is_empty()) {
            nowhere(&f, &a, t.lines().next().unwrap());
        }
    }
}

// spec: specs/ap/unit-run.md#R42
// spec: specs/ap/unit-run.md#R42
// spec: specs/ap/unit-run.md#R31
#[test]
fn r42_the_status_is_posted_as_the_leads_app_with_a_fresh_installation_token() {
    // Decision (4): `ap unit run` itself posts NO `lead-review` status (the merge train posts it).
    let mut f = F::new();
    let token = "github_pat_InventedStageToken04";
    f.token(token);
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    assert!(f.statuses.is_empty());
    assert!(
        !f.calls
            .iter()
            .any(|c| c.0 == "sh" && c.1.get(1).map(String::as_str) == Some(SIGN))
    );

    // `review::post` (used by `ap unit reject` here and by the merge train) signs as the Lead's
    // App with a fresh installation token.
    let mut f = F::new();
    f.token(token);
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    let head = a["head"].as_str().unwrap().to_owned();
    let wall = SystemTime::now();
    f.wall = Some(wall);
    let r = json!({"request_id": "rj-app-steps", "reason": "Read the diff."});
    let rej = f.decide("reject", "lead-1", r).unwrap();
    assert_eq!(rej["lead_review"], "failure", "{rej}");
    let w = wall.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let at = f.first(|c| c.0 == "sh" && c.1[1] == SIGN).unwrap();
    let calls = &f.calls[at..at + 4];
    // (b) The signature: the fixed script, the input and the key's path as arguments, no input.
    let b = &calls[0];
    assert_eq!(b.1.len(), 5, "{b:?}");
    assert_eq!(b.1[..3], ["-c", SIGN, "sh"].map(str::to_owned));
    assert_eq!(b.1[4], f.p("secrets/app.pem"));
    assert!(b.2.is_null());
    // (a) The signing input: the header and the claims, base64url without padding.
    let input = &b.1[3];
    let (header, claims) = input.split_once('.').unwrap();
    assert_eq!(unb64url(header), br#"{"alg":"RS256","typ":"JWT"}"#);
    let want = format!(r#"{{"iat":{},"exp":{},"iss":"{APP_ID}"}}"#, w - 60, w + 540);
    assert_eq!(String::from_utf8(unb64url(claims)).unwrap(), want);
    assert!(!input.contains(['=', '+', '/']), "{input}");
    // (c) The installation lookup via fd-3 curl with AP_APP_JWT in env (zero JWT in argv).
    let c = &calls[1];
    assert_eq!(c.0, "sh");
    assert_eq!(c.1.len(), 4, "{c:?}");
    assert_eq!(c.1[0], "-c");
    assert!(c.1[1].contains("exec 3<<EOF") && c.1[1].contains("-K /dev/fd/3"));
    assert!(!c.1[1].contains("--data-binary"));
    assert_eq!(c.1[2], "sh");
    assert_eq!(
        c.1[3],
        "https://api.github.com/repos/invented/widgets/installation"
    );
    assert!(c.2.is_null());
    let c_env = f
        .env_calls
        .iter()
        .find(|e| {
            e.0 == "sh"
                && e.1.get(3).map(String::as_str)
                    == Some("https://api.github.com/repos/invented/widgets/installation")
        })
        .unwrap();
    let jwt = c_env
        .3
        .iter()
        .find(|(k, _)| k == "AP_APP_JWT")
        .map(|(_, v)| v.as_str())
        .unwrap();
    let (signed, signature) = jwt.rsplit_once('.').unwrap();
    assert_eq!(
        (signed, unb64url(signature).as_slice()),
        (input.as_str(), SIGNATURE)
    );
    // (d) The installation token mint via fd-3 curl with AP_APP_JWT in env and JSON body on stdin.
    let d = &calls[2];
    assert_eq!(d.0, "sh");
    assert_eq!(d.1.len(), 4, "{d:?}");
    assert_eq!(d.1[0], "-c");
    assert!(
        d.1[1].contains("exec 3<<EOF")
            && d.1[1].contains("-K /dev/fd/3")
            && d.1[1].contains("--data-binary @-")
    );
    assert_eq!(d.1[2], "sh");
    assert_eq!(
        d.1[3],
        format!("https://api.github.com/app/installations/{INSTALLATION}/access_tokens")
    );
    assert_eq!(
        d.2,
        json!({"repositories": ["widgets"], "permissions": {"statuses": "write"}})
    );
    let d_env = f
        .env_calls
        .iter()
        .find(|e| e.0 == "sh" && e.1.get(3).map(String::as_str) == Some(d.1[3].as_str()))
        .unwrap();
    assert_eq!(d_env.3, vec![("AP_APP_JWT".to_owned(), jwt.to_owned())]);
    // (e) The status call of before, with GH_TOKEN in call_env and zero `-H` token in argv.
    let words = status_words(&head, "failure", "rejected by the Lead");
    assert_eq!((calls[3].0.as_str(), &calls[3].1), ("gh", &words));
    assert_eq!(f.status_tokens, [Some(INSTALLATION_TOKEN.to_owned())]);
    // Zero JWT or installation token bytes in ANY process argv or stdin input.
    let in_argv_or_input = |t: &str| {
        f.calls
            .iter()
            .filter(|c| c.1.iter().any(|w| w.contains(t)) || c.2.to_string().contains(t))
            .count()
    };
    assert_eq!(
        (in_argv_or_input(jwt), in_argv_or_input(INSTALLATION_TOKEN)),
        (0, 0)
    );
    for secret in [jwt, INSTALLATION_TOKEN, token, signature] {
        nowhere(&f, &rej, secret);
    }
    // A failure at each step: `not_posted`, nothing called after it.
    let steps = [
        ("openssl", "sh"),
        ("openssl-missing", "sh"),
        ("installation", "/installation"),
        ("installation-missing", "/installation"),
        ("access_tokens", "/access_tokens"),
        ("access_tokens-missing", "/access_tokens"),
        ("status", "/statuses/"),
    ];
    for (step, call) in steps {
        let mut f = F::new();
        f.token(token);
        f.set_unit(json!({"class": "contract"}));
        f.steps(&["implement", "accept"]);
        let _ = f.ok();
        f.gh_says = LEAKY;
        f.app_fails = Some(step);
        let r = json!({"request_id": format!("rj-{step}"), "reason": "Read."});
        let rej = f.decide("reject", "lead-1", r).unwrap();
        assert_eq!(rej["lead_review"], "not_posted", "{step}: {rej}");
        assert!(f.statuses.is_empty(), "{step}");
        let failed = f.calls.iter().rposition(|c| match call {
            "sh" => c.0 == "sh" && c.1[1] == SIGN,
            "/statuses/" => c.0 == "gh" && c.1.iter().any(|w| w.contains(call)),
            _ => c.0 == "sh" && c.1.iter().any(|w| w.contains(call)),
        });
        let failed = failed.unwrap_or_else(|| panic!("{step}"));
        let later = f.calls[failed + 1..].iter();
        assert!(
            !later.clone().any(|c| c.0 == "gh" || c.0 == "sh"),
            "{step}: {:?}",
            later.collect::<Vec<_>>()
        );
        nowhere(&f, &rej, token);
    }
}

// spec: specs/ap/unit-run.md#R42
// spec: specs/ap/unit-run.md#R34
#[test]
fn r42_reject_posts_as_the_app_where_a_stage_token_exists_and_else_as_before() {
    let accepted = |tokens: bool| {
        let mut f = F::new();
        if tokens {
            let stage_tok = format!("github_pat_{}", "s".repeat(25));
            f.token(&stage_tok);
        }
        f.set_unit(json!({"class": "contract"}));
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        assert_eq!(a["waits_for"], "approve", "{a}");
        (f, a["head"].as_str().unwrap().to_owned())
    };
    let reject = |f: &mut F, id: &str| {
        let r = json!({"request_id": id, "reason": "The list shows a widget twice."});
        f.decide("reject", "lead-1", r).unwrap()["lead_review"].clone()
    };
    // As the App (lead_app takes priority over stage_tokens): signature, fd-3 curl installation +
    // access_tokens with AP_APP_JWT in env, status POST with GH_TOKEN in env and zero -H in argv.
    let (mut f, head) = accepted(true);
    assert!(status_calls(&f).is_empty());
    assert_eq!(reject(&mut f, "rj-app"), "failure");
    let words = status_words(&head, "failure", "rejected by the Lead");
    assert_eq!(status_calls(&f), [words]);
    assert_eq!(f.status_tokens, [Some(INSTALLATION_TOKEN.to_owned())]);
    assert_eq!(
        f.calls
            .iter()
            .filter(|c| c.0 == "sh" && c.1[1] == SIGN)
            .count(),
        1
    );
    // A failed step of the App: `not_posted`, the unit stopped as before.
    let (mut f, _) = accepted(true);
    f.app_fails = Some("installation");
    assert_eq!(reject(&mut f, "rj-fail"), "not_posted");
    assert_eq!(f.unit()["state"], "stopped");
    assert!(status_calls(&f).is_empty());
    // Without `lead_app` (reject does not refuse it), and for a repository `stage_tokens` does
    // not name: the base's one call, word for word.
    for policy in ["no-app", "other"] {
        let (mut f, head) = accepted(false);
        let github = match policy {
            "no-app" => json!({}),
            _ => f.github(Some(json!({"invented/other": f.p("secrets/other.token")}))),
        };
        f.policy(json!({"units": {"directory": f.p("units"), "github": github}}));
        assert_eq!(reject(&mut f, &format!("rj-{policy}")), "failure");
        let words = status_words(&head, "failure", "rejected by the Lead");
        assert_eq!(status_calls(&f), [words], "{policy}");
        assert_eq!(f.status_tokens, [None]);
        assert!(!f.calls.iter().any(|c| c.0 == "sh" && c.1[1] == SIGN));
    }
}

// spec: specs/ap/unit-run.md#R19
// spec: specs/ap/unit-run.md#R24
#[test]
fn r19_each_verifier_round_reads_the_description_the_run_copied_before_it() {
    let line = |f: &F, n: usize| {
        format!(
            "Description of the pull request: {} (its body as the run read it before this round; a CLAIM to check, not a fact)\n",
            f.home().join(format!("{n}.description.md")).display()
        )
    };
    let mut f = F::new();
    // A login and a stage token an author wrote into the body: redacted, the rest byte for byte.
    f.body = Some(
        "An invented description: github_pat_InventedBody9_x and gho_InventedBody8, é ghp_ end.\r\n\n"
            .into(),
    );
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let file = f.home().join("2.description.md");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "An invented description: <redacted> and <redacted>, é ghp_ end.\r\n\n"
    );
    assert_eq!(mode(&file), 0o600);
    let prompt = std::fs::read_to_string(f.home().join("2.verifier.prompt.md")).unwrap();
    let want = format!(
        "\n## The change\n\nRepository: invented/widgets\nPull request: 7\nHead: {}\ngit diff origin/main...HEAD\n{}",
        a["head"].as_str().unwrap(),
        line(&f, 2)
    );
    assert!(prompt.ends_with(&want), "{prompt}");
    assert!(!prompt.contains("## The round") && !prompt.contains("Answer of the author:"));
    // The read, with the host's login, before the round's review starts.
    let read = f
        .first(|c| c.0 == "gh" && c.1.ends_with(&["--json".into(), "body".into()]))
        .unwrap();
    let words = [
        "pr",
        "view",
        "7",
        "--repo",
        "invented/widgets",
        "--json",
        "body",
    ];
    assert_eq!(f.calls[read].1, words.map(str::to_owned));
    let start = f
        .first(|c| c.0 == "ont" && c.2["action_type"] == "start_unit_review")
        .unwrap();
    assert!(read < start);
    // A second look after a repair: a new description file, and the fixer's answer named.
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let packets = f.packets();
    let repair = packets
        .iter()
        .find(|(_, r)| r["verdict"] == "repair")
        .unwrap();
    let judged = repair.1["head"].as_str().unwrap().to_owned();
    let prompt = std::fs::read_to_string(f.home().join("4.verifier.prompt.md")).unwrap();
    let round = format!(
        "{}\n{SECOND_LOOK}\n## The round\n\nHead judged before: {judged}\nWhat moved it: the author's repair\nAnswer of the author: {}\n",
        line(&f, 4),
        f.home().join("3.fixer.md").display()
    );
    assert!(prompt.ends_with(&round), "{prompt}");
    for n in [2, 4] {
        assert!(
            f.home().join(format!("{n}.description.md")).is_file(),
            "{n}"
        );
    }
    let reads = f.calls.iter().filter(|c| c.1.ends_with(&["body".into()]));
    assert_eq!(reads.count(), 2);
    // A second look after an update alone: no answer of the author.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "acceptmain", "accept"]);
    f.ok();
    f.set_unit(json!({"state": "running"}));
    f.ok();
    let (_, prompt) = f.launch(3);
    assert!(prompt.contains("## The round"), "{prompt}");
    assert!(
        prompt.contains("What moved it: a merge of origin/main\n"),
        "{prompt}"
    );
    assert!(!prompt.contains("Answer of the author:"), "{prompt}");
    assert!(
        prompt.contains("Description of the pull request: "),
        "{prompt}"
    );
    // A read that fails, and an answer without `body`: no review started, no verifier launched.
    for broken in ["fails", "absent"] {
        let mut f = F::new();
        f.gh_says = LEAKY;
        match broken {
            "fails" => f.body_fails = true,
            _ => f.body = None,
        }
        f.steps(&["implement", "accept"]);
        let a = f.stopped("github_unreadable");
        let d: Value = serde_json::from_str(a["stop_detail"].as_str().unwrap()).unwrap();
        assert_eq!(d["call"], "pr view", "{broken}: {d}");
        if broken == "fails" {
            redacted(d["reply"].as_str().unwrap());
        }
        let validated = f.first(|c| c.0 == "ont" && c.2["action_type"] == "start_unit_review");
        assert!(validated.is_none(), "{broken}");
        assert!(f.packets().is_empty() && f.launches == 1, "{broken}");
        assert!(!f.home().join("2.description.md").exists());
    }
}

// spec: specs/ap/unit-run.md#R43
// spec: specs/ap/unit-run.md#R23
#[test]
fn r43_the_report_of_each_closed_round_is_posted_as_one_comment() {
    let comment = |f: &F, key: &str| -> Vec<String> {
        let report = f.p(&format!("reviews/{key}.md"));
        let words = [
            "pr",
            "comment",
            "7",
            "--repo",
            "invented/widgets",
            "--body-file",
        ];
        let mut w = words.map(str::to_owned).to_vec();
        w.push(report);
        w
    };
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let packets = by_round(&f);
    let want: Vec<Vec<String>> = packets.iter().map(|(k, _)| comment(&f, k)).collect();
    assert_eq!(f.comments, want);
    // Each after its round closed, before the next stage.
    for (k, _) in &packets {
        let closed = f
            .first(|c| {
                c.0 == "ont"
                    && c.2["action_type"] == "close_unit_review"
                    && c.2["parameters"]["review"]["native_key"] == k.as_str()
            })
            .unwrap();
        let posted = f.first(|c| c.0 == "gh" && c.1 == comment(&f, k)).unwrap();
        assert!(closed < posted, "{k}");
    }
    // An abandoned review: no comment.
    let mut f = F::new();
    f.steps(&["implement", "noform", "noform"]);
    f.stopped("verifier_failed");
    assert!(f.comments.is_empty());
    // A carried accept: the one verifier round's comment alone.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "acceptoutside"]);
    f.ok();
    f.set_unit(json!({"state": "running"}));
    let (a, _) = f.ok();
    assert!(a["carried"].is_object(), "{a}");
    let judged: Vec<String> = (f.packets().into_iter())
        .filter(|(_, r)| r["carried_from"].is_null())
        .map(|(k, _)| k)
        .collect();
    assert_eq!(judged.len(), 1);
    assert_eq!(f.comments, [comment(&f, &judged[0])]);
    // A comment that fails changes nothing: no stop, no second call, no member of the answer.
    let mut f = F::new();
    f.comment_fails = true;
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.comments.len(), 1);
    assert!(
        a.get("detail").is_none() && a.get("refused").is_none(),
        "{a}"
    );
}

// spec: specs/ap/unit-run.md#R44
#[test]
fn r44_a_line_of_a_token_form_stops_the_unit_before_its_verifier_and_an_admission_takes_it() {
    // The token is built at run time, so that no line of this file holds the form.
    let token = format!("{}{}_{}", "gh", "p", "aB3dE5".repeat(6));
    let edit = format!("mkdir docs; printf '%s\\n' '{token}' > docs/fixture.txt");
    let mut f = F::new();
    let (a, status) = f.edit("plain", json!(["docs/**"]), &[], &edit);
    assert_eq!((a["state"].as_str(), status), (Some("stopped"), 3), "{a}");
    assert_eq!(a["stop_cause"], "secret_in_diff", "{a}");
    assert_eq!(
        detail(&a),
        json!({"lines": [{"path": "docs/fixture.txt", "line": 1, "form": "github_token"}], "count": 1}),
        "{a}"
    );
    for piece in token.as_bytes().windows(8) {
        let piece = std::str::from_utf8(piece).unwrap();
        assert!(!a.to_string().contains(piece), "{piece}");
    }
    assert!(f.packets().is_empty());
    assert_eq!(f.merges(), (0, 0));
    // The same edit with the admission of that path and that line's digest is merged.
    let digest = format!("{:x}", Sha256::digest(token.as_bytes()));
    let mut f = F::new();
    f.set_unit(json!({"notes": format!("Admitted line: docs/fixture.txt {digest}")}));
    let (a, status) = f.edit("plain", json!(["docs/**"]), &[], &edit);
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
}

// ---- A look on the PC (specs/ap/unit-run.md R45) ----------------------------------------------

/// The policy with `hosts.pc.stages`, and a `tailscale` that never answers: a look that asks for the
/// PC runs here with `pc_unreachable`, so its record's `host_reason` shows the request had `host`.
fn pc_world(f: &mut F, capacity: Option<Value>) {
    f.policy(
        json!({"hosts": {"pc": {"ssh": "u@pc-1", "work": f.p("pcchecks"), "busy_load": 0.5,
        "stages": {"ssh": "stage@pc-1", "work": f.p("pcwork")}}}}),
    );
    let stand_in = f.t.join("bin/tailscale");
    std::fs::write(&stand_in, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();
    forks::settled();
    let path = format!(
        "{}:{}",
        f.p("bin"),
        std::env::var("PATH").unwrap_or_default()
    );
    f.env.retain(|(k, _)| k != "PATH");
    f.env.push(("PATH".into(), path));
    f.capacity = capacity;
}
fn capacity_of(pc_free: bool, local_load_x100: u64) -> Value {
    json!({"hosts": [
        {"host": "local", "machine": "vps", "cpus": 2, "load_x100": local_load_x100, "available_mb": 1000, "free": true},
        {"host": "pc", "machine": "desk", "cpus": 8, "load_x100": 10, "available_mb": 9000, "free": pc_free}],
        "machines": [], "accounts": [], "can_start": if pc_free { json!(["desk"]) } else { json!([]) }})
}
fn look_records(f: &F) -> Vec<Value> {
    let mut packets = f.packets();
    packets.sort_by_key(|(_, v)| v["round"].as_u64());
    packets
        .iter()
        .map(|(key, _)| {
            serde_json::from_slice(
                &std::fs::read(f.p(&format!("reviews/{key}.md.run.json"))).unwrap(),
            )
            .unwrap()
        })
        .collect()
}

// spec: specs/ap/unit-run.md#R45
#[test]
fn r45_a_look_asks_for_the_pc_while_this_host_is_idle() {
    let mut f = F::new();
    // This host idle (0.00 on 2 CPUs) and drive's old probe of the PC answering busy: the look asks
    // all the same, and `ap run`'s placement (run.md R58) keeps it here as the PC does not answer.
    pc_world(&mut f, Some(capacity_of(false, 0)));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let records = look_records(&f);
    assert_eq!(
        records[0]["host_reason"], "pc_unreachable",
        "{}",
        records[0]
    );
    let wanted = f.home().join("2.description.md");
    assert_eq!(
        records[0]["limits"]["read_only"],
        json!([wanted.to_str().unwrap()])
    );
    // No store `capacity` and no `tailscale ssh` of drive's own.
    assert_eq!(f.capacity_calls, 0);
}

// spec: specs/ap/unit-run.md#R45
#[test]
fn r45_no_stages_or_a_large_file_gives_no_host_and_an_agy_verifier_asks_as_claudes_does() {
    let run = |f: &mut F, case: &str, asks: bool| {
        // This host loaded and the old probe answering free: only the request's own admission
        // (`ap run`'s, run.md R78 and R79) decides whether the look asks for the PC.
        f.capacity = Some(capacity_of(true, 400));
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        assert_eq!(a["state"], "merged", "{case} {a}");
        let look = &look_records(f)[0];
        match asks {
            true => assert_eq!(look["host_reason"], "pc_unreachable", "{case} {look}"),
            false => assert!(look.get("host").is_none(), "{case}"),
        }
    };
    // (i) `hosts.pc` without `stages`.
    let mut f = F::new();
    f.policy(
        json!({"hosts": {"pc": {"ssh": "u@pc-1", "work": f.p("pcchecks"), "busy_load": 0.5}}}),
    );
    forks::settled();
    run(&mut f, "no stages", false);
    // (ii) A verifier of runtime `agy` asks as a Claude one does (run.md R79); its implementer,
    // of the same runtime, is no look and never asks.
    let mut f = F::new();
    pc_world(&mut f, None);
    let file = f.t.join("policy.json");
    let read = |p: &std::path::Path| -> Value {
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    };
    let hosts = read(&file)["hosts"].clone();
    f.agy_tiers();
    let mut policy = read(&file);
    policy["hosts"] = hosts;
    std::fs::write(&file, policy.to_string()).unwrap();
    run(&mut f, "agy", true);
    // (iii) A description file over 1 MiB.
    let mut f = F::new();
    pc_world(&mut f, None);
    f.body = Some("x".repeat((1 << 20) + 1));
    run(&mut f, "large file", false);
}

// spec: specs/ap/unit-run.md#R67
// spec: specs/ap/unit-run.md#R45
/// A look whose questions name, in a backticked span, a command the PC does not serve (`ap` with a verb
/// but `check`, `ont`, `gh`, `herdr`, `systemctl`, `journalctl`, `sqlite3`, `psql`) does not ask for the PC:
/// its record says `local`, `command_not_on_pc` and the command. Questions that name only `ap check`,
/// `git`, `cargo` or reads, and a unit without questions, are placed as before. Every look gets
/// `AP_CHECK_MAX_SECONDS` 540.
#[test]
fn verifier_naming_an_ap_verb_stays_here() {
    let long = format!("Run `ont {}` now.", "é".repeat(150));
    let cut = format!("ont {}", "é".repeat(98));
    let cases: [(&str, Option<&str>); 11] = [
        (
            "1. Run:\n```\ngh pr view 3\nont render runs_of_unit\n```\n",
            Some("gh pr view 3"),
        ),
        (&long, Some(&cut)),
        (
            "Run `ap unit page k --for verifier` and read it.",
            Some("ap unit page k --for verifier"),
        ),
        (
            "Does `ap check /w -- cargo test` pass?\nThen `ont render runs_of_unit`.",
            Some("ont render runs_of_unit"),
        ),
        ("Ask `gh pr view 3` for the body.", Some("gh pr view 3")),
        (
            "`git log` and `systemctl status ap`.",
            Some("systemctl status ap"),
        ),
        ("Use `psql -c x`.", Some("psql -c x")),
        (
            "Run `ap check /w -- cargo test --locked -p ap` and read `crates/ap/src/run.rs`.",
            None,
        ),
        (
            "`git diff` and `cargo test --locked -p ap`; the word ont and gh without ticks.",
            None,
        ),
        ("`ap` alone, and `ap  check /w`.", None),
        ("", None),
    ];
    for (questions, command) in cases {
        let mut f = F::new();
        pc_world(&mut f, None);
        f.set_unit(json!({"verifier_questions": questions}));
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        assert_eq!(a["state"], "merged", "{questions} {a}");
        let look = &look_records(&f)[0];
        match command {
            Some(command) => assert_eq!(
                (&look["host"], &look["host_reason"], &look["host_command"]),
                (
                    &json!("local"),
                    &json!("command_not_on_pc"),
                    &json!(command)
                ),
                "{questions} {look}"
            ),
            // Placed as before: it asked, and `ap run` kept it here as the PC does not answer.
            None => assert_eq!(look["host_reason"], "pc_unreachable", "{questions} {look}"),
        }
        assert_eq!(
            env_of(&f, 1, "AP_CHECK_MAX_SECONDS").as_deref(),
            Some("540"),
            "{questions}"
        );
        // An author's stage has no cap.
        assert_eq!(env_of(&f, 0, "AP_CHECK_MAX_SECONDS"), None, "{questions}");
    }
}

// spec: specs/ap/unit-run.md#R45
#[test]
fn r45_a_second_look_after_one_on_the_pc_starts_a_fresh_session() {
    let two_calls = |f: &mut F, pc: bool| {
        f.set_unit(json!({"class": "contract"}));
        f.steps(&["implement", "acceptmain", "accept"]);
        f.ok();
        if pc {
            // The earlier look ran on the PC: its record says so (its session lives there).
            for e in std::fs::read_dir(f.t.join("reviews")).unwrap().flatten() {
                if e.file_name().to_string_lossy().ends_with(".run.json") {
                    let mut record: Value =
                        serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
                    assert_eq!(record["host"], "local", "{record}");
                    record["host"] = json!("pc");
                    std::fs::write(e.path(), record.to_string()).unwrap();
                }
            }
        }
        f.set_unit(json!({"state": "running"}));
        f.ok();
    };
    // Baseline: the earlier look ran here, so the second look resumes its session.
    let mut f = F::new();
    pc_world(&mut f, None);
    two_calls(&mut f, false);
    let (_, prompt) = f.launch(3);
    assert!(prompt.contains("## The round"), "{prompt}");
    assert!(!look_records(&f)[1]["resumes"].is_null());
    // On the PC the second look starts a fresh session as a first round does, placed by the rule.
    let mut f = F::new();
    pc_world(&mut f, None);
    two_calls(&mut f, true);
    let (_, prompt) = f.launch(3);
    assert!(!prompt.contains("## The round"), "{prompt}");
    let records = look_records(&f);
    assert!(records[1]["resumes"].is_null(), "{}", records[1]);
    assert_eq!(records[1]["host_reason"], "pc_unreachable");
    assert_eq!(f.capacity_calls, 0);
}

// ---- Authors on the PC (specs/ap/unit-run.md R59) -------------------------------------------------

/// A PC that answers (run.md R58 to R60, R84): the ping, a probe of a ready PC, a fetch of the proxy's
/// lines that fails (null, run.md R60), and the patch the last launch left. A launch does the next
/// line of `pcfake/steps`: `change` and `nothing` work in a copy of the worktree and leave the binary
/// diff against `HEAD` as the patch, answering `pcfake/answer.<k>` or an invented report; `accept` and
/// `repair` answer a verdict on the worktree's head; `acceptclash` and `repairmain` first move `main`
/// on the origin by one commit that sets `src/widgets.rs` (a conflict with the branch) or
/// `src/other.rs` (none); any other line loses the connection.
const PC_ANSWERS: &str = r#"#!/bin/bash
st=@T@/pcfake
n=$(( $(cat "$st/count" 2>/dev/null || echo 0) + 1 )); echo $n > "$st/count"
printf '%s\n' "$*" > "$st/args.$n"
[ "$1" = ping ] && exit 0
[ "$1" = ssh ] || exit 1
text=$3
case $text in
  *ap-stage-probe*)
    printf '8 0.10 9000000\nprograms yes yes yes\negress ap-egress ready 3.12.0\nconfig /home/stage/.claude\nexpires 99999999999999\nstages 0\nhead -\n'
    exit 0 ;;
  *ap-stage-fetch*) exit 1 ;;
  *ap-stage-patch*)
    if [ -e "$st/patch" ]; then printf 'patch %s\n' "$(wc -c < "$st/patch")"; cat "$st/patch"; rm -f "$st/patch"; else echo none; fi
    exit 0 ;;
esac
cat > /dev/null
k=$(( $(cat "$st/launches" 2>/dev/null || echo 0) + 1 )); echo $k > "$st/launches"
act=$(sed -n "${k}p" "$st/steps")
sid=$(printf '%s\n' "$text" | grep -oE -- "--session-id'? '?[0-9a-f-]{36}" | grep -oE '[0-9a-f-]{36}$' | head -n 1)
wt=$(cat "$st/wt")
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
mainmove() {
  o=@T@/origin.git; base=$(git --git-dir="$o" rev-parse refs/heads/main); idx=$(mktemp -u)
  GIT_INDEX_FILE=$idx git --git-dir="$o" read-tree "$base"
  blob=$(printf '%s\n' "$2" | git --git-dir="$o" hash-object -w --stdin)
  GIT_INDEX_FILE=$idx git --git-dir="$o" update-index --add --cacheinfo "100644,$blob,$1"
  tree=$(GIT_INDEX_FILE=$idx git --git-dir="$o" write-tree); rm -f "$idx"
  c=$(git --git-dir="$o" -c user.name=Invented -c user.email=invented@example.invalid commit-tree "$tree" -p "$base" -m "main moved $k")
  git --git-dir="$o" update-ref refs/heads/main "$c"
}
answer() {
  printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"true"}}]},"session_id":"%s"}\n' "$sid"
  python3 -I -c 'import json,sys; print(json.dumps({"type":"result","subtype":"success","is_error":False,"num_turns":1,"result":sys.argv[1],"session_id":sys.argv[2],"usage":{"input_tokens":1,"output_tokens":1},"permission_denials":[]}))' "$1" "$sid"
}
case $act in
  change | nothing)
    d=$(mktemp -d); cp -a "$wt/." "$d/"; rm -f "$d/.git"
    if [ "$act" = change ]; then mkdir -p "$d/src"; echo "pc $k" >> "$d/src/widgets.rs"; echo "new $k" > "$d/src/pc$k.rs"; fi
    g=$(git -C "$wt" rev-parse --absolute-git-dir); idx=$(mktemp -u)
    ( cd "$d" && export GIT_DIR=$g GIT_WORK_TREE=$d GIT_INDEX_FILE=$idx && git read-tree HEAD && git add -A && git diff --cached --binary --full-index --no-renames ) > "$st/patch.new"
    mv "$st/patch.new" "$st/patch"; rm -rf "$d" "$idx"
    answer "$(cat "$st/answer.$k" 2>/dev/null || printf 'Plan: the widget list, as it ended.\nDepartures: none')" ;;
  accept | repair) answer "$(printf 'Verdict: %s\n%s\nAn invented report.' "$act" "$(git -C "$wt" rev-parse HEAD)")" ;;
  acceptclash) mainmove src/widgets.rs "main's widget $k"; answer "$(printf 'Verdict: accept\n%s\nAn invented report.' "$(git -C "$wt" rev-parse HEAD)")" ;;
  repairmain) mainmove src/other.rs "other $k"; answer "$(printf 'Verdict: repair\n%s\nAn invented report.' "$(git -C "$wt" rev-parse HEAD)")" ;;
  *) echo 'connection to pc-1 lost' >&2; exit 255 ;;
esac
"#;

/// The clone's `origin` in the form of the hosting service, as `ap run` sends a worktree to the PC
/// only from such a clone (`specs/ap/check.md` R2): an `ssh` stand-in serves it from `origin.git`.
const SSH: &str = r#"#!/bin/sh
for last; do :; done
case $last in
  git-upload-pack*) exec git-upload-pack "@ORIGIN@" ;;
  git-receive-pack*) exec git-receive-pack "@ORIGIN@" ;;
esac
exit 1
"#;

/// The policy with `hosts.pc.stages` and the PC of `PC_ANSWERS` doing `steps`, one per launch there.
fn pc_answers(f: &mut F, steps: &[&str]) {
    let ssh = f.t.join("bin/ssh-origin");
    std::fs::write(&ssh, SSH.replace("@ORIGIN@", &f.p("origin.git"))).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let clone = f.t.join("clone");
    git(
        &clone,
        &["config", "core.sshCommand", ssh.to_str().unwrap()],
    );
    let url = "ssh://git@github.com/invented/widgets.git";
    git(&clone, &["remote", "set-url", "origin", url]);
    f.policy(
        json!({"hosts": {"pc": {"ssh": "u@pc-1", "work": f.p("pcchecks"), "busy_load": 0.5,
        "stages": {"ssh": "stage@pc-1", "work": f.p("pcwork")}}}}),
    );
    let st = f.t.join("pcfake");
    std::fs::create_dir_all(&st).unwrap();
    std::fs::write(st.join("wt"), f.wt().to_str().unwrap()).unwrap();
    std::fs::write(st.join("steps"), steps.join("\n") + "\n").unwrap();
    let stand_in = f.t.join("bin/tailscale");
    std::fs::write(&stand_in, PC_ANSWERS.replace("@T@", f.t.to_str().unwrap())).unwrap();
    std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();
    forks::settled();
    let path = format!(
        "{}:{}",
        f.p("bin"),
        std::env::var("PATH").unwrap_or_default()
    );
    f.env.retain(|(k, _)| k != "PATH");
    f.env.push(("PATH".into(), path));
}
/// The author records of the unit's directory by `<n>`: `(n, role, record)`.
fn author_records(f: &F) -> Vec<(u64, String, Value)> {
    let mut list = vec![];
    for e in std::fs::read_dir(f.home()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((n, rest)) = name.split_once('.') else {
            continue;
        };
        let role = rest.strip_suffix(".md.run.json");
        if let (Ok(n), Some(role @ ("implementer" | "fixer"))) = (n.parse::<u64>(), role) {
            let rec: Value = serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
            list.push((n, role.to_owned(), rec));
        }
    }
    list.sort_by_key(|(n, _, _)| *n);
    list
}
/// The commits of the unit's branch on the origin after `base`, oldest first: author, committer,
/// subject.
fn branch_commits(f: &F, base: &str) -> Vec<String> {
    let range = format!("{base}..refs/heads/unit/{KEY}");
    let log = f.origin(&["log", "--reverse", "--format=%an|%cn|%s", &range]);
    log.lines().map(str::to_owned).collect()
}

// spec: specs/ap/unit-run.md#R59
#[test]
fn r59_an_implementer_on_the_pc_gives_one_commit_a_push_and_a_draft_pull_request_by_the_run() {
    let mut f = F::new();
    pc_answers(&mut f, &["change", "accept"]);
    let answer = "Plan: an invented plan, as it ended.\nChoices: none.\nDepartures: none";
    std::fs::write(f.t.join("pcfake/answer.1"), answer).unwrap();
    let base = f.origin(&["rev-parse", "refs/heads/main"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    // The implementer ran on the PC and its patch was applied here (run.md R63, R84).
    let authors = author_records(&f);
    let (n, role, rec) = &authors[0];
    assert_eq!((authors.len(), role.as_str()), (1, "implementer"));
    assert_eq!(rec["host"], "pc", "{rec}");
    assert_eq!(rec["host_reason"], Value::Null, "{rec}");
    assert_eq!(rec["patch"]["files"], 2, "{rec}");
    // It held no credential, no write right and no push right: scratch and read-only files only.
    let credential = std::fs::read_to_string(f.home().join(format!("{n}.credential"))).unwrap();
    assert_eq!(credential, "none\n");
    assert!(
        a["credentials"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["credential"] == "none")
    );
    let limits = rec["limits"].as_object().unwrap();
    assert!(
        limits.keys().all(|k| k == "scratch" || k == "read_only"),
        "{limits:?}"
    );
    // Its frame tells it to change files only, its final message being the description.
    let prompt =
        std::fs::read_to_string(f.home().join(format!("{n}.implementer.prompt.md"))).unwrap();
    assert!(prompt.contains("Do not commit") && prompt.contains("Departures: none"));
    // No CLI ran here: every launch was the PC's.
    assert!(!f.t.join("bin/calls.log").exists());
    // ONE commit, made by the run with the author's name, pushed as the branch's head.
    let commits = branch_commits(&f, &base);
    assert_eq!(commits.len(), 1, "{commits:?}");
    assert!(
        commits[0].starts_with("implementer opus|ap unit run|The invented widget list"),
        "{commits:?}"
    );
    let shown = f.origin(&[
        "show",
        "--name-only",
        "--format=",
        &format!("refs/heads/unit/{KEY}"),
    ]);
    assert!(
        shown.contains("src/widgets.rs") && shown.contains("src/pc1.rs"),
        "{shown}"
    );
    // The draft pull request, opened by the run with the author's final message as its body.
    assert_eq!(f.creates.len(), 1);
    let (words, body) = &f.creates[0];
    for w in [
        "--draft",
        "--repo",
        "invented/widgets",
        "--base",
        "main",
        &format!("unit/{KEY}"),
    ] {
        assert!(words.iter().any(|x| x == w), "{w} {words:?}");
    }
    assert_eq!(body.trim_end(), answer);
}

// spec: specs/ap/unit-run.md#R59
#[test]
fn r59_a_fixer_of_an_author_on_the_pc_starts_fresh_with_the_report_inline() {
    let mut f = F::new();
    pc_answers(&mut f, &["change", "repair", "change", "accept"]);
    let base = f.origin(&["rev-parse", "refs/heads/main"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let authors = author_records(&f);
    let roles: Vec<&str> = authors.iter().map(|(_, r, _)| r.as_str()).collect();
    assert_eq!(roles, ["implementer", "fixer"]);
    let (n, _, fixer) = &authors[1];
    // A fresh session (never the resume of the PC's), placed on the PC, its patch applied here.
    assert!(fixer["resumes"].is_null(), "{fixer}");
    assert_eq!(fixer["host"], "pc", "{fixer}");
    assert_eq!(fixer["patch"]["files"], 2, "{fixer}");
    let prompt = std::fs::read_to_string(f.home().join(format!("{n}.fixer.prompt.md"))).unwrap();
    assert!(prompt.contains("its session is not resumed"), "{prompt}");
    assert!(prompt.contains("## The report, written here"), "{prompt}");
    assert!(prompt.contains("Verdict: repair") && prompt.contains("An invented report."));
    assert!(prompt.contains("Do not commit"));
    // The fixer's work: one more commit by the run, pushed to the open pull request.
    let commits = branch_commits(&f, &base);
    assert_eq!(commits.len(), 2, "{commits:?}");
    assert!(
        commits[1].starts_with("fixer opus|ap unit run|Repair: "),
        "{commits:?}"
    );
    assert_eq!(f.creates.len(), 1);
    assert_eq!(a["repairs"], 1, "{a}");
}

// spec: specs/ap/unit-run.md#R59
#[test]
fn r59_an_author_that_asked_and_ran_here_runs_once_more_without_host_as_today() {
    // The implementer's launch on the PC is lost; R62's launch here, its worktree read-only on the
    // real host, changes nothing (the fake step `nothing`). The run publishes nothing of it and runs
    // the round once more without `host`: that author commits, pushes and opens its pull request.
    let mut f = F::new();
    pc_answers(&mut f, &["lost", "accept"]);
    f.steps(&["nothing", "implement"]);
    let base = f.origin(&["rev-parse", "refs/heads/main"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let authors = author_records(&f);
    let roles: Vec<&str> = authors.iter().map(|(_, r, _)| r.as_str()).collect();
    assert_eq!(roles, ["implementer", "implementer"]);
    let (first, _, asked) = &authors[0];
    assert_eq!(
        (
            &asked["host"],
            &asked["host_reason"],
            &asked["patch_reason"]
        ),
        (&json!("local"), &json!("pc_lost"), &json!("launch")),
        "{asked}"
    );
    let (second, _, again) = &authors[1];
    assert!(again.get("host").is_none(), "{again}");
    assert!(again["resumes"].is_null(), "{again}");
    let read = |n: &u64, name: &str| {
        std::fs::read_to_string(f.home().join(format!("{n}.{name}"))).unwrap()
    };
    assert_eq!(read(first, "credential"), "none\n");
    assert_eq!(read(second, "credential"), "host\n");
    assert!(read(first, "implementer.prompt.md").contains("Do not commit"));
    assert!(!read(second, "implementer.prompt.md").contains("Do not commit"));
    // The second author's own commit and pull request; the run made neither.
    let commits = branch_commits(&f, &base);
    assert_eq!(commits.len(), 1, "{commits:?}");
    assert!(
        commits[0].starts_with("implementer opus|implementer opus|widget "),
        "{commits:?}"
    );
    assert!(f.creates.is_empty());
    // A fixer that asked and was lost runs once more here as today, and pushes to the open one.
    let mut f = F::new();
    pc_answers(&mut f, &["change", "repair", "lost", "accept"]);
    f.steps(&["nothing", "fix"]);
    let base = f.origin(&["rev-parse", "refs/heads/main"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let authors = author_records(&f);
    let roles: Vec<&str> = authors.iter().map(|(_, r, _)| r.as_str()).collect();
    assert_eq!(roles, ["implementer", "fixer", "fixer"]);
    assert_eq!(authors[1].2["host"], "local", "{}", authors[1].2);
    assert!(authors[2].2.get("host").is_none(), "{}", authors[2].2);
    let commits = branch_commits(&f, &base);
    assert_eq!(commits.len(), 2, "{commits:?}");
    assert!(
        commits[0].starts_with("implementer opus|ap unit run|"),
        "{commits:?}"
    );
    assert!(
        commits[1].starts_with("fixer opus|fixer opus|fix "),
        "{commits:?}"
    );
    assert_eq!(f.creates.len(), 1);
    // A launch here that moved the branch's head (an author that could write here) did today's
    // work itself: it is neither run again nor published by the run.
    let mut f = F::new();
    pc_answers(&mut f, &["lost", "accept"]);
    f.steps(&["implement"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let authors = author_records(&f);
    assert_eq!(authors.len(), 1);
    assert_eq!(authors[0].2["host"], "local");
    assert!(f.creates.is_empty());
}

// spec: specs/ap/unit-run.md#R59
#[test]
fn r59_no_change_gives_no_commit_and_a_failed_commit_or_push_stops_with_the_worktree_as_it_is() {
    // An implementer that changed nothing: no commit, no push, no pull request, as here.
    let mut f = F::new();
    pc_answers(&mut f, &["nothing"]);
    f.stopped("no_pull_request");
    assert_eq!(author_records(&f)[0].2["patch"]["bytes"], 0);
    assert!(f.creates.is_empty() && f.origin_head().is_none());
    // A commit the repository's hook refuses: the run's commit is this host's ordinary one.
    let hook = |f: &F, repo: &str, name: &str| {
        let dir = f.t.join(format!("hooks-{name}"));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(name);
        std::fs::write(&file, "#!/bin/sh\necho invented refusal >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        forks::settled();
        git(
            &f.t.join(repo),
            &["config", "core.hooksPath", dir.to_str().unwrap()],
        );
    };
    let mut f = F::new();
    pc_answers(&mut f, &["change"]);
    hook(&f, "clone", "pre-commit");
    let a = f.stopped("commit_failed");
    let detail: Value = serde_json::from_str(a["stop_detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail["step"], "commit", "{detail}");
    assert!(
        detail["reply"]
            .as_str()
            .unwrap()
            .contains("invented refusal")
    );
    // The files as the author left them, nothing staged.
    let status = git(&f.wt(), &["status", "--porcelain", "--untracked-files=all"]);
    let lines: Vec<&str> = status.lines().collect();
    assert_eq!(lines, ["?? src/pc1.rs", "?? src/widgets.rs"], "{status}");
    assert!(f.creates.is_empty() && f.origin_head().is_none());
    // A push the origin refuses.
    let mut f = F::new();
    pc_answers(&mut f, &["change"]);
    hook(&f, "origin.git", "pre-receive");
    f.stopped("push_failed");
    assert!(f.creates.is_empty() && f.origin_head().is_none());
    assert!(git(&f.wt(), &["status", "--porcelain"]).is_empty());
}

// spec: specs/ap/unit-run.md#R59
#[test]
fn r59_an_author_asks_what_the_admission_of_an_author_by_ap_run_accepts() {
    let mut f = F::new();
    let asks = |f: &F, req: Value| ap::unit::pc::author(f, &req, &[]);
    // Without `hosts.pc.stages`, nothing asks.
    assert!(!asks(
        &f,
        json!({"role": "implementer", "runtime": "claude"})
    ));
    pc_answers(&mut f, &[]);
    for runtime in ["claude", "agy", "codex"] {
        for role in ["implementer", "fixer"] {
            assert!(
                asks(&f, json!({"role": role, "runtime": runtime})),
                "{runtime} {role}"
            );
        }
        // A look is the look's asker's (R45), never an author's.
        assert!(
            !asks(&f, json!({"role": "reviewer", "runtime": runtime})),
            "{runtime}"
        );
    }
    let resumed = json!({"role": "fixer", "runtime": "claude", "resume": {"record": "/x"}});
    assert!(!asks(&f, resumed));
    assert!(!asks(
        &f,
        json!({"role": "implementer", "runtime": "claude", "mcp_config": "/x"})
    ));
    assert!(!asks(
        &f,
        json!({"role": "implementer", "runtime": "other"})
    ));
    let big = f.t.join("big.md");
    std::fs::write(&big, "x".repeat((1 << 20) + 1)).unwrap();
    let files = [big.to_string_lossy().into_owned()];
    let req = json!({"role": "fixer", "runtime": "claude"});
    assert!(!ap::unit::pc::author(&f, &req, &files));
}

// spec: specs/ap/unit-run.md#R59
#[test]
fn r59_an_author_that_does_not_ask_publishes_as_today_and_a_resume_never_asks() {
    // No `hosts.pc.stages`: the implementer commits, pushes and opens its pull request itself.
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let (n, _, rec) = &author_records(&f)[0];
    assert!(rec.get("host").is_none(), "{rec}");
    let credential = std::fs::read_to_string(f.home().join(format!("{n}.credential"))).unwrap();
    assert_eq!(credential, "host\n");
    assert!(f.creates.is_empty());
    let prompt =
        std::fs::read_to_string(f.home().join(format!("{n}.implementer.prompt.md"))).unwrap();
    assert!(!prompt.contains("Do not commit"));
    // A session resumed after the PC came into the policy: the resume does not ask for the PC.
    let mut f = F::new();
    f.steps(&["nopr", "implement"]);
    f.stopped("no_pull_request");
    pc_answers(&mut f, &["accept"]);
    f.set_unit(json!({"state": "stopped"}));
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let authors = author_records(&f);
    let (_, _, resumed) = &authors[1];
    assert!(!resumed["resumes"].is_null(), "{resumed}");
    assert!(resumed.get("host").is_none(), "{resumed}");
    assert!(f.creates.is_empty());
}

/// The line after the page of an author round kept here by a conflict with the base (R59 (1)).
const CONFLICT_LINE: &str = "The branch conflicts with main: merge origin/main into the branch, resolve every conflict inside the write set, commit, and push nothing else.";

// spec: specs/ap/unit-run.md#R59
// spec: specs/ap/unit-run.md#R13
#[test]
fn r59_an_author_round_on_a_head_that_conflicts_with_main_runs_here_and_a_clean_one_asks() {
    // The implementer ran on the PC; `main` then moved over its file, and the update stops
    // `merge_conflict`. The Lead amends the page: the author's one turn (R13) starts fresh, and since
    // the head conflicts with the base it runs here without `host`, with the line that says why, and
    // merges `main` itself; the unit then goes on to its merge.
    let mut f = F::new();
    pc_answers(&mut f, &["change", "acceptclash", "accept"]);
    let a = f.stopped("merge_conflict");
    assert!(
        a["stop_detail"]
            .as_str()
            .unwrap()
            .contains("src/widgets.rs"),
        "{a}"
    );
    let resolve = "git -c user.name=Invented -c user.email=invented@example.invalid merge -q origin/main >/dev/null 2>&1; echo resolved > src/widgets.rs\n";
    std::fs::write(f.t.join("bin/edit.sh"), resolve).unwrap();
    f.steps(&["edit"]);
    let amended = f.backdated_amendment();
    f.set_unit(json!({"amended_at": amended, "state": "ready"}));
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let authors = author_records(&f);
    let roles: Vec<&str> = authors.iter().map(|(_, r, _)| r.as_str()).collect();
    assert_eq!(roles, ["implementer", "implementer"]);
    assert_eq!(authors[0].2["host"], "pc", "{}", authors[0].2);
    let (n, _, turn) = &authors[1];
    assert!(turn.get("host").is_none(), "{turn}");
    assert!(turn["resumes"].is_null(), "{turn}");
    let read = |name: &str| std::fs::read_to_string(f.home().join(format!("{n}.{name}"))).unwrap();
    assert_eq!(read("credential"), "host\n");
    let prompt = read("implementer.prompt.md");
    assert!(prompt.contains(CONFLICT_LINE), "{prompt}");
    assert!(!prompt.contains("Do not commit"), "{prompt}");
    // The `merge-tree` read the clone, and the head the turn pushed holds `main`.
    assert!(f.calls.iter().any(|c| c.0 == "git"
        && c.1.iter().any(|w| w == "merge-tree")
        && c.1.iter().any(|w| w == "--write-tree")));
    let log = f.origin(&["log", "--format=%s", &format!("refs/heads/unit/{KEY}")]);
    assert!(log.lines().any(|l| l == "main moved 2"), "{log}");
    // `main` moved beside the branch's file without a conflict: the author's turn after another stop
    // still asks for the PC and runs there, its prompt without the line.
    let mut f = F::new();
    f.set_unit(json!({"acceptance": [{"check": "grep -q amended src/widgets.rs", "kind": "fails_on_base"}]}));
    pc_answers(&mut f, &["change", "change", "accept"]);
    f.stopped("acceptance_failed");
    let other = f.t.join("other");
    git(
        &f.t,
        &[
            "clone",
            "-q",
            f.p("origin.git").as_str(),
            other.to_str().unwrap(),
        ],
    );
    std::fs::write(other.join("other.md"), "other\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-qm", "main moved beside"]);
    git(&other, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let amended = f.backdated_amendment();
    f.set_unit(
        json!({"acceptance": [{"check": "test -f src/widgets.rs", "kind": "fails_on_base"}],
        "amended_at": amended, "state": "ready"}),
    );
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let authors = author_records(&f);
    let roles: Vec<&str> = authors.iter().map(|(_, r, _)| r.as_str()).collect();
    assert_eq!(roles, ["implementer", "implementer"]);
    let (n, _, turn) = &authors[1];
    assert_eq!(turn["host"], "pc", "{turn}");
    let prompt =
        std::fs::read_to_string(f.home().join(format!("{n}.implementer.prompt.md"))).unwrap();
    assert!(!prompt.contains(CONFLICT_LINE), "{prompt}");
    assert!(prompt.contains("Do not commit"), "{prompt}");
    assert!(
        f.calls
            .iter()
            .any(|c| c.1.iter().any(|w| w == "merge-tree"))
    );
}

impl F {
    /// The policy with `units.approval` set to `approval`.
    fn approval(&self, approval: Value) {
        let units = json!({"directory": self.p("units"), "github": self.github(None),
            "approval": approval});
        self.policy(json!({ "units": units }));
    }
    /// The parameter `guarded` of every `record_head`, in order, with its head.
    fn guarded_heads(&self) -> Vec<(Value, Option<Value>)> {
        let heads = self.bodies("record_head");
        heads
            .iter()
            .map(|b| {
                let p = &b["parameters"];
                (p["head"].clone(), p.get("guarded").cloned())
            })
            .collect()
    }
}

// spec: specs/ap/unit-run.md#R46
#[test]
fn r46_policy_head_guarded_is_recorded_once_more_after_the_checks_pass() {
    // Without the member: no `record_head` passes `guarded`, and the unit holds none.
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let heads = f.guarded_heads();
    assert_eq!(heads.len(), 1, "{heads:?}");
    assert!(heads.iter().all(|(_, g)| g.is_none()), "{heads:?}");
    assert!(f.unit().get("guarded").is_none());
    // With it: the head the checks passed on is recorded again, `guarded` true when a changed path
    // meets a pattern, after the acceptance checks and before the verifier's round.
    for (patterns, want) in [
        (json!(["ci/**", "src/widgets.rs"]), true),
        (json!(["ci/**", "src"]), false),
    ] {
        let mut f = F::new();
        f.approval(json!({"contract": "lead", "guarded": patterns, "sample": 2}));
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        assert_eq!(a["state"], "merged", "{a}");
        let heads = f.guarded_heads();
        assert_eq!(heads.len(), 2, "{heads:?}");
        assert_eq!(heads[0], (a["head"].clone(), None));
        assert_eq!(heads[1], (a["head"].clone(), Some(json!(want))));
        assert_eq!(f.unit()["guarded"], want);
        let check = f.first(|c| {
            c.0 == "systemd-run" && c.1.iter().any(|w| w.contains("test -f src/widgets.rs"))
        });
        let recorded = f
            .first(|c| {
                c.0 == "ont"
                    && c.2["action_type"] == "record_head"
                    && c.2["parameters"].get("guarded").is_some()
            })
            .unwrap();
        let review = f
            .first(|c| {
                c.0 == "ont" && c.1[1] == "apply" && c.2["action_type"] == "start_unit_review"
            })
            .unwrap();
        assert!(
            check.unwrap() < recorded,
            "the guard came before the checks"
        );
        assert!(recorded < review);
        // The plain unit merged as on the base: no approval of any kind.
        let actions = f.actions();
        assert!(
            !actions.iter().any(|a| a.starts_with("approve_unit")),
            "{actions:?}"
        );
    }
}

// spec: specs/ap/unit-run.md#R46
#[test]
fn r46_added_ci_or_test_file_is_not_guarded_while_modified_or_deleted_is_guarded() {
    let write_set = json!(["ci/**", "tests/**", "crates/**", "engine/**", "src/**"]);
    // (guarded patterns, files on the base, the author's edit, the recorded `guarded`)
    let cases: [(Value, &[&str], &str, bool); 12] = [
        // A ci-or-test path the head only adds does not guard, whatever pattern it meets.
        (
            json!(["ci/**"]),
            &[],
            "mkdir -p ci; echo x > ci/new.sh",
            false,
        ),
        (
            json!(["tests/**"]),
            &[],
            "mkdir -p tests; echo x > tests/new.rs",
            false,
        ),
        (
            json!(["crates/**"]),
            &[],
            "mkdir -p crates/x/tests; echo x > crates/x/tests/new.rs",
            false,
        ),
        // ... unless it equals an exact entry of the guarded list.
        (
            json!(["ci/**", "ci/exact.sh"]),
            &[],
            "mkdir -p ci; echo x > ci/exact.sh",
            true,
        ),
        // A ci-or-test path the head modifies, deletes or changes in type always guards, even
        // when it meets no pattern.
        (
            json!(["docs/**"]),
            &["ci/old.sh"],
            "echo y >> ci/old.sh",
            true,
        ),
        (
            json!(["docs/**"]),
            &["tests/old.rs"],
            "git rm -q tests/old.rs",
            true,
        ),
        (
            json!(["docs/**"]),
            &["crates/x/tests/old.rs"],
            "echo y >> crates/x/tests/old.rs",
            true,
        ),
        (
            json!(["docs/**"]),
            &["crates/x/tests/old.rs"],
            "rm crates/x/tests/old.rs; ln -s other.rs crates/x/tests/old.rs",
            true,
        ),
        // An added path that is not a ci-or-test path guards when it meets a pattern, as before.
        (
            json!(["engine/**"]),
            &[],
            "mkdir -p engine; echo x > engine/new.rs",
            true,
        ),
        (
            json!(["crates/x/src/drive.rs"]),
            &[],
            "mkdir -p crates/x/src; echo x > crates/x/src/drive.rs",
            true,
        ),
        // A name that only looks like a tests directory is not one.
        (
            json!(["crates/**"]),
            &[],
            "mkdir -p crates/x/mytests; echo x > crates/x/mytests/new.rs",
            true,
        ),
        // A modified path that is not a ci-or-test path and meets no pattern does not guard.
        (
            json!(["docs/**"]),
            &["src/old.rs"],
            "echo y >> src/old.rs",
            false,
        ),
    ];
    for (patterns, seed, edit, want) in cases {
        let mut f = F::new();
        f.approval(json!({"contract": "lead", "guarded": patterns, "sample": 2}));
        let (a, _) = f.edit("contract", write_set.clone(), seed, edit);
        assert_eq!(a["state"], "accepted", "{edit}: {a}");
        let last = f.guarded_heads().last().cloned();
        assert_eq!(last, Some((a["head"].clone(), Some(json!(want)))), "{edit}");
        assert_eq!(f.unit()["guarded"], want, "{edit}");
    }
    // With `contract` `verifier`, the head that only adds a test lands by policy, and the head that
    // modifies one waits for the Lead.
    for (seed, edit, approved) in [
        (&[][..], "mkdir -p tests; echo x > tests/new.rs", true),
        (&["tests/old.rs"][..], "echo y >> tests/old.rs", false),
    ] {
        let mut f = F::new();
        f.approval(json!({"contract": "verifier", "guarded": ["tests/**"], "sample": 100}));
        let (a, _) = f.edit("contract", write_set.clone(), seed, edit);
        let actions = f.actions();
        let by_policy = actions.iter().any(|a| a == "approve_unit_by_policy");
        assert_eq!(by_policy, approved, "{edit}: {actions:?}");
        match approved {
            true => assert_eq!(a["state"], "merged", "{edit}: {a}"),
            false => assert_eq!(
                (&a["state"], &a["waits_for"]),
                (&json!("accepted"), &json!("approve")),
                "{edit}: {a}"
            ),
        }
    }
}

// spec: specs/ap/unit-run.md#R47
#[test]
fn r47_policy_approval_merges_an_unguarded_contract_unit_in_the_call_that_accepts_it() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 100}));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert!(a.get("waits_for").is_none(), "{a}");
    let u = f.unit();
    assert_eq!(
        (&u["approved_head"], &u["approved_by"]),
        (&a["head"], &json!("policy"))
    );
    let actions = f.actions();
    assert!(!actions.contains(&"approve_unit".to_owned()), "{actions:?}");
    let at = |name: &str| actions.iter().position(|a| a == name).unwrap();
    assert!(at("accept_unit") < at("approve_unit_by_policy"));
    assert!(at("approve_unit_by_policy") < at("request_merge"));
    let body = f.bodies("approve_unit_by_policy")[0].clone();
    assert_eq!(
        (&body["role"], &body["agent"], &body["parameters"]["head"]),
        (&json!("dispatch"), &json!("ap-unit"), &a["head"])
    );
    assert_eq!(f.merges(), (0, 0));
    assert_eq!(f.merge_requests(), 1);
}

// spec: specs/ap/unit-run.md#R47
#[test]
fn r47_policy_approval_leaves_to_the_lead_a_guarded_head_an_effect_unit_and_the_member_lead() {
    let cases = [
        (
            "contract",
            json!({"contract": "verifier", "guarded": ["src/**"], "sample": 2}),
        ),
        (
            "effect",
            json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 2}),
        ),
        (
            "contract",
            json!({"contract": "lead", "guarded": ["ci/**"], "sample": 2}),
        ),
    ];
    for (class, approval) in cases {
        let mut f = F::new();
        f.set_unit(json!({ "class": class }));
        f.approval(approval.clone());
        f.steps(&["implement", "accept"]);
        let (a, status) = f.ok();
        assert_eq!(
            (a["state"].as_str(), a["waits_for"].as_str(), status),
            (Some("accepted"), Some("approve"), 0),
            "{class} {approval}: {a}"
        );
        let actions = f.actions();
        assert!(
            !actions.iter().any(|a| a.starts_with("approve_unit")),
            "{actions:?}"
        );
        assert_eq!(f.merges(), (0, 0));
    }
}

// spec: specs/ap/unit-run.md#R47
#[test]
fn r47_policy_approval_refused_or_cut_waits_for_the_lead() {
    // The store refuses the approval: the unit answers accepted and waits for the Lead.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 2}));
    f.refuse = Some(("approve_unit_by_policy", "guarded"));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0),
        "{a}"
    );
    assert!(a.get("refused").is_none(), "{a}");
    assert_eq!(f.merges(), (0, 0));
    // A landing cut between `accept_unit` and the approval: the next call finds `guarded` false
    // stored by the call before, and never approves on it.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 2}));
    f.die_after = Some("accept_unit");
    f.steps(&["implement", "accept"]);
    let _ = f.run();
    (f.dead, f.die_after) = (false, None);
    assert_eq!(
        (&f.unit()["state"], &f.unit()["guarded"]),
        (&json!("accepted"), &json!(false))
    );
    let (a, status) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0),
        "{a}"
    );
    assert!(!f.actions().iter().any(|a| a.starts_with("approve_unit")));
    assert_eq!(f.merges(), (0, 0));
}

// spec: specs/ap/unit-run.md#R48
#[test]
fn r48_every_sample_policy_merge_runs_cross_family_audit_and_opens_finding_only_on_defect() {
    let install_audit_stage = |f: &F| {
        let replacement = r#"auditaccept|auditrepair)
    mc=$(sed -n 's/^- Merged commit: //p' "$here/prompt.$n")
    if [ "$act" = auditaccept ]; then
      printf 'Verdict: accept\n%s\nNo blocking defects.\n' "$mc"
    else
      printf 'Verdict: repair\n%s\nMissing bounds check in src/widgets.rs.\n' "$mc"
    fi
    ;;
  accept|repair) verdict "$act" ;;"#;
        let script = STAGE.replace("accept|repair) verdict \"$act\" ;;", replacement);
        for e in std::fs::read_dir(f.t.join("bin")).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("script-") && name.ends_with(".sh") {
                std::fs::write(e.path(), &script).unwrap();
            }
        }
    };
    let read_audit_record = |report_path: &str| -> Value {
        let rec_path = format!("{report_path}.run.json");
        serde_json::from_slice(&std::fs::read(&rec_path).expect("audit stage run record"))
            .expect("audit run record json")
    };

    // 1. Clean audit (`Verdict: accept`): records integration review, opens NO finding.
    {
        let mut f = F::new();
        install_audit_stage(&f);
        f.put(
            "unit",
            "earlier-unit",
            json!({"state": "done", "approved_by": "policy"}),
        );
        f.put(
            "unit",
            "lead-unit",
            json!({"state": "merged", "approved_by": "lead"}),
        );
        f.set_unit(json!({"class": "contract"}));
        f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 2}));
        f.steps(&["implement", "accept", "auditaccept"]);
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        assert!(a.get("refused").is_none(), "{a}");
        assert_eq!(a["cleanup"]["worktree"], "removed", "{a}");
        let n = a["pull_request"].as_u64().unwrap();
        let merged_commit = a["merged_commit"].as_str().unwrap().to_owned();
        let starts = f.bodies("start_unit_review");
        let audit_starts: Vec<_> = starts
            .iter()
            .filter(|b| b["parameters"]["kind"] == "integration")
            .collect();
        assert_eq!(audit_starts.len(), 1, "{starts:?}");
        let sp = &audit_starts[0]["parameters"];
        assert_eq!(sp["unit"]["native_key"], KEY);
        assert_eq!(sp["repository"], "invented/widgets");
        assert_eq!(sp["pull_request"], json!(n));
        assert_eq!(sp["head"], merged_commit);
        assert!(sp["base"].as_str().is_some_and(|b| !b.is_empty()));
        assert!(sp["model"].as_str().is_some_and(|m| !m.is_empty()));
        assert!(sp["effort"].as_str().is_some_and(|e| !e.is_empty()));
        assert_eq!(sp["author_family"], "anthropic", "{sp}");
        assert!(
            sp["author_run"]["native_key"]
                .as_str()
                .is_some_and(|k| !k.is_empty()),
            "{sp}"
        );
        assert!(
            sp["runtime"].as_str().is_some_and(|r| !r.is_empty()),
            "{sp}"
        );
        assert!(sp.get("same_family_admitted").is_none(), "{sp}");
        let prompt_path = sp["prompt"].as_str().unwrap();
        let prompt = std::fs::read_to_string(prompt_path).unwrap();
        assert!(prompt.contains("## Post-merge audit"), "{prompt}");
        let closes = f.bodies("close_unit_review");
        let last_close = closes.last().unwrap();
        assert_eq!(
            last_close["parameters"]["verdict"], "accept",
            "{last_close}"
        );
        let report_path = last_close["parameters"]["report"].as_str().unwrap();
        assert!(last_close["parameters"]["report_sha256"].as_str().is_some());
        let rec = read_audit_record(report_path);
        assert_eq!(rec["cwd"], f.p("clone"), "{rec}");
        assert!(rec["limits"].get("write").is_none(), "{rec}");
        assert!(rec["limits"].get("over").is_none(), "{rec}");
        assert!(rec["limits"].get("show").is_none(), "{rec}");
        assert!(rec["env"].get("GH_TOKEN").is_none(), "{rec}");
        assert!(
            f.bodies("open_finding").is_empty(),
            "clean audit must open no finding: {:?}",
            f.bodies("open_finding")
        );
    }

    // 2. Defect audit (`Verdict: repair`): opens policy-audit-<unit>; store refusal never fails merge.
    for refused in [false, true] {
        let mut f = F::new();
        install_audit_stage(&f);
        f.put(
            "unit",
            "earlier-unit",
            json!({"state": "done", "approved_by": "policy"}),
        );
        f.set_unit(json!({"class": "contract"}));
        f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 2}));
        if refused {
            f.refuse = Some(("open_finding", "revision_conflict"));
        }
        f.steps(&["implement", "accept", "auditrepair"]);
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        assert!(a.get("refused").is_none(), "{a}");
        let actions = f.actions();
        let at = |name: &str| actions.iter().rposition(|a| a == name);
        assert!(at("request_merge") < at("open_finding"), "{actions:?}");
        let closes = f.bodies("close_unit_review");
        let last_close = closes.last().unwrap();
        assert_eq!(last_close["parameters"]["verdict"], "repair");
        let report_path = last_close["parameters"]["report"].as_str().unwrap();
        let opened = f.bodies("open_finding");
        assert_eq!(opened.len(), 1, "{opened:?}");
        let p = &opened[0]["parameters"];
        assert_eq!(p["finding"]["native_key"], format!("policy-audit-{KEY}"));
        assert_eq!(p["subject"]["native_key"], KEY);
        assert_eq!(
            (
                &p["detector"],
                &p["kind"],
                &p["severity"],
                &opened[0]["role"]
            ),
            (
                &json!("ap-unit"),
                &json!("bottleneck"),
                &json!("act"),
                &json!("dispatch")
            )
        );
        let summary = p["summary"].as_str().unwrap();
        assert!(
            summary.contains("Missing bounds check in src/widgets.rs.")
                && summary.contains(report_path),
            "{summary}"
        );
        assert_eq!(a["cleanup"]["worktree"], "removed", "{a}");
    }

    // 3. Audit stage failure never alters the merged answer or exit status.
    {
        let mut f = F::new();
        install_audit_stage(&f);
        f.put(
            "unit",
            "earlier-unit",
            json!({"state": "done", "approved_by": "policy"}),
        );
        f.set_unit(json!({"class": "contract"}));
        f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 2}));
        f.steps(&["implement", "accept", "noform"]);
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        assert!(a.get("refused").is_none(), "{a}");
        let closes = f.bodies("close_unit_review");
        let last_close = closes.last().unwrap();
        assert_eq!(last_close["parameters"]["verdict"], "abandoned");
        assert!(f.bodies("open_finding").is_empty());
    }

    // 4. First merge of `sample` 2 and a plain unit's merge: no audit review, no finding.
    for (class, earlier) in [("contract", false), ("plain", true)] {
        let mut f = F::new();
        if earlier {
            f.put(
                "unit",
                "earlier-unit",
                json!({"state": "done", "approved_by": "policy"}),
            );
        }
        f.set_unit(json!({ "class": class }));
        f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 2}));
        f.steps(&["implement", "accept"]);
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        let audit_starts = f
            .bodies("start_unit_review")
            .into_iter()
            .filter(|b| b["parameters"]["kind"] == "integration")
            .count();
        assert_eq!(audit_starts, 0);
        assert!(!f.actions().contains(&"open_finding".to_owned()));
    }

    // 5. R7 recovery closes a stale `running` integration review on a `merged` unit (F1).
    {
        let mut f = F::new();
        f.set_unit(json!({"state": "merged", "approved_by": "policy"}));
        let rev_key = "act-rq-stale-audit";
        f.put(
            "review",
            rev_key,
            json!({
                "kind": "integration",
                "status": "running",
                "unit": {"namespace": {"account": "root", "instance": "vps://palantirkc"}, "native_key": KEY, "object_type": "unit"},
                "started_at": "2026-12-19T00:00:00Z",
            }),
        );
        let reviews_dir = f.t.join("reviews");
        std::fs::create_dir_all(&reviews_dir).unwrap();
        let rec_path = reviews_dir.join(format!("{rev_key}.md.run.json"));
        std::fs::write(
            &rec_path,
            serde_json::to_vec(&json!({
                "state": "running",
                "session": "stale-audit-session",
            }))
            .unwrap(),
        )
        .unwrap();
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        let closes = f.bodies("close_unit_review");
        assert_eq!(closes.len(), 1, "{closes:?}");
        let cp = &closes[0]["parameters"];
        assert_eq!(cp["review"]["native_key"], rev_key);
        assert_eq!(cp["verdict"], "abandoned");
        assert_eq!(cp["session"], "stale-audit-session");
    }
}

// spec: specs/ap/unit-run.md#R9
#[test]
fn gh_retry_a_transient_reply_then_success_goes_on() {
    let mut f = F::new();
    f.gh_flaky = vec![
        "Post: dial tcp 1.2.3.4:443: i/o timeout",
        "HTTP 502: Bad Gateway",
    ];
    f.steps(&["implement"]);
    let (a, _) = f.ok();
    assert_ne!(a["stop_cause"], "github_unreadable", "{a}");
    assert!(f.gh_flaky.is_empty());
    let ten = Duration::from_secs(10);
    let thirty = Duration::from_secs(30);
    let waits: Vec<_> = f
        .pauses
        .iter()
        .filter(|d| **d == ten || **d == thirty)
        .collect();
    assert_eq!(waits, [&ten, &thirty]);
}

// spec: specs/ap/unit-run.md#R9
#[test]
fn gh_retry_three_transient_replies_stop_github_unreadable() {
    let mut f = F::new();
    f.gh_flaky = vec![
        "HTTP 503",
        "HTTP 401: Bad credentials",
        "dial tcp: i/o timeout",
    ];
    f.steps(&["implement"]);
    let a = f.stopped("github_unreadable");
    assert!(a["stop_detail"].as_str().unwrap().contains("i/o timeout"));
    assert!(f.gh_flaky.is_empty());
}

// spec: specs/ap/unit-run.md#R9
#[test]
fn gh_retry_a_404_stops_at_once() {
    let mut f = F::new();
    f.gh_flaky = vec!["HTTP 404: Not Found", "HTTP 503"];
    f.steps(&["implement"]);
    f.stopped("github_unreadable");
    assert_eq!(f.gh_flaky, ["HTTP 503"]);
}

impl F {
    /// `ci/skips.json` on `main` with `text`.
    fn seed_skips(&self, text: &str) {
        let seed = self.t.join("seed");
        std::fs::create_dir_all(seed.join("ci")).unwrap();
        std::fs::write(seed.join("ci/skips.json"), text).unwrap();
        git(&seed, &["add", "-A"]);
        git(&seed, &["commit", "--quiet", "-m", "invented skips"]);
        let origin = self.t.join("origin.git");
        git(
            &seed,
            &["push", "--quiet", origin.to_str().unwrap(), "main"],
        );
    }
}
/// A table of one declared skip that covers `covers` and runs on `runs_on`.
fn skips_table(covers: &str, runs_on: &str) -> String {
    json!({"rows": [{"id": "invented-skip", "file": "ci/invented.sh", "covers": [covers],
        "runs_on": runs_on, "how": "bash ci/invented.sh"}]})
    .to_string()
}

// spec: specs/ap/unit-run.md#R49
#[test]
fn r49_a_head_is_guarded_by_skip_rows_of_the_base_and_the_head() {
    let last = |f: &F| f.guarded_heads().last().cloned().map(|(_, g)| g);
    // A changed path that meets the covers of a row not run in CI makes the head guarded; a row of
    // `ci`, or one whose covers it does not meet, does not; with `vps-root` as with `vps`.
    for (covers, runs_on, want) in [
        ("src/widgets.rs", "vps", true),
        ("src/**", "vps-root", true),
        ("src/widgets.rs", "ci", false),
        ("docs/**", "vps", false),
    ] {
        let mut f = F::new();
        f.set_unit(json!({"class": "contract"}));
        f.approval(json!({"contract": "lead", "guarded": ["ci/**"], "sample": 2}));
        f.seed_skips(&skips_table(covers, runs_on));
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        assert_eq!(a["state"], "accepted", "{covers} {runs_on}: {a}");
        assert_eq!(last(&f), Some(Some(json!(want))), "{covers} {runs_on}");
        assert_eq!(f.unit()["guarded"], want, "{covers} {runs_on}");
    }
    // Without the policy's member nothing changes: no `guarded`, and a contract head is not held by it.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.seed_skips(&skips_table("src/widgets.rs", "vps"));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "accepted", "{a}");
    assert!(f.guarded_heads().iter().all(|(_, g)| g.is_none()));
    // A head cannot free itself: removing the row, narrowing its covers or making it `ci` at the head
    // leaves the base's row, which still counts.
    for head_table in [
        r#"{"rows": []}"#.to_owned(),
        skips_table("docs/x", "vps"),
        skips_table("src/widgets.rs", "ci"),
    ] {
        let mut f = F::new();
        f.approval(json!({"contract": "lead", "guarded": ["docs/**"], "sample": 2}));
        f.seed_skips(&skips_table("src/widgets.rs", "vps"));
        let edit = format!(
            "mkdir -p src; echo x > src/widgets.rs; printf '%s' '{head_table}' > ci/skips.json"
        );
        let (a, _) = f.edit("contract", json!(["src/**", "ci/**"]), &[], &edit);
        assert_eq!(a["state"], "accepted", "{head_table}: {a}");
        assert_eq!(last(&f), Some(Some(json!(true))), "{head_table}");
    }
    // A row the head adds counts as well.
    let mut f = F::new();
    f.approval(json!({"contract": "lead", "guarded": ["docs/**"], "sample": 2}));
    let edit = format!(
        "mkdir -p src ci; echo x > src/widgets.rs; printf '%s' '{}' > ci/skips.json",
        skips_table("src/**", "vps")
    );
    let (a, _) = f.edit("contract", json!(["src/**", "ci/**"]), &[], &edit);
    assert_eq!(a["state"], "accepted", "{a}");
    assert_eq!(last(&f), Some(Some(json!(true))));
    // A table that is not of its form, at the base or at the head, makes the head guarded.
    for table in [
        "invented\n".to_owned(),
        r#"{"rows": [{"id": "Upper", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "ci", "how": "x"}]}"#.to_owned(),
        r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": [], "runs_on": "ci", "how": "x"}]}"#.to_owned(),
        r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/*"], "runs_on": "ci", "how": "x"}]}"#.to_owned(),
        r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "pc", "how": "x"}]}"#.to_owned(),
        r#"{"rows": [{"id": "x", "file": "ci/x.sh", "covers": ["docs/x"], "runs_on": "ci"}]}"#.to_owned(),
        r#"{"rows": [], "more": 1}"#.to_owned(),
    ] {
        let mut f = F::new();
        f.set_unit(json!({"class": "contract"}));
        f.approval(json!({"contract": "lead", "guarded": ["docs/**"], "sample": 2}));
        f.seed_skips(&table);
        f.steps(&["implement", "accept"]);
        let (a, _) = f.ok();
        assert_eq!(a["state"], "accepted", "{table}: {a}");
        assert_eq!(last(&f), Some(Some(json!(true))), "{table}");
    }
}

// spec: specs/ap/unit-run.md#R50
// spec: specs/ap/unit-run.md#R36
#[test]
fn r50_plain_stopped_by_skip_rows_on_a_path_they_cover() {
    // A path that meets the covers of a row not run in CI is a protected path for a plain unit, with
    // or without the policy's member.
    for approval in [false, true] {
        let mut f = F::new();
        if approval {
            f.approval(json!({"contract": "lead", "guarded": ["docs/**"], "sample": 2}));
        }
        f.seed_skips(&skips_table("src/widgets.rs", "vps"));
        f.steps(&["implement", "accept"]);
        let a = f.stopped("protected_path_changed");
        let detail = a["stop_detail"].as_str().unwrap();
        assert!(detail.contains("src/widgets.rs"), "{a}");
        assert!(f.packets().is_empty());
        assert_eq!(f.merges(), (0, 0));
    }
    // A row run in CI, or one whose covers the head does not meet, leaves the plain unit as before.
    for (covers, runs_on) in [("src/widgets.rs", "ci"), ("docs/**", "vps")] {
        let mut f = F::new();
        f.seed_skips(&skips_table(covers, runs_on));
        f.steps(&["implement", "accept"]);
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    }
    // A table that is not of its form stops it the same way, with the path ci/skips.json.
    let mut f = F::new();
    f.seed_skips("invented\n");
    f.steps(&["implement", "accept"]);
    let a = f.stopped("protected_path_changed");
    let detail = a["stop_detail"].as_str().unwrap();
    assert!(
        detail.contains("ci/skips.json") && !detail.contains("src/"),
        "{a}"
    );
    // A contract unit whose write set names the path goes on.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.seed_skips(&skips_table("src/widgets.rs", "vps"));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "accepted", "{a}");
}

// ---- The unit's own objects, ref and reflog in an author's view, and their import (R38, R51) ---

/// The four directories of the unit's own objects, ref, reflog and view of the clone's objects.
const OWN: [&str; 4] = ["objects", "heads", "logs", "base"];
/// `git` in `dir` with the tests' configuration and no other variable: whether it succeeded.
fn git_ok(dir: &Path, words: &[&str]) -> bool {
    let out = forks::forking(|| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(words)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
    })
    .unwrap();
    out.status.success()
}
/// `git` in the worktree as an author's view runs it: its objects in the unit's own directory, the
/// clone's objects its alternate (R38).
fn in_view(f: &F, words: &[&str]) -> String {
    let (g, _) = f.git_dirs();
    let out = forks::forking(|| {
        Command::new("git")
            .arg("-C")
            .arg(f.wt())
            .args(words)
            .env("GIT_OBJECT_DIRECTORY", f.home().join("objects"))
            .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", g.join("objects"))
            .env("GIT_AUTHOR_NAME", "Invented")
            .env("GIT_AUTHOR_EMAIL", "invented@example.invalid")
            .env("GIT_COMMITTER_NAME", "Invented")
            .env("GIT_COMMITTER_EMAIL", "invented@example.invalid")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
    })
    .unwrap();
    assert!(out.status.success(), "git {words:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
/// The names of the entries of a directory, sorted.
fn names(p: &Path) -> Vec<String> {
    let mut n: Vec<String> = std::fs::read_dir(p)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    n.sort();
    n
}

// spec: specs/ap/unit-run.md#R38
// spec: specs/ap/unit-run.md#R51
#[test]
fn objects_own_directory() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["viewimplement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str()),
        (Some("accepted"), Some("approve")),
        "{a}"
    );
    let home = f.home();
    let (g, _) = f.git_dirs();
    // The record of the author: its objects, ref and reflog through `over` alone, the clone's
    // objects read-only at `base`, its alternates read-only.
    let limits = f.record("1.implementer.md.run.json")["limits"].clone();
    let over = limits["over"].as_array().unwrap();
    assert_eq!(over.len(), 6, "{limits}");
    assert_eq!(
        over[3..],
        [
            json!([home.join("objects"), g.join("objects")]),
            json!([home.join("heads"), g.join("refs/heads/unit")]),
            json!([home.join("logs"), g.join("logs/refs/heads/unit")]),
        ]
    );
    let read_only = limits["read_only"].as_array().unwrap();
    assert_eq!(
        read_only[5..7],
        [
            json!([g.join("objects"), home.join("base")]),
            json!([home.join("objects/info"), g.join("objects/info")]),
        ],
        "{limits}"
    );
    let writable: Vec<&str> = (limits["writable"].as_array().unwrap().iter())
        .map(|w| w.as_str().unwrap())
        .collect();
    for p in ["objects", "refs/heads/unit", "logs/refs/heads/unit"] {
        let p = g.join(p);
        let count = writable.iter().filter(|w| Path::new(w) == p).count();
        assert_eq!(count, 1, "{p:?}: {writable:?}");
    }
    // The stage's environment gains no `GIT_` variable (the repositories its tests make are their
    // own): its `GIT_` variables are the author's identity of `git_author` alone.
    let git_vars: BTreeSet<&str> = (f.launch_envs[0].iter())
        .map(|(k, _)| k.as_str())
        .filter(|k| k.starts_with("GIT_"))
        .collect();
    let identity = [
        "GIT_AUTHOR_EMAIL",
        "GIT_AUTHOR_NAME",
        "GIT_COMMITTER_EMAIL",
        "GIT_COMMITTER_NAME",
    ];
    assert_eq!(git_vars, identity.into(), "{:?}", f.launch_envs[0]);
    // The four directories, made by the run, mode 0700, and the run's alternates.
    for d in OWN {
        let m = std::fs::symlink_metadata(home.join(d)).unwrap();
        assert!(m.is_dir(), "{d}");
        assert_eq!(mode(&home.join(d)), 0o700, "{d}");
    }
    assert_eq!(
        std::fs::read_to_string(home.join("objects/info/alternates")).unwrap(),
        format!("{}\n", home.join("base").display())
    );
    // The stage's commit reached the clone and its branch; the unit's objects hold only the
    // run's alternates, and the stage's ref and the run's `written` name the commit.
    let head = f.origin_head().unwrap();
    let clone = f.t.join("clone");
    assert_eq!(
        git(&clone, &["rev-parse", &format!("refs/heads/unit/{KEY}")]),
        head
    );
    assert!(git_ok(
        &clone,
        &["cat-file", "-e", &format!("{head}^{{tree}}")]
    ));
    assert_eq!(names(&home.join("objects")), ["info"]);
    assert_eq!(names(&home.join("objects/info")), ["alternates"]);
    for file in [format!("heads/{KEY}"), "written".to_owned()] {
        assert_eq!(
            std::fs::read_to_string(home.join(&file)).unwrap(),
            format!("{head}\n"),
            "{file}"
        );
    }
    // The import's proof ran with no `GIT_` variable, then the branch moved from what the run wrote.
    let proofs: Vec<&Vec<String>> = (f.calls.iter())
        .filter(|c| c.0 == "env" && c.1.iter().any(|a| a == "rev-list"))
        .map(|c| &c.1)
        .collect();
    assert_eq!(proofs.len(), 1, "{proofs:?}");
    assert!(proofs[0][0] == "-i" && proofs[0][1].starts_with("PATH=") && proofs[0][2] == "git");
    assert_eq!(calls_with(&f, 0, "update-ref"), 1);
    // A branch of one component stops the unit before any launch: the directory of its ref would
    // be the clone's `refs/heads`.
    let mut f = F::new();
    f.set_unit(json!({"branch": "widgets"}));
    f.steps(&["implement"]);
    let a = f.stopped("invalid_input");
    assert_eq!(a["stop_detail"], json!({"field": "branch"}).to_string());
    assert_eq!(f.launches, 0);
}

/// The variable that names the file of the skips of `./check` (`specs/ap/check.md` R22).
const CHECK_SKIPS: &str = "CHECK_SKIPS";
/// A test that cannot run here notes its row's id (`ci/skips.json`) as one line of the file `var`
/// names, when that is set and not empty (`specs/ap/check.md` R22).
fn skipped(var: &str, id: &str) {
    let Some(path) = std::env::var_os(var).filter(|p| !p.is_empty()) else {
        return;
    };
    let options = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path);
    let mut file = options.expect(var);
    std::io::Write::write_all(&mut file, format!("{id}\n").as_bytes()).expect(var);
}
/// Whether the real `bwrap` of the stages can make the view's first namespaces here: a user and a
/// PID namespace (not inside a stage's own view, not on every CI runner).
fn bwrap_works() -> bool {
    forks::forking(|| {
        Command::new(BWRAP)
            .args([
                "--unshare-user",
                "--uid",
                "0",
                "--gid",
                "0",
                "--unshare-pid",
                "--die-with-parent",
                "--new-session",
            ])
            .args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--",
                "true",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
    })
    .is_ok_and(|s| s.success())
}

// spec: specs/ap/unit-run.md#R38
#[test]
fn r38_an_authors_head_is_read_only_in_its_view() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["viewimplement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "accepted", "{a}");
    let (_, admin) = f.git_dirs();
    let head = admin.join("HEAD");
    let text = |p: &Path| p.to_str().unwrap().to_owned();
    // The author's record and launch hold `<A>/HEAD` read-only, after the bind of `<A>`.
    let rec = f.record("1.implementer.md.run.json");
    let limits = &rec["limits"];
    assert_eq!(limits["read_only"][4], json!(head), "{limits}");
    let wrap = &f.wraps[0];
    let at = |words: [String; 3]| wrap.windows(3).position(|w| w == words);
    let bind = at(["--bind".to_owned(), text(&admin), text(&admin)]);
    let ro = at(["--ro-bind".to_owned(), text(&head), text(&head)]);
    assert!(
        bind.is_some() && ro.is_some() && bind < ro,
        "{bind:?} {ro:?}: {wrap:?}"
    );
    if !bwrap_works() {
        eprintln!("skipped: bwrap cannot make a user namespace on this host");
        skipped(CHECK_SKIPS, "unit-run-bwrap");
        return;
    }
    f.push_from_elsewhere("main", "src/main-moved.rs");
    // The view of the stage from its record (`specs/ap/run-limits.md` R5), the origin writable in
    // place of GitHub.
    let origin = text(&f.t.join("origin.git"));
    let mut words: Vec<String> = [
        "--unshare-user",
        "--uid",
        "0",
        "--gid",
        "0",
        "--unshare-pid",
        "--die-with-parent",
        "--new-session",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--bind",
        &origin,
        &origin,
    ]
    .map(str::to_owned)
    .to_vec();
    let path = |v: &Value| v.as_str().unwrap().to_owned();
    // R38's `write`, named here: the record keeps no `write` member (`specs/ap/run-limits.md` R7).
    let wt = text(&f.wt());
    for p in [&wt, &text(&admin)] {
        words.extend(["--bind", p, p].map(str::to_owned));
    }
    for pair in limits["over"].as_array().unwrap() {
        words.extend(["--bind".to_owned(), path(&pair[0]), path(&pair[1])]);
    }
    for entry in limits["read_only"].as_array().unwrap() {
        let (from, to) = match entry.as_array() {
            Some(pair) => (path(&pair[0]), path(&pair[1])),
            None => (path(entry), path(entry)),
        };
        words.extend(["--ro-bind".to_owned(), from, to]);
    }
    let branch = format!("unit/{KEY}");
    let script = "b=$1\n\
        echo view >> src/view.rs; git add -A; git commit -qm view; echo \"commit=$?\"\n\
        git fetch -q origin main; echo \"fetch=$?\"\n\
        git merge --no-ff -q -m merge origin/main; echo \"merge=$?\"\n\
        git reset -q --hard HEAD~1; echo \"reset=$?\"\n\
        git push -q origin \"HEAD:refs/heads/$b\"; echo \"push=$?\"\n\
        git checkout -q --detach; echo \"detach=$?\"; git reset -q --hard\n\
        git switch -q -c other; echo \"switch=$?\"; git reset -q --hard\n\
        git rebase -q origin/main >/dev/null 2>&1; echo \"rebase=$?\"; git reset -q --hard\n\
        git bisect start HEAD HEAD~2 >/dev/null 2>&1; echo \"bisect=$?\"; git reset -q --hard\n";
    words.extend(["--chdir", &wt, "--", "bash", "-c", script, "view", &branch].map(str::to_owned));
    let out = forks::forking(|| {
        Command::new(BWRAP)
            .args(&words)
            .env("GIT_AUTHOR_NAME", "Invented")
            .env("GIT_AUTHOR_EMAIL", "invented@example.invalid")
            .env("GIT_COMMITTER_NAME", "Invented")
            .env("GIT_COMMITTER_EMAIL", "invented@example.invalid")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
    })
    .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    eprintln!("{stdout}");
    eprintln!("{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{:?}", out.status);
    // The gate: a commit, a fetch, a merge, a reset and a push go on with `<A>/HEAD` read-only; a
    // detach, a switch, a rebase and a bisect fail.
    let lines: Vec<&str> = stdout.lines().collect();
    assert!(lines.len() >= 9, "{stdout}");
    assert_eq!(
        lines[..5],
        ["commit=0", "fetch=0", "merge=0", "reset=0", "push=0"],
        "{stdout}"
    );
    for (line, name) in lines[5..9]
        .iter()
        .zip(["detach", "switch", "rebase", "bisect"])
    {
        let ended = line.strip_prefix(&format!("{name}=")).unwrap_or("0");
        assert_ne!(ended, "0", "{name}: {stdout}");
    }
    // `<A>/HEAD` still names the branch, the origin holds the unit's head, and the clone fetches.
    assert_eq!(
        std::fs::read_to_string(&head).unwrap(),
        format!("ref: refs/heads/{branch}\n")
    );
    let own = std::fs::read_to_string(f.home().join("heads").join(KEY)).unwrap();
    let pushed = f.origin(&["rev-parse", &format!("refs/heads/{branch}")]);
    assert_eq!(pushed, own.strip_suffix('\n').unwrap_or(&own));
    assert!(git_ok(&f.t.join("clone"), &["fetch", "--quiet", "origin"]));
}

// spec: specs/ap/unit-run.md#R51
// spec: specs/ap/unit-run.md#R32
#[test]
fn objects_clone_stays_whole() {
    // An author's commit made as its view makes it, in a clone where another unit has its worktree.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    let clone = f.t.join("clone");
    let other = f.t.join("other");
    let other_text = other.to_str().unwrap().to_owned();
    git(
        &clone,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "unit/other",
            &other_text,
            "origin/main",
        ],
    );
    f.steps(&["viewimplement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "accepted", "{a}");
    let head = f.origin_head().unwrap();
    assert_eq!(
        git(&clone, &["rev-parse", &format!("refs/heads/unit/{KEY}")]),
        head
    );
    assert!(git_ok(&clone, &["fsck", "--no-progress", "--no-dangling"]));
    // The other unit's fetch and its commit, the fetch of `ap unit ready`, and a gc of the clone.
    f.push_from_elsewhere("main", "src/main-moved.rs");
    assert!(git_ok(&clone, &["fetch", "--quiet", "origin", "main"]));
    git(&other, &["merge", "--quiet", "--ff-only", "origin/main"]);
    std::fs::write(other.join("other.rs"), "other\n").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "--quiet", "-m", "other unit"]);
    assert!(git_ok(&clone, &["fetch", "--quiet", "origin", "main"]));
    assert!(git_ok(&clone, &["gc", "--quiet"]));
    assert!(git_ok(&clone, &["fsck", "--no-progress", "--no-dangling"]));
    // R32 after the commit: the dropped unit's worktree goes, then its four directories, no import.
    let calls = f.calls.len();
    f.set_unit(json!({"state": "dropped"}));
    let (a, _) = f.ok();
    assert_eq!(a["cleanup"]["worktree"], "removed", "{a}");
    for d in OWN {
        assert!(!f.home().join(d).exists(), "{d}");
    }
    assert_eq!(calls_with(&f, calls, "index-pack"), 0);
    assert!(git_ok(&clone, &["gc", "--quiet"]));
    assert!(git_ok(&clone, &["fsck", "--no-progress", "--no-dangling"]));

    // A stage that only staged a file and was cut before the import: its blob is in the unit's
    // objects alone, so a gc of the clone fails, until the next call imports it before its stage.
    let mut f = F::new();
    f.steps(&["nopr", "probe"]);
    f.stopped("no_pull_request");
    let clone = f.t.join("clone");
    let wt = f.wt();
    std::fs::create_dir_all(wt.join("src")).unwrap();
    std::fs::write(wt.join("src/staged.rs"), "staged by a cut stage\n").unwrap();
    in_view(&f, &["add", "-A"]);
    let blob = git(&wt, &["rev-parse", ":src/staged.rs"]);
    assert!(!git_ok(&clone, &["cat-file", "-e", &blob]));
    assert!(!git_ok(&clone, &["gc", "--quiet"]));
    std::fs::write(f.t.join("bin/probe"), &blob).unwrap();
    f.stopped("no_pull_request");
    assert_eq!(
        std::fs::read_to_string(f.t.join("bin/probe.2")).unwrap(),
        "present\n"
    );
    assert!(git_ok(&clone, &["gc", "--quiet"]));
    assert!(git_ok(&clone, &["fsck", "--no-progress", "--no-dangling"]));
    assert_eq!(names(&f.home().join("objects")), ["info"]);
}

// spec: specs/ap/unit-run.md#R51
#[test]
fn objects_import_refuses() {
    let mut f = F::new();
    f.steps(&["nopr"]);
    f.stopped("no_pull_request");
    let home = f.home();
    let (g, _) = f.git_dirs();
    let clone = f.t.join("clone");
    let objects = home.join("objects");
    let heads = home.join(format!("heads/{KEY}"));
    let written = std::fs::read_to_string(home.join("written")).unwrap();
    let branch = |f: &F| {
        git(
            &f.t.join("clone"),
            &["rev-parse", &format!("refs/heads/unit/{KEY}")],
        )
    };
    let before = branch(&f);
    assert_eq!(written, format!("{before}\n"));
    let launches = f.launches;
    let step = |a: &Value| detail(a)["step"].as_str().unwrap().to_owned();
    // A link in the unit's objects: `git_dir_link` naming it, its target untouched.
    let outside = target(&f, "objects");
    link_to(&objects.join("ab"), &outside);
    let a = f.stopped("git_dir_link");
    assert_eq!(
        detail(&a)["paths"],
        json!([text(&objects.join("ab"))]),
        "{a}"
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "objects kept\n");
    std::fs::remove_file(objects.join("ab")).unwrap();
    // Alternates of other bytes, and `info/http-alternates`, beside a stray file that makes the
    // import due.
    std::fs::create_dir_all(objects.join("pack")).unwrap();
    std::fs::write(objects.join("pack/stray"), "stray\n").unwrap();
    let alternates = objects.join("info/alternates");
    let ours = std::fs::read(&alternates).unwrap();
    std::fs::write(&alternates, format!("{}\n", g.join("objects").display())).unwrap();
    let a = f.stopped("git_dir_link");
    assert_eq!(detail(&a)["paths"], json!([text(&alternates)]), "{a}");
    std::fs::write(&alternates, &ours).unwrap();
    let http = objects.join("info/http-alternates");
    std::fs::write(&http, "https://example.invalid/objects\n").unwrap();
    let a = f.stopped("git_dir_link");
    assert_eq!(detail(&a)["paths"], json!([text(&http)]), "{a}");
    std::fs::remove_file(&http).unwrap();
    // The walk's bound: 10,001 entries.
    let many = objects.join("zz");
    std::fs::create_dir(&many).unwrap();
    for i in 0..10_001 {
        std::fs::write(many.join(format!("{i:038}")), "").unwrap();
    }
    let a = f.stopped("objects_import_failed");
    assert_eq!(step(&a), "walk", "{a}");
    std::fs::remove_dir_all(&many).unwrap();
    // A stage's ref of another form.
    std::fs::write(&heads, "not a commit\n").unwrap();
    let a = f.stopped("objects_import_failed");
    assert_eq!(step(&a), "heads", "{a}");
    std::fs::write(&heads, &written).unwrap();
    // An odd `.gitmodules` committed in the view: `index-pack --strict` refuses the pack.
    let wt = f.wt();
    std::fs::write(
        wt.join(".gitmodules"),
        "[submodule \"x\"]\n\tpath = x\n\turl = --upload-pack=invented\n",
    )
    .unwrap();
    in_view(&f, &["add", ".gitmodules"]);
    let tree = in_view(&f, &["write-tree"]);
    let odd = in_view(&f, &["commit-tree", &tree, "-p", &before, "-m", "odd"]);
    std::fs::write(&heads, format!("{odd}\n")).unwrap();
    let a = f.stopped("objects_import_failed");
    assert_eq!(step(&a), "index-pack", "{a}");
    assert_eq!(branch(&f), before);
    // What the odd commit left goes: the ref, the index, the file, the unit's objects.
    std::fs::write(&heads, &written).unwrap();
    std::fs::remove_file(wt.join(".gitmodules")).unwrap();
    git(&wt, &["reset", "--quiet"]);
    for e in names(&objects).into_iter().filter(|n| n != "info") {
        std::fs::remove_dir_all(objects.join(e)).unwrap();
    }
    // A commit that does not descend from what the run wrote stops every call that goes on to a
    // pass, the branch unmoved; a drop removes the four directories with no import.
    let empty = git(&clone, &["hash-object", "-t", "tree", "-w", "/dev/null"]);
    let root = git(&clone, &["commit-tree", &empty, "-m", "an invented root"]);
    std::fs::write(&heads, format!("{root}\n")).unwrap();
    for _ in 0..2 {
        let a = f.stopped("objects_import_failed");
        assert_eq!(step(&a), "descent", "{a}");
        assert_eq!(branch(&f), before);
    }
    assert_eq!(f.launches, launches, "no stage started");
    let calls = f.calls.len();
    f.set_unit(json!({"state": "dropped"}));
    let (a, _) = f.ok();
    assert_eq!(a["cleanup"]["worktree"], "removed", "{a}");
    for d in OWN {
        assert!(!home.join(d).exists(), "{d}");
    }
    assert_eq!(calls_with(&f, calls, "rev-list"), 0);
    assert_eq!(calls_with(&f, calls, "update-ref"), 0);
}

/// `ap unit approve` in its key form on the scratch store: the answer, or the refusal, `after` and `unit`.
#[allow(
    clippy::type_complexity,
    reason = "the three outputs of the call, as the command prints them"
)]
fn approve_keyed(
    f: &mut F,
    words: &[&str],
) -> Result<Value, (Failure, Option<String>, Option<String>)> {
    let mut argv: Vec<std::ffi::OsString> = words.iter().map(Into::into).collect();
    argv.extend(["--store", STORE].map(Into::into));
    let (mut after, mut unit) = (None, None);
    forks::settled();
    approve_key_form(f, &argv, &mut after, &mut unit).map_err(|e| (e, after, unit))
}

// spec: specs/ap/unit-run.md#R52
#[test]
fn r52_key_form_of_approve_resolves_a_prefix_of_the_head_from_the_unit_read() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    let head = a["head"].as_str().unwrap().to_owned();
    let reason = "Read the diff.";
    // Checked before any call: the session, the form, the head's form.
    f.env.retain(|(k, _)| k != "CLAUDE_CODE_SESSION_ID");
    f.calls.clear();
    let (e, after, unit) =
        approve_keyed(&mut f, &[KEY, "--head", &head[..7], "--reason", reason]).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), after, unit),
        ("usage", "session", None, None)
    );
    for words in [
        &[KEY, "--reason", reason][..],
        &[KEY, "--head", &head[..7]],
        &["--head", &head[..7], "--reason", reason],
        &[
            KEY,
            "--head",
            &head[..7],
            "--head",
            &head[..7],
            "--reason",
            reason,
        ],
        &[
            KEY,
            "--head",
            &head[..7],
            "--reason",
            reason,
            "--colour",
            "x",
        ],
    ] {
        let (e, ..) = approve_keyed(&mut f, words).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{words:?}");
    }
    let upper = "ABCDEF012345";
    let long = format!("{head}0");
    for bad in [&head[..6], upper, long.as_str(), "abcdefg-"] {
        let (e, ..) = approve_keyed(
            &mut f,
            &[
                KEY,
                "--session",
                "lead-1",
                "--head",
                bad,
                "--reason",
                reason,
            ],
        )
        .unwrap_err();
        assert_eq!(
            (e.code, e.field.as_str()),
            ("invalid_input", "head"),
            "{bad}"
        );
        // The request form refuses the same head as the key form, a short one too.
        let r = json!({"request_id": "ap-x", "head": bad, "reason": reason});
        let (same, _) = f.decide("approve", "lead-1", r).unwrap_err();
        assert_eq!((same.code, same.field), (e.code, e.field));
    }
    assert!(f.actions().is_empty(), "{:?}", f.actions());
    // Another session than the intent's Lead, by the environment's variable: the request form's refusal.
    f.env
        .push(("CLAUDE_CODE_SESSION_ID".into(), "someone-else".into()));
    let (e, after, unit) =
        approve_keyed(&mut f, &[KEY, "--head", &head[..7], "--reason", reason]).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail, after, unit.as_deref()),
        ("not_the_lead", "session", &json!("lead-1"), None, Some(KEY))
    );
    // A prefix that is not the head's: the digits followed by zeros, refused by the store as the
    // request form with that head is.
    let other = if head.starts_with('0') {
        "1111111"
    } else {
        "0000000"
    };
    let padded = format!("{other:0<40}");
    let (e, after, _) = approve_keyed(
        &mut f,
        &[
            "--session",
            "lead-1",
            KEY,
            "--head",
            other,
            "--reason",
            reason,
        ],
    )
    .unwrap_err();
    let r = json!({"request_id": "ap-p", "head": padded, "reason": reason});
    let (same, same_after) = f.decide("approve", "lead-1", r).unwrap_err();
    assert_eq!(
        (store_code(&e), e.field.as_str(), after),
        ("head_differs".into(), "approve", None)
    );
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail),
        (same.code, same.field.as_str(), &same.detail)
    );
    assert_eq!(same_after, None);
    let sent: Vec<Value> = f
        .bodies("approve_unit")
        .iter()
        .map(|b| b["parameters"]["head"].clone())
        .collect();
    assert_eq!(sent, [json!(padded), json!(padded)]);
    // The prefix of the head: the unit's head is sent, with a request id drawn anew and the agent
    // `--agent` names.
    let answer = approve_keyed(
        &mut f,
        &[
            KEY,
            "--head",
            &head[..7],
            "--reason",
            reason,
            "--session",
            "lead-1",
            "--agent",
            "lead-b",
        ],
    )
    .unwrap();
    assert_eq!(
        (
            &answer["unit"],
            &answer["outcome"],
            &answer["approved_head"]
        ),
        (&json!(KEY), &json!("applied"), &json!(head))
    );
    let body = f.bodies("approve_unit").pop().unwrap();
    let rid = body["request_id"].as_str().unwrap();
    assert!(
        rid.starts_with("uk-") && rid.ends_with("-approve") && rid.len() == 43,
        "{rid}"
    );
    assert_eq!(
        (
            &body["role"],
            &body["agent"],
            &body["session"],
            &body["parameters"]["head"]
        ),
        (
            &json!("lead"),
            &json!("lead-b"),
            &json!("lead-1"),
            &json!(head)
        )
    );
    // Forty digits are sent as given.
    let again = approve_keyed(
        &mut f,
        &[
            KEY,
            "--head",
            &head,
            "--reason",
            reason,
            "--session",
            "lead-1",
        ],
    )
    .unwrap();
    assert_eq!(again["approved_head"], json!(head));
}

// spec: specs/ap/unit-run.md#R52
#[test]
fn r52_key_form_of_approve_reads_no_standard_input_and_reject_has_none() {
    let ap = |args: &[&str]| {
        let mut child = forks::forking(|| {
            Command::new(env!("CARGO_BIN_EXE_ap"))
                .args(args)
                .env_remove("ONT_ROLE")
                .env_remove("CLAUDE_CODE_SESSION_ID")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
        })
        .unwrap();
        // The pipe stays open and empty while the call runs: a read of it would never end.
        let stdin = child.stdin.take();
        let out = child.wait_with_output().unwrap();
        drop(stdin);
        let e: Value = serde_json::from_slice(&out.stderr).unwrap();
        (out.status.code(), e)
    };
    let (status, e) = ap(&["unit", "approve", KEY, "--head", "abcdef0", "--reason", "r"]);
    assert_eq!(
        (status, e),
        (
            Some(2),
            json!({"error": {"code": "usage", "field": "session", "detail": null, "after": null,
                "unit": null}})
        )
    );
    let (status, e) = ap(&["unit", "reject", KEY, "--reason", "r", "--session", "s"]);
    assert_eq!(
        (status, &e["error"]["code"], &e["error"]["field"]),
        (Some(2), &json!("usage"), &json!("args"))
    );
    let help = forks::forking(|| {
        Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["unit", "--help"])
            .output()
    })
    .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(
        help.contains(
            "ap unit approve <key> --head <hex> --reason <text> [--store <path>] [--session <id>] [--agent <name>]"
        ),
        "{help}"
    );
}

/// Whether `c` is a call of `git` whose words end in `tail`.
fn git_ends(c: &(String, Vec<String>, Value), tail: &[&str]) -> bool {
    c.0 == "git" && c.1.len() >= tail.len() && c.1[c.1.len() - tail.len()..] == *tail
}
const PACK_READ: [&str; 4] = ["config", "--local", "--get", "gc.packRefs"];
const PACK_WRITE: [&str; 4] = ["config", "--local", "gc.packRefs", "false"];

// spec: specs/ap/unit-run.md#R53
#[test]
fn r53_the_run_sets_gc_pack_refs_false_before_it_writes_the_branch() {
    // A clone with no `gc.packRefs`: a run that reaches the implementer leaves it `false`, written
    // with R39's words before the worktree is made.
    let mut f = F::new();
    let clone = f.t.join("clone");
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str()),
        (Some("accepted"), Some("approve")),
        "{a}"
    );
    assert!(f.launches >= 1);
    assert_eq!(git(&clone, &PACK_READ), "false");
    let write = f.first(|c| git_ends(c, &PACK_WRITE)).unwrap();
    let words = &f.calls[write].1;
    let at = words.iter().position(|w| w == "config").unwrap();
    assert!(at >= 4 && words[at - 4..at] == SAFE, "{words:?}");
    let add = f
        .first(|c| c.0 == "git" && c.1.windows(2).any(|w| w == ["worktree", "add"]))
        .unwrap();
    assert!(write < add, "{write} {add}");
    let read = f.first(|c| git_ends(c, &PACK_READ)).unwrap();
    assert!(read < write);
    // A second call of the same unit, now accepted: one read, no write.
    let from = f.calls.len();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "accepted", "{a}");
    let later = &f.calls[from..];
    assert_eq!(later.iter().filter(|c| git_ends(c, &PACK_READ)).count(), 1);
    assert!(!later.iter().any(|c| git_ends(c, &PACK_WRITE)));
    // A merged or dropped unit's call is its cleanup alone: no `config` call.
    for state in ["merged", "dropped"] {
        f.set_unit(json!({"state": state}));
        let from = f.calls.len();
        f.ok();
        let config = f.calls[from..]
            .iter()
            .any(|c| c.0 == "git" && c.1.iter().any(|w| w == "config"));
        assert!(!config, "{state}");
    }

    // A clone with `gc.packRefs` true set locally ends `false`.
    let mut f = F::new();
    let clone = f.t.join("clone");
    git(&clone, &["config", "--local", "gc.packRefs", "true"]);
    git(&clone, &["branch", &format!("unit/{KEY}"), "main"]);
    f.stopped("branch_in_use");
    assert_eq!(git(&clone, &PACK_READ), "false");
    assert_eq!(
        f.calls.iter().filter(|c| git_ends(c, &PACK_WRITE)).count(),
        1
    );

    // Another write holding the clone's config lock: the run reads once more, then stops before
    // any worktree is made.
    let mut f = F::new();
    let clone = f.t.join("clone");
    let lock = clone.join(".git/config.lock");
    std::fs::write(&lock, "").unwrap();
    let a = f.stopped("git_failed");
    assert_eq!(a["stop_detail"], "config gc.packRefs", "{a}");
    assert_eq!(f.unit()["stop_detail"], "config gc.packRefs");
    let reads = f.calls.iter().filter(|c| git_ends(c, &PACK_READ)).count();
    let writes = f.calls.iter().filter(|c| git_ends(c, &PACK_WRITE)).count();
    assert_eq!((reads, writes), (2, 1));
    let add = f.first(|c| c.0 == "git" && c.1.windows(2).any(|w| w == ["worktree", "add"]));
    assert!(add.is_none());
    assert_eq!(f.launches, 0);
    std::fs::remove_file(&lock).unwrap();
    // Once the lock is gone, the stopped unit is taken back and the value written.
    f.steps(&["implement", "accept"]);
    assert_eq!(f.ok().0["state"], "merged");
    assert_eq!(git(&clone, &PACK_READ), "false");
    assert_eq!(f.bodies("resume_unit").len(), 1);
}

// spec: specs/ap/unit-run.md#R53
#[test]
fn r53_a_gc_in_the_clone_leaves_the_loose_branch_ref_and_its_directory() {
    use std::os::unix::fs::MetadataExt;
    // After a run made the worktree and the branch, a gc keeps the ref's directory and loose ref.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    let clone = f.t.join("clone");
    let holder = clone.join(".git/refs/heads/unit");
    let loose = holder.join(KEY);
    assert!(loose.symlink_metadata().unwrap().file_type().is_file());
    let before = holder.symlink_metadata().unwrap();
    assert!(before.file_type().is_dir());
    git(&clone, &["gc", "--quiet"]);
    let after = holder.symlink_metadata().unwrap();
    assert!(after.file_type().is_dir());
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    assert!(loose.symlink_metadata().unwrap().file_type().is_file());
    // The control: a gc that packs refs removes the directory a handle holds open.
    let f = F::new();
    let clone = f.t.join("clone");
    git(&clone, &["branch", "unit/x"]);
    let holder = clone.join(".git/refs/heads/unit");
    let held = std::fs::File::open(&holder).unwrap();
    assert!(held.metadata().unwrap().nlink() >= 2);
    git(&clone, &["-c", "gc.packRefs=true", "gc", "--quiet"]);
    assert_eq!(held.metadata().unwrap().nlink(), 0);
    let x = holder.join("x").symlink_metadata();
    assert!(!x.is_ok_and(|m| m.file_type().is_file()));
}

/// A commit of `main` pushed from elsewhere whose `specs/w.md` is `text`: the commit.
fn main_with(f: &F, text: &str) -> String {
    let other = f.t.join("other");
    if !other.exists() {
        f.push_from_elsewhere("main", "notes-a.md");
    }
    std::fs::create_dir_all(other.join("specs")).unwrap();
    std::fs::write(other.join("specs/w.md"), text).unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "--quiet", "-m", "invented requirement"]);
    git(
        &other,
        &["push", "--quiet", "origin", "HEAD:refs/heads/main"],
    );
    git(&other, &["rev-parse", "HEAD"])
}
/// A review that accepted the unit's page as it is now, with the base `base`, closed at `closed`.
fn page_accepted(f: &mut F, key: &str, base: &str, closed: &str) {
    let review = json!({"kind": "page", "unit": oid("unit", KEY), "status": "closed",
        "verdict": "accept", "head": page_digest(KEY, &f.unit()), "base": base,
        "started_at": "2026-11-18T00:00:00Z", "closed_at": closed});
    f.put("review", key, review);
}

// spec: specs/ap/unit-run.md#R54
#[test]
fn r54_a_cited_requirement_changed_since_a_page_review_stops_nothing() {
    // The run compares no cited requirement (schema version 40): a page review's base is no reference.
    let mut f = F::new();
    let b = main_with(&f, "- R1: a widget is listed once.\n");
    main_with(&f, "- R1: a widget is listed twice.\n");
    f.set_unit(json!({"specs": ["specs/w.md#R1", "specs/w.md"]}));
    page_accepted(&mut f, "page-1", &b, "2026-11-18T01:00:00Z");
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    assert!(f.launches >= 1);
    assert!(
        !f.actions().iter().any(|a| a == "stop_unit"),
        "{:?}",
        f.actions()
    );
}

// spec: specs/ap/unit-run.md#R55
#[test]
fn r55_start_unit_review_and_leftover_close_run_write_waste_fields() {
    // 1. Implementer -> repair -> fixer -> accept: round 1 names implementer's run/family,
    //    round 2 names fixer's run/family (last author stage with a run_object.key).
    let mut f = F::new();
    f.set_unit(json!({
        "implementer": {"runtime": "claude", "model": "sonnet", "effort": "high"},
        "verifier": {"runtime": "claude", "model": "opus", "effort": "high"}
    }));
    f.steps(&["implement", "repair", "fix", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let impl_rec: Value =
        serde_json::from_slice(&std::fs::read(f.home().join("1.implementer.md.run.json")).unwrap())
            .unwrap();
    let fixer_rec: Value =
        serde_json::from_slice(&std::fs::read(f.home().join("3.fixer.md.run.json")).unwrap())
            .unwrap();
    let starts = f.bodies("start_unit_review");
    assert_eq!(starts.len(), 2);
    let p1 = &starts[0]["parameters"];
    assert_eq!(p1["runtime"], "claude");
    assert_eq!(p1["family"], "anthropic");
    assert_eq!(p1["author_run"]["object_type"], "run");
    assert_eq!(
        p1["author_run"]["native_key"],
        impl_rec["run_object"]["key"]
    );
    assert_eq!(p1["author_family"], "anthropic");
    let p2 = &starts[1]["parameters"];
    assert_eq!(p2["runtime"], "claude");
    assert_eq!(p2["family"], "anthropic");
    assert_eq!(p2["author_run"]["object_type"], "run");
    assert_eq!(
        p2["author_run"]["native_key"],
        fixer_rec["run_object"]["key"]
    );
    assert_eq!(p2["author_family"], "anthropic");

    // 2. No author record with a `run_object.key` -> `author_run` and `author_family` absent.
    //    Also test R7 leftover `close_run` writes `duration_seconds` computed from the record.
    let mut f = F::new();
    f.steps(&["implement", "accept", "accept"]);
    f.die_at_launch = Some(2);
    assert_eq!(f.refusal().status, 3);
    let (key, _) = f.packets()[0].clone();
    let record_path = f.t.join(format!("reviews/{key}.md.run.json"));
    f.cut(&record_path);
    // Give the cut verifier record a deterministic start 180s before f.wall.
    let mut cut_rec: Value = serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    cut_rec["start"] = json!("2026-12-09T10:00:00Z");
    cut_rec["end"] = Value::Null;
    std::fs::write(&record_path, cut_rec.to_string()).unwrap();
    let close_wall_secs = ap::run::parse_rfc3339("2026-12-09T10:03:00Z").unwrap();
    f.wall = Some(UNIX_EPOCH + Duration::from_secs(close_wall_secs));
    // Clear `run_object.key` on the implementer record so the next verifier round has no author run.
    let impl_path = f.home().join("1.implementer.md.run.json");
    let mut impl_rec: Value = serde_json::from_slice(&std::fs::read(&impl_path).unwrap()).unwrap();
    impl_rec["run_object"]["key"] = Value::Null;
    std::fs::write(&impl_path, impl_rec.to_string()).unwrap();
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    // Verify leftover `close_run` wrote duration_seconds computed from the cut record read back.
    let read_back: Value = serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    let expected_dur = close_wall_secs
        .saturating_sub(ap::run::parse_rfc3339(read_back["start"].as_str().unwrap()).unwrap());
    let close_for_run2 = f
        .bodies("close_run")
        .into_iter()
        .rev()
        .find(|b| b["parameters"]["run"]["native_key"] == "run-2")
        .expect("close_run for run-2");
    assert_eq!(close_for_run2["parameters"]["state"], "killed");
    assert_eq!(
        close_for_run2["parameters"]["duration_seconds"],
        json!(expected_dur)
    );
    // Verify second verifier round omitted `author_run` and `author_family`.
    let last_start = f.bodies("start_unit_review").pop().unwrap();
    assert!(
        last_start["parameters"].get("author_run").is_none(),
        "{last_start}"
    );
    assert!(
        last_start["parameters"].get("author_family").is_none(),
        "{last_start}"
    );
    assert_eq!(last_start["parameters"]["runtime"], "claude");
    assert_eq!(last_start["parameters"]["family"], "anthropic");
}

// spec: specs/ap/unit-run.md#R37
// spec: specs/ap/merge.md#R2
#[test]
fn r37_carry_copies_merge_fields() {
    // 1. A carried accept copies pull_request, family, author_family, runtime and author_run from
    //    the source review so `ap merge request` finds the carried review for the PR and lands the
    //    unit through the merge train without a second verifier round.
    let mut f = F::new();
    f.policy(json!({"models": {"allowed": ["opus", "gpt-5"], "never": []}}));
    f.set_unit(json!({
        "implementer": {"runtime": "claude", "model": "opus", "effort": "high"},
        "verifier": {"runtime": "claude", "model": "gpt-5", "effort": "xhigh"}
    }));
    f.train_queue = vec!["conflict", "ok"];
    f.steps(&["implement", "acceptoutside"]);
    let (a, status) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            a["rounds"].as_u64(),
            a["updates"].as_u64(),
            status
        ),
        (Some("merged"), Some(1), Some(1), 0),
        "{a}"
    );
    assert_eq!(f.launches, 2, "no second verifier stage after carry");
    assert_eq!(f.bodies("carry_review").len(), 1);
    let packets = f.packets();
    assert_eq!(packets.len(), 2);
    let (orig_key, orig) = &packets[0];
    let (carried_key, carried) = &packets[1];
    assert_eq!(carried["carried_from"]["native_key"], *orig_key);
    assert_eq!(carried["pull_request"], orig["pull_request"]);
    assert_eq!(carried["pull_request"], 7);
    assert_eq!(carried["family"], "openai");
    assert_eq!(carried["author_family"], "anthropic");
    assert_ne!(carried["family"], carried["author_family"]);
    assert_eq!(carried["runtime"], "claude");
    assert_eq!(carried["author_run"], orig["author_run"]);
    assert_eq!(carried["author_run"]["object_type"], "run");
    let mreqs = f.bodies("request_merge");
    assert_eq!(mreqs.len(), 2, "{mreqs:?}");
    assert_eq!(mreqs[1]["parameters"]["review"]["native_key"], *carried_key);
    assert_eq!(mreqs[1]["parameters"]["pull_request"], 7);
    assert_eq!(mreqs[1]["parameters"]["head"], a["head"]);

    // 2. A source review lacking any of the five copied fields causes the store to refuse
    //    `carry_review` with `rule_value_unavailable`, and the head goes to a verifier round.
    for missing in [
        "pull_request",
        "family",
        "author_family",
        "runtime",
        "author_run",
    ] {
        let mut f = F::new();
        f.set_unit(json!({"class": "contract"}));
        f.steps(&["implement", "acceptoutside", "accept"]);
        let (first_ans, _) = f.ok();
        assert_eq!(first_ans["waits_for"], "approve", "{missing}: {first_ans}");
        let orig_key = f.packets()[0].0.clone();
        f.objects
            .get_mut(&k("review", &orig_key))
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove(missing);
        f.set_unit(json!({"state": "running"}));
        let (b, status) = f.ok();
        assert_eq!(
            (
                b["state"].as_str(),
                b["rounds"].as_u64(),
                f.launches,
                status
            ),
            (Some("accepted"), Some(2), 3, 0),
            "{missing}: {b}"
        );
        assert_eq!(f.bodies("carry_review").len(), 1, "{missing}");
        assert!(b.get("carried").is_none(), "{missing}: {b}");
        assert!(f.update_files().is_empty(), "{missing}");
        assert_eq!(f.bodies("start_unit_review").len(), 2, "{missing}");
    }
}

// spec: specs/ap/ci.md#R7
// spec: specs/ap/unit-run.md#R17
// spec: specs/ap/unit-run.md#R19
#[test]
fn r17_passed_local_check_record_starts_verifier_without_rerunning_ap_check() {
    // 1. A head with a passed `./check` record in `AP_CHECKS_LOG` starts the verifier directly
    //    without `ap unit run` running `ap check` again.
    let mut f = F::new();
    f.steps(&["implementchecked", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert!(
        f.local_checks.is_empty(),
        "ap check must not run again when checks.jsonl has a passed ./check: {:?}",
        f.local_checks
    );
    assert_eq!(
        f.readies.len(),
        1,
        "draft PR marked ready once after accept"
    );
    assert!(!f.pr_draft);

    // 2. Partial checks (`./check lint`, `./check test`), non-zero exits, and other repos do NOT
    //    satisfy the local check requirement: `ap unit run` runs `ap check` itself.
    let mut f = F::new();
    f.steps(&["implementpartial", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(
        f.local_checks.len(),
        1,
        "partial/failing/other-repo records must trigger ap check: {:?}",
        f.local_checks
    );
}

// spec: specs/ap/ci.md#R7
// spec: specs/ap/unit-run.md#R17
// spec: specs/ap/unit-run.md#R18
// spec: specs/ap/unit-run.md#R21
#[test]
fn r17_accept_then_required_check_fails_goes_to_repair() {
    // 1. Verifier accepts draft head H1 -> gate marks PR ready once -> required check fails ->
    //    unit goes back to implementer (fixer) counted as repair #1 -> fixer pushes H2 ->
    //    verifier second look accepts H2 -> required check passes -> merges H2 without a second
    //    `gh pr ready`.
    let mut f = F::new();
    f.check_queue = vec!["FAILURE", "SUCCESS"];
    f.steps(&["implement", "accept", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            status,
            a["rounds"].as_u64(),
            a["repairs"].as_u64()
        ),
        (Some("merged"), 0, Some(2), Some(1)),
        "{a}"
    );
    assert_eq!(f.launches, 4, "implementer, verifier 1, fixer, verifier 2");
    assert_eq!(
        f.readies.len(),
        1,
        "ready mark made once across the whole unit: {:?}",
        f.readies
    );
    // Fixer resumed the implementer's session and received the required-check report read-only.
    let (fixer_line, fixer_prompt) = f.launch(3);
    assert!(
        fixer_line.contains(&format!("--resume {}", f.session_of(1))),
        "{fixer_line}"
    );
    assert!(fixer_prompt.contains("Check report: "), "{fixer_prompt}");
    let report_path = fixer_prompt
        .lines()
        .find_map(|l| l.strip_prefix("Check report: "))
        .unwrap();
    let report_text = std::fs::read_to_string(report_path).unwrap();
    assert!(report_text.contains("Check: rust"), "{report_text}");
    assert!(report_text.contains("State: FAILURE"), "{report_text}");
    assert!(
        f.wraps[2]
            .windows(3)
            .any(|w| w[0] == "--ro-bind" && w[1] == report_path && w[2] == report_path),
        "check report must be mounted read-only in fixer view: {:?}",
        f.wraps[2]
    );
    // Verifier round 2 resumed as a second look after the repair.
    let (second_line, second_prompt) = f.launch(4);
    assert!(
        second_line.contains(&format!("--resume {}", f.session_of(2))),
        "{second_line}"
    );
    assert!(
        second_prompt.contains("What moved it: the author's repair\n"),
        "{second_prompt}"
    );
    // Only H2 (accepted AND check passed) was accepted and requested for merge.
    let accepted = f.bodies("accept_unit");
    assert_eq!(accepted.len(), 1);
    assert_eq!(accepted[0]["parameters"]["head"], a["head"]);
    assert_eq!(f.merge_requests(), 1);

    // 2. Third-repair limit (R21): 2 verifier repairs + 1 failed required check after accept = 3
    //    repairs -> stops `repair_limit` with `repairs: 3` and launches no 3rd fixer.
    let mut f = F::new();
    f.check = "FAILURE";
    f.steps(&[
        "implement",
        "repair",
        "fix",
        "repair",
        "fix",
        "accept",
        "fix",
    ]);
    let a = f.stopped("repair_limit");
    assert_eq!(
        (a["repairs"].as_u64(), a["rounds"].as_u64(), f.launches),
        (Some(3), Some(3), 6),
        "{a}"
    );
    assert!(f.bodies("accept_unit").is_empty());

    // 3. Mixed order: 1 check repair + 2 verifier repairs = 3 repairs -> stops `repair_limit`.
    let mut f = F::new();
    f.check_queue = vec!["FAILURE", "SUCCESS"];
    f.steps(&[
        "implement",
        "accept",
        "fix",
        "repair",
        "fix",
        "repair",
        "fix",
    ]);
    let a = f.stopped("repair_limit");
    assert_eq!(
        (a["repairs"].as_u64(), a["rounds"].as_u64(), f.launches),
        (Some(3), Some(3), 6),
        "{a}"
    );

    // 4. Guarded contract unit: a failed required check sends to repair BEFORE `accept_unit` /
    //    Lead approval; once the repaired head passes both verifier and gate, it waits for approval.
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.approval(json!({"contract": "verifier", "guarded": ["src/**"], "sample": 2}));
    f.check_queue = vec!["FAILURE", "SUCCESS"];
    f.steps(&["implement", "accept", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!(
        (
            a["state"].as_str(),
            a["waits_for"].as_str(),
            a["repairs"].as_u64(),
            status
        ),
        (Some("accepted"), Some("approve"), Some(1), 0),
        "{a}"
    );
    assert_eq!(f.bodies("accept_unit").len(), 1);
    assert_eq!(f.bodies("accept_unit")[0]["parameters"]["head"], a["head"]);
    assert_eq!(f.readies.len(), 1);
}

// spec: specs/ap/ci.md#R7
// spec: specs/ap/unit-run.md#R17
#[test]
fn r17_fixer_push_keeps_pr_draft_and_ready_mark_runs_once_after_accept() {
    // 1. Verifier returns `repair` on H1 -> fixer pushes H2 -> PR stays a draft until verifier
    //    accepts H2, and only then does the gate mark the PR ready once.
    let mut f = F::new();
    f.steps(&["implement", "repair", "nothing"]);
    f.stopped("repair_refused");
    assert!(
        f.pr_draft,
        "PR must remain a draft during verifier repair and fixer round"
    );
    assert!(
        f.readies.is_empty(),
        "no gh pr ready before accept: {:?}",
        f.readies
    );
    assert_eq!(f.gate_polls, 0, "no gate poll before accept");

    // 2. Full repair round: implement -> verifier repair -> fixer push (still draft!) ->
    //    verifier accept -> gate marks ready ONCE -> merged.
    let mut f = F::new();
    f.steps(&["implement", "repair", "fix", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(
        f.readies.len(),
        1,
        "gh pr ready called once: {:?}",
        f.readies
    );
    // The ready call occurred AFTER the accepting review closed, never before the fixer.
    let closed_accept = f
        .calls
        .iter()
        .rposition(|c| {
            c.0 == "ont"
                && c.1[..2] == ["action", "apply"]
                && c.2["action_type"] == "close_unit_review"
                && c.2["parameters"]["verdict"] == "accept"
        })
        .unwrap();
    let ready_call = f
        .first(|c| c.0 == "gh" && c.1[..2] == ["pr", "ready"])
        .unwrap();
    let accepted_call = f
        .first(|c| {
            c.0 == "ont" && c.1[..2] == ["action", "apply"] && c.2["action_type"] == "accept_unit"
        })
        .unwrap();
    assert!(
        closed_accept < ready_call && ready_call < accepted_call,
        "ready must run after verifier accept and before accept_unit ({closed_accept} < {ready_call} < {accepted_call})"
    );
    assert!(!f.pr_draft);
}

/// The default policy's accounts, with `extra` over them.
fn accounts_with(f: &F, extra: Value) -> Value {
    let mut a = json!({"claude/implementer": [f.p("a1")], "claude/fixer": [f.p("a1"), f.p("a3")],
        "claude/reviewer": [f.p("a2")], "claude": [f.p("a3")]});
    for (k, v) in extra.as_object().unwrap() {
        a[k] = v.clone();
    }
    a
}
/// A policy with `routing.cross_family` true and a `quota_routing` whose other family (`gpt-5`, run on Claude) is
/// read on the verifier's account `a2`, observed at `used` of its five-hour window.
fn admission_fixture(f: &mut F, used: f64) {
    f.policy(json!({
        "models": {"allowed": ["opus", "sonnet", "gpt-5"], "never": []},
        "accounts": accounts_with(f, json!({})),
        "routing": {"cross_family": true},
        "quota_routing": {"min_remaining_percent": 15, "tiers": {"large": [
            {"runtime": "claude", "model": "opus", "effort": "high"},
            {"runtime": "claude", "model": "gpt-5", "effort": "high"}
        ]}}
    }));
    let at = now();
    f.put(
        "run",
        "quota-a2",
        json!({"runtime": "claude", "account": "a2", "started_at": at, "ended_at": at,
            "limit": json!({"window": "five_hour", "utilization": used}).to_string()}),
    );
}

// spec: specs/ap/unit-run.md#R19
#[test]
fn r19_the_default_policy_records_no_admission_and_stops_nothing_new() {
    // policy {} with Claude Opus on both sides: as on the base.
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    let start = f.bodies("start_unit_review");
    assert_eq!(start.len(), 1);
    let p = &start[0]["parameters"];
    assert_eq!(
        (&p["family"], &p["author_family"]),
        (&json!("anthropic"), &json!("anthropic"))
    );
    assert!(p.get("same_family_admitted").is_none(), "{p}");
}

// spec: specs/ap/unit-run.md#R19
// spec: specs/ap/policy.md#R22
#[test]
fn r19_a_same_family_look_under_cross_family_stops_fail_closed_before_the_stage() {
    // Under fail-closed `routing.cross_family: true`, even when every other family reads under 15%
    // (account at 5%), same-family is NEVER admitted: the unit stops `cross_family_unavailable`
    // before `start_unit_review` and no verifier stage is launched.
    for used in [0.95, 0.5] {
        let mut f = F::new();
        admission_fixture(&mut f, used);
        f.steps(&["implement", "accept"]);
        let a = f.stopped("cross_family_unavailable");
        assert!(f.bodies("start_unit_review").is_empty(), "{used}: {a}");
        assert_eq!(f.launches, 1, "{used}: {a}");
    }
    // Missing `quota_routing` under `cross_family: true` also stops fail-closed before the stage.
    let mut f = F::new();
    f.policy(json!({
        "models": {"allowed": ["opus", "gpt-5"], "never": []},
        "accounts": accounts_with(&f, json!({})),
        "routing": {"cross_family": true}
    }));
    f.set_unit(json!({"verifier": {"runtime": "claude", "model": "gpt-5", "effort": "high"}}));
    f.steps(&["implement", "accept"]);
    let a = f.stopped("cross_family_unavailable");
    assert!(f.bodies("start_unit_review").is_empty(), "{a}");
    assert_eq!(f.launches, 1, "{a}");
}

// spec: specs/ap/unit-run.md#R19
#[test]
fn r19_cross_family_false_records_a_same_family_look_and_a_cross_family_look_records_nothing() {
    let mut f = F::new();
    f.policy(json!({"routing": {"cross_family": false}}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let start = f.bodies("start_unit_review");
    assert_eq!(start[0]["parameters"]["same_family_admitted"], true);
    // A look on another family passes no member under `cross_family: false`.
    let mut f = F::new();
    f.policy(
        json!({"models": {"allowed": ["opus", "gpt-5"], "never": []},
        "routing": {"cross_family": false}}),
    );
    f.set_unit(json!({"verifier": {"runtime": "claude", "model": "gpt-5", "effort": "xhigh"}}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let start = f.bodies("start_unit_review");
    assert_eq!(start[0]["parameters"]["family"], "openai");
    assert!(
        start[0]["parameters"].get("same_family_admitted").is_none(),
        "{start:?}"
    );
    // Under `cross_family: true` with an `agy` implementer and measured healthy `claude/opus` verifier:
    // merges cleanly with `same_family_admitted` omitted.
    let mut f = F::new();
    f.agy_tiers();
    f.policy(json!({
        "models": {"allowed": ["opus", "gemini-4-neon-high", "gemini-4-neon-medium"], "never": []},
        "accounts": {
            "agy/implementer": [f.p("a4"), f.p("a5")],
            "agy/reviewer": [f.p("a5")],
            "claude/reviewer": [f.p("a2")],
            "claude": [f.p("a2")]
        },
        "routing": {"cross_family": true},
        "quota_routing": {
            "min_remaining_percent": 15,
            "tiers": {
                "review_large": [
                    {"runtime": "claude", "model": "opus", "effort": "high"},
                    {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"}
                ]
            }
        }
    }));
    f.set_unit(json!({
        "implementer": {"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"},
        "verifier": {"runtime": "claude", "model": "opus", "effort": "high"}
    }));
    let at = now();
    f.put(
        "run",
        "quota-a2",
        json!({"runtime": "claude", "account": "a2", "started_at": at, "ended_at": at,
            "limit": json!({"window": "five_hour", "utilization": 0.25}).to_string()}),
    );
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let start = f.bodies("start_unit_review");
    assert_eq!(start[0]["parameters"]["family"], "anthropic");
    assert_eq!(start[0]["parameters"]["author_family"], "google");
    assert!(
        start[0]["parameters"].get("same_family_admitted").is_none(),
        "{start:?}"
    );
}

// spec: specs/ap/unit-run.md#R37
// spec: specs/ap/merge.md#R2
#[test]
fn r37_a_carry_passes_the_admission_exactly_when_the_carried_review_holds_it() {
    // An admitted same-family review (cross_family false): the carry passes the parameter true, and the carried
    // review holds it.
    let mut f = F::new();
    f.policy(json!({"routing": {"cross_family": false}}));
    f.train_queue = vec!["conflict", "ok"];
    f.steps(&["implement", "acceptoutside"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let carried = f.bodies("carry_review");
    assert_eq!(carried.len(), 1);
    assert_eq!(carried[0]["parameters"]["same_family_admitted"], true);
    let packets = f.packets();
    assert_eq!(packets[1].1["same_family_admitted"], true);
    // A review without the record (policy {}): the carry passes nothing, as on the base.
    let mut f = F::new();
    f.train_queue = vec!["conflict", "ok"];
    f.steps(&["implement", "acceptoutside"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let carried = f.bodies("carry_review");
    assert_eq!(carried.len(), 1);
    assert!(
        carried[0]["parameters"]
            .get("same_family_admitted")
            .is_none()
    );
}

/// A first output of `ap check` with failed-test lines: Cargo's twice for one test of the binary its
/// `Running` line names, unittest's with a scratch path and a duration (R56).
const FLAKY_FIRST: &str = "     Running tests/widgets.rs (target/debug/deps/widgets-0123abcd)\nrunning 2 tests\ntest widgets::lists_once ... FAILED\ntest widgets::sorted ... ok\nFAIL: test_render (tests.test_page.Page) in /tmp/ap-x1/page.py 0.25s\ntest widgets::lists_once ... FAILED\n";
/// The failed-test lines of `FLAKY_FIRST` as the key's hash reads them: replaced, then sorted.
const FLAKY_LINES: &str = "FAIL: test_render (tests.test_page.Page) in X X\ntest widgets::lists_once ... FAILED\ntest widgets::lists_once ... FAILED";
const FLAKY_SUMMARY: &str = "flaky check: test_render (tests.test_page.Page) in /tmp/ap-x1/page.py 0.25s, widgets::lists_once failed once and passed on the rerun, unit widgets-list";
/// `ap check`'s refusal before any effect (`specs/ap/check.md` R3): exit 2, nothing on standard
/// output, one JSON line on standard error.
const CHECK_REFUSAL: &str =
    "{\"error\":{\"code\":\"origin_not_github\",\"field\":\"origin\",\"detail\":null}}\n";
fn hex12(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))[..12].to_owned()
}
impl F {
    /// The policy's `units` with `check_rerun` (`specs/ap/policy.md` R23).
    fn rerun_policy(&self, n: Value) {
        let units =
            json!({"directory": self.p("units"), "github": self.github(None), "check_rerun": n});
        self.policy(json!({"units": units}));
    }
    /// The kept base copy of `invented/widgets` (R57).
    fn base_copy(&self) -> PathBuf {
        self.t.join("units/_base/invented-widgets")
    }
    fn main_commit(&self) -> String {
        git(
            &self.t.join("origin.git"),
            &["rev-parse", "refs/heads/main"],
        )
    }
    fn wt_text(&self) -> String {
        self.wt().to_string_lossy().into_owned()
    }
    /// A unit whose first local check fails with `first`, and the ends of the runs of R56 and R57.
    fn failing(first: &'static str, then: &[(i32, &str, &str)]) -> Self {
        let f = F::new();
        f.rerun_policy(json!(1));
        let mut f = f;
        f.local_check_exit = 1;
        f.local_check_output = first;
        f.split_checks = (then.iter())
            .map(|(e, o, r)| (*e, (*o).to_owned(), (*r).to_owned()))
            .collect();
        f
    }
    /// The reads of the check runs of the base `commit` on the hosting service (R57).
    fn base_ci_reads(&self, commit: &str) -> usize {
        let path = format!("repos/invented/widgets/commits/{commit}/check-runs?per_page=100");
        let reads = self.calls.iter();
        reads
            .filter(|c| c.0 == "gh" && c.1 == ["api", path.as_str()])
            .count()
    }
}
fn words(w: &[&str]) -> Vec<String> {
    w.iter().map(|w| (*w).to_owned()).collect()
}
/// The ends of the runs alone of the two tests of `FLAKY_FIRST`, in the byte order of their names
/// (unittest's, then Cargo's), each passing.
const PASSED: [(i32, &str, &str); 2] = [
    (0, "", "Ran 1 test\n\nOK\n"),
    (0, "running 1 test\ntest widgets::lists_once ... ok\n", ""),
];
/// The ends of the runs alone of the two tests of `FLAKY_FIRST`, in the same order, each failing
/// again, unittest's at another scratch path and time.
const AGAIN: [(i32, &str, &str); 2] = [
    (
        1,
        "FAIL: test_render (tests.test_page.Page) in /tmp/ap-c9/page.py 3.1s\n",
        "",
    ),
    (101, "test widgets::lists_once ... FAILED\n", ""),
];
/// What `ap check <dir> --` runs for those two tests, each alone.
fn known_commands() -> Vec<Vec<String>> {
    vec![
        words(&[
            "python3",
            "-B",
            "-m",
            "unittest",
            "tests.test_page.Page.test_render",
        ]),
        words(&[
            "cargo",
            "test",
            "--locked",
            "--test",
            "widgets",
            "--",
            "--exact",
            "widgets::lists_once",
        ]),
    ]
}
/// `AGAIN` on the head, then on the base.
fn again_twice() -> Vec<(i32, &'static str, &'static str)> {
    AGAIN.iter().chain(AGAIN.iter()).copied().collect()
}

// spec: specs/ap/unit-run.md#R56
// spec: specs/ap/policy.md#R23
#[test]
fn r17_rerun_that_passes_goes_on_and_opens_the_flaky_finding() {
    let mut f = F::failing(FLAKY_FIRST, &PASSED);
    // An open flaky finding of the unit from an earlier pass; one of another unit, a closed one and
    // one of another kind name no line.
    let earlier = "flaky-check-000000000000-widgets-list";
    let earlier_summary =
        "flaky check: widgets::earlier failed once and passed on the rerun, unit widgets-list";
    let finding = |state: &str, kind: &str, unit: &str, summary: &str| {
        json!({"state": state, "kind": kind, "subject": oid("unit", unit), "summary": summary,
            "detector": "ap-unit", "severity": "act"})
    };
    f.put(
        "finding",
        earlier,
        finding("open", "incident", KEY, earlier_summary),
    );
    let other = finding("open", "incident", "other-unit", "flaky check: other");
    f.put("finding", "flaky-check-ffffffffffff-other-unit", other);
    let closed = finding("closed", "incident", KEY, "flaky check: closed");
    f.put("finding", "flaky-check-111111111111-widgets-list", closed);
    let note = finding("open", "note", KEY, "sample: read");
    f.put("finding", "flaky-check-222222222222-widgets-list", note);
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    // One first check, each failed test once alone on the worktree, no base check.
    assert_eq!(f.local_checks.len(), 1);
    assert_eq!(f.split_dirs, [f.wt_text(), f.wt_text()]);
    assert_eq!(f.split_commands, known_commands());
    assert!(!f.t.join("units/_base").exists());
    let key = format!(
        "flaky-check-{}-{KEY}",
        hex12(&format!("invented/widgets\n{FLAKY_LINES}"))
    );
    let opened = f.bodies("open_finding");
    assert_eq!(opened.len(), 1, "{opened:?}");
    let p = &opened[0]["parameters"];
    assert_eq!(p["finding"]["native_key"], key);
    assert_eq!(
        (&p["kind"], &p["detector"], &p["severity"]),
        (&json!("incident"), &json!("ap-unit"), &json!("act"))
    );
    assert_eq!(
        (&p["subject"]["object_type"], &p["subject"]["native_key"]),
        (&json!("unit"), &json!(KEY))
    );
    assert_eq!(p["summary"], FLAKY_SUMMARY);
    assert_eq!(opened[0]["role"], "dispatch");
    let actions = f.actions();
    let at = |name: &str| actions.iter().position(|a| a == name);
    assert!(at("open_finding") < at("start_unit_review"), "{actions:?}");
    // The run applies no finding action but `open_finding`.
    assert!(
        !actions
            .iter()
            .any(|a| a.ends_with("_finding") && a != "open_finding"),
        "{actions:?}"
    );
    // The verifier's prompt ends with one line per open flaky finding of the unit, in key order.
    let started = f.bodies("start_unit_review");
    let prompt = started[0]["parameters"]["prompt"].as_str().unwrap();
    let prompt = std::fs::read_to_string(prompt).unwrap();
    let tail = format!(
        "(its body as the run read it before this round; a CLAIM to check, not a fact)\n{earlier_summary}\n{FLAKY_SUMMARY}\n"
    );
    assert!(prompt.ends_with(&tail), "{prompt}");
}

// spec: specs/ap/unit-run.md#R66
// spec: specs/ap/unit-run.md#R56
#[test]
fn r17_second_flake_of_the_same_tests_goes_on() {
    // The key is held already: the unit goes on as after a new key, to its verifier round.
    let mut f = F::failing(FLAKY_FIRST, &PASSED);
    f.refuse = Some(("open_finding", "revision_conflict"));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.split_dirs, [f.wt_text(), f.wt_text()], "no base check");
    let actions = f.actions();
    let at = |name: &str| actions.iter().position(|a| a == name);
    assert!(at("open_finding") < at("start_unit_review"), "{actions:?}");
    assert_eq!(f.bodies("start_unit_review").len(), 1);
    // No other finding action is applied.
    assert!(
        !actions
            .iter()
            .any(|a| a.ends_with("_finding") && a != "open_finding"),
        "{actions:?}"
    );

    // Any other refusal of that apply ends the call as R22 says.
    let mut f = F::failing(FLAKY_FIRST, &PASSED);
    f.refuse = Some(("open_finding", "not_granted"));
    f.steps(&["implement"]);
    let e = f.refusal();
    assert_eq!((e.code.as_str(), e.status), ("store_refused", 3), "{e:?}");
    assert_eq!(f.launches, 1);
    assert!(f.bodies("start_unit_review").is_empty());
}

// spec: specs/ap/unit-run.md#R57
#[test]
fn r17_rerun_and_base_fail_stops_base_check_failed() {
    for held in [false, true] {
        let mut f = F::failing(FLAKY_FIRST, &again_twice());
        if held {
            // The second failure of the same base: the key the store holds changes nothing.
            f.refuse = Some(("open_finding", "revision_conflict"));
        }
        let main = f.main_commit();
        f.steps(&["implement"]);
        let a = f.stopped("base_check_failed");
        // The detail of the last run on the base.
        assert_eq!(
            detail(&a),
            json!({"base": main, "exit": 101, "output": AGAIN[1].1, "scope": "base"})
        );
        let copy = f.base_copy();
        let wt = f.wt_text();
        assert_eq!(f.split_dirs, [wt.clone(), wt, text(&copy), text(&copy)]);
        let mut commands = known_commands();
        commands.extend(known_commands());
        assert_eq!(f.split_commands, commands);
        let opened = f.bodies("open_finding");
        assert_eq!(opened.len(), 1, "{opened:?}");
        let p = &opened[0]["parameters"];
        let key = format!(
            "base-check-failed-{}",
            hex12(&format!("invented/widgets\n{main}"))
        );
        assert_eq!(p["finding"]["native_key"], key);
        assert_eq!(
            p["summary"],
            format!("base check failed: invented/widgets at {main}")
        );
        assert_eq!(
            (&p["kind"], &p["detector"], &p["severity"]),
            (&json!("incident"), &json!("ap-unit"), &json!("act"))
        );
        assert_eq!(p["subject"]["native_key"], KEY);
        // The kept base copy: outside the unit's directory, its `origin` the GitHub address, a
        // detached checkout of the base, beside its lock; the base directory has mode 0700.
        assert!(!copy.starts_with(f.home()));
        assert_eq!(
            git(&copy, &["remote", "get-url", "origin"]),
            "https://github.com/invented/widgets"
        );
        assert_eq!(git(&copy, &["rev-parse", "HEAD"]), main);
        assert!(f.t.join("units/_base/invented-widgets.lock").is_file());
        assert_eq!(mode(&f.t.join("units/_base")) & 0o777, 0o700);
        // The unit's worktree and clone gain no remote, branch or worktree.
        let clone = f.t.join("clone");
        assert_eq!(git(&clone, &["remote"]), "origin");
        assert_eq!(git(&f.wt(), &["remote"]), "origin");
        let worktrees = git(&clone, &["worktree", "list", "--porcelain"]);
        assert_eq!(worktrees.matches("worktree ").count(), 2, "{worktrees}");
        let refs = git(&clone, &["for-each-ref", "--format=%(refname)"]);
        assert!(!refs.contains("_base"), "{refs}");
        assert_eq!(git(&f.wt(), &["status", "--porcelain"]), "");
        assert_eq!(f.launches, 1, "no verifier");
    }
}

// spec: specs/ap/unit-run.md#R56
// spec: specs/ap/unit-run.md#R57
// spec: specs/ap/policy.md#R23
#[test]
fn r17_rerun_fails_and_base_passes_stops_check_failed_scope_diff() {
    // With the member 0, a failed local check stops as R17 says: no rerun, no base check.
    let mut f = F::failing(FLAKY_FIRST, &[]);
    f.rerun_policy(json!(0));
    f.steps(&["implement"]);
    let d = detail(&f.stopped("check_failed"));
    assert_eq!(
        d,
        json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": FLAKY_FIRST})
    );
    assert!(f.split_dirs.is_empty());
    assert_eq!(f.local_commands, [words(&["./check"])]);

    // Both tests fail again on the head, Cargo's passes on the base: the cause lies in the diff, with
    // the output of the head's run that failed it again. `output` is cut first, so that the detail
    // holds within 1,000 bytes with `rerun` and `base` whole.
    let long = format!(
        "test widgets::lists_once ... FAILED\n{}rerun tail\n",
        "\"".repeat(3000)
    );
    let long: &'static str = Box::leak(long.into_boxed_str());
    let base_ok = (0, "test widgets::lists_once ... ok\n", "");
    let mut f = F::failing(
        FLAKY_FIRST,
        &[AGAIN[0], (101, long, "\"quoted\"\n"), AGAIN[0], base_ok],
    );
    let main = f.main_commit();
    f.steps(&["implement"]);
    let a = f.stopped("check_failed");
    let raw = a["stop_detail"].as_str().unwrap();
    assert!(raw.len() <= 1000, "{}", raw.len());
    let d = detail(&a);
    assert_eq!(
        (&d["scope"], &d["exit"], &d["rerun"], &d["base"]),
        (
            &json!("diff"),
            &json!(1),
            &json!({"exit": 101}),
            &json!({"commit": main, "exit": 0})
        ),
        "{d}"
    );
    assert_eq!((&d["head"], &d["local"]), (&f.unit()["head"], &json!(true)));
    assert!(
        d["output"]
            .as_str()
            .unwrap()
            .ends_with("rerun tail\n\"quoted\"\n"),
        "{d}"
    );
    assert!(f.bodies("open_finding").is_empty());
    let (wt, copy) = (f.wt_text(), text(&f.base_copy()));
    assert_eq!(f.split_dirs, [wt.clone(), wt, copy.clone(), copy]);
    assert_eq!(f.base_ci_reads(&main), 0);

    // A first output without a failed-test line is never quarantined, and nothing runs again.
    let first = "invented local check failure\n";
    let mut f = F::failing(first, &[]);
    f.steps(&["implement"]);
    let d = detail(&f.stopped("check_failed"));
    assert_eq!(
        d,
        json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": first,
            "scope": "diff"})
    );
    assert!(f.split_dirs.is_empty());
    assert!(f.bodies("open_finding").is_empty());
    assert_eq!(f.launches, 1, "no verifier");
}

// spec: specs/ap/unit-run.md#R56
// spec: specs/ap/unit-run.md#R57
#[test]
fn r17_exit_that_is_no_test_result_stops_scope_platform() {
    let platform = |f: &mut F, exit: i32, output: &str| {
        let d = detail(&f.stopped("check_failed"));
        assert_eq!(
            d,
            json!({"head": f.unit()["head"], "local": true, "exit": exit, "output": output,
                "scope": "platform"})
        );
        assert!(f.bodies("open_finding").is_empty());
        assert_eq!(f.launches, 1, "no verifier");
    };
    // The first check is refused by `ap check` before any effect: nothing runs again.
    let mut f = F::failing(CHECK_REFUSAL, &[]);
    f.local_check_exit = 2;
    f.steps(&["implement"]);
    platform(&mut f, 2, CHECK_REFUSAL);
    assert!(f.split_dirs.is_empty());

    // The run of the first test alone is refused: no other run, no base check.
    let mut f = F::failing(FLAKY_FIRST, &[(2, "", CHECK_REFUSAL)]);
    f.steps(&["implement"]);
    platform(&mut f, 2, CHECK_REFUSAL);
    assert_eq!(f.split_dirs, [f.wt_text()]);

    // That run's engine could not be built.
    let missing = "engine_missing@ci/engine.sh: cargo build failed\n";
    let mut f = F::failing(FLAKY_FIRST, &[(3, "step: engine\n", missing)]);
    f.steps(&["implement"]);
    platform(&mut f, 3, &format!("step: engine\n{missing}"));
    assert_eq!(f.split_dirs, [f.wt_text()]);

    // Both tests failed again, the first run on the base is refused: no `base_check_failed`, no
    // finding.
    let mut then = AGAIN.to_vec();
    then.push((2, "", CHECK_REFUSAL));
    let mut f = F::failing(FLAKY_FIRST, &then);
    f.steps(&["implement"]);
    platform(&mut f, 2, CHECK_REFUSAL);
    assert_eq!(f.split_dirs.len(), 3);

    // A tree without `engine/` (exit 2 without a JSON line) is a failed run that names none of its
    // tests: the head's own failure once the head's runs end, and the base is not checked.
    let no_engine = "engine_missing@check: no engine/\n";
    let mut f = F::failing(FLAKY_FIRST, &[(2, "", no_engine)]);
    f.steps(&["implement"]);
    let d = detail(&f.stopped("check_failed"));
    assert_eq!(
        d,
        json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": no_engine,
            "scope": "diff", "rerun": {"exit": 2}})
    );
    assert_eq!(f.split_dirs, [f.wt_text(), f.wt_text()]);
    assert!(!f.base_copy().exists());

    // Another run holds the base copy's lock past the wait: the exit and output of the head's last
    // run, reason `base_busy`, no run on the base.
    let mut f = F::failing(FLAKY_FIRST, &AGAIN);
    let base = f.t.join("units/_base");
    std::fs::create_dir_all(&base).unwrap();
    let held = std::fs::File::create(base.join("invented-widgets.lock")).unwrap();
    held.lock().unwrap();
    f.steps(&["implement"]);
    let d = detail(&f.stopped("check_failed"));
    assert_eq!(
        d,
        json!({"head": f.unit()["head"], "local": true, "exit": 101, "output": AGAIN[1].1,
            "scope": "platform", "reason": "base_busy"})
    );
    assert_eq!(f.split_dirs, [f.wt_text(), f.wt_text()]);
    let waited: Duration = f.pauses.iter().sum();
    assert!(waited >= Duration::from_secs(2_760), "{waited:?}");
    assert!(!f.base_copy().exists());
    drop(held);
}

/// The check runs of a base as the hosting service lists them (R57): one run of `rust` of GitHub
/// Actions, with its status and conclusion, beside an older failed one and another app's.
fn base_runs(status: &str, conclusion: Option<&str>) -> Value {
    json!({"total_count": 3, "check_runs": [
        {"id": 1, "name": "rust", "status": "completed", "conclusion": "failure",
            "started_at": "2026-01-01T00:00:00Z", "completed_at": "2026-01-01T00:10:00Z",
            "app": {"id": 15368, "slug": "github-actions"}},
        {"id": 2, "name": "rust", "status": status, "conclusion": conclusion,
            "started_at": "2026-01-02T00:00:00Z", "completed_at": "2026-01-02T00:10:00Z",
            "app": {"id": 15368, "slug": "github-actions"}},
        {"id": 3, "name": "rust", "status": "completed", "conclusion": "failure",
            "started_at": "2026-01-03T00:00:00Z", "completed_at": "2026-01-03T00:10:00Z",
            "app": {"id": 9, "slug": "invented-app"}}]})
}
/// The names of `FLAKY_FIRST` as the key's hash reads them, in byte order.
const KNOWN: [&str; 2] = [
    "test_render (tests.test_page.Page) in X X",
    "widgets::lists_once",
];

// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_green_base_ci_records_known_base_failures_and_continues() {
    // The finding is new, or seen again.
    for held in [false, true] {
        let mut f = F::failing(FLAKY_FIRST, &again_twice());
        f.base_ci = Some(base_runs("completed", Some("success")));
        if held {
            f.refuse = Some(("open_finding", "revision_conflict"));
        }
        let main = f.main_commit();
        f.steps(&["implement", "accept"]);
        let (a, status) = f.ok();
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        assert_eq!(a["known_base_failures"], json!(KNOWN), "{a}");
        // Each test alone on the worktree, then each alone in the kept copy; never the whole check.
        let copy = text(&f.base_copy());
        let wt = f.wt_text();
        assert_eq!(f.split_dirs, [wt.clone(), wt, copy.clone(), copy]);
        let mut commands = known_commands();
        commands.extend(known_commands());
        assert_eq!(f.split_commands, commands);
        assert_eq!(f.local_commands, [words(&["./check"])]);
        assert_eq!(f.base_ci_reads(&main), 1);
        let key = format!(
            "flaky-check-{}-{KEY}",
            hex12(&format!("invented/widgets\n{main}\n{}", KNOWN.join("\n")))
        );
        let summary = format!(
            "flaky check: {} failed on this host at the head and at the base {main}, whose required CI passed on the hosting service; the pull request's CI decides them, unit {KEY}",
            KNOWN.join(", ")
        );
        let opened = f.bodies("open_finding");
        assert_eq!(opened.len(), 1, "{opened:?}");
        let p = &opened[0]["parameters"];
        assert_eq!(
            (&p["finding"]["native_key"], &p["summary"]),
            (&json!(key), &json!(summary))
        );
        assert_eq!(
            (&p["kind"], &p["detector"], &p["severity"]),
            (&json!("incident"), &json!("ap-unit"), &json!("act"))
        );
        assert_eq!(p["subject"]["native_key"], KEY);
        // The verifier ran and the gate read the pull request's CI.
        assert_eq!(f.bodies("start_unit_review").len(), 1);
        assert!(f.gate_polls > 0);
        if !held {
            // The finding is open in the store: the verifier's prompt ends with its summary.
            let started = f.bodies("start_unit_review");
            let prompt = started[0]["parameters"]["prompt"].as_str().unwrap();
            let prompt = std::fs::read_to_string(prompt).unwrap();
            assert!(prompt.ends_with(&format!("{summary}\n")), "{prompt}");
        }
    }
}

// spec: specs/ap/unit-run.md#R56
// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_green_base_reruns_only_the_named_tests() {
    // The head names a test of a library, a test of an integration binary and a unittest; the
    // integration test passes alone, so only the other two run on the base.
    let head = "     Running unittests src/lib.rs (target/debug/deps/widgets_core-77aa)\ntest core::one ... FAILED\n     Running tests/lists.rs (target/debug/deps/lists-12ef)\ntest lists::two ... FAILED\nFAIL: test_page (tests.test_page.Page.test_page)\n";
    let core = (101, "test core::one ... FAILED\n", "");
    let page = (1, "FAIL: test_page (tests.test_page.Page.test_page)\n", "");
    let then = [core, (0, "test lists::two ... ok\n", ""), page, core, page];
    let mut f = F::failing(head, &then);
    f.base_ci = Some(base_runs("completed", Some("success")));
    let main = f.main_commit();
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    let known = ["core::one", "test_page (tests.test_page.Page.test_page)"];
    assert_eq!(a["known_base_failures"], json!(known), "{a}");
    let core = words(&[
        "cargo",
        "test",
        "--locked",
        "--lib",
        "--",
        "--exact",
        "core::one",
    ]);
    let lists = words(&[
        "cargo",
        "test",
        "--locked",
        "--test",
        "lists",
        "--",
        "--exact",
        "lists::two",
    ]);
    let page = words(&[
        "python3",
        "-B",
        "-m",
        "unittest",
        "tests.test_page.Page.test_page",
    ]);
    let expected = vec![core.clone(), lists, page.clone(), core, page];
    assert_eq!(f.split_commands, expected);
    for c in &f.split_commands {
        assert!(!c.iter().any(|w| w.ends_with("check")), "{c:?}");
    }
    // The finding names the tests that failed twice; the one that passed alone gets none.
    let key = format!(
        "flaky-check-{}-{KEY}",
        hex12(&format!("invented/widgets\n{main}\n{}", known.join("\n")))
    );
    let opened = f.bodies("open_finding");
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0]["parameters"]["finding"]["native_key"], key);
}

// spec: specs/ap/unit-run.md#R56
// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_green_base_reruns_a_unittest_of_a_directory_with_its_package() {
    // `unittest discover -s ci` names a test without its directory: the module is `ci/test_page.py`
    // of the tree, so each run names `ci.test_page...` and its output names it so.
    let id = "test_page.Page.test_page";
    let head = format!("FAIL: test_page ({id})\n");
    let again = format!("FAIL: test_page (ci.{id})\n");
    let first: &'static str = Box::leak(head.clone().into_boxed_str());
    let mut f = F::failing(first, &[(1, &again, ""), (1, &again, "")]);
    f.seed_main("ci/test_page.py");
    f.base_ci = Some(base_runs("completed", Some("success")));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(
        a["known_base_failures"],
        json!([format!("test_page ({id})")]),
        "{a}"
    );
    let command = words(&[
        "python3",
        "-B",
        "-m",
        "unittest",
        "ci.test_page.Page.test_page",
    ]);
    assert_eq!(f.split_commands, [command.clone(), command]);
    assert_eq!(f.split_dirs, [f.wt_text(), text(&f.base_copy())]);
}

// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_green_base_ci_and_a_named_test_that_passes_on_the_base_stops_check_failed_scope_diff() {
    // The run of Cargo's test on the base passes, or fails with no failed test, or names another.
    let ends: [(i32, &str, &str); 3] = [
        (0, "test result: ok\n", ""),
        (101, "error[E0425]: cannot find value `x`\n", ""),
        (
            1,
            "FAIL: test_other (tests.test_page.Page) in /tmp/ap-c9/page.py 3.1s\n",
            "",
        ),
    ];
    for end in ends {
        let mut f = F::failing(FLAKY_FIRST, &[AGAIN[0], AGAIN[1], AGAIN[0], end]);
        f.base_ci = Some(base_runs("completed", Some("success")));
        let main = f.main_commit();
        f.steps(&["implement"]);
        let d = detail(&f.stopped("check_failed"));
        assert_eq!(
            d,
            json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": AGAIN[1].1,
                "scope": "diff", "rerun": {"exit": 101},
                "base": {"commit": main, "exit": end.0}})
        );
        // Each test ran once on the base; no CI is read and no finding is applied.
        assert_eq!(f.split_dirs.len(), 4);
        assert_eq!(f.base_ci_reads(&main), 0);
        assert!(f.bodies("open_finding").is_empty());
        assert_eq!(f.launches, 1, "no verifier");
    }
}

// spec: specs/ap/unit-run.md#R56
// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_green_base_ci_and_a_test_of_the_head_alone_stops_check_failed_scope_diff() {
    // The run of Cargo's test alone on the head fails naming only another test, or fails with no
    // test named, or passes without the line of its test: the cause lies in the diff, with no base
    // run or finding.
    let ends: [(i32, &str); 3] = [
        (101, "test widgets::extra ... FAILED\n"),
        (101, "error[E0425]: cannot find value `x`\n"),
        (0, "running 0 tests\n"),
    ];
    for (exit, out) in ends {
        let mut f = F::failing(
            FLAKY_FIRST,
            &[AGAIN[0], (exit, out, ""), AGAIN[0], AGAIN[1]],
        );
        f.base_ci = Some(base_runs("completed", Some("success")));
        f.steps(&["implement"]);
        let d = detail(&f.stopped("check_failed"));
        assert_eq!(
            d,
            json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": out,
                "scope": "diff", "rerun": {"exit": exit}})
        );
        assert_eq!(f.split_dirs, [f.wt_text(), f.wt_text()]);
        assert!(!f.base_copy().exists());
        assert!(f.bodies("open_finding").is_empty());
        assert_eq!(f.launches, 1, "no verifier");
    }

    // A run on the base is no test result: `check_failed` with scope `platform`, no finding.
    let mut f = F::failing(FLAKY_FIRST, &[AGAIN[0], AGAIN[1], (2, "", CHECK_REFUSAL)]);
    f.base_ci = Some(base_runs("completed", Some("success")));
    f.steps(&["implement"]);
    let d = detail(&f.stopped("check_failed"));
    assert_eq!(
        d,
        json!({"head": f.unit()["head"], "local": true, "exit": 2, "output": CHECK_REFUSAL,
            "scope": "platform"})
    );
    assert!(f.bodies("open_finding").is_empty());
    assert_eq!(f.split_dirs.len(), 3);
}

// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_red_pending_missing_or_unreadable_base_ci_stops_base_check_failed() {
    let other_app = json!({"check_runs": [{"id": 4, "name": "rust", "status": "completed",
        "conclusion": "success", "app": {"id": 9, "slug": "invented-app"}}]});
    let cases = [
        Some(base_runs("completed", Some("failure"))),
        Some(base_runs("in_progress", None)),
        Some(json!({"check_runs": []})),
        Some(other_app),
        Some(json!({"message": "Not Found"})),
        None,
    ];
    for ci in cases {
        let mut f = F::failing(FLAKY_FIRST, &again_twice());
        f.base_ci = ci;
        let main = f.main_commit();
        f.steps(&["implement"]);
        let a = f.stopped("base_check_failed");
        assert_eq!(
            detail(&a),
            json!({"base": main, "exit": 101, "output": AGAIN[1].1, "scope": "base"})
        );
        assert!(a.get("known_base_failures").is_none(), "{a}");
        assert_eq!(f.split_dirs.len(), 4);
        let opened = f.bodies("open_finding");
        assert_eq!(opened.len(), 1, "{opened:?}");
        let key = format!(
            "base-check-failed-{}",
            hex12(&format!("invented/widgets\n{main}"))
        );
        assert_eq!(opened[0]["parameters"]["finding"]["native_key"], key);
        assert_eq!(f.launches, 1, "no verifier");
    }
}

// spec: specs/ap/unit-run.md#R56
#[test]
fn r56_a_build_failure_stops_without_a_rerun() {
    // A compile, format or lint error, alone or beside a failed test; a test binary that failed
    // without a failed test of its own; failed-test lines no command runs alone.
    let firsts: [&'static str; 7] = [
        "   Compiling widgets v0.1.0\nerror[E0425]: cannot find value `x` in this scope\nerror: could not compile `widgets`\n",
        "Diff in src/lib.rs at line 3:\nerror: invented format step failed\n",
        "     Running tests/widgets.rs (target/debug/deps/widgets-0123abcd)\ntest widgets::lists_once ... FAILED\nerror: invented clippy failure\n",
        "     Running tests/widgets.rs (target/debug/deps/widgets-0123abcd)\ntest widgets::lists_once ... FAILED\n     Running unittests src/lib.rs (target/debug/deps/widgets-77aa)\nerror: test failed, to rerun pass `--lib`\n",
        "test widgets::lists_once ... FAILED\n",
        "ERROR: invented step\n",
        "FAIL restore keeps the newest copy\n",
    ];
    for first in firsts {
        let mut f = F::failing(first, &[]);
        f.base_ci = Some(base_runs("completed", Some("success")));
        f.steps(&["implement"]);
        let d = detail(&f.stopped("check_failed"));
        assert_eq!(
            d,
            json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": first,
                "scope": "diff"}),
            "{first}"
        );
        assert!(f.split_dirs.is_empty(), "{first}");
        assert!(!f.base_copy().exists());
        assert!(f.bodies("open_finding").is_empty());
        assert_eq!(f.local_commands, [words(&["./check"])]);
        assert_eq!(f.launches, 1, "no verifier");
    }
}

// spec: specs/ap/unit-run.md#R56
#[test]
fn r56_a_failed_test_is_run_again_alone_on_the_head() {
    // Cargo's failed test with its captured output, whose `error:` line is the test's, not a step's;
    // the binary's own `error: test failed` names the binary of that test.
    let first = "     Running tests/widgets.rs (target/debug/deps/widgets-0123abcd)\nrunning 2 tests\ntest widgets::lists_once ... FAILED\ntest widgets::sorted ... ok\n\nfailures:\n\n---- widgets::lists_once stdout ----\nerror: invented assertion\n\nfailures:\n    widgets::lists_once\n\ntest result: FAILED. 1 passed; 1 failed\nerror: test failed, to rerun pass `--test widgets`\n";
    let mut f = F::failing(first, &[PASSED[1]]);
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    // One `./check`, then that test alone, never `./check` again.
    assert_eq!(f.local_commands, [words(&["./check"])]);
    assert_eq!(f.split_dirs, [f.wt_text()]);
    assert_eq!(f.split_commands, [known_commands()[1].clone()]);
    let key = format!(
        "flaky-check-{}-{KEY}",
        hex12("invented/widgets\ntest widgets::lists_once ... FAILED")
    );
    let opened = f.bodies("open_finding");
    assert_eq!(opened.len(), 1, "{opened:?}");
    let p = &opened[0]["parameters"];
    assert_eq!(p["finding"]["native_key"], key);
    assert_eq!(
        p["summary"],
        format!("flaky check: widgets::lists_once failed once and passed on the rerun, unit {KEY}")
    );
}

// spec: specs/ap/unit-run.md#R56
#[test]
fn r56_a_script_fail_line_is_a_failed_test_line() {
    // A script test's `FAIL <name>`, its script named by the summary line after it.
    let first = "check: scripts\nFAIL restore keeps the newest copy\ntest-backup-store: 1 FAILED\n";
    let script = words(&["bash", "scripts/test-backup-store.sh"]);
    let name = "restore keeps the newest copy";

    // It passes alone: a chance failure, its line in the key.
    let mut f = F::failing(first, &[(0, "test-backup-store: ok\n", "")]);
    f.seed_main("scripts/test-backup-store.sh");
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.split_commands, std::slice::from_ref(&script));
    let key = format!(
        "flaky-check-{}-{KEY}",
        hex12(&format!("invented/widgets\nFAIL {name}"))
    );
    let opened = f.bodies("open_finding");
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0]["parameters"]["finding"]["native_key"], key);
    assert_eq!(
        opened[0]["parameters"]["summary"],
        format!("flaky check: {name} failed once and passed on the rerun, unit {KEY}")
    );

    // It fails alone on the head and on the base, whose CI is green: a known base failure.
    let again = (
        1,
        "FAIL restore keeps the newest copy\ntest-backup-store: 1 FAILED\n",
        "",
    );
    let mut f = F::failing(first, &[again, again]);
    f.seed_main("scripts/test-backup-store.sh");
    f.base_ci = Some(base_runs("completed", Some("success")));
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(a["known_base_failures"], json!([name]), "{a}");
    assert_eq!(f.split_commands, [script.clone(), script]);
    assert_eq!(f.split_dirs, [f.wt_text(), text(&f.base_copy())]);

    // A script the tree does not hold names no test: a failed step, nothing runs again.
    let mut f = F::failing(first, &[]);
    f.steps(&["implement"]);
    let d = detail(&f.stopped("check_failed"));
    assert_eq!((&d["scope"], &d["output"]), (&json!("diff"), &json!(first)));
    assert!(f.split_dirs.is_empty());
}

// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_a_test_failed_twice_runs_alone_on_the_base() {
    // The unittest passes alone on the head, Cargo's test fails again: only Cargo's runs on the
    // base, once, alone; it fails there and the base's CI is green.
    let mut f = F::failing(FLAKY_FIRST, &[PASSED[0], AGAIN[1], AGAIN[1]]);
    f.base_ci = Some(base_runs("completed", Some("success")));
    let main = f.main_commit();
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(
        a["known_base_failures"],
        json!(["widgets::lists_once"]),
        "{a}"
    );
    let wt = f.wt_text();
    assert_eq!(f.split_dirs, [wt.clone(), wt, text(&f.base_copy())]);
    let cargo = known_commands()[1].clone();
    let mut commands = known_commands();
    commands.push(cargo);
    assert_eq!(f.split_commands, commands);
    assert_eq!(f.base_ci_reads(&main), 1);
    // One finding, of the test that failed twice.
    let key = format!(
        "flaky-check-{}-{KEY}",
        hex12(&format!("invented/widgets\n{main}\nwidgets::lists_once"))
    );
    let opened = f.bodies("open_finding");
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0]["parameters"]["finding"]["native_key"], key);
}

// spec: specs/ap/unit-run.md#R56
// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_a_waived_test_does_not_cover_a_failed_step() {
    // The head's tests fail as known base failures would, but its output also has a failed step
    // that names no test: a lint error, or a test binary that failed without a failed test.
    let steps = [
        "error: invented lint failure\n",
        "     Running unittests src/lib.rs (target/debug/deps/widgets-77aa)\nerror: test failed, to rerun pass `--lib`\n",
    ];
    for step in steps {
        let first: &'static str = Box::leak(format!("{FLAKY_FIRST}{step}").into_boxed_str());
        let mut f = F::failing(first, &again_twice());
        f.base_ci = Some(base_runs("completed", Some("success")));
        f.steps(&["implement", "accept"]);
        let a = f.stopped("check_failed");
        assert_eq!(
            detail(&a),
            json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": first,
                "scope": "diff"})
        );
        assert!(a.get("known_base_failures").is_none(), "{a}");
        assert!(f.split_dirs.is_empty());
        assert!(f.bodies("open_finding").is_empty());
        assert_eq!(f.launches, 1, "no verifier");
    }
}

// spec: specs/ap/unit-run.md#R17
// spec: specs/ap/unit-run.md#R57
#[test]
fn r57_a_waived_python_mode_does_not_spare_lint() {
    let python = words(&["./check", "python"]);
    let lint = words(&["./check", "lint"]);
    let docs = "mkdir -p docs; echo x > docs/x.md";
    // A change of no test whose `./check python` fails only in known base failures: `./check lint`
    // still runs, and a failed step of it stops the unit though every named failure is the base's.
    let lint_step = "error: invented lint failure\n";
    for (lint_end, stops) in [(Some((1, lint_step)), true), (None, false)] {
        let mut f = F::new();
        f.rerun_policy(json!(1));
        f.seed_text("ci/job-inputs.json", JOB_INPUTS);
        f.local_check_ends = vec![(1, FLAKY_FIRST)];
        f.local_check_ends.extend(lint_end);
        f.split_checks = (again_twice().iter())
            .map(|(e, o, r)| (*e, (*o).to_owned(), (*r).to_owned()))
            .collect();
        f.base_ci = Some(base_runs("completed", Some("success")));
        let (a, status) = f.edit("plain", json!(["docs/**"]), &[], docs);
        assert_eq!(f.local_commands, [python.clone(), lint.clone()], "{a}");
        let copy = text(&f.base_copy());
        let wt = f.wt_text();
        assert_eq!(f.split_dirs, [wt.clone(), wt, copy.clone(), copy]);
        if stops {
            assert_eq!((a["state"].as_str(), status), (Some("stopped"), 3), "{a}");
            assert_eq!(a["stop_cause"], "check_failed", "{a}");
            assert_eq!(
                detail(&a),
                json!({"head": f.unit()["head"], "local": true, "exit": 1, "output": lint_step,
                    "scope": "diff"})
            );
        } else {
            assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
            assert_eq!(a["known_base_failures"], json!(KNOWN), "{a}");
        }
    }
}

/// `ci/job-inputs.json` as the repository holds it: the paths of a change of no test (R17).
const JOB_INPUTS: &str = r#"{"no_test": ["docs/**", "content/**", "specs/**", "README.md"], "no_test_exclude": ["specs/ap/roles.md", "specs/evals/questions.md"]}"#;

// spec: specs/ap/unit-run.md#R17
// spec: specs/ap/policy.md#R23
#[test]
fn r17_a_no_test_change_runs_the_ci_steps_of_such_a_change() {
    let python = words(&["./check", "python"]);
    let lint = words(&["./check", "lint"]);
    let docs = "mkdir -p docs; echo x > docs/x.md";
    // A diff only in `no_test` paths: `./check python` and `./check lint`, both recorded, never
    // the whole check.
    let mut f = F::new();
    f.rerun_policy(json!(1));
    f.seed_text("ci/job-inputs.json", JOB_INPUTS);
    let (a, status) = f.edit("plain", json!(["docs/**"]), &[], docs);
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(f.local_commands, [python.clone(), lint.clone()]);
    assert!(f.split_dirs.is_empty());
    let record = std::fs::read_to_string(f.t.join("checks.jsonl")).unwrap();
    let recorded: Vec<Value> = (record.lines())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["exit"] == 0)
        .map(|v| v["command"].clone())
        .collect();
    assert_eq!(recorded, [json!(python), json!(lint)], "{record}");

    // A path outside `no_test`, a path of `no_test_exclude`, no `ci/job-inputs.json`, or the
    // member 0: the whole `./check`.
    let excluded = r#"{"no_test": ["docs/**"], "no_test_exclude": ["docs/x.md"]}"#;
    let both = "mkdir -p docs src; echo x > docs/x.md; echo y > src/y.rs";
    let cases: [(u8, Option<&str>, Value, &str); 4] = [
        (1, Some(JOB_INPUTS), json!(["docs/**", "src/**"]), both),
        (1, Some(excluded), json!(["docs/**"]), docs),
        (1, None, json!(["docs/**"]), docs),
        (0, Some(JOB_INPUTS), json!(["docs/**"]), docs),
    ];
    for (rerun, inputs, write_set, edit) in cases {
        let mut f = F::new();
        f.rerun_policy(json!(rerun));
        if let Some(inputs) = inputs {
            f.seed_text("ci/job-inputs.json", inputs);
        }
        let (a, status) = f.edit("plain", write_set, &[], edit);
        assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
        assert_eq!(f.local_commands, [words(&["./check"])], "{inputs:?} {edit}");
    }

    // A failed `./check python` is judged by R56 (here a step that names no test), and
    // `./check lint` does not run.
    let mut f = F::new();
    f.rerun_policy(json!(1));
    f.seed_text("ci/job-inputs.json", JOB_INPUTS);
    f.local_check_ends = vec![(1, "error: invented python step\n")];
    let (a, status) = f.edit("plain", json!(["docs/**"]), &[], docs);
    assert_eq!((a["state"].as_str(), status), (Some("stopped"), 3), "{a}");
    assert_eq!(a["stop_cause"], "check_failed", "{a}");
    assert_eq!(
        detail(&a),
        json!({"head": f.unit()["head"], "local": true, "exit": 1,
            "output": "error: invented python step\n", "scope": "diff"})
    );
    assert_eq!(f.local_commands, [python]);
    assert!(f.split_dirs.is_empty());
}

/// The command that writes the invented repository's sums again, as the policy declares it for a
/// repository whose `SHA256SUMS` lists every other tracked file.
const REGENERATE: &str =
    "git ls-files -z | grep -zvx SHA256SUMS | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS";
impl F {
    /// The policy's entry of `invented/widgets` with the members `generated` and `shared_docs`.
    fn declared(&self, generated: Value, shared_docs: Value) {
        let entry =
            json!({"clone": self.p("clone"), "generated": generated, "shared_docs": shared_docs});
        self.policy(json!({"repositories": {"invented/widgets": entry}}));
    }
    /// The sums of `main` declared as generated, with `argv` as their `regenerate`.
    fn sums(&self, argv: &[&str]) {
        self.declared(
            json!([{"path": "SHA256SUMS", "regenerate": argv}]),
            json!([]),
        );
    }
    /// A commit on the origin's `main` made by the shell lines `lines` in a clone of it.
    fn main_by(&self, lines: &str) {
        let dir = self.t.join("mover");
        let _ = std::fs::remove_dir_all(&dir);
        let origin = self.p("origin.git");
        git(&self.t, &["clone", "--quiet", &origin, "mover"]);
        let out = forks::forking(|| {
            Command::new("sh")
                .args(["-ec", lines])
                .current_dir(&dir)
                .env("GIT_AUTHOR_NAME", "Invented")
                .env("GIT_AUTHOR_EMAIL", "invented@example.invalid")
                .env("GIT_COMMITTER_NAME", "Invented")
                .env("GIT_COMMITTER_EMAIL", "invented@example.invalid")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
        })
        .unwrap();
        assert!(out.status.success(), "{out:?}");
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "--quiet", "-m", "main moved"]);
        git(&dir, &["push", "--quiet", "origin", "HEAD:refs/heads/main"]);
    }
    /// The file `path` of the commit `commit` on the origin.
    fn shown(&self, commit: &str, path: &str) -> String {
        self.origin(&["show", &format!("{commit}:{path}")])
    }
}
/// The author's edit: a widget and the sums written again; `main` moved by `main` in its own clone.
fn sums_edit(main: &str) -> String {
    format!(
        "set -e\nmkdir -p src; echo widget >> src/widgets.rs\ngit add -A\n{REGENERATE}\nm=$(mktemp -d)\n\
         git clone -q \"$(git remote get-url origin)\" \"$m\"\n\
         (cd \"$m\" && {main} && git add -A && {REGENERATE} && git add -A \
         && git -c user.name=Invented -c user.email=invented@example.invalid commit -qm 'main moved' \
         && git push -q origin HEAD:refs/heads/main)\nrm -rf \"$m\"\n"
    )
}

// spec: specs/ap/unit-run.md#R26
// spec: specs/ap/policy.md#R24
#[test]
fn r26_a_conflict_only_on_a_declared_generated_file_is_regenerated_and_merged() {
    let mut f = F::new();
    f.sums(&["sh", "-c", REGENERATE]);
    f.seed_main("SHA256SUMS");
    f.set_unit(json!({"write_set": ["src/**", "SHA256SUMS"], "acceptance": []}));
    let edit = sums_edit("mkdir -p docs && echo other > docs/other.md");
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    assert_eq!(a["updates"], 1, "{a}");
    // The run's own merge: two parents, R26's message and author, the sums of the merged tree.
    let head = a["head"].as_str().unwrap();
    let parents = f.origin(&["rev-list", "--parents", "-n", "1", head]);
    assert_eq!(parents.split(' ').count(), 3, "{parents}");
    let line = f.origin(&["log", "-1", "--format=%an <%ae>|%cn|%s", head]);
    assert_eq!(
        line,
        format!(
            "ap unit run <ap-unit@agents.invalid>|ap unit run|Merge origin/main into unit/{KEY} (ap unit run)"
        )
    );
    let sums = f.shown(head, "SHA256SUMS");
    assert!(!sums.contains("<<<<<<<"), "{sums}");
    let listed: Vec<&str> = sums.lines().map(|l| &l[66..]).collect();
    assert_eq!(listed, ["AGENTS.md", "docs/other.md", "src/widgets.rs"]);
    let check = f.t.join("check-sums");
    git(
        &f.t,
        &[
            "clone",
            "--quiet",
            "--branch",
            &format!("unit/{KEY}"),
            &f.p("origin.git"),
            "check-sums",
        ],
    );
    assert_eq!(git(&check, &["rev-parse", "HEAD"]), head);
    let out = forks::forking(|| {
        Command::new("sh")
            .args(["-c", &format!("{REGENERATE} && git diff --exit-code")])
            .current_dir(&check)
            .output()
    })
    .unwrap();
    assert!(
        out.status.success(),
        "the sums are the merged tree's: {out:?}"
    );
    // The regenerate ran as an acceptance check runs: in the worktree's view, without a network.
    let wrap = f.check_wraps.last().unwrap();
    assert!(wrap.iter().any(|w| w == "--unshare-net"), "{wrap:?}");

    // A regenerate that fails aborts the merge: `merge_conflict` with the path and its cause.
    let mut f = F::new();
    f.sums(&["sh", "-c", "exit 3"]);
    f.seed_main("SHA256SUMS");
    f.set_unit(json!({"write_set": ["src/**", "SHA256SUMS"], "acceptance": []}));
    let edit = sums_edit("mkdir -p docs && echo other > docs/other.md");
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "accept"]);
    let a = f.stopped("merge_conflict");
    let d = detail(&a);
    assert_eq!(d["paths"], json!(["SHA256SUMS"]), "{d}");
    assert_eq!(
        d["resolved"],
        json!({"path": "SHA256SUMS", "cause": "regenerate_failed"})
    );
    assert!(d["base"].as_str().is_some_and(|b| b.len() == 40), "{d}");
    assert_eq!(git(&f.wt(), &["status", "--porcelain"]), "");
    // A regenerate that leaves no file: `absent`.
    let mut f = F::new();
    f.sums(&["sh", "-c", "rm -f SHA256SUMS"]);
    f.seed_main("SHA256SUMS");
    f.set_unit(json!({"write_set": ["src/**", "SHA256SUMS"], "acceptance": []}));
    let edit = sums_edit("mkdir -p docs && echo other > docs/other.md");
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "accept"]);
    let d = detail(&f.stopped("merge_conflict"));
    assert_eq!(
        d["resolved"],
        json!({"path": "SHA256SUMS", "cause": "absent"})
    );
    assert_eq!(git(&f.wt(), &["status", "--porcelain"]), "");
}

// spec: specs/ap/unit-run.md#R26
#[test]
fn r26_a_conflict_on_an_undeclared_path_still_stops() {
    // The sums are declared, the widgets are not: the stop of R26 as without the member.
    let mut f = F::new();
    f.sums(&["sh", "-c", REGENERATE]);
    f.seed_main("SHA256SUMS");
    f.set_unit(json!({"write_set": ["src/**", "SHA256SUMS"], "acceptance": []}));
    let edit = sums_edit("mkdir -p src && echo theirs >> src/widgets.rs");
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "accept"]);
    let a = f.stopped("merge_conflict");
    let d = detail(&a);
    assert_eq!(
        d.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["base", "paths"],
        "{d}"
    );
    assert_eq!(d["paths"], json!(["SHA256SUMS", "src/widgets.rs"]), "{d}");
    assert_eq!(git(&f.wt(), &["status", "--porcelain"]), "");
    assert!(f.check_wraps.is_empty(), "no regenerate ran");
    assert_eq!(f.launches, 1);
}

// spec: specs/ap/unit-run.md#R26
// spec: specs/ap/unit-run.md#R37
#[test]
fn r26_a_conflict_only_on_a_shared_doc_is_union_merged() {
    // A contract unit's accept; `main` then adds a line to the same shared document.
    let mut f = F::new();
    f.declared(json!([]), json!(["docs/shared.md"]));
    f.seed_main("docs/shared.md");
    f.set_unit(
        json!({"class": "contract", "write_set": ["src/**", "docs/shared.md"], "acceptance": []}),
    );
    let edit = "set -e\nmkdir -p src; echo widget >> src/widgets.rs; echo 'the unit line' >> docs/shared.md\n";
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    f.main_by("echo 'the main line' >> docs/shared.md; mkdir -p docs; echo other > docs/other.md");
    f.set_unit(json!({"state": "running"}));
    let (b, status) = f.ok();
    assert_eq!(
        (
            b["state"].as_str(),
            b["updates"].as_u64(),
            b["rounds"].as_u64(),
            status
        ),
        (Some("accepted"), Some(1), Some(1), 0),
        "{b}"
    );
    // Git's union merge: both lines kept, no conflict marker.
    let head = b["head"].as_str().unwrap();
    assert_eq!(
        f.shown(head, "docs/shared.md"),
        "invented\nthe unit line\nthe main line"
    );
    // The review stands: carried, no second verifier, the shared document named as resolved.
    assert_eq!(f.launches, 2);
    assert_eq!(b["carried"]["from"], a["reviews"][0]["key"], "{b}");
    let text = std::fs::read_to_string(b["carried"]["file"].as_str().unwrap()).unwrap();
    for part in [
        "\n- docs/other.md\n",
        "\nResolved generated and shared files:\n- docs/shared.md\n",
        "The unit's patch is unchanged outside the declared generated and shared files",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

impl F {
    /// A commit on the origin's `main` that writes each of `files` (path and text) and the link `src/out.rs`
    /// to a file outside every worktree, before any call.
    fn seed_packet(&self, files: &[(&str, &str)]) {
        let seed = self.t.join("seed");
        for (rel, body) in files {
            std::fs::create_dir_all(seed.join(rel).parent().unwrap()).unwrap();
            std::fs::write(seed.join(rel), body).unwrap();
        }
        let outside = self.t.join("outside.rs");
        std::fs::write(&outside, "pub fn outside_only() {}\n").unwrap();
        std::os::unix::fs::symlink(&outside, seed.join("src/out.rs")).unwrap();
        git(&seed, &["add", "-A"]);
        git(
            &seed,
            &["commit", "--quiet", "-m", "invented packet sources"],
        );
        let origin = self.t.join("origin.git");
        git(
            &seed,
            &["push", "--quiet", origin.to_str().unwrap(), "main"],
        );
    }
}

// spec: specs/ap/unit-run.md#R61
#[test]
fn r61_each_stage_prompt_holds_the_packet_between_the_page_and_the_frame() {
    let mut f = F::new();
    f.seed_packet(&[
        (
            "specs/w.md",
            "# W\n\n- R1: A widget is listed once.\n- R2: Another.\n",
        ),
        (
            "src/lib.rs",
            "pub fn list() {}\nfn hidden() {}\npub struct Widget;\n",
        ),
    ]);
    f.set_unit(json!({
        "specs": ["specs/w.md#R1"],
        "read_first": ["src/lib.rs:1-2 the list", "../outside.rs:1-1"],
        "write_set": ["src/**", "src/lib.rs", "src/new.rs", "src/out.rs"],
    }));
    let digest = page_digest(KEY, &f.unit());
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    let packet = "## Stage packet (auto-packed)\n\n\
        Read from the worktree when this stage started, each line as `<line number>: <text>`; the files themselves stay the truth, and a line that holds a secret's form is withheld.\n\
        \n### Cited clauses\nspecs/w.md#R1\n3: - R1: A widget is listed once.\n\
        \n### Read first\nsrc/lib.rs:1-2\n1: pub fn list() {}\n2: fn hidden() {}\n../outside.rs:1-1 (path refused)\n\
        \n### Write set signatures\nsrc/lib.rs\n1: pub fn list() {}\n3: pub struct Widget;\n\
        src/new.rs (new file)\nsrc/out.rs (path refused)\n";
    for name in ["1.implementer.prompt.md", "2.verifier.prompt.md"] {
        let prompt = std::fs::read_to_string(f.home().join(name)).unwrap();
        assert_eq!(prompt.matches(packet).count(), 1, "{name}: {prompt}");
        let at = prompt.find(packet).unwrap();
        assert!(prompt[..at].ends_with("\n\n"), "{name}");
        assert!(
            prompt[at + packet.len()..].starts_with("\n## How you work\n"),
            "{name}"
        );
        assert!(!prompt.contains("outside_only"), "{name}");
    }
    // The page's digest is the one before the run.
    assert_eq!(page_digest(KEY, &f.unit()), digest);
}

// spec: specs/ap/unit-run.md#R37
// spec: specs/ap/unit-run.md#R26
#[test]
fn r37_an_accept_carries_over_a_regenerated_generated_file() {
    let mut f = F::new();
    f.sums(&["sh", "-c", REGENERATE]);
    f.seed_main("SHA256SUMS");
    f.set_unit(
        json!({"class": "contract", "write_set": ["src/**", "SHA256SUMS"], "acceptance": []}),
    );
    let edit =
        format!("set -e\nmkdir -p src; echo widget >> src/widgets.rs\ngit add -A\n{REGENERATE}\n");
    std::fs::write(f.t.join("bin/edit.sh"), edit).unwrap();
    f.steps(&["edit", "accept", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    let judged = a["head"].as_str().unwrap().to_owned();
    // `main` moves outside the write set and writes its sums again: the update conflicts on them only.
    f.main_by(&format!(
        "mkdir -p docs; echo other > docs/other.md; git add -A; {REGENERATE}"
    ));
    f.set_unit(json!({"state": "running"}));
    let (b, _) = f.ok();
    assert_eq!(
        (
            b["state"].as_str(),
            b["updates"].as_u64(),
            b["rounds"].as_u64()
        ),
        (Some("accepted"), Some(1), Some(1)),
        "{b}"
    );
    assert_eq!(f.launches, 2, "no verifier stage after the update");
    assert_eq!(b["carried"]["from"], a["reviews"][0]["key"], "{b}");
    let head = b["head"].as_str().unwrap();
    assert_eq!(f.origin(&["rev-parse", &format!("{head}^1")]), judged);
    let text = std::fs::read_to_string(b["carried"]["file"].as_str().unwrap()).unwrap();
    for part in [
        "\n- docs/other.md\n",
        "\nResolved generated and shared files:\n- SHA256SUMS\n",
        "Every update merged without a conflict outside the declared generated and shared files.",
        "None of these paths meets the unit's write set.",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // A change of another file of the unit's patch needs a new look: a verifier round, nothing carried.
    f.push_from_elsewhere(&format!("unit/{KEY}"), "src/widgets.rs");
    let (c, _) = f.ok();
    assert_eq!(
        (c["state"].as_str(), c["rounds"].as_u64()),
        (Some("accepted"), Some(2)),
        "{c}"
    );
    assert_eq!(f.bodies("carry_review").len(), 1);
}

// spec: specs/ap/unit-run.md#R60
// spec: specs/ap/unit-run.md#R33
#[test]
fn r60_approve_holds_a_changed_model_list_to_its_citations() {
    const OWNER: &str = "act-rq-00000000000000000000000000000060";
    const EVAL_RUN: &str = "act-evolve-60-1";
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["waits_for"], "approve", "{a}");
    let head = a["head"].as_str().unwrap().to_owned();
    // A head that adds the policy's source with a list of models and a qualified list, made in the
    // clone (the merge base with `main` has no such file).
    let clone = f.t.join("clone");
    let edit = f.t.join("policy-edit");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            edit.to_str().unwrap(),
            &head,
        ],
    );
    let source = edit.join("host/etc/agent-platform/policy.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    let policy = json!({
        "models": {"allowed": ["opus"], "never": []},
        "ontology": {
            "qualified": [["claude", "opus"]],
            "suite": "oec-design-briefs",
            "bar_bps": 8000,
            "evidence": [{"pair": ["claude", "opus"], "eval_run": EVAL_RUN, "score_bps": 8500}]
        }
    });
    std::fs::write(&source, policy.to_string()).unwrap();
    git(&edit, &["add", "-A"]);
    git(&edit, &["commit", "--quiet", "-m", "qualify opus"]);
    let changed = git(&edit, &["rev-parse", "HEAD"]);
    git(
        &clone,
        &["worktree", "remove", "--force", edit.to_str().unwrap()],
    );
    f.set_unit(json!({"head": changed}));
    let r = json!({"request_id": "ap-60", "head": changed, "reason": "Read the diff."});
    // No citation on the page.
    let (e, after) = f.decide("approve", "lead-1", r.clone()).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), after),
        ("model_list_requires_owner_request", "request", None)
    );
    assert_eq!(
        e.detail["changed"],
        json!([
            "models.allowed",
            "models.never",
            "ontology.qualified",
            "ontology.suite",
            "ontology.bar_bps",
            "ontology.evidence"
        ])
    );
    // A cited request the store does not hold, then one that is not the owner's word.
    f.set_unit(json!({"notes": format!("Owner request {OWNER}; eval_run {EVAL_RUN}.")}));
    let (e, _) = f.decide("approve", "lead-1", r.clone()).unwrap_err();
    assert_eq!(e.code, "model_list_requires_owner_request");
    f.put(
        "request",
        OWNER,
        json!({"status": "current", "words_verified": true, "kind": "preference", "words": "w"}),
    );
    let (e, _) = f.decide("approve", "lead-1", r.clone()).unwrap_err();
    assert_eq!(e.code, "model_list_requires_owner_request");
    // The owner's order, but no stored eval run for the qualified list.
    f.modify("request", OWNER, json!({"kind": "order"}));
    let (e, _) = f.decide("approve", "lead-1", r.clone()).unwrap_err();
    assert_eq!(
        (e.code, e.field.as_str(), &e.detail["changed"]),
        (
            "qualification_requires_eval_run",
            "eval_run",
            &json!([
                "ontology.qualified",
                "ontology.suite",
                "ontology.bar_bps",
                "ontology.evidence"
            ])
        )
    );
    assert!(f.bodies("approve_unit").is_empty());
    // Both in the store: the approval applies.
    f.put(
        "eval_run",
        EVAL_RUN,
        json!({"suite": "oec-design-briefs", "target_model": "opus", "score_bps": 8500, "effort": "high"}),
    );
    let answer = f.decide("approve", "lead-1", r).unwrap();
    assert_eq!(
        (&answer["outcome"], &answer["approved_head"]),
        (&json!("applied"), &json!(changed))
    );
    assert_eq!(f.bodies("approve_unit").len(), 1);
}

// spec: specs/ap/unit-run.md#R11
// spec: specs/ap/unit-run.md#R25
#[test]
fn resume_after_push_failed_pushes_ahead_branch_and_opens_pr() {
    // 1. Trigger push_failed via a pre-receive hook on origin.git after PC implementer commits.
    let mut f = F::new();
    pc_answers(&mut f, &["change", "accept"]);
    let hooks_dir = f.t.join("hooks-pre-receive");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    let hook_path = hooks_dir.join("pre-receive");
    std::fs::write(
        &hook_path,
        "#!/bin/sh\necho 'invented refusal' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &f.t.join("origin.git"),
        &["config", "core.hooksPath", hooks_dir.to_str().unwrap()],
    );
    f.stopped("push_failed");
    assert!(f.creates.is_empty() && f.origin_head().is_none());
    assert!(git(&f.wt(), &["status", "--porcelain"]).is_empty());
    let local_head = git(&f.wt(), &["rev-parse", "HEAD"]);

    // 2. Remove the hook and resume ap unit run.
    git(
        &f.t.join("origin.git"),
        &["config", "--unset", "core.hooksPath"],
    );
    let authors_before = std::fs::read_dir(f.home())
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .ends_with(".implementer.md.run.json")
        })
        .count();
    assert_eq!(authors_before, 1);

    // Clear PC script so a second implementer launch would fail, and let the verifier accept.
    f.calls.clear();
    let (a, code) = f.run().unwrap();
    assert_eq!(code, 0, "{a}");
    assert_eq!(a["state"], "merged", "{a}");
    assert_eq!(f.origin_head().as_deref(), Some(local_head.as_str()));
    // No second implementer stage ran; draft PR was opened with the author's answer; push was never forced.
    let authors_after = std::fs::read_dir(f.home())
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .ends_with(".implementer.md.run.json")
        })
        .count();
    assert_eq!(authors_after, 1, "must not re-invoke implementer");
    assert_eq!(f.creates.len(), 1, "must open one draft PR");
    for (prog, args, _) in &f.calls {
        if prog == "git" && args.iter().any(|w| w == "push") {
            assert!(
                !args
                    .iter()
                    .any(|w| w == "--force" || w == "-f" || w.starts_with("--force-with-lease")),
                "push must never force-push: {args:?}"
            );
        }
    }
    // Verifier review ran (not bypassed).
    assert!(!a["reviews"].as_array().unwrap().is_empty(), "{a}");
}

/// A fake `claude` of the stage scripts (`fixtures/fake-claude.sh`'s mode `script`) whose launch <n>
/// passes a ceiling of 1000000 tokens when the file `over-<n>` exists: the step's own work is done
/// first, then two messages of 600015 tokens each (cache reads and creation among them) are
/// streamed and the session waits, as one that has more to do does.
const FAKE_OVER: &str = r#"#!/usr/bin/env bash
here=$(cd "$(dirname "$0")" && pwd)
n=$(( $(cat "$here/count" 2>/dev/null || echo 0) + 1 )); echo "$n" > "$here/count"
printf '%s|%s\n' "$CLAUDE_CONFIG_DIR" "$*" >> "$here/calls.log"
cat > "$here/prompt.$n"
case $CLAUDE_CONFIG_DIR in */homes/*) CLAUDE_CONFIG_DIR=${CLAUDE_CONFIG_DIR%/homes/*} ;; esac
sid=; prev=; for a in "$@"; do case "$prev" in --session-id|--resume) sid=$a ;; esac; prev=$a; done
printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"
printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"true"}}]},"session_id":"%s"}\n' "$sid"
text=$(bash "$here/script-$(basename "$CLAUDE_CONFIG_DIR").sh")
msg() { printf '{"type":"assistant","message":{"id":"%s","role":"assistant","content":[{"type":"text","text":"working"}],"usage":{"input_tokens":5,"output_tokens":10,"cache_read_input_tokens":600000,"cache_creation_input_tokens":0}},"session_id":"%s"}\n' "$1" "$sid"; }
if [ -f "$here/over-$n" ]; then
  msg m1; msg m2
  /bin/bash -c 'sleep 600; :' & wait $!
fi
python3 -I -c 'import json,sys; print(json.dumps({"type":"result","subtype":"success","is_error":False,"num_turns":2,"result":sys.argv[1],"session_id":sys.argv[2],"usage":{"input_tokens":1,"output_tokens":1},"permission_denials":[]}))' "$text" "$sid"
"#;

impl F {
    fn fake_over(&self, launches: &[usize]) {
        let fake = self.t.join("bin/claude");
        std::fs::write(&fake, FAKE_OVER).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        for n in launches {
            std::fs::write(self.t.join(format!("bin/over-{n}")), "").unwrap();
        }
        forks::settled();
    }
}

// spec: specs/ap/run.md#R86
// spec: specs/ap/unit-run.md#R62
#[test]
fn token_ceiling_stops_the_unit_without_retry() {
    let mut f = F::new();
    f.policy(json!({"stage_tokens": {"implementer": 1_000_000, "verifier": 20_000_000}}));
    f.fake_over(&[1]);
    f.steps(&["implement", "implement", "accept"]);
    let a = f.stopped("token_ceiling");
    let detail: Value = serde_json::from_str(a["stop_detail"].as_str().unwrap()).unwrap();
    let record = f.home().join("1.implementer.md.run.json");
    assert_eq!(
        detail,
        json!({"role": "implementer", "limit": 1_000_000, "spent": 1_200_030,
            "record": record.to_string_lossy()}),
        "{a}"
    );
    assert_eq!(f.unit()["stop_cause"], "token_ceiling");
    // The record the stop names is the stage's: failed, unmet `token_ceiling`.
    let rec: Value = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    assert_eq!(
        (rec["state"].as_str(), rec["unmet"].as_str()),
        (Some("failed"), Some("token_ceiling")),
        "{rec}"
    );
    // The stage's work stays: the worktree and its branch hold the commit it made, and nothing was
    // launched again, resumed, settled or reviewed.
    assert_eq!(f.launches, 1);
    assert!(f.wt().join("src/widgets.rs").is_file());
    assert_eq!(
        git(&f.wt(), &["rev-parse", "--abbrev-ref", "HEAD"]),
        format!("unit/{KEY}")
    );
    assert!(f.bodies("start_unit_review").is_empty());
}

// spec: specs/ap/run.md#R86
// spec: specs/ap/unit-run.md#R62
#[test]
fn token_ceiling_of_a_verifier_abandons_the_review_and_stops_the_unit() {
    let mut f = F::new();
    f.policy(json!({"stage_tokens": {"implementer": 20_000_000, "verifier": 1_000_000}}));
    f.fake_over(&[2]);
    f.steps(&["implement", "accept", "accept"]);
    let a = f.stopped("token_ceiling");
    let detail: Value = serde_json::from_str(a["stop_detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail["role"], "verifier", "{a}");
    assert_eq!(detail["limit"], 1_000_000, "{a}");
    let record = detail["record"].as_str().unwrap();
    assert!(
        record.contains("/reviews/") && record.ends_with(".md.run.json"),
        "{a}"
    );
    assert_eq!(f.packets()[0].1["verdict"], "abandoned");
    assert_eq!(f.launches, 2);
}

impl F {
    /// A contract unit under the policy's member whose author writes a spec file, a source file and
    /// an owed skip row's covers; the packet's read of each is in the sections.
    fn packet_unit(&mut self, specs: Value, edit: &str) -> (Value, u8) {
        self.approval(json!({"contract": "lead", "guarded": ["docs/**"], "sample": 2}));
        let rows = json!({"rows": [
            {"id": "owed-one", "file": "ci/owed.sh", "covers": ["src/**"], "runs_on": "vps",
             "how": "echo owed-ran && test -f src/widgets.rs"},
            {"id": "owed-ci", "file": "ci/ci.sh", "covers": ["src/**"], "runs_on": "ci",
             "how": "echo never-run"},
            {"id": "owed-other", "file": "ci/other.sh", "covers": ["docs/none/**"], "runs_on": "vps",
             "how": "echo not-covered"}]});
        self.seed_skips(&rows.to_string());
        self.set_unit(json!({"specs": specs, "verifier_questions": "Invented question?"}));
        self.edit("contract", json!(["src/**", "docs/**"]), &[], edit)
    }
    fn packet_path(&self, a: &Value) -> PathBuf {
        self.home()
            .join(format!("{}.approval.md", a["head"].as_str().unwrap()))
    }
}

// spec: specs/ap/unit-run.md#R64
// spec: specs/ap/unit-run.md#R30
// spec: specs/ap/unit-run.md#R46
// spec: specs/ap/unit-run.md#R47
#[test]
fn guarded_accepted_unit_writes_approval_packet_with_diff_report_specs_and_skips() {
    use std::os::unix::fs::PermissionsExt;
    let mut f = F::new();
    let edit = "mkdir -p src docs; echo widget-line > src/widgets.rs; \
        printf '%s\\n' '# Rules' '' '- R7: the invented clause' '  and its second line' '' '- R8: another' > docs/rules.md";
    let (a, status) = f.packet_unit(json!(["docs/rules.md#R7"]), edit);
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0),
        "{a}"
    );
    let path = f.packet_path(&a);
    assert_eq!(a["approval_packet"], path.to_string_lossy().as_ref(), "{a}");
    assert!(a.get("approval_packet_error").is_none(), "{a}");
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let bytes = std::fs::read(&path).unwrap();
    let text = String::from_utf8(bytes.clone()).unwrap();
    // The sections, in their order.
    let at = |h: &str| text.find(h).unwrap_or_else(|| panic!("no {h} in:\n{text}"));
    let order = [
        "## Summary",
        "## Page",
        "## Cited Specifications",
        "## Checks and Owed Skips",
        "## Verifier Report",
        "## Diff",
    ];
    let places: Vec<usize> = order.iter().map(|h| at(&format!("\n{h}\n"))).collect();
    assert!(places.windows(2).all(|w| w[0] < w[1]), "{places:?}");
    // The summary's members.
    let summary = &text[places[0]..places[1]];
    for want in [
        format!("- unit: {KEY}"),
        "- repository: invented/widgets".to_owned(),
        format!("- head: {}", a["head"].as_str().unwrap()),
        "- verdict: accept".to_owned(),
        "- author_family:".to_owned(),
        "- verifier family:".to_owned(),
        "- round:".to_owned(),
        "- guarded patterns matched:".to_owned(),
    ] {
        assert!(summary.contains(&want), "{want} not in {summary}");
    }
    // The page, with the Lead's questions.
    assert!(text[places[1]..places[2]].contains("Invented question?"));
    // The clause as the head holds it, and no other.
    let specs = &text[places[2]..places[3]];
    assert!(
        specs.contains("- R7: the invented clause\n  and its second line"),
        "{specs}"
    );
    assert!(!specs.contains("another"), "{specs}");
    // The owed row that meets the changed paths ran; the CI row and the uncovered row did not.
    let checks = &text[places[3]..places[4]];
    assert!(checks.contains("`owed-one` runs_on vps"), "{checks}");
    assert!(checks.contains("how: echo owed-ran && test -f src/widgets.rs"));
    assert!(checks.contains("result: passed (exit 0)"), "{checks}");
    assert!(checks.contains("owed-ran"), "{checks}");
    assert!(
        !checks.contains("owed-ci") && !checks.contains("owed-other"),
        "{checks}"
    );
    // The accepting report, whole.
    let review = a["reviews"].as_array().unwrap().last().unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let report = std::fs::read_to_string(f.t.join("reviews").join(format!("{review}.md"))).unwrap();
    assert!(!report.trim().is_empty());
    assert!(text[places[4]..places[5]].contains(report.trim_end()));
    // The diff of base..head.
    let diff = &text[places[5]..];
    assert!(
        diff.contains("diff --git a/src/widgets.rs b/src/widgets.rs"),
        "{diff}"
    );
    assert!(diff.contains("+widget-line"), "{diff}");
    // The record: the lead's apply with the digest of the file's bytes, then the unit holds both.
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let recorded = f.bodies("record_approval_packet");
    assert_eq!(recorded.len(), 1, "{:?}", f.actions());
    assert_eq!(
        (&recorded[0]["role"], &recorded[0]["parameters"]["digest"]),
        (&json!("lead"), &json!(digest))
    );
    let u = f.unit();
    assert_eq!(u["approval_packet_digest"], digest.as_str());
    assert!(u["approval_packet_at"].is_string());
    // Nothing approved, the tree as it was, and the packet's apply came after the accept.
    let actions = f.actions();
    assert!(
        !actions.iter().any(|x| x.starts_with("approve_unit")),
        "{actions:?}"
    );
    let place = |n: &str| actions.iter().position(|x| x == n).unwrap();
    assert!(place("accept_unit") < place("record_approval_packet"));
    assert_eq!(u["state"], "accepted");
    assert_eq!(git(&f.wt(), &["status", "--porcelain"]), "");
    assert_eq!(
        git(&f.wt(), &["rev-parse", "HEAD"]).trim(),
        a["head"].as_str().unwrap()
    );
    // A second call on the same head keeps the file and records nothing again.
    let (b, _) = f.ok();
    assert_eq!(b["approval_packet"], a["approval_packet"], "{b}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(f.bodies("record_approval_packet").len(), 1);
}

// spec: specs/ap/unit-run.md#R64
#[test]
fn approval_packet_keeps_the_accept_when_a_read_or_the_record_fails_and_cuts_a_long_diff() {
    // A cited clause that is not there, a refused record and a diff over 200 KiB.
    let mut f = F::new();
    f.refuse = Some(("record_approval_packet", "not_the_lead"));
    let edit = "mkdir -p src docs; yes invented-diff-line | head -n 20000 > src/widgets.rs; echo x > docs/rules.md";
    let (a, status) = f.packet_unit(json!(["docs/rules.md#R9", "docs/absent.md#R1"]), edit);
    assert_eq!(
        (a["state"].as_str(), a["waits_for"].as_str(), status),
        (Some("accepted"), Some("approve"), 0),
        "{a}"
    );
    let line = a["approval_packet_error"].as_str().unwrap();
    assert!(line.contains("record_approval_packet"), "{a}");
    assert!(f.unit().get("approval_packet_digest").is_none());
    let text = std::fs::read_to_string(f.packet_path(&a)).unwrap();
    assert!(
        text.contains("error: no clause R9 in docs/rules.md"),
        "{text}"
    );
    assert!(
        text.contains("error: docs/absent.md unread at the head"),
        "{text}"
    );
    let diff = &text[text.find("\n## Diff\n").unwrap()..];
    assert!(diff.len() < 200 * 1024 + 512, "{}", diff.len());
    let notice = diff.lines().last().unwrap();
    assert!(
        notice.starts_with("[diff truncated:")
            && notice.contains("bytes")
            && notice.contains("lines"),
        "{notice}"
    );
    // A later call on the accepted unit, which never took the base, rebuilds the packet whole
    // (the record is refused again, so no digest stands for the first one).
    let (b, _) = f.ok();
    assert!(b["approval_packet_error"].is_string(), "{b}");
    let again = std::fs::read_to_string(f.packet_path(&b)).unwrap();
    assert!(!again.contains("diff not read"), "{again}");
    assert!(!again.contains("changed paths unread"), "{again}");
    assert!(!again.contains("- base: \n"), "{again}");
    assert!(
        again.contains("diff --git a/src/widgets.rs b/src/widgets.rs"),
        "{again}"
    );
}

// spec: specs/ap/unit-run.md#R64
#[test]
fn an_unguarded_policy_approved_unit_and_a_plain_unit_write_no_approval_packet() {
    let mut f = F::new();
    f.set_unit(json!({"class": "contract"}));
    f.approval(json!({"contract": "verifier", "guarded": ["ci/**"], "sample": 100}));
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert_eq!(a["state"], "merged", "{a}");
    assert!(a.get("approval_packet").is_none(), "{a}");
    assert!(!f.actions().contains(&"record_approval_packet".to_owned()));
    assert!(!f.packet_path(&a).exists());
    let mut f = F::new();
    f.steps(&["implement", "accept"]);
    let (a, _) = f.ok();
    assert!(a.get("approval_packet").is_none(), "{a}");
    assert!(!f.actions().contains(&"record_approval_packet".to_owned()));
}

// spec: specs/ap/unit-run.md#R41
// spec: specs/ap/unit-run.md#R65
#[test]
fn actions_write_reruns_use_host_login_config_dir_without_home_or_stage_token() {
    let repo = "invented/widgets";
    let tok = format!("github_pat_{}", "r".repeat(30));
    let set_empty_home = |f: &mut F| {
        f.env.retain(|(k, _)| k != "HOME" && k != "GH_CONFIG_DIR");
        f.env
            .push(("HOME".into(), "/nonexistent-empty-home".into()));
    };
    let check_env = |f: &F, run_id: &str| {
        let expected_dir = ap::host::System::home(f)
            .map(|h| h.join(".config/gh").to_string_lossy().into_owned())
            .unwrap_or_else(|| "/root/.config/gh".to_owned());
        assert!(!expected_dir.starts_with("/nonexistent-empty-home"));

        let rerun_calls: Vec<_> = f
            .env_calls
            .iter()
            .filter(|(p, a, _, _)| {
                p == "gh" && a.get(0..2) == Some(&["run".into(), "rerun".into()])
            })
            .collect();
        assert_eq!(rerun_calls.len(), 1, "{rerun_calls:?}");
        assert_eq!(
            rerun_calls[0].1,
            vec!["run", "rerun", run_id, "--failed", "--repo", repo]
        );
        assert_eq!(
            rerun_calls[0].3,
            vec![("GH_CONFIG_DIR".into(), expected_dir.clone())]
        );
        assert!(
            !rerun_calls[0].3.iter().any(|(k, _)| k == "GH_TOKEN"),
            "rerun must not inject stage_tokens GH_TOKEN: {:?}",
            rerun_calls[0].3
        );

        let stage_calls: Vec<_> = f
            .env_calls
            .iter()
            .filter(|(p, a, _, _)| {
                p == "gh"
                    && a.get(0..2) != Some(&["run".into(), "rerun".into()])
                    && !a
                        .iter()
                        .any(|w| w == "--version" || w.contains("/statuses/"))
            })
            .collect();
        assert!(!stage_calls.is_empty());
        for (_, argv, _, env) in stage_calls {
            assert_eq!(
                env,
                &vec![("GH_TOKEN".into(), tok.clone())],
                "non-rerun gh call must keep stage_tokens GH_TOKEN: {argv:?}"
            );
        }
    };

    // 1. `check_not_started` resume rerun (`unit/drive.rs`).
    let mut f = F::new();
    f.token(&format!("{tok}\n"));
    set_empty_home(&mut f);
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/555200"));
    f.check_jobs = Some(json!({"jobs": [{"name": "rust", "conclusion": "failure", "steps": []}]}));
    f.steps(&["implement", "accept"]);
    f.stopped("check_not_started");
    f.check_after_rerun = Some("SUCCESS");
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    check_env(&f, "555200");

    // 2. R65 `check_failed` rerun (`unit/drive.rs`).
    let mut f = F::new();
    f.token(&format!("{tok}\n"));
    set_empty_home(&mut f);
    f.check = "FAILURE";
    f.check_run_url = Some(format!("https://github.com/{repo}/actions/runs/777200"));
    f.check_after_rerun = Some("SUCCESS");
    f.steps(&["implement", "accept"]);
    let (a, status) = f.ok();
    assert_eq!((a["state"].as_str(), status), (Some("merged"), 0), "{a}");
    check_env(&f, "777200");
}
