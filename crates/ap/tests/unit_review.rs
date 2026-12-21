//! `ap unit review` (`specs/ap/unit-review.md`) against fakes: a fake of `ont` that answers the reads and
//! the actions of this verb, of `ap run` and of `ap unit ready` as the engine does (submission criteria,
//! `expected` revisions, request ids replayed as `already_applied` or refused `request_id_reused`, a
//! refused request id left unused, the key of a start derived from the client, the agent and the request
//! id, the view `reviews_of_unit`); the fake `claude` of tests/fixtures/fake-claude.sh in mode `script`
//! with the reviewer of tests/fixtures/unit_review/script.sh; a scratch repository and its clone;
//! `systemctl` and the unit launcher replaced as in tests/run.rs. The policy file and the reviews
//! directory are under a temporary directory: no test starts a unit of the service manager or reaches
//! the host's store, policy file or reviews directory.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Failure, Host, Reply, System};
use ap::unit::page_review::{Refusal, arguments, execute, execute_as, key_form};
use ap::unit::render::{Role, page, page_digest, page_part, plan_block, plan_structure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

static NEXT: AtomicU32 = AtomicU32::new(0);
const FAKE: &str = include_str!("fixtures/fake-claude.sh");
const FAKE_TAILSCALE: &str = r#"#!/bin/bash
here=$(dirname "$(readlink -f "$0")")
eval "set -- $3"
sid= prev=
for a; do
  case $prev in --session-id) sid=$a ;; esac
  prev=$a
done
digest=$(tr -d '\0' | grep -a '^Digest: ' | tail -n 1 | sed 's/^Digest: //')
verdict=$(cat "$here/verdict" 2>/dev/null || echo accept)
printf '{"type":"system","subtype":"init","session_id":"%s","mcp_servers":[]}\n' "$sid"
printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"command":"true"}}]},"session_id":"%s"}\n' "$sid"
printf '{"type":"result","subtype":"success","is_error":false,"num_turns":1,"result":"Verdict: %s\\nDigest: %s","session_id":"%s","usage":{"input_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":5},"permission_denials":[],"api_error_status":null}\n' "$verdict" "$digest" "$sid"
"#;
const SCRIPT: &str = include_str!("fixtures/unit_review/script.sh");
const FAKE_AGY: &str = include_str!("fixtures/fake-agy.sh");
const PLAN_PART: &str = include_str!("fixtures/unit_review/plan-part.md");
const REPAIR_LOOK: &str = include_str!("../src/unit/frames/repair-look.md");
const PLAN_REVIEWER: &str = include_str!("../src/unit/frames/plan-reviewer.md");
const STORE: &str = "/invented/scratch/store";
const BWRAP: &str = "/usr/bin/bwrap";
/// The epoch second of `2026-11-18T00:00:00Z`, the fake store's clock at 0.
const EPOCH: u64 = 1_794_960_000;
/// The submission criteria of `ready_unit` in the store's order (`ontology/work.schema.json`).
const READY_CRITERIA: [&str; 12] = [
    "unit_not_draft",
    "write_set_missing",
    "acceptance_missing",
    "tiers_missing",
    "dependency_dropped",
    "intent_not_open_for_units",
    "intent_differs",
    "intent_parameter_required",
    "page_digest_differs",
    "page_not_reviewed",
    "deferred",
    "objective_use_required",
];

fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type":kind,"namespace":{"instance":"vps://palantirkc","account":"root"},"native_key":key})
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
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
fn refused(code: &str, extra: Value) -> Value {
    let mut v = json!({"status": "refused", "code": code});
    for (k, x) in extra.as_object().into_iter().flatten() {
        v[k] = x.clone();
    }
    v
}
fn lost_answer() -> Answer {
    lost()
}
fn lost() -> Answer {
    Err(Failure {
        code: "process_failed",
        field: "ont".into(),
        detail: Value::Null,
    })
}
/// The key the engine gives the object a start creates: from the client, the agent and the request id.
fn made_key(agent: &str, rid: &str) -> String {
    format!(
        "act-rq-{}",
        &sha(format!("ap/{agent}/{rid}").as_bytes())[..32]
    )
}
fn stamp(clock: u64) -> String {
    format!(
        "2026-11-18T{:02}:{:02}:{:02}Z",
        clock / 3600,
        clock / 60 % 60,
        clock % 60
    )
}
/// Git with fixed names and times, so a commit is the same on every run.
fn git(dir: &Path, words: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(words)
        .env("GIT_AUTHOR_NAME", "Invented")
        .env("GIT_AUTHOR_EMAIL", "invented@example.invalid")
        .env("GIT_COMMITTER_NAME", "Invented")
        .env("GIT_COMMITTER_EMAIL", "invented@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {words:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}
fn kill_group(pgid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pgid}")])
        .stderr(std::process::Stdio::null())
        .status();
}
type Key = (String, String);
fn k(kind: &str, key: &str) -> Key {
    (kind.to_owned(), key.to_owned())
}

/// The fake store and host.
struct F {
    t: PathBuf,
    objects: BTreeMap<Key, Value>,
    revisions: BTreeMap<Key, u64>,
    /// The request ids applied (`agent/request_id`): the action with its parameters, and its edits.
    applied: BTreeMap<String, (Value, Value)>,
    clock: u64,
    /// Every call of `ont` and `systemctl`: the program, its arguments and its input.
    calls: Vec<(String, Vec<String>, Value)>,
    pauses: Vec<Duration>,
    groups: BTreeMap<String, u32>,
    alive: BTreeSet<String>,
    env: Vec<(String, String)>,
    policy: Option<PathBuf>,
    launches: usize,
    /// `systemctl stop` does nothing.
    stop_fails: bool,
    /// After this action is applied, every later call of `ont` fails and no stage launches: the call was cut.
    die_after: Option<&'static str>,
    dead: bool,
    /// When a stage launches, or when a start is validated, this unit is amended (another session's).
    amend_at_launch: Option<&'static str>,
    /// When a stage launches, this unit's tiers and estimate are amended, and nothing else.
    tiers_at_launch: Option<&'static str>,
    /// When a stage launches, this unit's structure is amended: its objective and the `plan_digest` `amend` sends.
    structure_at_launch: Option<&'static str>,
    amend_at_validate: Option<&'static str>,
    /// When `close_run` is applied, the run's report is replaced.
    replace_report: bool,
    /// Every session but the caller's wrote to the units.
    stage_writes: bool,
    /// When a start is applied, a file is put at the review's out: its stage is refused at its start.
    block_out: bool,
    /// The apply of a start names another key than its validate.
    other_key: bool,
    /// Every call of `git`, by its arguments.
    git: Vec<Vec<String>>,
    /// The unit of a check of the base is read as active after its stop.
    checks_alive: bool,
    /// The words of each launch between `systemd-run … --` and the CLI: `bwrap … --` under
    /// `limits`, else none. They are dropped before the fake CLI runs.
    wraps: Vec<Vec<String>>,
    /// The answer of `/usr/bin/bwrap --version`, and how many times it was called.
    bwrap: bool,
    probes: usize,
    /// The mark of this unit (or `design`) is lost on its way: the call gets no answer.
    mark_fails: Option<&'static str>,
    /// The criteria a validate of `ready_unit` fails besides those the fake judges itself.
    ready_fails: Vec<&'static str>,
    /// The store refuses a validate of `ready_unit` with this code, not by a criterion.
    ready_refused: Option<&'static str>,
    /// Fake PC state for `pc::place` and launch recording.
    pc_ping_refused: bool,
    pc_probe_refused: bool,
    pc_load: String,
    pc_mem_kb: String,
    tailscale_calls: Vec<Vec<String>>,
    launch_envs: Vec<Vec<(String, String)>>,
    cwd_git: Vec<(String, String, String, String)>,
    /// Applied action log rows served by the fake `ont log` arm (R34).
    log_rows: Vec<Value>,
    log_withheld: u64,
}
impl F {
    fn new() -> Self {
        // Resolved through links once: a scratch path below it holds no link (R2 of run-limits).
        let t = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "ap-unit-review-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&t);
        for d in ["bin", "a1", "a2", "origin", "home/.ssh"] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        let fake = t.join("bin/claude");
        std::fs::write(&fake, FAKE).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake_ts = t.join("bin/tailscale");
        std::fs::write(&fake_ts, FAKE_TAILSCALE).unwrap();
        std::fs::set_permissions(&fake_ts, std::fs::Permissions::from_mode(0o755)).unwrap();
        for account in ["a1", "a2"] {
            std::fs::write(t.join(format!("bin/mode-{account}")), "script").unwrap();
            std::fs::write(t.join(format!("bin/script-{account}.sh")), SCRIPT).unwrap();
        }
        let origin = t.join("origin");
        git(&origin, &["init", "--quiet", "-b", "main"]);
        std::fs::write(
            origin.join("AGENTS.md"),
            "# Invented widgets\n\nRead src/.\n",
        )
        .unwrap();
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "--quiet", "-m", "invented"]);
        git(&t, &["clone", "--quiet", origin.to_str().unwrap(), "clone"]);
        let mut f = Self {
            policy: Some(t.join("policy.json")),
            t,
            objects: BTreeMap::new(),
            revisions: BTreeMap::new(),
            applied: BTreeMap::new(),
            clock: 10,
            calls: vec![],
            pauses: vec![],
            groups: BTreeMap::new(),
            alive: BTreeSet::new(),
            env: vec![
                ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
                ("HOME".into(), "/root".into()),
                ("LANG".into(), "C.UTF-8".into()),
            ],
            launches: 0,
            stop_fails: false,
            die_after: None,
            dead: false,
            amend_at_launch: None,
            tiers_at_launch: None,
            structure_at_launch: None,
            amend_at_validate: None,
            replace_report: false,
            stage_writes: false,
            block_out: false,
            other_key: false,
            git: vec![],
            checks_alive: false,
            wraps: vec![],
            bwrap: true,
            probes: 0,
            mark_fails: None,
            ready_fails: vec![],
            ready_refused: None,
            pc_ping_refused: false,
            pc_probe_refused: false,
            pc_load: "0.10".into(),
            pc_mem_kb: "16000000".into(),
            tailscale_calls: vec![],
            launch_envs: vec![],
            cwd_git: vec![],
            log_rows: vec![],
            log_withheld: 0,
        };
        f.write_policy(json!({}));
        f.put("task", "invented-task", json!({"status": "open"}));
        f.put(
            "intent",
            "widgets",
            json!({"status": "confirmed", "outcome": "Every invented widget is listed once.",
                "first_user": "An invented reader of the widget list.",
                "not_included": "No prices of widgets.", "constraints": "One line per widget."}),
        );
        f.page_unit("u1", "contract", true);
        f.reviewed_design();
        f
    }
    /// A unit of `unit` that also names a specification, as the Lead's look at a draft unit asks first
    /// (`specs/ap/unit-review.md` R28, `specs/ap/unit.md` R53), in the same first revision.
    fn page_unit(&mut self, key: &str, class: &str, repository: bool) {
        self.unit(key, class, repository);
        self.objects.get_mut(&k("unit", key)).unwrap()["specs"] = json!(["specs/widgets.md"]);
    }
    /// The intent `widgets` names the design record `DESIGN.md`, marked as a plan review read it (R53).
    fn reviewed_design(&mut self) {
        let design = self.t.join("DESIGN.md");
        std::fs::write(&design, "# Design\n\nD1: one list.\n").unwrap();
        let sha = format!("{:x}", Sha256::digest(std::fs::read(&design).unwrap()));
        self.modify(
            "intent",
            "widgets",
            json!({"design": design.to_str().unwrap(), "plan_design": sha}),
        );
    }
    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_string_lossy().into_owned()
    }
    fn dir(&self) -> PathBuf {
        self.t.join("reviews")
    }
    /// The policy file: `models` and `accounts` for `ap run`, the clone, and `reviews` with `extra`'s
    /// members over the defaults (a null member left out).
    fn write_policy(&self, extra: Value) {
        let mut reviews = json!({"model": "sonnet", "effort": "high", "account": self.p("a1"),
            "permission_mode": "auto", "directory": self.dir(), "task": "invented-task"});
        for (key, v) in extra.as_object().unwrap() {
            match v {
                Value::Null => {
                    reviews.as_object_mut().unwrap().remove(key);
                }
                v => reviews[key] = v.clone(),
            }
        }
        let policy = json!({"models": {"allowed": ["sonnet", "opus"], "never": []},
            "accounts": {"claude": [self.p("a1"), self.p("a2")]},
            "repositories": {"invented/widgets": {"clone": self.p("clone")}}, "reviews": reviews});
        std::fs::write(self.t.join("policy.json"), policy.to_string()).unwrap();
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
    fn get(&self, kind: &str, key: &str) -> Value {
        self.objects[&k(kind, key)].clone()
    }
    /// A `draft` unit of the intent `widgets`, with or without the repository `invented/widgets`.
    fn unit(&mut self, key: &str, class: &str, repository: bool) {
        let now = stamp(self.clock);
        let mut u = json!({"lane": "objective", "class": class, "intent": oid("intent", "widgets"),
            "objective": "The invented widget list shows each widget once.",
            "use": "fixture use",
            "interface": "1. `widgets list` prints one line per widget.",
            "write_set": ["src/widgets.rs"], "acceptance": [{"check": "true", "kind": "invariant"}],
            "implementer": {"runtime": "claude", "model": "opus", "effort": "high"},
            "verifier": {"runtime": "claude", "model": "opus", "effort": "xhigh"},
            "estimate_lines": 40, "state": "draft", "writers": [], "rounds": 0,
            "added_at": now, "amended_at": now});
        if class == "contract" {
            u["kind"] = json!("schema");
        }
        if repository {
            u["repository"] = json!("invented/widgets");
            u["branch"] = json!("ap/widgets-list");
        }
        self.put("unit", key, u);
        self.log_rows.push(json!({
            "action_type": "add_unit",
            "outcome": "applied",
            "submitted_at": now,
            "parameters": {"unit": oid("unit", key)},
        }));
    }
    /// Another session's `amend_unit` that changes `plan_digest` and appends a log row (R34).
    fn restructure(&mut self, key: &str) -> String {
        let now = stamp(self.clock);
        let rev = self.revisions[&k("unit", key)] + 1;
        let d = sha(format!("plan-{key}-{now}-{rev}").as_bytes());
        self.modify("unit", key, json!({"plan_digest": d, "amended_at": now}));
        self.log_rows.push(json!({
            "action_type": "amend_unit",
            "outcome": "applied",
            "submitted_at": now,
            "parameters": {"unit": oid("unit", key), "plan_digest": d},
        }));
        d
    }
    /// Another session's `amend_unit`: a new objective, `amended_at` now (omits `plan_digest`).
    fn amend(&mut self, key: &str) {
        let now = stamp(self.clock);
        let objective = format!("The invented widget list shows each widget once ({now}).");
        self.modify(
            "unit",
            key,
            json!({"objective": objective, "amended_at": now}),
        );
        self.log_rows.push(json!({
            "action_type": "amend_unit",
            "outcome": "applied",
            "submitted_at": now,
            "parameters": {"unit": oid("unit", key)},
        }));
    }
    fn tick(&mut self, seconds: u64) {
        self.clock += seconds;
    }
    fn mode(&self, account: &str, mode: &str) {
        std::fs::write(self.t.join(format!("bin/mode-{account}")), mode).unwrap();
    }
    /// A file of the reviewer's directory: `verdict`, `digest`, `digest-once`, `none`, `body` or `touch`.
    fn answer(&self, name: &str, text: Option<&str>) {
        let path = self.t.join("bin").join(name);
        match text {
            Some(text) => std::fs::write(path, text).unwrap(),
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    fn count(&self) -> String {
        std::fs::read_to_string(self.t.join("bin/count"))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }
    fn seen(&self, what: &str) -> String {
        std::fs::read_to_string(self.t.join(format!("bin/{what}.{}", self.count()))).unwrap()
    }
    fn req(&self, kind: &str, key: &str) -> Value {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        json!({"request_id": format!("rq{n}"), "agent": "lead", "session": "lead-1", kind: key})
    }
    fn review(&mut self, r: &Value) -> Result<(Value, u8), Box<Refusal>> {
        execute(self, Some(STORE), r)
    }
    fn ok(&mut self, r: &Value) -> (Value, u8) {
        self.review(r).unwrap_or_else(|e| panic!("refused: {e:?}"))
    }
    fn refusal(&mut self, r: &Value) -> Refusal {
        match self.review(r) {
            Err(e) => *e,
            Ok(v) => panic!("expected a refusal, got {v:?}"),
        }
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
    fn bodies(&self, verb: &str, action: &str) -> Vec<Value> {
        let all = self
            .calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1.len() > 1 && c.1[1] == verb);
        all.filter(|c| c.2["action_type"] == action)
            .map(|c| c.2.clone())
            .collect()
    }
    fn reviews_of(&self, member: &str, key: &str) -> Vec<(String, Value)> {
        let all = self
            .objects
            .iter()
            .filter(|((t, _), v)| t == "review" && v[member]["native_key"] == key);
        all.map(|((_, k), v)| (k.clone(), v.clone())).collect()
    }
    fn work(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.dir().join("work"))
            .into_iter()
            .flatten();
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
    fn wrap(fields: &Value) -> Value {
        let o = fields.as_object().unwrap().iter();
        o.map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
            .collect()
    }
    fn exists(&self, id: &Value) -> bool {
        let (kind, key) = (id["object_type"].as_str(), id["native_key"].as_str());
        matches!((kind, key), (Some(t), Some(n)) if self.objects.contains_key(&k(t, n)))
    }
    fn start_failed(&self, p: &Value) -> Vec<&'static str> {
        let mut failed = vec![];
        let duplicate = self.objects.iter().any(|((t, _), r)| {
            t == "review"
                && r["status"] == "running"
                && r.get("unit") == p.get("unit")
                && r.get("intent") == p.get("intent")
                && r["head"] == p["head"]
                && r["kind"] == p["kind"]
        });
        if duplicate {
            failed.push("duplicate_running_review");
        }
        let missing = (p["kind"] == "page" && p.get("unit").is_none())
            || (p["kind"] == "plan" && p.get("intent").is_none());
        if missing {
            failed.push("subject_required");
        }
        if p.get("unit").is_some_and(|u| !self.exists(u)) {
            failed.push("unknown_unit");
        }
        if p.get("intent").is_some_and(|i| !self.exists(i)) {
            failed.push("unknown_intent");
        }
        failed
    }
    fn expected(&self, body: &Value) -> Option<Value> {
        for e in body["expected"].as_array().into_iter().flatten() {
            let key = k("unit", e["id"]["native_key"].as_str().unwrap());
            if Some(format!("r#{}", self.revisions[&key]))
                != e["revision"].as_str().map(str::to_owned)
            {
                return Some(refused("revision_conflict", json!({"id": e["id"]})));
            }
        }
        None
    }
    fn ont(&mut self, args: &[String], input: &Value) -> Answer {
        assert_eq!(args[args.len() - 2..], ["--store", STORE], "{args:?}");
        if self.dead {
            return lost();
        }
        let now = EPOCH + self.clock;
        match args[0].as_str() {
            "get" => {
                let id = &input["id"];
                let key = k(
                    id["object_type"].as_str().unwrap(),
                    id["native_key"].as_str().unwrap(),
                );
                let Some(o) = self.objects.get(&key) else {
                    return reply(false, &refused("unavailable", json!({})));
                };
                let revision = format!("r#{}", self.revisions[&key]);
                let object = json!({"id": id, "head": revision, "observations": [
                    {"revision": revision, "fields": Self::wrap(o)}]});
                reply(
                    true,
                    &json!({"status": "ok", "now": now, "result": {"objects": [object]}}),
                )
            }
            "search" => {
                let kind = input["object_type"].as_str().unwrap();
                let all = input["where"]["all"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let found = self.objects.iter().filter(|((t, _), o)| {
                    t == kind
                        && all
                            .iter()
                            .all(|c| match (c.get("eq"), c.get("in"), c.get("ge")) {
                                (Some(eq), _, _) => o[eq[0].as_str().unwrap()] == eq[1],
                                (_, Some(any), _) => any[1]
                                    .as_array()
                                    .unwrap()
                                    .contains(&o[any[0].as_str().unwrap()]),
                                (_, _, Some(ge)) => o[ge[0].as_str().unwrap()]
                                    .as_str()
                                    .is_some_and(|at| at >= ge[1].as_str().unwrap()),
                                _ => panic!("filter {c}"),
                            })
                });
                let objects: Vec<Value> = found
                    .map(|((t, key), o)| json!({"id": oid(t, key), "head": {"fields": Self::wrap(o)}}))
                    .collect();
                reply(
                    true,
                    &json!({"status": "ok", "result": {"basis": {"qualified": true},
                    "objects": objects, "continuation": null}}),
                )
            }
            "render" => {
                assert_eq!(input["view"], "reviews_of_unit");
                let rows = self.reviews_of("unit", input["args"]["unit"].as_str().unwrap());
                let mut table = "| Key | Kind | Head | Round | Status | Verdict | Closed at |\n| --- | --- | --- | --- | --- | --- | --- |\n".to_owned();
                for (key, r) in &rows {
                    table.push_str(&format!(
                        "| {key} | {} | {} | {} | {} | {} | |\n",
                        r["kind"], r["head"], r["round"], r["status"], r["verdict"]
                    ));
                }
                reply(
                    true,
                    &json!({"status": "ok", "markdown": table, "rows": rows.len(), "truncated": false}),
                )
            }
            "log" => {
                let action = input["action_type"].as_str().unwrap_or_default();
                let outcome = input["outcome"].as_str();
                // Real `ont log` returns rows newest-first (descending `seq`).
                let rows: Vec<Value> = self
                    .log_rows
                    .iter()
                    .rev()
                    .filter(|row| {
                        row["action_type"] == action && outcome.is_none_or(|o| row["outcome"] == o)
                    })
                    .cloned()
                    .collect();
                reply(
                    true,
                    &json!({
                        "status": "ok",
                        "now": now,
                        "result": {
                            "rows": rows,
                            "continuation": null,
                            "withheld": self.log_withheld,
                            "skipped": 0,
                            "scan_limited": false,
                        },
                    }),
                )
            }
            "action" if args[1] == "validate" => self.validate(input),
            "action" => self.apply(input),
            other => panic!("ont {other}"),
        }
    }
    /// The criteria of `ready_unit` that fail for the parameters `p`: `unit_not_draft` and
    /// `page_not_reviewed` as the apply judges them, and `ready_fails`.
    fn ready_failed(&self, p: &Value) -> Vec<&'static str> {
        let key = p["unit"]["native_key"].as_str().unwrap();
        let u = self.get("unit", key);
        let mut failed = vec![];
        if u["state"] != "draft" {
            failed.push("unit_not_draft");
        }
        // Version 12: an accept whose head is `page_digest`, whenever it started.
        let reviewed = self.reviews_of("unit", key).iter().any(|(_, r)| {
            r["kind"] == "page"
                && r["status"] == "closed"
                && r["verdict"] == "accept"
                && p.get("page_digest").is_some_and(|d| &r["head"] == d)
        });
        // Version 40: only a unit without a repository needs the page review.
        let class = &u["class"];
        let repository = u["repository"].as_str().is_some_and(|r| !r.is_empty());
        if (class == "contract" || class == "effect") && !repository && !reviewed {
            failed.push("page_not_reviewed");
        }
        failed.extend(self.ready_fails.iter().copied());
        failed
    }
    fn validate(&mut self, body: &Value) -> Answer {
        if body["action_type"] == "ready_unit" {
            if let Some(code) = self.ready_refused {
                return reply(false, &refused(code, json!({})));
            }
            if let Some(conflict) = self.expected(body) {
                return reply(false, &conflict);
            }
            let failed = self.ready_failed(&body["parameters"]);
            let criteria: Vec<Value> = READY_CRITERIA
                .iter()
                .map(|c| json!({"code": c, "passed": !failed.contains(c)}))
                .collect();
            return reply(
                true,
                &json!({"status": "ok", "now": EPOCH + self.clock, "result": {
                "valid": failed.is_empty(), "criteria": criteria, "edits": []}}),
            );
        }
        assert_eq!(body["action_type"], "start_unit_review");
        if let Some(key) = self.amend_at_validate.take() {
            self.amend(key);
        }
        if let Some(conflict) = self.expected(body) {
            return reply(false, &conflict);
        }
        let failed = self.start_failed(&body["parameters"]);
        let criteria: Vec<Value> = [
            "duplicate_running_review",
            "subject_required",
            "unknown_unit",
            "unknown_intent",
        ]
        .iter()
        .map(|c| json!({"code": c, "passed": !failed.contains(c)}))
        .collect();
        let key = made_key(
            body["agent"].as_str().unwrap(),
            body["request_id"].as_str().unwrap(),
        );
        let edits = match failed.is_empty() {
            true => json!([{"change": "initial", "id": oid("review", &key)}]),
            false => json!([]),
        };
        reply(
            true,
            &json!({"status": "ok", "now": EPOCH + self.clock, "result": {
            "valid": failed.is_empty(), "criteria": criteria, "edits": edits}}),
        )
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
                false => reply(false, &refused("request_id_reused", json!({}))),
            };
        }
        if let Some(conflict) = self.expected(body) {
            return reply(false, &conflict);
        }
        let now = stamp(self.clock);
        let criteria =
            |failed: Vec<&str>| refused("submission_criteria", json!({"failed": failed}));
        let edits = match action.as_str() {
            "start_unit_review" => {
                let failed = self.start_failed(p);
                if !failed.is_empty() {
                    return reply(false, &criteria(failed));
                }
                let mut key = made_key(
                    body["agent"].as_str().unwrap(),
                    body["request_id"].as_str().unwrap(),
                );
                if self.other_key {
                    key.push_str("-other");
                }
                let mut r = p.clone();
                (r["status"], r["started_at"], r["running_in"]) =
                    (json!("running"), json!(now), p["task"].clone());
                self.put("review", &key, r);
                if self.block_out {
                    std::fs::write(self.dir().join(format!("{key}.md")), "in the way").unwrap();
                }
                json!([{"change": "initial", "id": oid("review", &key)}])
            }
            "close_unit_review" => {
                let key = p["review"]["native_key"].as_str().unwrap().to_owned();
                let r = self.objects.get(&k("review", &key)).cloned();
                let mut failed = vec![];
                if r.as_ref().is_none_or(|r| r["status"] != "running") {
                    failed.push("review_not_running");
                }
                if p["verdict"] != "abandoned"
                    && (p.get("report").is_none() || p.get("report_sha256").is_none())
                {
                    failed.push("report_required");
                }
                if r.as_ref()
                    .is_some_and(|r| r.get("unit").is_some() && r["unit"] != p["unit"])
                {
                    failed.push("unit_differs");
                }
                if p.get("unit").is_some() && p.get("session").is_none() {
                    failed.push("session_required");
                }
                let unit = p["unit"]["native_key"]
                    .as_str()
                    .and_then(|u| self.objects.get(&k("unit", u)));
                let wrote =
                    unit.is_some_and(|u| u["writers"].as_array().unwrap().contains(&p["session"]));
                if wrote
                    || (self.stage_writes && p.get("unit").is_some() && p["session"] != "lead-1")
                {
                    failed.push("writer_cannot_review");
                }
                if !failed.is_empty() {
                    return reply(false, &criteria(failed));
                }
                let mut set = json!({"status": "closed", "closed_at": now, "running_in": null});
                for m in ["verdict", "report", "report_sha256", "account", "session"] {
                    set[m] = p.get(m).cloned().unwrap_or(Value::Null);
                }
                self.modify("review", &key, set);
                json!([{"change": "update", "id": oid("review", &key)}])
            }
            "start_run" => {
                // The run claims `dispatch`; its `role` parameter is the stage's (roles.md R3).
                assert_eq!(
                    (&body["agent"], &body["role"]),
                    (&json!("ap-run"), &json!("dispatch"))
                );
                assert!(
                    p["role"] == "reviewer" || p["role"] == "verifier",
                    "unexpected start_run role: {}",
                    p["role"]
                );
                let key = format!(
                    "run-{}",
                    self.objects.keys().filter(|(t, _)| t == "run").count() + 1
                );
                let mut r = p.clone();
                (r["status"], r["started_at"]) = (json!("running"), json!(now));
                self.put("run", &key, r);
                json!([{"change": "initial", "id": oid("run", &key)}])
            }
            "close_run" => {
                // The run claims `dispatch` (roles.md R3).
                assert_eq!(
                    (&body["agent"], &body["role"]),
                    (&json!("ap-run"), &json!("dispatch"))
                );
                let key = p["run"]["native_key"].as_str().unwrap().to_owned();
                let run = self.objects.get(&k("run", &key)).cloned();
                if run.as_ref().is_none_or(|r| r["status"] != "running") {
                    return reply(false, &criteria(vec!["run_not_running"]));
                }
                if self.replace_report {
                    let record = run.unwrap()["record"].as_str().unwrap().to_owned();
                    std::fs::write(
                        record.trim_end_matches(".run.json"),
                        "Verdict: accept\nreplaced",
                    )
                    .unwrap();
                }
                self.modify(
                    "run",
                    &key,
                    json!({"status": "closed", "state": p["state"], "ended_at": now}),
                );
                json!([{"change": "update", "id": oid("run", &key)}])
            }
            "ready_unit" => {
                let key = p["unit"]["native_key"].as_str().unwrap().to_owned();
                let mut failed = self.ready_failed(p);
                // The order of the store's criteria.
                failed.sort_by_key(|c| READY_CRITERIA.iter().position(|r| r == c));
                if !failed.is_empty() {
                    return reply(false, &criteria(failed));
                }
                self.modify("unit", &key, json!({"state": "ready", "ready_at": now}));
                json!([{"change": "update", "id": oid("unit", &key)}])
            }
            // Version 27: the marks of an accepted plan.
            "mark_plan_reviewed" | "mark_design_reviewed" => {
                let (kind, member, set) = match action.as_str() {
                    "mark_plan_reviewed" => ("unit", "unit", "plan_reviewed"),
                    _ => ("intent", "intent", "plan_design"),
                };
                let key = p[member]["native_key"].as_str().unwrap().to_owned();
                let lost = match kind {
                    "unit" => self.mark_fails == Some(key.as_str()),
                    _ => self.mark_fails == Some("design"),
                };
                if lost {
                    return lost_answer();
                }
                let r = self
                    .objects
                    .get(&k("review", p["review"]["native_key"].as_str().unwrap()))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut failed = vec![];
                if r["kind"] != "plan" || r["status"] != "closed" || r["verdict"] != "accept" {
                    failed.push("review_not_accepting");
                }
                let own = match kind {
                    "unit" => self.get("unit", &key)["intent"].clone(),
                    _ => oid("intent", &key),
                };
                if r["intent"].is_null() || r["intent"] != own {
                    failed.push("review_of_another_intent");
                }
                if !failed.is_empty() {
                    return reply(false, &criteria(failed));
                }
                self.modify(kind, &key, json!({set: p["digest"]}));
                json!([{"change": "update", "id": oid(kind, &key)}])
            }
            "ask_question" => {
                let key = p["question"]["native_key"].as_str().unwrap().to_owned();
                if self.objects.contains_key(&k("question", &key)) {
                    return reply(false, &criteria(vec!["question_exists"]));
                }
                self.put("question", &key, p.clone());
                json!([{"change": "initial", "id": oid("question", &key)}])
            }
            "record_host_readings" => {
                // The PC's reading of `ap run`'s probe claims `dispatch` (run.md R76, roles.md R3).
                assert_eq!(
                    (&body["agent"], &body["role"]),
                    (&json!("ap-run"), &json!("dispatch"))
                );
                json!([])
            }
            other => panic!("action {other}"),
        };
        self.applied.insert(derived, (content, edits.clone()));
        if self.die_after == Some(action.as_str()) {
            self.dead = true;
        }
        reply(
            true,
            &json!({"status": "ok", "result": {"outcome": "applied", "edits": edits}}),
        )
    }
}
impl Drop for F {
    fn drop(&mut self) {
        for pgid in self.groups.values() {
            kill_group(*pgid);
        }
        let _ = std::fs::remove_dir_all(&self.t);
    }
}
impl System for F {
    fn call(&mut self, program: &str, args: &[String], input: &Value, ms: u64) -> Answer {
        match program {
            "ont" => {
                self.calls
                    .push((program.into(), args.to_vec(), input.clone()));
                self.ont(args, input)
            }
            "systemctl" => {
                self.calls
                    .push((program.into(), args.to_vec(), input.clone()));
                let unit = args.last().unwrap();
                let (success, stdout) = match args[0].as_str() {
                    "stop" if self.stop_fails => (false, vec![]),
                    "stop" => {
                        if let Some(pgid) = self.groups.get(unit) {
                            kill_group(*pgid);
                        }
                        self.alive.remove(unit);
                        (true, vec![])
                    }
                    "is-active"
                        if self.alive.contains(unit)
                            || (self.checks_alive && unit.starts_with("ap-check-")) =>
                    {
                        (true, b"active\n".to_vec())
                    }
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
            "git" => {
                self.git.push(args.to_vec());
                Host.call(program, args, input, ms)
            }
            // A check of `ap unit ready`: the command after `--`, run here (no unit is started),
            // without the `bwrap … --` of its view, as `launch` drops the one of a stage.
            "systemd-run" => {
                let at = args.iter().position(|a| a == "--").unwrap();
                let mut command = args[at + 1..].to_vec();
                if let Some(from) = command.iter().position(|a| a == BWRAP) {
                    let to = from + command[from..].iter().position(|a| a == "--").unwrap();
                    command.drain(from..=to);
                }
                Host.call(&command[0], &command[1..], input, ms)
            }
            // The probe of `limits`: no `bwrap` of the host is called.
            BWRAP => {
                assert_eq!(args, ["--version"]);
                self.probes += 1;
                Ok(Reply {
                    success: self.bwrap,
                    exit: None,
                    bytes: vec![],
                    stdout: b"bubblewrap 0.0.0\n".to_vec(),
                })
            }
            "/usr/bin/env" if args.iter().any(|a| a == "tailscale") => {
                let pos = args.iter().position(|a| a == "tailscale").unwrap();
                let ts = args[pos + 1..].to_vec();
                self.tailscale_calls.push(ts.clone());
                let ok = |stdout: Vec<u8>| {
                    Ok(Reply {
                        success: true,
                        exit: Some(0),
                        bytes: stdout.clone(),
                        stdout,
                    })
                };
                let nope = || {
                    Ok(Reply {
                        success: false,
                        exit: Some(1),
                        bytes: vec![],
                        stdout: vec![],
                    })
                };
                match ts.first().map(String::as_str) {
                    Some("ping") => {
                        if self.pc_ping_refused {
                            nope()
                        } else {
                            ok(vec![])
                        }
                    }
                    Some("ssh") if ts.last().is_some_and(|a| a.contains("ap-stage-probe")) => {
                        if self.pc_probe_refused {
                            nope()
                        } else {
                            let expires = (EPOCH + self.clock + 3600) * 1000;
                            let out = format!(
                                "4 {} {}\nprograms yes yes yes\negress ap-egress ready 3.12.0\nconfig /invented/pc/.claude\nexpires {expires}\nstages 0\nhead \n",
                                self.pc_load, self.pc_mem_kb
                            );
                            ok(out.into_bytes())
                        }
                    }
                    Some("ssh") if ts.last().is_some_and(|a| a.contains("ap-stage-fetch")) => {
                        ok(vec![])
                    }
                    _ => nope(),
                }
            }
            _ => Host.call(program, args, input, ms),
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
        if let Some(key) = self.amend_at_launch.take() {
            self.amend(key);
        }
        if let Some(key) = self.structure_at_launch.take() {
            self.amend(key);
            let u = self.get("unit", key);
            self.modify(
                "unit",
                key,
                json!({"plan_digest": sha(plan_structure(key, &u).as_bytes())}),
            );
        }
        if let Some(key) = self.tiers_at_launch.take() {
            let now = stamp(self.clock);
            self.modify(
                "unit",
                key,
                json!({"implementer": {"runtime": "codex", "model": "m9", "effort": "low"},
                    "estimate_lines": 77, "amended_at": now}),
            );
        }
        if Path::new(cwd).join(".git").exists() {
            let git_at = |s: &mut F, args: &[&str]| -> String {
                let words: Vec<String> = ["-C", cwd]
                    .into_iter()
                    .chain(args.iter().copied())
                    .map(str::to_owned)
                    .collect();
                s.call("git", &words, &Value::Null, 60_000)
                    .map(|r| String::from_utf8_lossy(&r.stdout).trim().to_owned())
                    .unwrap_or_default()
            };
            let top = git_at(self, &["rev-parse", "--show-toplevel"]);
            let head = git_at(self, &["rev-parse", "-q", "--verify", "HEAD^{commit}"]);
            let origin = git_at(self, &["remote", "get-url", "origin"]);
            self.cwd_git.push((cwd.to_owned(), top, head, origin));
        }
        self.launches += 1;
        let at = argv.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            &argv[..4],
            ["systemd-run", "--scope", "--quiet", "--collect"]
        );
        let unit = argv[..at]
            .iter()
            .find_map(|a| a.strip_prefix("--unit="))
            .unwrap()
            .to_owned();
        self.launch_envs.push(env.to_vec());
        if argv[at + 1] == "tailscale" {
            self.wraps.push(vec![]);
            let child = Command::new(self.t.join("bin/tailscale"))
                .args(&argv[at + 2..])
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
            return Ok(child);
        }
        // `bwrap … --` in front of the CLI is kept for the tests and dropped here.
        let mut at = at;
        let mut wrap = vec![];
        if argv[at + 1] == BWRAP {
            let end = at + 1 + argv[at + 1..].iter().position(|a| a == "--").unwrap();
            wrap = argv[at + 1..=end].to_vec();
            at = end;
        }
        self.wraps.push(wrap);
        let child = Command::new(self.t.join("bin").join(&argv[at + 1]))
            .args(&argv[at + 2..])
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
    fn pause(&mut self, duration: Duration) {
        self.pauses.push(duration);
        self.clock += duration.as_secs();
    }
    fn units(&self) -> bool {
        true
    }
    fn home(&self) -> Option<PathBuf> {
        Some(self.t.join("home"))
    }
    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn wall(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(EPOCH + self.clock)
    }
}
fn code(e: &Refusal) -> (String, String) {
    (e.code.clone(), e.field.clone())
}
fn record(report: &str) -> Value {
    serde_json::from_slice(&std::fs::read(format!("{report}.run.json")).unwrap()).unwrap()
}
fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

// spec: specs/ap/unit-review.md#R1
#[test]
fn r1_the_form_and_a_malformed_request_are_refused_before_any_call() {
    let words = |w: &[&str]| w.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(arguments(&words(&[])).unwrap(), None);
    assert_eq!(
        arguments(&words(&["--store", "/s"])).unwrap(),
        Some("/s".into())
    );
    for bad in [
        &["--store", "s"][..],
        &["--store"],
        &["x"],
        &["--store", "/s", "--store", "/t"],
    ] {
        assert_eq!(arguments(&words(bad)).unwrap_err().code, "usage", "{bad:?}");
    }
    let mut f = F::new();
    let base = f.req("unit", "u1");
    let mut cases = vec![(json!([]), "stdin"), (json!("u1"), "stdin")];
    for (member, value, field) in [
        ("colour", json!("blue"), "colour"),
        ("request_id", json!("a b"), "request_id"),
        ("request_id", json!("r".repeat(45)), "request_id"),
        ("agent", json!(""), "agent"),
        ("session", json!(7), "session"),
        ("timeout_seconds", json!(0), "timeout_seconds"),
    ] {
        let mut r = base.clone();
        r[member] = value;
        cases.push((r, field));
    }
    for (r, field) in cases {
        let e = f.refusal(&r);
        assert_eq!(code(&e), ("invalid_input".into(), field.into()), "{r}");
        assert_eq!((e.after, &e.reviews), (None, &Value::Null));
    }
    f.env.push(("ONT_ROLE".into(), "lead".into()));
    assert_eq!(
        code(&f.refusal(&base)),
        ("role_in_environment".into(), "ONT_ROLE".into())
    );
    assert!(f.calls.is_empty(), "{:?}", f.calls);
    // The command: `usage`, and a refusal object with its seven members on standard error.
    let ap = |args: &[&str], stdin: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(args)
            .env_remove("ONT_ROLE")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        // A refusal by the arguments comes before standard input is read: the pipe may be closed.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        child.wait_with_output().unwrap()
    };
    let out = ap(&["unit", "review", "--colour"], "{}");
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), &e["error"]["code"]),
        (Some(2), &json!("usage"))
    );
    let out = ap(
        &["unit", "review", "--store", "/s"],
        r#"{"request_id":"r","agent":"a","session":"s","unit":"u1","colour":1}"#,
    );
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    let members: BTreeSet<&str> = e["error"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        members,
        BTreeSet::from([
            "code", "field", "detail", "after", "unit", "intent", "reviews"
        ])
    );
    assert_eq!(
        (out.status.code(), &e["error"]["field"], &e["error"]["unit"]),
        (Some(2), &json!("colour"), &json!("u1"))
    );
    let help = String::from_utf8(
        Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["unit", "--help"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        help.contains("ap unit review [--store <path>] < request.json"),
        "{help}"
    );
}

// spec: specs/ap/unit-review.md#R2
#[test]
fn r2_the_subject_and_every_key_are_checked_before_any_call() {
    let mut f = F::new();
    let mut both = f.req("unit", "u1");
    both["intent"] = json!("widgets");
    let none = json!({"request_id": "r", "agent": "lead", "session": "lead-1"});
    let mut cases = vec![(both, "intent"), (none, "intent")];
    for bad in ["..", "a/b", "/etc", "a.b", "", &"u".repeat(81)] {
        cases.push((f.req("unit", bad), "unit"));
        cases.push((f.req("intent", bad), "intent"));
        for member in ["resume", "abandon", "finish"] {
            let mut r = f.req("unit", "u1");
            r[member] = json!(bad);
            cases.push((r, member));
        }
        let mut r = f.req("unit", "u1");
        r["earlier"] = json!(["fine-key", bad]);
        cases.push((r, "earlier"));
    }
    let mut r = f.req("unit", "u1");
    (r["abandon"], r["finish"]) = (json!("a"), json!("b"));
    cases.push((r, "finish"));
    let mut r = f.req("unit", "u1");
    (r["abandon"], r["task"]) = (json!("a"), json!("invented-task"));
    cases.push((r, "task"));
    for (r, field) in cases {
        let e = f.refusal(&r);
        assert_eq!(code(&e), ("invalid_input".into(), field.into()), "{r}");
    }
    assert!(f.calls.is_empty(), "{:?}", f.calls);
    assert!(!f.dir().exists());
}

// spec: specs/ap/unit-review.md#R3
#[test]
fn r3_the_task_is_the_request_s_or_the_policy_s() {
    // In work@29 the legacy `task` object type is retired: `reviews.task` is optional and omitted
    // from `start_unit_review`.
    let mut f = F::new();
    f.write_policy(json!({"task": null}));
    let (v, _) = f.ok(&f.req("unit", "u1"));
    assert!(
        f.get("review", v["review"].as_str().unwrap())
            .get("task")
            .is_none()
    );
}

// spec: specs/ap/unit-review.md#R4
#[test]
fn r4_the_reviewer_s_members_come_from_the_request_or_the_policy() {
    let mut f = F::new();
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"model": "opus", "effort": "xhigh"});
    let (v, _) = f.ok(&r);
    let review = f.get("review", v["review"].as_str().unwrap());
    assert_eq!(
        (&review["model"], &review["effort"]),
        (&json!("opus"), &json!("xhigh"))
    );
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"colour": "blue"});
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "reviewer.colour".into())
    );
    for (policy, member) in [
        (json!({"colour": "blue"}), "reviews.colour"),
        (json!({"compact_window": "large"}), "reviews.compact_window"),
        (json!({"account": "relative"}), "reviews.account"),
        (json!({"models": []}), "reviews.models"),
        (json!({"next_accounts": []}), "reviews.next_accounts"),
        (
            json!({"next_accounts": ["relative"]}),
            "reviews.next_accounts",
        ),
        (json!({"next_accounts": "/a"}), "reviews.next_accounts"),
        (
            json!({"next_accounts": ["/a", "/b", "/c", "/d", "/e"]}),
            "reviews.next_accounts",
        ),
        (json!({"directory": "/a b"}), "reviews.directory"),
    ] {
        f.write_policy(policy);
        let e = f.refusal(&f.req("unit", "u1"));
        assert_eq!(code(&e), ("policy_invalid".into(), "policy".into()));
        assert!(
            e.detail.as_str().unwrap().starts_with(member),
            "{:?}",
            e.detail
        );
    }
    let file = f.t.join("policy.json");
    std::fs::write(
        &file,
        r#"{"models":{"allowed":["sonnet"],"never":[]},"accounts":{},"reviews":"x"}"#,
    )
    .unwrap();
    let e = f.refusal(&f.req("unit", "u1"));
    assert!(
        e.detail.as_str().unwrap().starts_with("reviews "),
        "{:?}",
        e.detail
    );
    f.write_policy(json!({"model": null}));
    assert_eq!(
        code(&f.refusal(&f.req("unit", "u1"))),
        ("invalid_input".into(), "reviewer".into())
    );
    f.write_policy(json!({"models": ["opus"]}));
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        code(&e),
        ("reviewer_model_not_allowed".into(), "reviewer.model".into())
    );
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"model": "opus"});
    f.ok(&r);
    f.tick(5);
    f.amend("u1");
    // The policy of `ap run` still applies to the stage: refused at admission, nothing applied.
    f.write_policy(json!({}));
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"model": "haiku"});
    let before = f.actions().len();
    let e = f.refusal(&r);
    assert_eq!(
        (code(&e), e.after),
        (("model_not_allowed".into(), "reviewer.model".into()), None)
    );
    assert_eq!(f.actions().len(), before);
    // Without a policy file the host has said nothing; refused before the default directory is made.
    f.policy = None;
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(code(&e), ("invalid_input".into(), "reviewer".into()));
}

// spec: specs/ap/unit-review.md#R5
#[test]
fn r5_the_prompt_file_and_the_directories() {
    let mut f = F::new();
    let digest = page_digest("u1", &f.get("unit", "u1"));
    let dir = f.dir();
    let (v, _) = f.ok(&f.req("unit", "u1"));
    assert_eq!(v["round"], 1);
    let first = dir.join(format!("prompts/page-u1-{}-1.md", &digest[..16]));
    assert_eq!(mode(&first), 0o600);
    for d in [dir.clone(), dir.join("prompts"), dir.join("work")] {
        assert_eq!(mode(&d), 0o700, "{d:?}");
    }
    let review = f.get("review", v["review"].as_str().unwrap());
    assert_eq!(review["prompt"], json!(first));
    assert_eq!(
        review["prompt_sha256"],
        json!(sha(&std::fs::read(&first).unwrap()))
    );
    assert_eq!(review["round"], 1);
    // A link at the path of the next prompt: replaced, the file it names untouched.
    let outside = f.t.join("outside.md");
    std::fs::write(&outside, "invented, not the verb's").unwrap();
    let second = dir.join(format!("prompts/page-u1-{}-2.md", &digest[..16]));
    symlink(&outside, &second).unwrap();
    let mut r = f.req("unit", "u1");
    r["again"] = json!("an invented reason");
    let (v, _) = f.ok(&r);
    assert_eq!(v["round"], 2);
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "invented, not the verb's"
    );
    assert!(std::fs::symlink_metadata(&second).unwrap().is_file());
    assert_eq!(mode(&second), 0o600);
    // A call refused before its start removes the prompt it wrote.
    f.amend_at_validate = Some("u1");
    let mut r = f.req("unit", "u1");
    r["again"] = json!("an invented reason");
    let e = f.refusal(&r);
    assert_ne!(code(&e).0, "already_reviewed");
    assert!(
        !dir.join(format!("prompts/page-u1-{}-3.md", &digest[..16]))
            .exists()
    );
    let mut names: Vec<String> = std::fs::read_dir(dir.join("prompts"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names.len(), 2, "{names:?}");
    f.write_policy(json!({"directory": "relative/reviews"}));
    assert_eq!(code(&f.refusal(&f.req("unit", "u1"))).0, "policy_invalid");
}

// spec: specs/ap/unit-review.md#R6
#[test]
fn r6_a_page_is_the_reviewer_s_page_and_its_digest_from_one_read() {
    let mut f = F::new();
    // A commit on the origin the clone has not fetched: the review fetches first.
    std::fs::write(f.t.join("origin/AGENTS.md"), "# Invented widgets, second\n").unwrap();
    git(&f.t.join("origin"), &["commit", "--quiet", "-am", "second"]);
    let commit = git(&f.t.join("origin"), &["rev-parse", "HEAD"]);
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")), "{v}");
    let digest = page_digest("u1", &f.get("unit", "u1"));
    assert_eq!(v["digest"], json!(digest));
    let prompt = std::fs::read_to_string(
        f.get("review", v["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let text = page(&mut f, Some(STORE), "u1", Some(Role::Reviewer), false).unwrap();
    assert_eq!(prompt, format!("{text}\nDigest: {digest}\n"));
    assert!(prompt.contains(&format!("## The repository at {commit}\n")));
    // ONE read of the unit before the validate.
    let validate = f
        .calls
        .iter()
        .position(|c| c.1.get(1).is_some_and(|w| w == "validate"))
        .unwrap();
    let reads = f.calls[..validate]
        .iter()
        .filter(|c| c.1[0] == "get" && c.2["id"]["object_type"] == "unit");
    assert_eq!(reads.count(), 1);
    f.tick(5);
    f.amend("u1");
    git(
        &f.t.join("clone"),
        &["remote", "set-url", "origin", "/invented/nowhere"],
    );
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after),
        (("fetch_failed".into(), "clone".into()), None)
    );
    let e = f.refusal(&f.req("unit", "no-such-unit"));
    assert_eq!(code(&e), ("unknown_unit".into(), "unit".into()));
}

// spec: specs/ap/unit-review.md#R6
#[test]
fn r6_a_page_look_stores_its_base() {
    let mut f = F::new();
    // A commit on the origin the clone has not fetched: the base is the commit the fetch names.
    std::fs::write(f.t.join("origin/AGENTS.md"), "# Invented widgets, second\n").unwrap();
    git(&f.t.join("origin"), &["commit", "--quiet", "-am", "second"]);
    let commit = git(&f.t.join("origin"), &["rev-parse", "HEAD"]);
    let (v, _) = f.ok(&f.req("unit", "u1"));
    let apply = &f.bodies("apply", "start_unit_review")[0];
    let validate = &f.bodies("validate", "start_unit_review")[0];
    assert_eq!(apply["parameters"]["base"], json!(commit));
    assert_eq!(validate["parameters"]["base"], json!(commit));
    let base = f.get("review", v["review"].as_str().unwrap())["base"].clone();
    assert_eq!(base, json!(commit));
    let base = base.as_str().unwrap();
    assert!(
        base.len() == 40
            && base
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{base}"
    );
    assert_eq!(base, git(&f.t.join("clone"), &["rev-parse", "origin/main"]));
    // A unit without a repository: no base.
    f.page_unit("u2", "contract", false);
    f.modify(
        "unit",
        "u2",
        json!({"acceptance": [{"check": "true", "kind": "invariant"}]}),
    );
    let (v, _) = f.ok(&f.req("unit", "u2"));
    let start = f.bodies("apply", "start_unit_review").pop().unwrap();
    assert_eq!(start["parameters"]["unit"], oid("unit", "u2"));
    assert!(start["parameters"].get("base").is_none(), "{start}");
    let review = f.get("review", v["review"].as_str().unwrap());
    assert!(review.get("base").is_none_or(Value::is_null), "{review}");
    // A plan: no base.
    let mut f = F::new();
    plan_fixture(&mut f);
    f.ok(&f.req("intent", "widgets"));
    let start = &f.bodies("apply", "start_unit_review")[0];
    assert!(start["parameters"].get("base").is_none(), "{start}");
}

/// The intent `widgets` with two criteria and seven units: `a`, `b` after `a`, `c` and `d` on a cycle,
/// `e` dropped, `f` of another intent, and `g` of the lane `small` that names the intent.
fn plan_fixture(f: &mut F) {
    f.put(
        "intent",
        "other",
        json!({"status": "confirmed", "outcome": "x", "first_user": "y"}),
    );
    for (key, statement, check, added) in [
        (
            "c2",
            "Each widget appears once.",
            "widgets list | sort | uniq -d is empty",
            "2026-11-18T00:00:02Z",
        ),
        (
            "c1",
            "The list names every widget.",
            "widgets list | wc -l equals the count",
            "2026-11-18T00:00:01Z",
        ),
    ] {
        f.put(
            "criterion",
            key,
            json!({"intent": oid("intent", "widgets"), "statement": statement,
            "check": check, "state": "open", "added_at": added}),
        );
    }
    for key in ["a", "b", "c", "d", "e", "f"] {
        f.unit(key, "plain", key != "c");
    }
    f.modify(
        "unit",
        "b",
        json!({"depends_on": [oid("unit", "a")], "specs": ["specs/widgets.md#R1"]}),
    );
    f.modify("unit", "c", json!({"depends_on": [oid("unit", "d")]}));
    f.modify(
        "unit",
        "d",
        json!({"depends_on": [oid("unit", "c"), oid("unit", "a")], "estimate_lines": null}),
    );
    f.modify("unit", "e", json!({"state": "dropped"}));
    f.modify("unit", "f", json!({"intent": oid("intent", "other")}));
    f.unit("g", "plain", true);
    f.modify(
        "unit",
        "g",
        json!({"lane": "small", "origin": oid("request", "q-small"), "estimate_lines": 12}),
    );
    f.objects.remove(&k("unit", "u1"));
    // The plan part of the base names no design record (R26).
    f.modify(
        "intent",
        "widgets",
        json!({"design": null, "plan_design": null}),
    );
}

// spec: specs/ap/unit-review.md#R7
#[test]
fn r7_the_plan_part_is_a_golden_text_and_its_digest_ignores_every_state() {
    let mut f = F::new();
    plan_fixture(&mut f);
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!(
        (status, &v["kind"], &v["intent"]),
        (0, &json!("plan"), &json!("widgets")),
        "{v}"
    );
    let review = f.get("review", v["review"].as_str().unwrap());
    let prompt = std::fs::read_to_string(review["prompt"].as_str().unwrap()).unwrap();
    let (part, rest) = prompt.split_once("\n## Repositories\n").unwrap();
    assert_eq!(part, PLAN_PART);
    assert_eq!(v["digest"], json!(sha(part.as_bytes())));
    assert_eq!(
        (&review["head"], &review["intent"]),
        (&v["digest"], &oid("intent", "widgets"))
    );
    let commit = git(&f.t.join("clone"), &["rev-parse", "origin/main"]);
    // The plan's one repository is the fresh look's working directory (R36).
    let repositories =
        format!("\n- invented/widgets: the working directory (cwd), origin/main at {commit}\n");
    assert!(rest.starts_with(&repositories), "{rest}");
    let states = "## States now\n\n- unit a: draft\n- unit b: draft\n- unit g: draft\n- unit c: draft\n- unit d: draft\n- criterion c1: open\n- criterion c2: open\n";
    assert!(rest.contains(states), "{rest}");
    assert!(rest.ends_with(&format!(
        "{PLAN_REVIEWER}\nDigest: {}\n",
        v["digest"].as_str().unwrap()
    )));
    // A state moves, the plan does not: the same digest, the states seen.
    f.modify("unit", "a", json!({"state": "running"}));
    f.modify("criterion", "c1", json!({"state": "met"}));
    let (again, _) = f.ok(&f.req("intent", "widgets"));
    assert_eq!(
        (&again["digest"], &again["round"]),
        (&v["digest"], &json!(2))
    );
    let prompt = std::fs::read_to_string(
        f.get("review", again["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(
        prompt.starts_with(PLAN_PART)
            && prompt.contains("- unit a: running\n")
            && prompt.contains("- criterion c1: met\n")
    );
    // A plan's reviews come from a search by kind: both, and none of another intent's.
    assert_eq!(again["reviews"].as_array().unwrap().len(), 2);
    let e = f.refusal(&f.req("intent", "no-such-intent"));
    assert_eq!(code(&e), ("unknown_intent".into(), "intent".into()));
}

/// A first look of `u1` that answers `verdict`: the answer.
fn first_look(f: &mut F, verdict: &str) -> Value {
    f.answer("verdict", Some(verdict));
    let (v, _) = f.ok(&f.req("unit", "u1"));
    f.answer("verdict", None);
    v
}
fn resume(f: &F, key: &Value) -> Value {
    let mut r = f.req("unit", "u1");
    r["resume"] = key.clone();
    r
}

// spec: specs/ap/policy.md#R22
// spec: specs/ap/unit-review.md#R8
#[test]
fn resumed_review_refuses_invalid_quota_routing() {
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    f.amend("u1");
    let path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    policy["quota_routing"] = json!({"min_remaining_percent": 101, "tiers": {"medium": [
        {"runtime": "claude", "model": "sonnet", "effort": "high"}
    ]}});
    std::fs::write(path, policy.to_string()).unwrap();
    let actions = f.actions();
    let launches = f.launches;
    let refused = f.refusal(&resume(&f, &first["review"]));
    assert_eq!(code(&refused), ("policy_invalid".into(), "policy".into()));
    assert!(
        refused
            .detail
            .as_str()
            .unwrap()
            .starts_with("quota_routing.min_remaining_percent")
    );
    assert_eq!(refused.after, None);
    assert_eq!(f.actions(), actions);
    assert_eq!(f.launches, launches);
}

fn reviewer_quota(f: &mut F) {
    let path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    policy["models"]["allowed"] = json!(["sonnet", "opus", "haiku"]);
    policy["accounts"] = json!({
        "claude/sonnet": [f.p("a1")], "claude/opus": [f.p("a2")], "claude/haiku": [f.p("a3")]
    });
    policy["reviews"]["models"] = json!(["sonnet", "opus"]);
    policy["quota_routing"] = json!({"min_remaining_percent": 10, "tiers": {"large": [
        {"runtime": "claude", "model": "sonnet", "effort": "high"},
        {"runtime": "claude", "model": "opus", "effort": "high"},
        {"runtime": "claude", "model": "haiku", "effort": "high"}
    ]}});
    std::fs::write(path, policy.to_string()).unwrap();
    for (account, used) in [("a1", 0.95), ("a2", 0.40), ("a3", 0.10)] {
        let at = stamp(f.clock);
        f.put(
            "run",
            account,
            json!({"runtime": "claude", "account": account,
            "started_at": at, "ended_at": at,
            "limit": json!({"window": "five_hour", "utilization": used}).to_string()}),
        );
    }
}

// spec: specs/ap/policy.md#R22
// spec: specs/ap/unit-review.md#R4
#[test]
fn quota_routing_cannot_replace_an_unsupported_reviewer_runtime() {
    let mut f = F::new();
    reviewer_quota(&mut f);
    // Opus is the highest-quota candidate here and would mask the unsupported runtime.
    f.objects.remove(&k("run", "a3"));
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"runtime": "unsupported", "model": "opus", "effort": "high",
        "account": f.p("a1"), "permission_mode": "auto"});
    let refused = f.refusal(&r);
    assert_eq!(
        code(&refused),
        ("invalid_input".into(), "reviewer.runtime".into())
    );
    assert_eq!(refused.after, None);
    assert!(f.calls.is_empty(), "{:?}", f.calls);
}

// spec: specs/ap/policy.md#R22
// spec: specs/ap/unit-review.md#R4
#[test]
fn review_quota_ranks_only_models_allowed_by_reviews() {
    let mut f = F::new();
    reviewer_quota(&mut f);
    let (result, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!(
        (result["verdict"].as_str(), status),
        (Some("accept"), 0),
        "{result}"
    );
    let look = f.get("review", result["review"].as_str().unwrap());
    let stage = record(look["report"].as_str().unwrap());
    // Static Sonnet has 5%, allowed Opus has 60%, and excluded Haiku has 90%.
    assert_eq!(stage["model"], "opus");
    assert_eq!(stage["account"], f.p("a2"));
}

// spec: specs/ap/unit-review.md#R8
#[test]
fn r8_a_repair_look_resumes_the_session_in_the_same_directory_three_times_at_most() {
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    assert_eq!(first["verdict"], "repair");
    let first_key = first["review"].as_str().unwrap().to_owned();
    let dir = f.dir().join("work").join(&first_key);
    assert_eq!(f.seen("cwd").trim(), dir.to_str().unwrap());
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    let mut r = resume(&f, &first["review"]);
    r["reviewer"] = json!({"next_accounts": [f.p("a2")]});
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "reviewer.next_accounts".into())
    );
    let (second, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(
        (status, &second["verdict"], &second["session"]),
        (0, &json!("accept"), &first["session"]),
        "{second}"
    );
    assert_eq!(f.seen("cwd").trim(), dir.to_str().unwrap());
    assert!(
        f.seen("ls").contains("AGENTS.md"),
        "the copy was made again"
    );
    assert!(!dir.exists());
    let prompt = std::fs::read_to_string(
        f.get("review", second["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(prompt.contains(&format!("\n{REPAIR_LOOK}\nDigest: ")));
    let rec = record(second["report"].as_str().unwrap());
    assert_eq!(
        (&rec["cwd"], &rec["resumes"]),
        (
            &json!(dir),
            &json!(format!("{}.run.json", first["report"].as_str().unwrap()))
        )
    );
    f.tick(5);
    f.amend("u1");
    let (third, _) = f.ok(&resume(&f, &second["review"]));
    assert_eq!(third["session"], first["session"]);
    // A fourth look of the session: without `again`, refused by `review_round_cap` (R34);
    // with `again` and a changed `plan_digest`, reaches `resume_limit` (R8).
    f.tick(5);
    f.amend("u1");
    f.restructure("u1");
    let e = f.refusal(&resume(&f, &third["review"]));
    assert_eq!(
        (code(&e), e.after),
        (("review_round_cap".into(), "unit".into()), None)
    );
    let mut r4 = resume(&f, &third["review"]);
    r4["again"] = json!("override cap to test session resume_limit");
    let e = f.refusal(&r4);
    assert_eq!(
        (code(&e), e.after),
        (("resume_limit".into(), "resume".into()), None)
    );
    let mut r_bad = resume(&f, &json!("no-such-review"));
    r_bad["again"] = json!("override cap to test resume_not_possible");
    let e = f.refusal(&r_bad);
    assert_eq!(code(&e), ("resume_not_possible".into(), "resume".into()));
}

// spec: specs/ap/unit-review.md#R8
#[test]
fn r8_the_resumed_record_s_directory_and_the_running_reviews_are_checked() {
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    let report = first["report"].as_str().unwrap().to_owned();
    let path = format!("{report}.run.json");
    let kept = std::fs::read(&path).unwrap();
    let other = f.t.join("another-directory");
    std::fs::create_dir(&other).unwrap();
    let work = f.dir().join("work");
    for cwd in [
        other.to_string_lossy().into_owned(),
        format!("{}/.", work.display()),
        format!("{}/", work.display()),
    ] {
        let mut rec = record(&report);
        rec["cwd"] = json!(cwd);
        std::fs::write(&path, rec.to_string()).unwrap();
        let e = f.refusal(&resume(&f, &first["review"]));
        assert_eq!(
            code(&e),
            ("resume_not_possible".into(), "resume".into()),
            "{cwd}"
        );
        assert!(other.is_dir() && work.is_dir());
    }
    std::fs::write(&path, &kept).unwrap();
    // A leftover at the path is removed and the copy made again.
    let leftover = work.join(first["review"].as_str().unwrap());
    std::fs::create_dir(&leftover).unwrap();
    std::fs::write(leftover.join("leftover.txt"), "invented").unwrap();
    // While a review of this subject runs, no look resumes.
    f.die_after = Some("close_run");
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(e.after, Some("start"));
    f.die_after = None;
    f.dead = false;
    let running = f
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let e = f.refusal(&resume(&f, &first["review"]));
    assert_eq!(code(&e), ("resume_not_possible".into(), "resume".into()));
    assert!(
        e.detail.as_str().unwrap().contains(&running),
        "{:?}",
        e.detail
    );
    assert!(
        leftover.join("leftover.txt").exists(),
        "nothing removed before the checks pass"
    );
    let mut r = f.req("unit", "u1");
    r["finish"] = json!(running);
    f.ok(&r);
    f.tick(5);
    f.amend("u1");
    let (v, _) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(v["verdict"], "accept");
    assert!(!f.seen("ls").contains("leftover.txt") && f.seen("ls").contains("AGENTS.md"));
    assert!(!leftover.exists());
}

// spec: specs/ap/unit-review.md#R9
#[test]
fn r9_a_new_session_is_given_the_earlier_reports_as_claims() {
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!([first["review"]]);
    let (v, _) = f.ok(&r);
    assert_ne!(v["session"], first["session"]);
    let prompt = std::fs::read_to_string(
        f.get("review", v["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let section = format!(
        "\n## Earlier reports (claims of earlier reviewers; check them, do not trust them)\n\n- {}: {}\n\nDigest: ",
        first["review"].as_str().unwrap(),
        first["report"].as_str().unwrap()
    );
    assert!(prompt.contains(&section), "{prompt}");
    assert!(!prompt.contains(REPAIR_LOOK));
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!(["no-such-review"]);
    let e = f.refusal(&r);
    assert_eq!(
        (code(&e), &e.detail),
        (
            ("earlier_not_possible".into(), "earlier".into()),
            &json!("no-such-review")
        )
    );
    let mut r = resume(&f, &first["review"]);
    r["earlier"] = json!([first["review"]]);
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "earlier".into())
    );
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!(["a", "b", "c", "d", "e", "f"]);
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "earlier".into())
    );
}

// spec: specs/ap/unit-review.md#R10
#[test]
fn r10_the_start_is_validated_and_the_stage_admitted_before_anything_is_written() {
    let mut f = F::new();
    let (v, _) = f.ok(&f.req("unit", "u1"));
    let validates = f.bodies("validate", "start_unit_review");
    let applies = f.bodies("apply", "start_unit_review");
    assert_eq!((validates.len(), applies.len()), (1, 1));
    assert_eq!(
        validates[0], applies[0],
        "the same request, client, agent and session"
    );
    let order: Vec<String> = f
        .calls
        .iter()
        .filter(|c| c.0 == "ont" && c.1[0] == "action")
        .map(|c| format!("{} {}", c.1[1], c.2["action_type"].as_str().unwrap()))
        .collect();
    // The Lead's look at a draft unit validates `ready_unit` first, and applies nothing of it (R28).
    assert_eq!(
        order[..3],
        [
            "validate ready_unit",
            "validate start_unit_review",
            "apply start_unit_review"
        ]
    );
    assert!(
        f.calls
            .iter()
            .filter(|c| c.1[0] == "action")
            .all(|c| c.1[2..4] == ["--client", "ap"])
    );
    assert_eq!(
        v["review"],
        json!(made_key("lead", applies[0]["request_id"].as_str().unwrap()))
    );
    f.tick(5);
    f.amend("u1");
    // A refusal of admission: nothing applied, the prompt removed.
    f.write_policy(json!({"account": f.p("bin")}));
    let before = f.actions().len();
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after),
        (
            ("account_not_allowed".into(), "reviewer.account".into()),
            None
        )
    );
    assert_eq!(f.actions().len(), before);
    assert_eq!(
        std::fs::read_dir(f.dir().join("prompts")).unwrap().count(),
        1
    );
    f.write_policy(json!({}));
    // A key of the apply that is not the validated one.
    f.other_key = true;
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after),
        (
            ("store_answer_unreadable".into(), "start".into()),
            Some("start")
        )
    );
    assert_eq!(f.launches, 1, "no stage for an unreadable start");
}

// spec: specs/ap/unit-review.md#R11
#[test]
fn r11_the_start_names_the_page_it_read_and_makes_no_pause() {
    let mut f = F::new();
    let unit = f.get("unit", "u1");
    // The read in the second of the amendment: no pause before the apply, as an accept counts by
    // its digest and not by when it started.
    f.ok(&f.req("unit", "u1"));
    // A pause of the verb's own would be one second; the stage's polling pauses are shorter.
    let seconds = |f: &F| {
        f.pauses
            .iter()
            .filter(|d| **d == Duration::from_secs(1))
            .count()
    };
    assert_eq!(seconds(&f), 0);
    let body = &f.bodies("apply", "start_unit_review")[0];
    let p = &body["parameters"];
    assert_eq!(
        body["expected"],
        json!([{"id": oid("unit", "u1"), "revision": "r#1"}])
    );
    assert_eq!(
        body["request_id"],
        json!(format!(
            "{}-start",
            body["request_id"]
                .as_str()
                .unwrap()
                .trim_end_matches("-start")
        ))
    );
    assert_eq!(body["role"], "lead");
    let keys: BTreeSet<&str> = p.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "kind",
            "head",
            "model",
            "effort",
            "prompt",
            "prompt_sha256",
            "unit",
            "round",
            "repository",
            "base",
            "runtime",
            "family"
        ])
    );
    let base = git(&f.t.join("clone"), &["rev-parse", "origin/main"]);
    assert_eq!(
        (
            &p["kind"],
            &p["head"],
            &p["repository"],
            &p["round"],
            &p["base"]
        ),
        (
            &json!("page"),
            &json!(page_digest("u1", &unit)),
            &json!("invented/widgets"),
            &json!(1),
            &json!(base)
        )
    );
    f.tick(3);
    f.amend("u1");
    f.ok(&f.req("unit", "u1"));
    assert_eq!(seconds(&f), 0, "nor a read later than the amendment");
    f.tick(5);
    f.amend("u1");
    // Amended between the read and the start: nothing started.
    f.amend_at_validate = Some("u1");
    let n = f.reviews_of("unit", "u1").len();
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after),
        (("revision_conflict".into(), "start".into()), None)
    );
    assert_eq!(f.reviews_of("unit", "u1").len(), n);
    // A running review of the same page.
    f.die_after = Some("close_run");
    let e = f.refusal(&f.req("unit", "u1"));
    assert_ne!(code(&e).0, "already_reviewed");
    (f.dead, f.die_after) = (false, None);
    let running = f
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after),
        (("duplicate_running_review".into(), "start".into()), None)
    );
    assert_eq!(e.detail["running"], json!(running));
    let next = e.detail["next"].as_str().unwrap();
    assert!(next.contains("abandon") && next.contains("finish"));
    assert!(e.reviews.as_array().is_some_and(|l| l.len() == n + 1));
    // A request id used before, with other content.
    let mut r = f.req("unit", "u1");
    r["abandon"] = json!(running);
    r["discard"] = json!(true);
    f.ok(&r);
    f.tick(5);
    f.restructure("u1");
    let mut reused = f.req("unit", "u1");
    reused["again"] = json!("override cap to verify request_id_reused");
    f.ok(&reused);
    f.tick(5);
    f.restructure("u1");
    let e = f.refusal(&reused);
    assert_eq!(
        (code(&e), e.after),
        (("request_id_reused".into(), "start".into()), None)
    );
}

// spec: specs/ap/unit-review.md#R12
#[test]
fn r12_the_working_directory_is_a_throwaway_copy_removed_after_the_stage() {
    let mut f = F::new();
    let clone = f.t.join("clone");
    let shown = |c: &Path| {
        (
            git(c, &["worktree", "list", "--porcelain"]),
            git(c, &["branch", "--list", "--all"]),
            git(c, &["status", "--porcelain"]),
        )
    };
    let before = shown(&clone);
    f.answer("touch", Some(""));
    let (v, _) = f.ok(&f.req("unit", "u1"));
    let key = v["review"].as_str().unwrap();
    assert_eq!(
        f.seen("cwd").trim(),
        f.dir().join("work").join(key).to_str().unwrap()
    );
    assert_eq!(f.seen("ls"), ".git\nAGENTS.md\n");
    assert_eq!(f.work(), Vec::<String>::new());
    assert_eq!(shown(&clone), before, "nothing added to the clone");
    f.answer("touch", None);
    // Without a repository: an empty directory.
    f.page_unit("u2", "contract", false);
    let (v, _) = f.ok(&f.req("unit", "u2"));
    assert_eq!(f.seen("ls"), "");
    assert_eq!(
        record(v["report"].as_str().unwrap())["cwd"],
        json!(f.dir().join("work").join(v["review"].as_str().unwrap()))
    );
    assert!(f.work().is_empty());
}

// spec: specs/ap/unit-review.md#R13
#[test]
fn r13_the_stage_is_ap_run_s_and_a_stage_refused_at_its_start_abandons() {
    let mut f = F::new();
    let mut r = f.req("unit", "u1");
    r["timeout_seconds"] = json!(600);
    let (v, _) = f.ok(&r);
    let key = v["review"].as_str().unwrap();
    let out = f.dir().join(format!("{key}.md"));
    assert_eq!(v["report"], json!(out));
    let rec = record(out.to_str().unwrap());
    assert_eq!(
        (&rec["role"], &rec["model"], &rec["effort"], &rec["account"]),
        (
            &json!("reviewer"),
            &json!("sonnet"),
            &json!("high"),
            &json!(f.p("a1"))
        )
    );
    assert_eq!(rec["prompt"]["path"], f.get("review", key)["prompt"]);
    assert_eq!(rec["run_object"]["start"], "applied");
    // The stage's `expect`: the verdict line, and the digest within the second line
    // (`second_line`): a second line without the digest is asked again in the same session, and
    // the ask that names it closes the review.
    f.tick(5);
    f.amend("u1");
    let digest = page_digest("u1", &f.get("unit", "u1"));
    f.answer("digest-once", Some(&"0".repeat(64)));
    let before = f.launches;
    let (asked, status) = f.ok(&f.req("unit", "u1"));
    f.answer("digest-once", None);
    assert_eq!(
        (status, &asked["verdict"], f.launches - before),
        (0, &json!("accept"), 2)
    );
    assert_eq!(
        f.seen("prompt"),
        "Your last answer did not have as its second line the line your task asks for: give the whole answer again with the same first line, that line as its second line and nothing before them, and post, push, send or change nothing a second time.\n"
    );
    let asked_rec = record(asked["report"].as_str().unwrap());
    assert_eq!(
        (&asked_rec["state"], &asked_rec["attempts"][1]["asked"]),
        (&json!("ok"), &json!(true))
    );
    let report = std::fs::read_to_string(asked["report"].as_str().unwrap()).unwrap();
    assert_eq!(
        report.lines().nth(1),
        Some(format!("Digest: {digest}").as_str())
    );
    // A plan's stage has the same `expect`: missed twice, the review closes `abandoned`.
    let mut g = F::new();
    plan_fixture(&mut g);
    g.answer("digest", Some(&"0".repeat(64)));
    let (plan, status) = g.ok(&g.req("intent", "widgets"));
    assert_eq!(
        (status, &plan["verdict"], &plan["cause"], g.launches),
        (3, &json!("abandoned"), &json!("no_result"), 2)
    );
    let plan_rec = record(
        g.dir()
            .join(format!("{}.md", plan["review"].as_str().unwrap()))
            .to_str()
            .unwrap(),
    );
    assert_eq!(plan_rec["unmet"], "second_line");
    let run = f.get("run", rec["run_object"]["key"].as_str().unwrap());
    assert_eq!(
        (&run["unit"], &run["status"]),
        (&oid("unit", "u1"), &json!("closed"))
    );
    f.tick(5);
    f.amend("u1");
    // A stage refused although it was admitted.
    f.block_out = true;
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!(
        (status, &v["verdict"], &v["cause"]),
        (3, &json!("abandoned"), &json!("stage_refused")),
        "{v}"
    );
    assert!(f.work().is_empty());
}

// spec: specs/ap/unit-review.md#R14
#[test]
fn r14_only_a_report_of_the_form_naming_the_digest_closes_accept_or_repair() {
    let mut f = F::new();
    let digest = page_digest("u1", &f.get("unit", "u1"));
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")));
    let close = f.bodies("apply", "close_unit_review").pop().unwrap();
    let p = &close["parameters"];
    let report = std::fs::read(v["report"].as_str().unwrap()).unwrap();
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(
        (&p["verdict"], &p["report"], &p["report_sha256"]),
        (&json!("accept"), &v["report"], &json!(sha(&report)))
    );
    assert_eq!(
        (&p["session"], &p["account"], &p["unit"]),
        (&rec["session"], &json!("a1"), &oid("unit", "u1"))
    );
    assert!(close["request_id"].as_str().unwrap().ends_with("-close"));
    // The second line the stage's `expect.second_line` (`*<digest>*`) misses is asked again and,
    // missed again, ends `no_result`; one it matches but the close refuses is `report_form`, with no
    // ask (R13).
    let cases: [(&str, Option<&str>, &str, usize); 7] = [
        ("verdict", Some("repair"), "repair", 1),
        ("none", Some(""), "no_result", 2),
        ("digest", Some(&"0".repeat(64)), "no_result", 2),
        (
            "digest",
            Some(&format!("{digest} {digest}")),
            "report_form",
            1,
        ),
        ("digest", Some(&format!("{digest}a")), "report_form", 1),
        ("digest", Some(&digest[..63]), "no_result", 2),
        ("verdict", Some("accepted"), "report_form", 1),
    ];
    for (file, text, want, launches) in cases {
        f.answer(file, text);
        let before = f.launches;
        let mut r = f.req("unit", "u1");
        r["again"] = json!("an invented reason");
        let (v, status) = f.ok(&r);
        f.answer(file, None);
        assert_eq!(f.launches - before, launches, "{file} {text:?}");
        match want {
            "repair" => assert_eq!(
                (status, &v["verdict"], &v["report"]),
                (0, &json!("repair"), &v["report"])
            ),
            cause => {
                assert_eq!(
                    (status, &v["verdict"], &v["cause"], &v["report"]),
                    (3, &json!("abandoned"), &json!(cause), &Value::Null),
                    "{file} {text:?}"
                );
                let p = &f.bodies("apply", "close_unit_review").pop().unwrap()["parameters"];
                assert!(
                    p.get("report").is_none()
                        && p["unit"] == oid("unit", "u1")
                        && p["session"].is_string()
                );
            }
        }
    }
    // A stage that fails, and one cut by its bound: the record's state is the cause.
    for (mode, timeout) in [("noout", 600), ("other", 2)] {
        f.mode("a1", mode);
        let mut r = f.req("unit", "u1");
        r["timeout_seconds"] = json!(timeout);
        r["again"] = json!("an invented reason");
        let (v, status) = f.ok(&r);
        let key = v["review"].as_str().unwrap();
        let state = record(f.dir().join(format!("{key}.md")).to_str().unwrap())["state"].clone();
        assert_ne!(state, "ok");
        assert_eq!(
            (status, &v["verdict"], &v["cause"]),
            (3, &json!("abandoned"), &state),
            "{mode}"
        );
    }
    f.mode("a1", "script");
    // The report replaced between the stage's end and the close.
    f.replace_report = true;
    let mut r = f.req("unit", "u1");
    r["again"] = json!("an invented reason");
    let (v, _) = f.ok(&r);
    assert_eq!(
        (&v["verdict"], &v["cause"]),
        (&json!("abandoned"), &json!("report_changed"))
    );
    let accepted = f
        .reviews_of("unit", "u1")
        .iter()
        .filter(|(_, r)| r["verdict"] == "accept")
        .count();
    assert_eq!(accepted, 1);
}

// spec: specs/ap/unit-review.md#R14
#[test]
fn r14_a_session_that_wrote_to_the_unit_does_not_close_its_review() {
    let mut f = F::new();
    f.stage_writes = true;
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!(
        (status, &v["verdict"], &v["cause"], &v["session"]),
        (
            3,
            &json!("abandoned"),
            &json!("writer_cannot_review"),
            &json!("lead-1")
        ),
        "{v}"
    );
    let closes = f.bodies("apply", "close_unit_review");
    assert_eq!(closes.len(), 2);
    assert_eq!(closes[0]["request_id"], closes[1]["request_id"]);
    f.modify("unit", "u1", json!({"writers": ["lead-1"]}));
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after),
        (
            ("writer_cannot_review".into(), "session".into()),
            Some("start")
        )
    );
    assert!(
        e.detail["next"]
            .as_str()
            .unwrap()
            .contains("another session must abandon")
    );
    let running = f
        .reviews_of("unit", "u1")
        .into_iter()
        .filter(|(_, r)| r["status"] == "running")
        .count();
    assert_eq!(running, 1);
}

/// A call of `u1` cut after the start and before its stage: the review is left `running` with an
/// empty-handed record; the answer is the review's key.
fn cut_after_start(f: &mut F) -> String {
    f.die_after = Some("start_unit_review");
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(e.after, Some("start"));
    (f.dead, f.die_after) = (false, None);
    f.reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0
}
fn ending(f: &F, which: &str, key: &str) -> Value {
    let mut r = f.req("unit", "u1");
    r[which] = json!(key);
    r
}

// spec: specs/ap/unit-review.md#R15
#[test]
fn r15_abandon_and_finish_read_the_review_first() {
    let mut f = F::new();
    let closed = first_look(&mut f, "accept")["review"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::create_dir_all(f.dir().join("work").join(&closed)).unwrap();
    f.page_unit("u2", "contract", false);
    f.die_after = Some("start_unit_review");
    let e = f.refusal(&f.req("unit", "u2"));
    assert_ne!(code(&e).0, "already_reviewed");

    (f.dead, f.die_after) = (false, None);
    let others = f.reviews_of("unit", "u2")[0].0.clone();
    std::fs::create_dir_all(f.dir().join("work").join(&others)).unwrap();
    let from = f.calls.len();
    for which in ["abandon", "finish"] {
        for key in [closed.as_str(), others.as_str(), "no-such-review"] {
            let calls = f.calls.len();
            let e = f.refusal(&ending(&f, which, key));
            assert_eq!(
                code(&e),
                ("review_not_running".into(), which.into()),
                "{which} {key}"
            );
            assert!(
                f.calls[calls..]
                    .iter()
                    .all(|c| c.0 == "ont" && c.1[0] == "get"),
                "only the read"
            );
        }
    }
    let mut r = ending(&f, "finish", "x");
    r["discard"] = json!(true);
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "discard".into())
    );
    let mut kept = vec![closed.clone(), others.clone()];
    kept.sort();
    assert_eq!(f.work(), kept);
    assert!(!f.calls[from..].iter().any(|c| c.0 == "systemctl"));
    f.tick(5);
    f.amend("u1");
    // `finish` needs the report and a record of state `ok`; `abandon` then needs `discard`.
    let running = cut_after_start(&mut f);
    let e = f.refusal(&ending(&f, "finish", &running));
    assert_eq!(
        (code(&e), &e.detail),
        (
            ("finish_not_possible".into(), "finish".into()),
            &json!("no report")
        )
    );
    let out = f.dir().join(format!("{running}.md"));
    let rec = record(out.to_str().unwrap());
    std::fs::write(
        &out,
        format!(
            "Verdict: accept\n{}\n",
            page_digest("u1", &f.get("unit", "u1"))
        ),
    )
    .unwrap();
    let e = f.refusal(&ending(&f, "finish", &running));
    assert_eq!(e.detail, json!("the run record's state is not ok"));
    let mut ok = rec.clone();
    ok["state"] = json!("ok");
    std::fs::write(format!("{}.run.json", out.display()), ok.to_string()).unwrap();
    let e = f.refusal(&ending(&f, "abandon", &running));
    assert_eq!(code(&e), ("report_exists".into(), "abandon".into()));
    let mut r = ending(&f, "abandon", &running);
    r["discard"] = json!(true);
    let (v, status) = f.ok(&r);
    assert_eq!(
        (status, &v["verdict"], &v["cause"]),
        (3, &json!("abandoned"), &json!("abandon"))
    );
}

// spec: specs/ap/unit-review.md#R16
#[test]
fn r16_only_a_stage_s_unit_is_stopped_and_finish_stops_nothing() {
    let mut f = F::new();
    let running = cut_after_start(&mut f);
    let out = f.dir().join(format!("{running}.md"));
    let path = format!("{}.run.json", out.display());
    let mut rec = record(out.to_str().unwrap());
    let stage_unit = rec["unit"].as_str().unwrap().to_owned();
    assert!(stage_unit.starts_with("ap-run-") && stage_unit.ends_with(".scope"));
    // A unit of the stage's form that does not end: nothing applied, nothing removed.
    let dir = f.dir().join("work").join(&running);
    std::fs::create_dir_all(&dir).unwrap();
    f.alive.insert(stage_unit.clone());
    f.stop_fails = true;
    let applied = f.actions().len();
    let e = f.refusal(&ending(&f, "abandon", &running));
    assert_eq!(
        (code(&e), &e.detail),
        (
            ("run_still_active".into(), "abandon".into()),
            &json!(stage_unit)
        )
    );
    assert_eq!(f.actions().len(), applied);
    assert!(dir.is_dir());
    // `finish` reads the unit and stops nothing.
    std::fs::write(&out, "Verdict: accept\nx\n").unwrap();
    rec["state"] = json!("ok");
    std::fs::write(&path, rec.to_string()).unwrap();
    let stops = |f: &F| {
        f.calls
            .iter()
            .filter(|c| c.0 == "systemctl" && c.1[0] == "stop")
            .count()
    };
    let before = stops(&f);
    let e = f.refusal(&ending(&f, "finish", &running));
    assert_eq!(code(&e).0, "run_still_active");
    assert_eq!(stops(&f), before);
    // Another unit's name: not stopped, named in the answer.
    rec["unit"] = json!("invented-database.service");
    rec["state"] = json!("running");
    std::fs::write(&path, rec.to_string()).unwrap();
    std::fs::remove_file(&out).unwrap();
    let calls = f.calls.len();
    let (v, _) = f.ok(&ending(&f, "abandon", &running));
    assert_eq!(v["unit_not_stopped"], "invented-database.service");
    assert!(!f.calls[calls..].iter().any(|c| c.0 == "systemctl"));
    // The stage's form: stopped and read as ended.
    f.stop_fails = false;
    let running = cut_after_start(&mut f);
    let calls = f.calls.len();
    let (v, _) = f.ok(&ending(&f, "abandon", &running));
    let unit = record(f.dir().join(format!("{running}.md")).to_str().unwrap())["unit"].clone();
    let systemctl: Vec<&Vec<String>> = f.calls[calls..]
        .iter()
        .filter(|c| c.0 == "systemctl")
        .map(|c| &c.1)
        .collect();
    assert_eq!(
        systemctl.iter().map(|a| a[0].as_str()).collect::<Vec<_>>(),
        ["stop", "is-active"]
    );
    assert_eq!(json!(systemctl[0][1]), unit);
    assert_eq!(v["unit_not_stopped"], Value::Null);
}

// spec: specs/ap/unit-review.md#R17
// spec: specs/ap/unit-review.md#R19
#[test]
fn r17_r19_a_call_cut_after_the_stage_is_finished_from_its_report() {
    let mut f = F::new();
    f.die_after = Some("close_run");
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(e.after, Some("start"));
    (f.dead, f.die_after) = (false, None);
    let (key, review) = f.reviews_of("unit", "u1").pop().unwrap();
    assert_eq!(review["status"], "running");
    let run = record(f.dir().join(format!("{key}.md")).to_str().unwrap())["run_object"]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(f.get("run", &run)["status"], "closed");
    let (v, status) = f.ok(&ending(&f, "finish", &key));
    assert_eq!(
        (status, &v["verdict"], &v["review"], &v["digest"]),
        (0, &json!("accept"), &json!(key), &review["head"]),
        "{v}"
    );
    assert_eq!(
        v["run_closed"], "request_id_reused",
        "the stage's own run closed its run"
    );
    let close = f.bodies("apply", "close_unit_review").pop().unwrap();
    assert!(close["request_id"].as_str().unwrap().ends_with("-close"));
    assert_eq!(
        close["parameters"]["report_sha256"],
        json!(sha(&std::fs::read(v["report"].as_str().unwrap()).unwrap()))
    );
    // A report whose second line the stage's pattern matches but that does not name the review's
    // own head as one run of 64 hexadecimal characters (here joined to a letter).
    f.tick(5);
    f.amend("u1");
    f.restructure("u1");
    f.die_after = Some("close_run");
    let joined = format!("{}z", page_digest("u1", &f.get("unit", "u1")));
    f.answer("digest", Some(&joined));
    let e = f.refusal(&f.req("unit", "u1"));
    assert_ne!(code(&e).0, "already_reviewed");

    f.answer("digest", None);
    (f.dead, f.die_after) = (false, None);
    let key = f
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let (v, status) = f.ok(&ending(&f, "finish", &key));
    assert_eq!(
        (status, &v["verdict"], &v["cause"]),
        (3, &json!("abandoned"), &json!("report_form"))
    );
    // A record whose run names another record: not closed.
    f.die_after = Some("start_run");
    let e = f.refusal(&f.req("unit", "u1"));
    assert_ne!(code(&e).0, "already_reviewed");

    (f.dead, f.die_after) = (false, None);
    let key = f
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let run = record(f.dir().join(format!("{key}.md")).to_str().unwrap())["run_object"]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    f.modify("run", &run, json!({"record": "/invented/other.run.json"}));
    let (v, _) = f.ok(&ending(&f, "abandon", &key));
    assert_eq!(
        (&v["run_closed"], &f.get("run", &run)["status"]),
        (&Value::Null, &json!("running"))
    );
}

// spec: specs/ap/unit-review.md#R17
// spec: specs/ap/unit-review.md#R18
#[test]
fn r17_r18_a_call_cut_after_the_start_is_abandoned_and_its_directory_removed() {
    let mut f = F::new();
    f.die_after = Some("start_run");
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(e.after, Some("start"));
    (f.dead, f.die_after) = (false, None);
    let key = f.reviews_of("unit", "u1").pop().unwrap().0;
    let out = f.dir().join(format!("{key}.md"));
    let rec = record(out.to_str().unwrap());
    let run = rec["run_object"]["key"].as_str().unwrap().to_owned();
    assert_eq!(f.get("run", &run)["status"], "running");
    // The call was killed before it removed its directory.
    let dir = f.dir().join("work").join(&key);
    std::fs::create_dir_all(dir.join("deep")).unwrap();
    std::fs::set_permissions(dir.join("deep"), std::fs::Permissions::from_mode(0o500)).unwrap();
    let (v, status) = f.ok(&ending(&f, "abandon", &key));
    assert_eq!(
        (status, &v["verdict"], &v["cause"], &v["session"]),
        (3, &json!("abandoned"), &json!("abandon"), &rec["session"]),
        "{v}"
    );
    assert_eq!(v["run_closed"], "applied");
    let run_object = f.get("run", &run);
    assert_eq!(
        (&run_object["status"], &run_object["state"]),
        (&json!("closed"), &rec["state"])
    );
    assert!(!dir.exists() && f.work().is_empty());
    let close = f.bodies("apply", "close_unit_review").pop().unwrap();
    assert!(close["request_id"].as_str().unwrap().ends_with("-abandon"));
    assert_eq!(close["parameters"]["unit"], oid("unit", "u1"));
    // No record: `<directory>/work/<key>` of the checked key; a link there is removed as a link.
    let key = cut_after_start(&mut f);
    std::fs::remove_file(format!(
        "{}.run.json",
        f.dir().join(format!("{key}.md")).display()
    ))
    .unwrap();
    let target = f.t.join("not-the-verb-s");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("kept.txt"), "invented").unwrap();
    symlink(&target, f.dir().join("work").join(&key)).unwrap();
    let decoy = f.dir().join("work/decoy");
    std::fs::create_dir(&decoy).unwrap();
    let (v, _) = f.ok(&ending(&f, "abandon", &key));
    assert_eq!(
        (&v["session"], &v["run_closed"]),
        (&json!("lead-1"), &Value::Null)
    );
    assert!(target.join("kept.txt").exists() && decoy.is_dir());
    assert_eq!(f.work(), ["decoy"]);
}

// spec: specs/ap/unit-review.md#R18
// spec: specs/ap/unit-review.md#R8
#[test]
fn r18_a_resumed_look_cut_during_its_stage_is_abandoned_and_resumed_again() {
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    let dir = f.dir().join("work").join(first["review"].as_str().unwrap());
    f.tick(5);
    f.amend("u1");
    f.die_after = Some("start_run");
    let e = f.refusal(&resume(&f, &first["review"]));
    assert_ne!(code(&e).0, "already_reviewed");

    (f.dead, f.die_after) = (false, None);
    let cut = f
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let rec = record(f.dir().join(format!("{cut}.md")).to_str().unwrap());
    assert_eq!(
        (&rec["cwd"], &rec["session"]),
        (&json!(dir), &first["session"])
    );
    std::fs::create_dir_all(&dir).unwrap();
    let (v, _) = f.ok(&ending(&f, "abandon", &cut));
    assert_eq!(
        v["session"], first["session"],
        "the look counts for its session"
    );
    assert!(!dir.exists());
    let (v, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!((status, &v["session"]), (0, &first["session"]));
    assert_eq!(f.seen("cwd").trim(), dir.to_str().unwrap());
    f.tick(5);
    f.amend("u1");
    let e = f.refusal(&resume(&f, &first["review"]));
    assert_eq!(code(&e).0, "resume_limit");
}

// spec: specs/ap/unit-review.md#R19
#[test]
fn r19_abandon_takes_the_caller_s_session_when_the_store_refuses_the_record_s() {
    let mut f = F::new();
    let key = cut_after_start(&mut f);
    f.stage_writes = true;
    let (v, _) = f.ok(&ending(&f, "abandon", &key));
    assert_eq!(
        (&v["session"], &v["cause"]),
        (&json!("lead-1"), &json!("abandon"))
    );
    let closes = f.bodies("apply", "close_unit_review");
    let (a, b) = (&closes[closes.len() - 2], &closes[closes.len() - 1]);
    assert_ne!(a["parameters"]["session"], json!("lead-1"));
    assert_eq!(
        (&a["request_id"], &b["parameters"]["session"]),
        (&b["request_id"], &json!("lead-1"))
    );
    let key = cut_after_start(&mut f);
    f.modify("unit", "u1", json!({"writers": ["lead-1"]}));
    let e = f.refusal(&ending(&f, "abandon", &key));
    assert_eq!(code(&e), ("writer_cannot_review".into(), "session".into()));
    assert!(e.detail["next"].as_str().unwrap().contains(&key));
}

// spec: specs/ap/unit-review.md#R20
#[test]
fn r20_the_answer_names_the_review_and_every_review_of_the_subject() {
    let mut f = F::new();
    let (v, status) = f.ok(&f.req("unit", "u1"));
    let members: BTreeSet<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        members,
        BTreeSet::from([
            "review",
            "kind",
            "unit",
            "digest",
            "round",
            "verdict",
            "report",
            "session",
            "reviews",
            "page_amended_during_review"
        ])
    );
    assert_eq!(
        (status, &v["kind"], &v["unit"]),
        (0, &json!("page"), &json!("u1"))
    );
    let review = f.get("review", v["review"].as_str().unwrap());
    assert_eq!(
        v["reviews"],
        json!([{"review": v["review"], "head": review["head"], "round": 1, "status": "closed", "verdict": "accept"}])
    );
    f.tick(5);
    f.amend("u1");
    f.answer("digest", Some(&"2".repeat(64)));
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!(
        (status, &v["cause"], v["reviews"].as_array().unwrap().len()),
        (3, &json!("no_result"), 2)
    );
    let rounds: Vec<&Value> = v["reviews"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["round"])
        .collect();
    assert_eq!(rounds, [&json!(1), &json!(2)]);
}

// spec: specs/ap/unit-review.md#R21
#[test]
fn r21_a_page_amended_while_its_review_ran_is_not_made_ready() {
    use ap::unit::object;
    let mut f = F::new();
    f.unit("u2", "contract", false);
    // The unit names a specification and its intent a design record that a plan review read (`specs/ap/unit.md`
    // R53), as the shared fixture's.
    f.modify("unit", "u2", json!({"specs": ["specs/widgets.md"]}));
    let ready = |f: &mut F| {
        let call = object::arguments(&["ready", "--store", STORE].map(OsString::from)).unwrap();
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let r = json!({"request_id": format!("rd{n}"), "agent": "lead", "session": "lead-1", "unit": "u2"});
        object::execute(f, &call, &r)
    };
    f.tick(1);
    f.amend_at_launch = Some("u2");
    let (v, status) = f.ok(&f.req("unit", "u2"));
    assert_eq!(
        (status, &v["verdict"], &v["page_amended_during_review"]),
        (0, &json!("accept"), &json!(true)),
        "{v}"
    );
    let e = ready(&mut f).unwrap_err();
    assert_eq!(e.code, "page_not_reviewed");
    // Amended while it ran, but only its tiers and estimate: the digest is the one reviewed, and the
    // accept counts although the amendment is later than its start.
    f.tiers_at_launch = Some("u2");
    let (v, _) = f.ok(&f.req("unit", "u2"));
    assert_eq!(v["page_amended_during_review"], false, "{v}");
    let unit = f.get("unit", "u2");
    let review = f.get("review", v["review"].as_str().unwrap());
    assert_eq!(unit["estimate_lines"], 77);
    assert!(unit["amended_at"].as_str() >= review["started_at"].as_str());
    let answer: Value = serde_json::from_str(&ready(&mut f).unwrap()).unwrap();
    assert_eq!(answer["state"], "ready", "{answer}");
}

// spec: specs/ap/unit-review.md#R22
#[test]
fn r22_the_verb_writes_only_its_actions_and_removes_only_its_own() {
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    let key = cut_after_start(&mut f);
    f.ok(&ending(&f, "abandon", &key));
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!([first["review"]]);
    f.ok(&r);
    let actions: BTreeSet<String> = f.actions().into_iter().collect();
    let allowed = [
        "start_unit_review",
        "close_unit_review",
        "start_run",
        "close_run",
    ];
    assert!(
        actions.iter().all(|a| allowed.contains(&a.as_str())),
        "{actions:?}"
    );
    assert!(
        f.calls
            .iter()
            .filter(|c| c.0 == "ont")
            .all(|c| c.1.ends_with(&["--store".into(), STORE.into()]))
    );
    // Left on the host: the prompts, the reports with their run files; no working directory.
    assert!(f.work().is_empty());
    let mut names: Vec<String> = std::fs::read_dir(f.dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert!(
        names
            .iter()
            .all(|n| ["prompts", "work", "scratch"].contains(&n.as_str())
                || n.starts_with("act-rq-")),
        "{names:?}"
    );
    // No scratch directory of a look is left either.
    assert_eq!(
        std::fs::read_dir(f.dir().join("scratch")).unwrap().count(),
        0
    );
}

/// What a refused look must leave as it was: the unit, its revision and digest, the reviews, the
/// sessions started, the prompts and the validates.
fn untouched(f: &F, key: &str) -> (Value, u64, String, usize, usize, usize, usize) {
    let unit = f.get("unit", key);
    let prompts = std::fs::read_dir(f.dir().join("prompts")).map_or(0, |d| d.count());
    (
        unit.clone(),
        f.revisions[&k("unit", key)],
        page_digest(key, &unit),
        f.reviews_of("unit", key).len(),
        f.launches,
        prompts,
        f.bodies("validate", "start_unit_review").len(),
    )
}
/// A look at `key` with these acceptance checks: refused before anything is validated or started.
fn refused_look(f: &mut F, key: &str, acceptance: Value) -> Refusal {
    f.modify("unit", key, json!({"acceptance": acceptance}));
    let before = untouched(f, key);
    let e = f.refusal(&f.req("unit", key));
    assert_eq!(e.after, None, "{e:?}");
    assert_eq!(untouched(f, key), before, "{e:?}");
    e
}

// spec: specs/ap/unit-review.md#R23
// spec: specs/ap/unit.md#R36
#[test]
fn r23_a_look_runs_the_checks_of_ready_on_the_base_at_the_commit_of_its_text() {
    let mut f = F::new();
    // A commit on the origin the clone has not fetched: the one fetch of the look serves both.
    std::fs::write(f.t.join("origin/AGENTS.md"), "# Invented widgets, second\n").unwrap();
    git(&f.t.join("origin"), &["commit", "--quiet", "-am", "second"]);
    let commit = git(&f.t.join("origin"), &["rev-parse", "HEAD"]);
    let seen = f.t.join("seen");
    std::fs::create_dir(&seen).unwrap();
    let seen = seen.display();
    let record = format!(
        "git rev-parse HEAD > {seen}/head && pwd > {seen}/pwd && printf '%s %s' \"$AP_BASE\" \"$AP_HEAD\" > {seen}/env"
    );
    f.modify(
        "unit",
        "u1",
        json!({"acceptance": [{"check": record, "kind": "invariant"},
            {"check": "test -e src/widgets.rs", "kind": "fails_on_base"}]}),
    );
    let before = f.get("unit", "u1");
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")), "{v}");
    // The unit is as it was: state, `amended_at`, digest; no `page_not_reviewed` of a contract page.
    assert_eq!(f.get("unit", "u1"), before);
    let read = |name: &str| std::fs::read_to_string(format!("{seen}/{name}")).unwrap();
    assert_eq!(read("head").trim(), commit);
    assert_eq!(read("env"), format!("{commit} {commit}"));
    let prompt = std::fs::read_to_string(
        f.get("review", v["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(prompt.contains(&format!("## The repository at {commit}\n")));
    let fetches = f.git.iter().filter(|a| a.iter().any(|w| w == "fetch"));
    assert_eq!(fetches.count(), 1, "{:?}", f.git);
    // `ready`'s temporary directory, removed after the checks.
    let pwd = PathBuf::from(read("pwd").trim());
    let name = pwd.parent().unwrap().file_name().unwrap().to_string_lossy();
    assert!(
        pwd.starts_with(std::env::temp_dir())
            && name.starts_with("ap-ready-")
            && pwd.ends_with("base"),
        "{pwd:?}"
    );
    assert!(!pwd.parent().unwrap().exists());
    // Each check in its own unit, stopped and read as ended, before the start is validated.
    let validate = f
        .calls
        .iter()
        .position(|c| {
            c.1.get(1).is_some_and(|w| w == "validate") && c.2["action_type"] == "start_unit_review"
        })
        .unwrap();
    let checks: Vec<&Vec<String>> = f.calls[..validate]
        .iter()
        .filter(|c| c.0 == "systemctl")
        .map(|c| &c.1)
        .collect();
    assert_eq!(checks.len(), 4, "{checks:?}");
    assert!(checks.iter().all(|a| a[1].starts_with("ap-check-")));
    assert_eq!(
        checks.iter().map(|a| a[0].as_str()).collect::<Vec<_>>(),
        ["stop", "is-active", "stop", "is-active"]
    );
}

// spec: specs/ap/unit-review.md#R23
// spec: specs/ap/unit.md#R36
#[test]
fn r23_a_check_that_does_not_hold_on_the_base_refuses_the_look_before_anything_starts() {
    let mut f = F::new();
    let e = refused_look(
        &mut f,
        "u1",
        json!([{"check": "true", "kind": "fails_on_base"}]),
    );
    assert_eq!(
        (code(&e), &e.detail["index"], &e.detail["status"]),
        (
            ("acceptance_passes_on_base".into(), "acceptance".into()),
            &json!(1),
            &json!(0)
        )
    );
    let e = refused_look(
        &mut f,
        "u1",
        json!([{"check": "true", "kind": "invariant"},
            {"check": "echo invented-output; exit 3", "kind": "invariant"}]),
    );
    assert_eq!(
        (code(&e), &e.detail["index"], &e.detail["status"]),
        (
            ("invariant_fails_on_base".into(), "acceptance".into()),
            &json!(2),
            &json!(3)
        )
    );
    assert!(
        e.detail["output"]
            .as_str()
            .unwrap()
            .contains("invented-output")
    );
    let e = refused_look(
        &mut f,
        "u1",
        json!([{"check": "exit 127", "kind": "fails_on_base"}]),
    );
    assert_eq!(code(&e).0, "acceptance_not_runnable");
    let e = refused_look(
        &mut f,
        "u1",
        json!([{"check": "exit 124", "kind": "invariant"}]),
    );
    assert_eq!(code(&e).0, "acceptance_timeout");
    f.checks_alive = true;
    let e = refused_look(
        &mut f,
        "u1",
        json!([{"check": "false", "kind": "fails_on_base"}]),
    );
    assert_eq!(code(&e), ("check_not_stopped".into(), "acceptance".into()));
    assert!(e.detail.as_str().unwrap().starts_with("ap-check-"));
    f.checks_alive = false;
    // The store's criteria, from the unit read, in the store's order; no check runs.
    let never = json!([{"check": "exit 99", "kind": "invariant"}]);
    let e = refused_look(&mut f, "u1", json!([]));
    assert_eq!(
        (code(&e), &e.detail),
        (
            ("acceptance_missing".into(), "unit".into()),
            &json!({"failed": ["acceptance_missing"]})
        )
    );
    f.modify("unit", "u1", json!({"verifier": null}));
    let e = refused_look(&mut f, "u1", never.clone());
    assert_eq!(
        (code(&e), &e.detail),
        (
            ("tiers_missing".into(), "unit".into()),
            &json!({"failed": ["tiers_missing"]})
        )
    );
    f.modify("unit", "u1", json!({"write_set": []}));
    let e = refused_look(&mut f, "u1", json!([]));
    assert_eq!(
        (code(&e), &e.detail),
        (
            ("write_set_missing".into(), "unit".into()),
            &json!({"failed": ["write_set_missing", "acceptance_missing", "tiers_missing"]})
        )
    );
    // A unit without a repository: an empty directory, `AP_BASE` and `AP_HEAD` empty.
    f.page_unit("u2", "contract", false);
    let empty = r#"test -z "$(ls -A)" && test -z "$AP_BASE$AP_HEAD" && exit 1"#;
    let e = refused_look(&mut f, "u2", json!([{"check": empty, "kind": "invariant"}]));
    assert_eq!(code(&e).0, "invariant_fails_on_base");
    // A `plain` page, a `ready` and a `stopped` unit are checked alike.
    for (key, class, state) in [
        ("u3", "plain", "draft"),
        ("u4", "contract", "ready"),
        ("u5", "effect", "stopped"),
    ] {
        f.page_unit(key, class, true);
        f.modify("unit", key, json!({"state": state}));
        let e = refused_look(
            &mut f,
            key,
            json!([{"check": "false", "kind": "invariant"}]),
        );
        assert_eq!(code(&e).0, "invariant_fails_on_base", "{key}");
        f.modify(
            "unit",
            key,
            json!({"acceptance": [{"check": "true", "kind": "invariant"}]}),
        );
        let (v, _) = f.ok(&f.req("unit", key));
        assert_eq!(v["verdict"], "accept", "{key}");
        assert_eq!(f.get("unit", key)["state"], state);
    }
}

// spec: specs/ap/unit-review.md#R23
// spec: specs/ap/unit.md#R36
#[test]
fn r23_a_look_refuses_a_pattern_outside_the_grammar_and_a_plain_page_of_protected_paths() {
    let mut f = F::new();
    let never = json!([{"check": "exit 99", "kind": "invariant"}]);
    let forms = json!(["<path>", "<dir>/**"]);
    let refused = |f: &mut F, key: &str, set: Value, class: &str| {
        f.modify("unit", key, json!({"write_set": set, "class": class}));
        f.git.clear();
        let calls = f.calls.len();
        let e = refused_look(f, key, never.clone());
        // The one fetch of the page, and nothing after it: no copy, no check, no unit of a check.
        let fetches = f.git.iter().filter(|a| a.iter().any(|w| w == "fetch"));
        assert_eq!(fetches.count(), 1, "{:?}", f.git);
        assert!(
            f.git.iter().all(|a| !a.iter().any(|w| w == "clone")),
            "{:?}",
            f.git
        );
        assert!(
            f.calls[calls..].iter().all(|c| c.0 != "systemctl"),
            "no check ran"
        );
        e
    };
    // Any state, any class: a stored text of neither form.
    for (key, class, state) in [
        ("u1", "contract", "draft"),
        ("u4", "plain", "ready"),
        ("u5", "effect", "stopped"),
    ] {
        f.unit(key, class, true);
        f.modify("unit", key, json!({"state": state}));
        let e = refused(
            &mut f,
            key,
            json!(["src/a.rs", "crates/ap/src/*", "a/[b]/**"]),
            class,
        );
        assert_eq!(
            code(&e),
            ("write_set_form".into(), "write_set".into()),
            "{key}"
        );
        assert_eq!(
            e.detail,
            json!({"patterns": ["crates/ap/src/*", "a/[b]/**"], "count": 2, "forms": forms}),
            "{key}"
        );
    }
    // A plain page whose pattern can only match protected paths; the class contract and effect are not refused.
    f.page_unit("u6", "plain", true);
    let e = refused(
        &mut f,
        "u6",
        json!(["src/a.rs", "specs/ap/unit.md", "ci/**"]),
        "plain",
    );
    assert_eq!(
        code(&e),
        ("plain_writes_protected".into(), "write_set".into())
    );
    assert_eq!(
        e.detail,
        json!({"patterns": ["specs/ap/unit.md", "ci/**"], "count": 2,
            "needs": "class contract, lane objective"})
    );
    // The form comes first when a page has both faults.
    let e = refused(&mut f, "u6", json!(["specs/ap/unit.md", "a/*"]), "plain");
    assert_eq!(code(&e).0, "write_set_form");
    // A page of the grammar that is not protected is looked at; so is a contract page naming protected paths.
    for (class, set) in [
        ("plain", json!(["crates/**"])),
        ("contract", json!(["ci/**"])),
    ] {
        f.modify("unit", "u6", json!({"write_set": set, "class": class}));
        f.modify(
            "unit",
            "u6",
            json!({"acceptance": [{"check": "true", "kind": "invariant"}]}),
        );
        let (v, _) = f.ok(&f.req("unit", "u6"));
        assert_eq!(v["verdict"], "accept", "{class}");
    }
}

// spec: specs/ap/unit.md#R61
// spec: specs/ap/unit-review.md#R23
#[test]
fn r61_a_look_refuses_a_plain_unit_whose_write_set_meets_a_guarded_pattern() {
    let mut f = F::new();
    let file = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    policy["units"] = json!({"approval": {"contract": "verifier",
        "guarded": ["crates/ap/src/store.rs", "ci/**"], "sample": 5}});
    std::fs::write(&file, policy.to_string()).unwrap();
    f.page_unit("u6", "plain", true);
    f.modify(
        "unit",
        "u6",
        json!({"write_set": ["src/a.rs", "crates/ap/src/store.rs"]}),
    );
    f.git.clear();
    let calls = f.calls.len();
    let e = refused_look(
        &mut f,
        "u6",
        json!([{"check": "exit 99", "kind": "invariant"}]),
    );
    assert_eq!(
        code(&e),
        ("plain_writes_guarded".into(), "write_set".into())
    );
    assert_eq!(
        e.detail,
        json!({"patterns": ["crates/ap/src/store.rs"], "count": 1,
            "guarded": ["crates/ap/src/store.rs"]})
    );
    // No prompt file, no copy of the clone, no check.
    let prompts = std::fs::read_dir(f.dir().join("prompts")).map_or(0, |d| d.count());
    assert_eq!(prompts, 0);
    assert!(f.git.iter().all(|a| !a.iter().any(|w| w == "clone")));
    assert!(f.calls[calls..].iter().all(|c| c.0 != "systemctl"));
    // The same page as class contract, and a plain page without a guarded path, are looked at.
    for (class, set) in [
        ("contract", json!(["src/a.rs", "crates/ap/src/store.rs"])),
        ("plain", json!(["src/a.rs", "crates/ap/src/store.rs/**"])),
    ] {
        f.modify(
            "unit",
            "u6",
            json!({"write_set": set, "class": class,
                "acceptance": [{"check": "true", "kind": "invariant"}]}),
        );
        let (v, _) = f.ok(&f.req("unit", "u6"));
        assert_eq!(v["verdict"], "accept", "{class}");
    }
}

// spec: specs/ap/unit-review.md#R23
// spec: specs/ap/unit.md#R46
#[test]
fn r23_a_look_refuses_a_page_whose_citations_fail_on_the_base() {
    let mut f = F::new();
    let origin = f.t.join("origin");
    std::fs::create_dir_all(origin.join("docs")).unwrap();
    std::fs::write(origin.join("docs/notes.txt"), "one\ntwo\nthree\n").unwrap();
    git(&origin, &["add", "-A"]);
    git(&origin, &["commit", "--quiet", "-m", "notes"]);
    let never = json!([{"check": "exit 99", "kind": "invariant"}]);
    let refused = |f: &mut F, key: &str, set: Value| {
        f.modify("unit", key, set);
        f.git.clear();
        let calls = f.calls.len();
        let e = refused_look(f, key, never.clone());
        // The one fetch of the page and no second; no copy, no check, no unit of a check.
        let fetches = f.git.iter().filter(|a| a.iter().any(|w| w == "fetch"));
        assert_eq!(fetches.count(), 1, "{:?}", f.git);
        assert!(
            f.git
                .iter()
                .all(|a| a[0] != "clone" && !a.iter().any(|w| w == "clone"))
        );
        assert!(
            f.calls[calls..].iter().all(|c| c.0 != "systemctl"),
            "no check ran"
        );
        e
    };
    let failed = |e: &Refusal| e.detail["failed"][0]["entry"].clone();
    // Each code, for a unit in any state.
    for (key, state) in [("u1", "draft"), ("u1", "ready")] {
        f.modify("unit", key, json!({"state": state}));
        let e = refused(&mut f, key, json!({"read_first": ["docs/missing.txt"]}));
        assert_eq!(
            code(&e),
            ("read_first_missing".into(), "read_first.0".into()),
            "{state}"
        );
        assert_eq!(e.detail["count"], 1);
        assert_eq!(failed(&e), "docs/missing.txt");
        let e = refused(
            &mut f,
            key,
            json!({"read_first": ["docs/notes.txt:1-9 why"]}),
        );
        assert_eq!(
            code(&e),
            ("read_first_range".into(), "read_first.0".into()),
            "{state}"
        );
    }
    f.modify(
        "unit",
        "u1",
        json!({"read_first": ["docs/notes.txt:1-3 what is read"]}),
    );
    // R38 comes first when a page has both faults.
    let e = refused(&mut f, "u1", json!({"write_set": ["src/*.rs"]}));
    assert_eq!(code(&e).0, "write_set_form");
    // A page whose read_first citations hold is looked at.
    for specs in [json!(["specs/w.md#R1"]), json!(["specs/w.md"])] {
        f.modify(
            "unit",
            "u1",
            json!({"write_set": ["src/widgets.rs"], "specs": specs}),
        );
        f.modify(
            "unit",
            "u1",
            json!({"acceptance": [{"check": "true", "kind": "invariant"}]}),
        );
        let (v, status) = f.ok(&f.req("unit", "u1"));
        assert_eq!((status, &v["verdict"]), (0, &json!("accept")), "{v}");
    }
}

// spec: specs/ap/unit-review.md#R23
// spec: specs/ap/unit-review.md#R8
#[test]
fn r23_a_look_that_resumes_runs_the_same_checks_first() {
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    let leftover = f.dir().join("work").join(first["review"].as_str().unwrap());
    std::fs::create_dir_all(&leftover).unwrap();
    f.modify(
        "unit",
        "u1",
        json!({"acceptance": [{"check": "false", "kind": "invariant"}]}),
    );
    let before = untouched(&f, "u1");
    let e = f.refusal(&resume(&f, &first["review"]));
    assert_eq!(
        (code(&e), e.after),
        (
            ("invariant_fails_on_base".into(), "acceptance".into()),
            None
        )
    );
    assert_eq!(untouched(&f, "u1"), before);
    assert!(leftover.is_dir(), "nothing removed before the checks pass");
    f.modify(
        "unit",
        "u1",
        json!({"acceptance": [{"check": "true", "kind": "invariant"}]}),
    );
    f.tick(5);
    f.amend("u1");
    let (v, _) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(
        (&v["verdict"], &v["session"]),
        (&json!("accept"), &first["session"])
    );
    assert!(!leftover.exists());
}

// spec: specs/ap/unit-review.md#R24
#[test]
fn r24_the_frames_name_the_kinds_of_a_blocking_finding() {
    let page = include_str!("../src/unit/frames/reviewer.md");
    for name in ["check", "write_set", "unguarded_effect"] {
        assert!(page.contains(&format!("`blocking {name}:`")), "{name}");
    }
    // A page look blocks on no rule the implementer resolves on the code (design 2.2).
    for name in ["unbuildable", "contradiction"] {
        assert!(!page.contains(&format!("`blocking {name}:`")), "{name}");
    }
    for name in [
        "unreached_criterion",
        "dependency",
        "conflict",
        "unguarded_effect",
    ] {
        assert!(
            PLAN_REVIEWER.contains(&format!("`blocking {name}:`")),
            "{name}"
        );
    }
    for frame in [page, PLAN_REVIEWER] {
        assert!(frame.contains("`note:`") && frame.contains("case-sensitive"));
    }
    assert!(REPAIR_LOOK.contains("`earlier <kind>: closed`"));
    assert!(REPAIR_LOOK.contains("`earlier <kind>: open`"));
    assert!(page.contains("`decision needed:`"));
    assert!(page.contains(
        "each numbered point of `interface`, each rule of `invariants` and each acceptance check"
    ));
    assert!(!page.contains("card line"));
    assert!(REPAIR_LOOK.contains("A defect on text that did not change is blocking only when"));
    assert!(REPAIR_LOOK.contains("`missed before:`"));
    assert!(REPAIR_LOOK.contains("`## Again`"));
    assert!(REPAIR_LOOK.contains("where the text changed and where a fact moved"));
}

// ---- A look under `limits` (specs/ap/run-limits.md) -------------------------------------------

/// The words of a launch under `limits` for a look on `account` with the scratch directory of
/// `review`, from `--dev /dev` up to the hidden paths (the view of `specs/ap/run-limits.md` R16
/// before them depends on the host).
fn limited(f: &F, account: &str, review: &str) -> Vec<String> {
    let (account, scratch) = (f.p(account), f.dir().join("scratch").join(review));
    let scratch = scratch.to_str().unwrap();
    [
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
        scratch,
        scratch,
    ]
    .map(str::to_owned)
    .to_vec()
}
/// Checks the launch `wrap` of the look of `review` in `cwd`: the three flags, the binds, the
/// fake's home outside the view (its `.ssh` neither bound nor hidden), a working directory that is
/// not bound writable, and the record's `limits`.
fn under_limits(f: &F, wrap: &[String], review: &str, cwd: &Path, report: &str) {
    let flags = [BWRAP, "--unshare-user", "--disable-userns", "--unshare-pid"];
    assert_eq!(wrap[..4], flags.map(str::to_owned), "{wrap:?}");
    let dev = wrap.iter().position(|w| w == "--dev").unwrap();
    let want = limited(f, "a1", review);
    assert_eq!(wrap[dev..dev + want.len()], want[..], "{wrap:?}");
    let ssh = f.p("home/.ssh");
    assert!(!wrap.iter().any(|w| w.starts_with(&ssh)), "{wrap:?}");
    let cwd = cwd.to_str().unwrap().to_owned();
    let tail = [
        "--remount-ro",
        "/",
        "--cap-drop",
        "ALL",
        "--chdir",
        &cwd,
        "--",
    ]
    .map(str::to_owned);
    assert_eq!(wrap[wrap.len() - 7..], tail[..], "{wrap:?}");
    let bound = wrap.windows(2).any(|w| w[0] == "--bind" && w[1] == cwd);
    assert!(
        !bound,
        "the working directory is read-only to the stage: {wrap:?}"
    );
    let limits = &record(report)["limits"];
    let scratch = f.dir().join("scratch").join(review);
    assert_eq!(limits["scratch"], json!(scratch), "{limits}");
    assert!(
        !limits["hidden"].as_array().unwrap().contains(&json!(ssh)),
        "{limits}"
    );
    assert!(limits["view"].is_array(), "{limits}");
    // `ap run` made it and removed it after the stage.
    assert!(!scratch.exists());
}

// spec: specs/ap/unit-review.md#R5
// spec: specs/ap/unit-review.md#R13
#[test]
fn r13_a_look_on_claude_runs_under_limits_with_its_own_scratch_directory() {
    let mut f = F::new();
    // A page.
    let first = first_look(&mut f, "repair");
    let key = first["review"].as_str().unwrap().to_owned();
    assert_eq!(mode(&f.dir().join("scratch")), 0o700);
    let work = f.dir().join("work").join(&key);
    let wrap = f.wraps.last().unwrap().clone();
    under_limits(&f, &wrap, &key, &work, first["report"].as_str().unwrap());
    assert_eq!(f.probes, 2, "the admission and the stage each probe once");
    // A resumed look: its own key's scratch directory, the resumed record's working directory.
    f.tick(5);
    f.amend("u1");
    let (v, _) = f.ok(&resume(&f, &first["review"]));
    let again = v["review"].as_str().unwrap().to_owned();
    assert_ne!(again, key);
    let wrap = f.wraps.last().unwrap().clone();
    under_limits(&f, &wrap, &again, &work, v["report"].as_str().unwrap());
    // A plan.
    let (v, _) = f.ok(&f.req("intent", "widgets"));
    let plan = v["review"].as_str().unwrap().to_owned();
    let wrap = f.wraps.last().unwrap().clone();
    let work = f.dir().join("work").join(&plan);
    under_limits(&f, &wrap, &plan, &work, v["report"].as_str().unwrap());
    assert_eq!(
        std::fs::read_dir(f.dir().join("scratch")).unwrap().count(),
        0
    );
}

// spec: specs/ap/unit-review.md#R18
// spec: specs/ap/unit-review.md#R22
#[test]
fn r18_abandon_and_finish_remove_the_scratch_directory_a_killed_run_left() {
    let mut f = F::new();
    let scratch = |f: &F, k: &str| f.dir().join("scratch").join(k);
    // Another review's directory, and a directory outside that a link points to: both stay.
    std::fs::create_dir_all(scratch(&f, "other/tmp")).unwrap();
    std::fs::create_dir_all(f.t.join("outside")).unwrap();
    std::fs::write(f.t.join("outside/keep"), "k").unwrap();
    // `abandon` of a cut look: the directory with everything in it, a link inside as a link.
    let key = cut_after_start(&mut f);
    std::fs::create_dir_all(scratch(&f, &key).join("tmp")).unwrap();
    symlink(f.t.join("outside"), scratch(&f, &key).join("tmp/link")).unwrap();
    f.ok(&ending(&f, "abandon", &key));
    assert!(std::fs::symlink_metadata(scratch(&f, &key)).is_err());
    // `finish` of a look cut after its stage; the path a link: removed as a link.
    f.die_after = Some("close_run");
    let e = f.refusal(&f.req("unit", "u1"));
    assert_ne!(code(&e).0, "already_reviewed");
    (f.dead, f.die_after) = (false, None);
    let key = f
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    symlink(f.t.join("outside"), scratch(&f, &key)).unwrap();
    let (v, _) = f.ok(&ending(&f, "finish", &key));
    assert_eq!(v["verdict"], "accept", "{v}");
    assert!(std::fs::symlink_metadata(scratch(&f, &key)).is_err());
    assert_eq!(
        std::fs::read_to_string(f.t.join("outside/keep")).unwrap(),
        "k"
    );
    assert!(scratch(&f, "other/tmp").is_dir());
}

// spec: specs/ap/unit-review.md#R6
#[test]
fn r6_a_page_look_holds_the_pages_of_the_dependencies_after_the_earlier_reports() {
    let mut f = F::new();
    f.unit("dep", "plain", false);
    f.modify("unit", "dep", json!({"state": "merged"}));
    f.modify(
        "unit",
        "u1",
        json!({"depends_on": [oid("unit", "dep"), oid("unit", "gone")]}),
    );
    let first = first_look(&mut f, "repair");
    let first_digest = page_digest("u1", &f.get("unit", "u1"));
    assert_eq!(first["digest"], json!(first_digest));
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!([first["review"]]);
    let (v, _) = f.ok(&r);
    let digest = page_digest("u1", &f.get("unit", "u1"));
    assert_eq!(v["digest"], json!(digest));
    let prompt = std::fs::read_to_string(
        f.get("review", v["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let earlier = format!(
        "\n## Earlier reports (claims of earlier reviewers; check them, do not trust them)\n\n- {}: {}\n",
        first["review"].as_str().unwrap(),
        first["report"].as_str().unwrap()
    );
    let part = page_part("dep", &f.get("unit", "dep"), false);
    let deps = format!(
        "\n## Pages of the dependencies\n\n### dep: merged\n\n{part}\n### gone\n\n(not in the store)\n"
    );
    assert!(
        prompt.ends_with(&format!("{earlier}{deps}\nDigest: {digest}\n")),
        "{prompt}"
    );
    // The first look's prompt, without earlier reports: the section right before the digest.
    let first_prompt = std::fs::read_to_string(
        f.get("review", first["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(first_prompt.ends_with(&format!("{deps}\nDigest: {first_digest}\n")));
    // A unit without dependencies gets no section.
    f.modify("unit", "u1", json!({"depends_on": []}));
    f.tick(5);
    f.amend("u1");
    let (v, _) = f.ok(&f.req("unit", "u1"));
    let prompt = std::fs::read_to_string(
        f.get("review", v["review"].as_str().unwrap())["prompt"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(
        !prompt.contains("\n## Pages of the dependencies\n"),
        "{prompt}"
    );
    assert!(!prompt.contains("This unit depends on no unit."));
}

// spec: specs/ap/unit-review.md#R13
#[test]
fn r13_a_look_reads_only_a_plans_clones_and_the_earlier_reports_beside_its_directory() {
    let mut f = F::new();
    // A page without `earlier`: no `read_only`.
    let first = first_look(&mut f, "repair");
    let rec = record(first["report"].as_str().unwrap());
    assert!(rec["limits"].get("read_only").is_none(), "{rec}");
    // A page with `earlier`: each report, in the order of `earlier`.
    f.tick(5);
    f.amend("u1");
    let second = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!([second["review"], first["review"]]);
    let (v, _) = f.ok(&r);
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(
        rec["limits"]["read_only"],
        json!([second["report"], first["report"]]),
        "{rec}"
    );
    let wrap = f.wraps.last().unwrap();
    for p in [&second["report"], &first["report"]] {
        let p = p.as_str().unwrap().to_owned();
        let bind = ["--ro-bind".to_owned(), p.clone(), p];
        assert!(wrap.windows(3).any(|w| w == bind), "{wrap:?}");
    }
    // A plan of one repository: its clone is the copy in the working directory, not read beside it
    // (R36); with `earlier`, the report.
    plan_fixture(&mut f);
    let (plan, _) = f.ok(&f.req("intent", "widgets"));
    let rec = record(plan["report"].as_str().unwrap());
    assert!(rec["limits"].get("read_only").is_none(), "{rec}");
    let mut r = f.req("intent", "widgets");
    r["earlier"] = json!([plan["review"]]);
    let (v, _) = f.ok(&r);
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(rec["limits"]["read_only"], json!([plan["report"]]), "{rec}");
}

impl F {
    /// The fake `agy` at `bin/agy`, the account `ag` that holds its login token, the policy's
    /// accounts `agy/reviewer: [ag]` and the models of `agy`; `reviews` as `write_policy` takes it.
    fn agy_policy(&self, reviews: Value) {
        let fake = self.t.join("bin/agy");
        std::fs::write(&fake, FAKE_AGY).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = self.t.join("ag/.gemini/antigravity-cli");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(self.t.join("token"), "not-a-token").unwrap();
        let _ = symlink(self.t.join("token"), dir.join("antigravity-oauth-token"));
        std::fs::write(self.t.join("bin/mode-ag"), "script").unwrap();
        std::fs::write(self.t.join("bin/script-ag.sh"), SCRIPT).unwrap();
        self.write_policy(reviews);
        let path = self.t.join("policy.json");
        let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        policy["accounts"]["agy/reviewer"] = json!([self.p("ag")]);
        policy["models"]["allowed"] = json!(["sonnet", "opus", "gemini-4-neon-high"]);
        std::fs::write(&path, policy.to_string()).unwrap();
    }
}

// spec: specs/ap/unit-review.md#R4
// spec: specs/ap/unit-review.md#R8
// spec: specs/ap/unit-review.md#R13
#[test]
fn r13_an_agy_look_runs_under_limits_on_the_policys_account_and_resumes_in_its_home() {
    let mut f = F::new();
    // The policy's defaults are Claude's, `compact_window` and `permission_mode` among them: an
    // `agy` look inherits none of them.
    f.agy_policy(json!({"compact_window": 400_000}));
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"});
    f.answer("verdict", Some("repair"));
    let (first, _) = f.ok(&r);
    assert_eq!(first["verdict"], "repair", "{first}");
    let rec = record(first["report"].as_str().unwrap());
    assert_eq!(
        (&rec["runtime"], &rec["account"]),
        (&json!("agy"), &json!(f.p("ag")))
    );
    assert!(rec["compact_window"].is_null(), "{rec}");
    let home = rec["home"].as_str().unwrap().to_owned();
    assert!(home.starts_with(&format!("{}/homes/", f.p("ag"))), "{home}");
    assert_eq!(rec["limits"]["writable"][0], json!(home));
    assert!(
        rec["limits"]["view"].is_array()
            && rec["limits"]["egress"]["names"][0] == "daily-cloudcode-pa.googleapis.com"
    );
    let wrap = f.wraps.last().unwrap();
    assert_eq!(wrap[0], BWRAP, "{wrap:?}");
    let words = ["--tmpfs", &f.p("ag"), "--bind", &home, &home].map(str::to_owned);
    assert!(wrap.windows(5).any(|w| w == words), "{wrap:?}");
    assert!(
        !wrap.iter().any(|w| w == &format!("{}/.gemini", f.p("ag"))),
        "{wrap:?}"
    );
    assert!(
        !f.dir()
            .join("scratch")
            .join(first["review"].as_str().unwrap())
            .exists()
    );
    // A resume reads the resumed record's runtime first: the same home, the same account, and
    // no `next_accounts` or Claude default.
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    f.answer("verdict", Some("accept"));
    let (second, _) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(second["verdict"], "accept", "{second}");
    let again = record(second["report"].as_str().unwrap());
    assert_eq!(
        (&again["runtime"], &again["home"], &again["session"]),
        (&json!("agy"), &json!(home), &rec["session"])
    );
    assert!(f.wraps.last().unwrap().iter().any(|w| w == BWRAP));
}

// spec: specs/ap/unit-review.md#R4
// spec: specs/ap/unit-review.md#R8
#[test]
fn reviews_compact_percent_reaches_a_claude_look_and_not_an_agy_look() {
    // A Claude look inherits `reviews.compact_percent` beside `reviews.compact_window`.
    let mut f = F::new();
    f.write_policy(json!({"compact_window": 500_000, "compact_percent": 90}));
    let (v, _) = f.ok(&f.req("unit", "u1"));
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(
        (
            &rec["runtime"],
            &rec["compact_window"],
            &rec["compact_percent"]
        ),
        (&json!("claude"), &json!(500_000), &json!(90)),
        "{rec}"
    );
    // The request's own value stands, and one out of range is the reviewer's member.
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"compact_percent": 70});
    let (v, _) = f.ok(&r);
    assert_eq!(record(v["report"].as_str().unwrap())["compact_percent"], 70);
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"compact_percent": 0});
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "reviewer.compact_percent".into())
    );
    // An `agy` look inherits neither member of Claude's `reviews`: no warning, null in the record.
    let mut f = F::new();
    f.agy_policy(json!({"compact_window": 500_000, "compact_percent": 90}));
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"});
    f.answer("verdict", Some("accept"));
    let (v, _) = f.ok(&r);
    let report = v["report"].as_str().unwrap().to_owned();
    let rec = record(&report);
    assert_eq!(rec["runtime"], "agy", "{rec}");
    assert!(
        rec["compact_window"].is_null() && rec["compact_percent"].is_null(),
        "{rec}"
    );
    let err = std::fs::read_to_string(format!("{report}.err")).unwrap_or_default();
    assert!(!err.contains("compact_percent ignored"), "{err}");
    assert!(!err.contains("compact_window ignored"), "{err}");
    // `reviews` holds each member in its range only.
    for (policy, member) in [
        (json!({"compact_percent": 0}), "reviews.compact_percent"),
        (json!({"compact_percent": 101}), "reviews.compact_percent"),
        (json!({"compact_window": 10}), "reviews.compact_window"),
        (
            json!({"compact_window": 1_000_001}),
            "reviews.compact_window",
        ),
    ] {
        f.write_policy(policy);
        let e = f.refusal(&f.req("unit", "u1"));
        assert_eq!(code(&e), ("policy_invalid".into(), "policy".into()));
        assert!(
            e.detail.as_str().unwrap().starts_with(member),
            "{:?}",
            e.detail
        );
    }
}

// spec: specs/ap/unit-review.md#R4
#[test]
fn r4_the_runtime_of_the_look_is_settled_before_the_defaults_of_reviews_are_read() {
    // `reviews` names `agy`: a Claude look of the request inherits none of its defaults.
    let mut f = F::new();
    f.agy_policy(
        json!({"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high",
        "account": f.p("ag"), "permission_mode": "bypassPermissions"}),
    );
    let (v, _) = f.ok(&f.req("unit", "u1"));
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(
        (&rec["runtime"], &rec["model"]),
        (&json!("agy"), &json!("gemini-4-neon-high"))
    );
    f.tick(5);
    f.amend("u1");
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"runtime": "claude"});
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "reviewer".into())
    );
    r["reviewer"] = json!({"runtime": "claude", "model": "sonnet", "effort": "high",
        "account": f.p("a1"), "permission_mode": "auto"});
    let (v, _) = f.ok(&r);
    assert_eq!(record(v["report"].as_str().unwrap())["runtime"], "claude");
    // An `agy` look without an account in the policy's `accounts` has none.
    let mut f = F::new();
    f.agy_policy(json!({}));
    let path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    policy["accounts"]
        .as_object_mut()
        .unwrap()
        .remove("agy/reviewer");
    std::fs::write(&path, policy.to_string()).unwrap();
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"});
    assert_eq!(
        code(&f.refusal(&r)),
        ("invalid_input".into(), "reviewer".into())
    );
    // The key of the model, then the runtime's own, name the account.
    policy["accounts"]["agy"] = json!([f.p("ag")]);
    std::fs::write(&path, policy.to_string()).unwrap();
    let (v, _) = f.ok(&r);
    assert_eq!(
        record(v["report"].as_str().unwrap())["account"],
        json!(f.p("ag"))
    );
}

// spec: specs/ap/unit-review.md#R4
// spec: specs/ap/unit-review.md#R8
#[test]
fn r4_a_claude_look_moves_to_the_rest_of_its_mapped_accounts_when_the_first_is_cut() {
    // The fixture maps `claude` to `[a1, a2]` and `reviews.account` is `a1`.
    let mut f = F::new();
    std::fs::write(f.t.join("bin/mode-a1"), "limit1").unwrap();
    let (v, _) = f.ok(&f.req("unit", "u1"));
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(
        (&v["verdict"], &rec["account"]),
        (&json!("accept"), &json!(f.p("a2"))),
        "{v}"
    );
    assert_eq!(rec["attempts"].as_array().unwrap().len(), 2);
    // A first account that is not the map's first: no other account.
    let mut f = F::new();
    f.write_policy(json!({"account": f.p("a2")}));
    std::fs::write(f.t.join("bin/mode-a2"), "limit1").unwrap();
    let (v, _) = f.ok(&f.req("unit", "u1"));
    assert_eq!((&v["verdict"], f.launches), (&json!("abandoned"), 1), "{v}");
}

// spec: specs/ap/unit-review.md#R4
// spec: specs/ap/unit-review.md#R8
#[test]
fn r4_the_next_accounts_of_reviews_or_the_request_stand_and_a_resume_has_none() {
    let mut f = F::new();
    // `reviews.next_accounts` is the look's list, not the map's.
    f.write_policy(json!({"next_accounts": [f.p("a2")]}));
    std::fs::write(f.t.join("bin/mode-a1"), "limit1").unwrap();
    let (v, _) = f.ok(&f.req("unit", "u1"));
    assert_eq!(
        record(v["report"].as_str().unwrap())["account"],
        json!(f.p("a2")),
        "{v}"
    );
    // A list the request names stands in place of the map's: here the cut account twice, so the look never reaches `a2`.
    let mut f = F::new();
    std::fs::write(f.t.join("bin/mode-a1"), "limit1").unwrap();
    let mut r = f.req("unit", "u1");
    r["reviewer"] = json!({"next_accounts": [f.p("a1")]});
    let (v, _) = f.ok(&r);
    assert_eq!((&v["verdict"], f.launches), (&json!("abandoned"), 2), "{v}");
    // A resume takes none of them: a cut resumed look stays on the record's account.
    let mut f = F::new();
    f.write_policy(json!({"next_accounts": [f.p("a2")]}));
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    std::fs::write(f.t.join("bin/mode-a1"), "limit1").unwrap();
    let (v, _) = f.ok(&resume(&f, &first["review"]));
    assert_eq!((&v["verdict"], f.launches), (&json!("abandoned"), 2), "{v}");
}

/// The prompt of the review `v` answered.
fn prompt_of(f: &F, v: &Value) -> String {
    let review = f.get("review", v["review"].as_str().unwrap());
    std::fs::read_to_string(review["prompt"].as_str().unwrap()).unwrap()
}
/// The plan part with the section of a design record at `path` holding `bytes` (R26).
fn with_design(path: &str, bytes: &str) -> String {
    let close = if bytes.ends_with('\n') { "" } else { "\n" };
    let section = format!("\n## Design record\n\nPath: {path}\n-----\n{bytes}{close}-----\n");
    PLAN_PART.replacen("\n## Units\n", &format!("{section}\n## Units\n"), 1)
}

// spec: specs/ap/unit-review.md#R26
#[test]
fn r26_the_design_record_in_plan_part_and_its_digest() {
    let mut f = F::new();
    plan_fixture(&mut f);
    // A record without a final line feed, reached through a link of a directory above.
    std::fs::create_dir(f.t.join("design")).unwrap();
    symlink(f.t.join("design"), f.t.join("above")).unwrap();
    let text = "# Design\n\nD1: every widget is listed once.";
    std::fs::write(f.t.join("design/DESIGN.md"), text).unwrap();
    let path = f.p("above/DESIGN.md");
    f.modify("intent", "widgets", json!({"design": path}));
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")), "{v}");
    let prompt = prompt_of(&f, &v);
    let (part, _) = prompt.split_once("\n## Repositories\n").unwrap();
    assert_eq!(part, with_design(&path, text));
    assert_eq!(v["digest"], json!(sha(part.as_bytes())));
    // The record ends with a line feed: none is added. Its bytes are part of the digest.
    let text = "# Design\n\nD1: every widget is listed once.\nD2: sorted by name.\n";
    std::fs::write(f.t.join("design/DESIGN.md"), text).unwrap();
    let (again, _) = f.ok(&f.req("intent", "widgets"));
    let prompt = prompt_of(&f, &again);
    let (part, _) = prompt.split_once("\n## Repositories\n").unwrap();
    assert_eq!(part, with_design(&path, text));
    assert_ne!(again["digest"], v["digest"]);
    // The file is only read.
    assert_eq!(
        std::fs::read_to_string(f.t.join("design/DESIGN.md")).unwrap(),
        text
    );
    // An intent without a design: the plan part of the base, byte for byte.
    f.modify("intent", "widgets", json!({"design": null}));
    let (bare, _) = f.ok(&f.req("intent", "widgets"));
    assert!(prompt_of(&f, &bare).starts_with(&format!("{PLAN_PART}\n## Repositories\n")));
}

// spec: specs/ap/unit-review.md#R26
#[test]
fn r26_a_design_unreadable_refuses_the_look_before_anything_is_applied() {
    let mut f = F::new();
    plan_fixture(&mut f);
    std::fs::create_dir(f.t.join("design")).unwrap();
    std::fs::write(f.t.join("design/DESIGN.md"), "D1.\n").unwrap();
    symlink(f.t.join("design/DESIGN.md"), f.t.join("design/LINK.md")).unwrap();
    std::fs::write(f.t.join("design/LARGE.md"), "x".repeat(60_001)).unwrap();
    std::fs::write(f.t.join("design/BYTES.md"), [b'D', 0xff, b'\n']).unwrap();
    for (name, why) in [
        ("ABSENT.md", "absent"),
        ("", "not_a_file"),
        ("LINK.md", "not_a_file"),
        ("LARGE.md", "too_large"),
        ("BYTES.md", "not_utf8"),
    ] {
        let path = f.p(&format!("design/{name}"));
        f.modify("intent", "widgets", json!({"design": path}));
        f.calls.clear();
        let e = f.refusal(&f.req("intent", "widgets"));
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), &e.detail, e.after),
            ("design_unreadable", "intent", &json!(why), None),
            "{name}"
        );
        assert_eq!(e.intent.as_deref(), Some("widgets"));
        let actions = f
            .calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1[0] == "action");
        assert_eq!(actions.count(), 0, "{name}");
        assert_eq!(f.launches, 0);
        let prompts = std::fs::read_dir(f.dir().join("prompts"))
            .into_iter()
            .flatten();
        assert_eq!(prompts.count(), 0, "{name}");
    }
    // At most 60,000 bytes is read.
    std::fs::write(f.t.join("design/FULL.md"), "y".repeat(60_000)).unwrap();
    f.modify(
        "intent",
        "widgets",
        json!({"design": f.p("design/FULL.md")}),
    );
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")), "{v}");
}

// spec: specs/ap/unit-review.md#R26
#[test]
fn r26_a_plan_look_scoped_to_a_wave_reads_its_section_of_a_large_record() {
    let mut f = F::new();
    plan_fixture(&mut f);
    // An intent's record of many waves, past 60,000 bytes: the look at the plan without a wave is refused.
    let section =
        "## 2. Wave two\n\nD2: sorted by name.\n\n### 2.1 Detail\n\n```\n# not a heading\n```\n";
    let text = format!(
        "# Design\n\n## 1. Wave one\n\n{}\n{section}## 3. Later\n\nD3.\n",
        "D1. ".repeat(16_000)
    );
    assert!(text.len() > 60_000);
    std::fs::write(f.t.join("DESIGN.md"), &text).unwrap();
    let path = f.p("DESIGN.md");
    f.modify("intent", "widgets", json!({"design": path}));
    let e = f.refusal(&f.req("intent", "widgets"));
    assert_eq!(
        (e.code.as_str(), e.field.as_str(), &e.detail),
        ("design_unreadable", "intent", &json!("too_large"))
    );
    // Scoped to the wave: its section alone is the record of the plan part, and no design mark is applied.
    let wave = |heading: &str, intent: &str| {
        json!({"intent": oid("intent", intent), "number": 2, "priority": 1, "design_path": path,
            "design_heading": heading, "design_digest": sha(section.as_bytes()), "state": "planned"})
    };
    f.put("wave", "w2", wave("## 2. Wave two", "widgets"));
    let mut r = f.req("intent", "widgets");
    r["wave"] = json!("w2");
    let (v, status) = f.ok(&r);
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")), "{v}");
    let prompt = prompt_of(&f, &v);
    let (part, _) = prompt.split_once("\n## Repositories\n").unwrap();
    let block = format!(
        "\n## Design record\n\nPath: {path}\nWave: w2\nSection: ## 2. Wave two\n-----\n{section}-----\n"
    );
    assert_eq!(
        part,
        PLAN_PART.replacen("\n## Units\n", &format!("{block}\n## Units\n"), 1)
    );
    assert_eq!(v["digest"], json!(sha(part.as_bytes())));
    assert_eq!(v["marks"], json!({"applied": 5, "failed": []}));
    assert!(f.bodies("apply", "mark_design_reviewed").is_empty());
    // A wave that is absent or serves another intent, a heading the record lacks, and a wave on a page look.
    f.put("wave", "w-other", wave("2. Wave two", "other"));
    f.put("wave", "w-lost", wave("9. Never", "widgets"));
    for (key, code, field, detail) in [
        ("w-none", "unknown_wave", "wave", json!("w-none")),
        ("w-other", "unknown_wave", "wave", json!("w-other")),
        ("w-lost", "design_unreadable", "wave", json!("no_section")),
    ] {
        let mut r = f.req("intent", "widgets");
        r["wave"] = json!(key);
        f.calls.clear();
        let e = f.refusal(&r);
        assert_eq!(
            (e.code.as_str(), e.field.as_str(), &e.detail, e.after),
            (code, field, &detail, None),
            "{key}"
        );
        let actions = f
            .calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1[0] == "action");
        assert_eq!(actions.count(), 0, "{key}");
    }
    let mut r = f.req("unit", "a");
    r["wave"] = json!("w2");
    let e = f.refusal(&r);
    assert_eq!(
        (e.code.as_str(), e.field.as_str()),
        ("invalid_input", "wave")
    );
}

// spec: specs/ap/unit-review.md#R25
#[test]
fn r25_marks_on_accept_name_every_block_read_and_the_design_record() {
    let mut f = F::new();
    plan_fixture(&mut f);
    let text = "D1: every widget is listed once.\n";
    std::fs::write(f.t.join("DESIGN.md"), text).unwrap();
    f.modify("intent", "widgets", json!({"design": f.p("DESIGN.md")}));
    let r = f.req("intent", "widgets");
    let rid = r["request_id"].as_str().unwrap().to_owned();
    let (v, status) = f.ok(&r);
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")));
    assert_eq!(v["marks"], json!({"applied": 6, "failed": []}));
    let review = v["review"].as_str().unwrap();
    // One mark per unit, in the order of the plan part; a unit stored without a digest (as here) with the digest
    // of the structure of the block the text held.
    let prompt = prompt_of(&f, &v);
    let marks = f.bodies("apply", "mark_plan_reviewed");
    let order = ["a", "b", "g", "c", "d"];
    assert_eq!(marks.len(), order.len());
    for (n, (body, key)) in marks.iter().zip(order).enumerate() {
        let block = plan_block(key, &f.get("unit", key));
        assert!(prompt.contains(&format!("\n{block}")), "{key}");
        let structure = plan_structure(key, &f.get("unit", key));
        assert!(block.starts_with(&structure), "{key}");
        assert_eq!(body["request_id"], json!(format!("{rid}-m{}", n + 1)));
        assert_eq!(body["role"], "lead");
        assert_eq!(
            body["parameters"],
            json!({"unit": oid("unit", key), "review": oid("review", review), "digest": sha(structure.as_bytes())})
        );
        assert_eq!(
            f.get("unit", key)["plan_reviewed"],
            json!(sha(structure.as_bytes()))
        );
    }
    let [design] = &f.bodies("apply", "mark_design_reviewed")[..] else {
        panic!("one mark of the design record")
    };
    assert_eq!(design["request_id"], json!(format!("{rid}-md")));
    assert_eq!(
        design["parameters"],
        json!({"intent": oid("intent", "widgets"), "review": oid("review", review), "digest": sha(text.as_bytes())})
    );
    assert_eq!(
        f.get("intent", "widgets")["plan_design"],
        json!(sha(text.as_bytes()))
    );
    // The marks come after the close.
    let actions = f.actions();
    let closed = actions
        .iter()
        .position(|a| a == "close_unit_review")
        .unwrap();
    assert!(actions[closed + 1..].iter().all(|a| a.starts_with("mark_")));
    // A repair marks nothing and answers without the member.
    let count = |f: &F| {
        f.actions()
            .iter()
            .filter(|a| a.starts_with("mark_"))
            .count()
    };
    let before = count(&f);
    f.answer("verdict", Some("repair"));
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!((status, &v["verdict"]), (0, &json!("repair")));
    assert!(v.get("marks").is_none());
    assert_eq!(count(&f), before);
    f.answer("verdict", None);
    // A mark lost on its way is named; the verdict and the exit stay.
    f.mark_fails = Some("b");
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")));
    assert_eq!(v["marks"], json!({"applied": 5, "failed": ["b"]}));
    f.mark_fails = Some("design");
    let mut r4 = f.req("intent", "widgets");
    r4["again"] = json!("test mark_design_reviewed failure past cap");
    let (v, status) = f.ok(&r4);
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")));
    assert_eq!(v["marks"], json!({"applied": 5, "failed": ["design"]}));
    // An intent without a design: the units alone. A page review marks nothing.
    f.mark_fails = None;
    f.modify("intent", "widgets", json!({"design": null}));
    let mut r5 = f.req("intent", "widgets");
    r5["again"] = json!("test plan without design past cap");
    let (v, _) = f.ok(&r5);
    assert_eq!(v["marks"], json!({"applied": 5, "failed": []}));
    let mut g = F::new();
    let (v, _) = g.ok(&g.req("unit", "u1"));
    assert_eq!(v["verdict"], "accept");
    assert!(v.get("marks").is_none() && !g.actions().iter().any(|a| a.starts_with("mark_")));
}

// spec: specs/ap/unit-review.md#R25
#[test]
fn r25_plan_structure_a_mark_carries_the_stored_digest_so_a_unit_of_the_old_formula_is_reviewed() {
    let mut f = F::new();
    plan_fixture(&mut f);
    // Unit `a` stored with a digest of the formula before the structure (of the whole block, its write set not
    // empty); unit `b` stored without one.
    let a = f.get("unit", "a");
    assert!(!a["write_set"].as_array().unwrap().is_empty());
    let old = sha(plan_block("a", &a).as_bytes());
    assert_ne!(old, sha(plan_structure("a", &a).as_bytes()));
    f.modify("unit", "a", json!({"plan_digest": old}));
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")));
    // The reviewer still reads both lines.
    let prompt = prompt_of(&f, &v);
    assert!(prompt.contains(&format!("\n{}", plan_block("a", &f.get("unit", "a")))));
    assert!(prompt.contains("Write set: src/widgets.rs\n"));
    let marks = f.bodies("apply", "mark_plan_reviewed");
    let digest = |key: &str| {
        let m = marks
            .iter()
            .find(|m| m["parameters"]["unit"] == oid("unit", key));
        m.unwrap()["parameters"]["digest"].clone()
    };
    assert_eq!(digest("a"), json!(old));
    // The store's criterion of `specs/ap/unit.md` R54: `plan_reviewed` equal to `plan_digest`, so `a` is free
    // of plan_not_reviewed without an amendment.
    let a = f.get("unit", "a");
    assert_eq!(a["plan_reviewed"], a["plan_digest"]);
    let b = f.get("unit", "b");
    assert_eq!(digest("b"), json!(sha(plan_structure("b", &b).as_bytes())));
    assert_ne!(digest("b"), json!(sha(plan_block("b", &b).as_bytes())));
}

// spec: specs/ap/unit-review.md#R25
#[test]
fn r25_plan_structure_a_unit_amended_while_the_review_runs_is_left_not_reviewed() {
    let mut f = F::new();
    plan_fixture(&mut f);
    let read = sha(plan_structure("a", &f.get("unit", "a")).as_bytes());
    f.modify("unit", "a", json!({"plan_digest": read}));
    f.structure_at_launch = Some("a");
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")));
    // The mark is the digest the review's one read gave, not the one stored since.
    let a = f.get("unit", "a");
    assert_eq!(a["plan_reviewed"], json!(read));
    assert_ne!(a["plan_digest"], a["plan_reviewed"]);
    // A unit amended in its write set alone keeps its digest, so the next review leaves it reviewed.
    f.modify("unit", "a", json!({"write_set": ["src/other.rs"]}));
    let (v, _) = f.ok(&f.req("intent", "widgets"));
    assert_eq!(v["verdict"], "accept");
    let a = f.get("unit", "a");
    assert_eq!(a["plan_reviewed"], a["plan_digest"]);
}

// spec: specs/ap/unit-review.md#R27
#[test]
fn r27_the_plan_frame_judges_the_units_against_a_design_record() {
    assert!(PLAN_REVIEWER.contains(
        "When the plan holds a `## Design record`, judge the units against its decisions"
    ));
    assert!(PLAN_REVIEWER.contains(
        "contradicts a decision of the record is a blocking finding of the kind `conflict`"
    ));
    assert!(
        PLAN_REVIEWER
            .contains("the record does not defer is one of the kind `unreached_criterion`")
    );
    // The list of kinds is the one of R24.
    for kind in [
        "unreached_criterion",
        "dependency",
        "conflict",
        "unguarded_effect",
    ] {
        assert!(
            PLAN_REVIEWER.contains(&format!("`blocking {kind}:`")),
            "{kind}"
        );
    }
    assert_eq!(PLAN_REVIEWER.matches("`blocking ").count(), 5);
}

/// `ap unit ready` of `key` (`specs/ap/unit.md` R20): its answer, or its refusal as `(code, field, detail)`.
fn ready_of(f: &mut F, key: &str) -> Result<Value, (String, String, Value)> {
    use ap::unit::object;
    let call = object::arguments(&["ready", "--store", STORE].map(OsString::from)).unwrap();
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let r =
        json!({"request_id": format!("rd{n}"), "agent": "lead", "session": "lead-1", "unit": key});
    match object::execute(f, &call, &r) {
        Ok(text) => Ok(serde_json::from_str(&text).unwrap()),
        Err(e) => Err((e.code.to_string(), e.field.clone(), e.detail.clone())),
    }
}
/// A look of the Lead at `key` refused by R28 and R29: nothing validated of the start, no prompt, no copy of
/// the clone, no check on the base, the unit as it was; the refusal as `(code, field, detail)`.
fn refused_first(f: &mut F, key: &str) -> (String, String, Value) {
    f.git.clear();
    let calls = f.calls.len();
    let before = untouched(f, key);
    let mut r = f.req("unit", key);
    r["again"] = json!("an invented reason");
    let e = f.refusal(&r);
    assert_eq!(e.after, None, "{e:?}");
    assert_eq!(untouched(f, key), before, "{e:?}");
    assert!(
        f.git.iter().all(|a| !a.iter().any(|w| w == "clone")),
        "no copy of the clone: {:?}",
        f.git
    );
    assert!(
        f.calls[calls..].iter().all(|c| c.0 != "systemctl"),
        "no check ran"
    );
    (e.code.clone(), e.field.clone(), e.detail.clone())
}
/// The policy file of the fake with the member `routing`: two Claude tiers, the strongest the lowest of every row.
fn routing_policy(f: &F) {
    let path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let both = json!({"implementer": ["claude", "opus"], "verifier": ["claude", "opus"]});
    policy["routing"] = json!({"order": [["claude", "sonnet"], ["claude", "opus"]],
        "large_lines": 400, "map": {"default": {"small": both, "large": both}},
        "bar": {"rate": 0.4, "window_days": 7, "min_merged": 3}});
    std::fs::write(&path, policy.to_string()).unwrap();
}

// spec: specs/ap/unit-review.md#R28
// spec: specs/ap/unit-review.md#R29
// spec: specs/ap/unit.md#R48
// spec: specs/ap/unit.md#R56
// spec: specs/ap/unit.md#R57
#[test]
fn r28_program_first_refuses_blank_and_whitespace_none_use_on_objective_draft() {
    let mut f = F::new();
    for bad_use in [
        json!("none:   "),
        json!("none:"),
        json!("none:\t\n"),
        json!("   "),
        json!(""),
        Value::Null,
    ] {
        f.modify("unit", "u1", json!({"use": bad_use}));
        let e = refused_first(&mut f, "u1");
        assert_eq!(e.0, "objective_use_required", "bad_use={bad_use}");
        assert_eq!(ready_of(&mut f, "u1").unwrap_err(), e, "bad_use={bad_use}");
        assert!(f.bodies("validate", "ready_unit").is_empty(), "no validate");
        assert!(f.reviews_of("unit", "u1").is_empty(), "no review started");
    }
    // Positive: valid regular use passes program_first and reaches review.
    f.modify(
        "unit",
        "u1",
        json!({"use": "Run ap status --sql-brief in task dir"}),
    );
    let (v, _) = f.ok(&f.req("unit", "u1"));
    assert_eq!(v["verdict"], "accept", "{v}");
    // Positive: valid "none: <reason>" passes program_first and reaches review.
    let mut f2 = F::new();
    f2.modify("unit", "u1", json!({"use": "none: internal refactor"}));
    let (v2, _) = f2.ok(&f2.req("unit", "u1"));
    assert_eq!(v2["verdict"], "accept", "{v2}");
}

// spec: specs/ap/unit-review.md#R28
// spec: specs/ap/unit-review.md#R29
// spec: specs/ap/unit.md#R53
// spec: specs/ap/unit.md#R56
// spec: specs/ap/unit.md#R57
#[test]
fn r28_program_first_a_page_without_specs_or_a_reviewed_design_is_refused() {
    let mut f = F::new();
    // The real run: a draft unit whose `specs` is empty, refused as `ap unit ready` refuses it.
    f.modify("unit", "u1", json!({"specs": []}));
    let e = refused_first(&mut f, "u1");
    assert_eq!(e, ("specs_missing".into(), "specs".into(), Value::Null));
    assert_eq!(ready_of(&mut f, "u1").unwrap_err(), e);
    assert!(f.bodies("validate", "ready_unit").is_empty(), "no validate");
    assert!(f.reviews_of("unit", "u1").is_empty(), "no review started");
    // The fetch and the text come first (R6): the one fetch is made before the refusal.
    let fetches = f.git.iter().filter(|a| a.iter().any(|w| w == "fetch"));
    assert_eq!(fetches.count(), 1, "{:?}", f.git);
    // The judgement of the write set comes before, the citations after.
    f.modify("unit", "u1", json!({"write_set": ["a/[b]/**"]}));
    assert_eq!(refused_first(&mut f, "u1").0, "write_set_form");
    f.modify(
        "unit",
        "u1",
        json!({"write_set": ["src/widgets.rs"], "read_first": ["no/such/file.md"]}),
    );
    assert_eq!(refused_first(&mut f, "u1").0, "specs_missing");
    f.modify(
        "unit",
        "u1",
        json!({"read_first": [], "specs": ["specs/widgets.md"]}),
    );
    // The intent's design: absent, then not the one a plan review read.
    let design = f.get("intent", "widgets")["design"].clone();
    f.modify("intent", "widgets", json!({"design": null}));
    let e = refused_first(&mut f, "u1");
    assert_eq!(
        e,
        (
            "design_missing".into(),
            "unit".into(),
            json!({"intent": "widgets"})
        )
    );
    assert_eq!(ready_of(&mut f, "u1").unwrap_err(), e);
    f.modify("intent", "widgets", json!({"design": design}));
    std::fs::write(f.t.join("DESIGN.md"), "# Design\n\nD1: two lists.\n").unwrap();
    let e = refused_first(&mut f, "u1");
    let reviewed = f.get("intent", "widgets")["plan_design"].clone();
    assert_eq!(
        e,
        (
            "design_not_reviewed".into(),
            "unit".into(),
            json!({"design": design, "reviewed": reviewed})
        )
    );
    assert_eq!(ready_of(&mut f, "u1").unwrap_err(), e);
    assert!(f.bodies("validate", "ready_unit").is_empty(), "no validate");
    // A unit of the lane `small` has none of these checks.
    f.reviewed_design();
    f.put(
        "request",
        "q-small",
        json!({"words": "List each invented widget once."}),
    );
    f.unit("s1", "contract", true);
    f.modify(
        "unit",
        "s1",
        json!({"lane": "small", "intent": null, "origin": oid("request", "q-small")}),
    );
    let (v, _) = f.ok(&f.req("unit", "s1"));
    assert_eq!(v["verdict"], "accept", "{v}");
}

// spec: specs/ap/unit-review.md#R28
// spec: specs/ap/unit-review.md#R29
// spec: specs/ap/unit.md#R51
// spec: specs/ap/unit.md#R56
// spec: specs/ap/unit.md#R57
#[test]
fn r28_program_first_tiers_the_routing_map_refuses_are_refused_as_ready_does() {
    let mut f = F::new();
    routing_policy(&f);
    // A plain page, so that `ap unit ready` reaches the tiers without a page review.
    f.page_unit("p1", "plain", true);
    f.modify(
        "unit",
        "p1",
        json!({"kind": "rust", "verifier": {"runtime": "claude", "model": "sonnet", "effort": "high"}}),
    );
    let e = refused_first(&mut f, "p1");
    assert_eq!((e.0.as_str(), e.1.as_str()), ("tier_below_map", "verifier"));
    assert_eq!(ready_of(&mut f, "p1").unwrap_err(), e);
    assert!(f.bodies("validate", "ready_unit").is_empty(), "no validate");
    // Specifications missing come before the tiers.
    f.modify("unit", "p1", json!({"specs": []}));
    assert_eq!(refused_first(&mut f, "p1").0, "specs_missing");
    // Tiers the map takes: the look goes on.
    f.modify(
        "unit",
        "p1",
        json!({"specs": ["specs/widgets.md"],
            "verifier": {"runtime": "claude", "model": "opus", "effort": "high"}}),
    );
    let (v, _) = f.ok(&f.req("unit", "p1"));
    assert_eq!(v["verdict"], "accept", "{v}");
}

// spec: specs/ap/routing.md#R16
// spec: specs/ap/unit.md#R51
// spec: specs/ap/unit.md#R56
// spec: specs/ap/unit.md#R57
#[test]
fn r28_program_first_tier_not_qualified_refuses_as_ready_does() {
    let mut f = F::new();
    let path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    policy["models"]["allowed"] = json!(["opus", "sonnet"]);
    policy["ontology"] = json!({
        "qualified": [["claude", "opus"]],
        "suite": "oec-design-briefs",
        "bar_bps": 8000,
        "evidence": [{"pair": ["claude", "opus"], "eval_run": "act-ev-1", "score_bps": 8500}]
    });
    std::fs::write(&path, policy.to_string()).unwrap();
    f.page_unit("ps1", "contract", true);
    f.modify(
        "unit",
        "ps1",
        json!({
            "kind": "schema",
            "implementer": {"runtime": "claude", "model": "sonnet", "effort": "high"},
            "verifier": {"runtime": "claude", "model": "opus", "effort": "high"}
        }),
    );
    let e = refused_first(&mut f, "ps1");
    assert_eq!(
        (e.0.as_str(), e.1.as_str(), &e.2["qualified"]),
        (
            "tier_not_qualified",
            "implementer",
            &json!([["claude", "opus"]])
        )
    );
    assert_eq!(ready_of(&mut f, "ps1").unwrap_err(), e);
    assert!(f.bodies("validate", "ready_unit").is_empty(), "no validate");
}

// spec: specs/ap/unit-review.md#R28
// spec: specs/ap/unit.md#R51
#[test]
fn r28_program_first_an_implementer_effort_outside_the_list_is_refused() {
    let mut f = F::new();
    routing_policy(&f);
    let path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    policy["routing"]["implementer_efforts"] = json!(["low", "medium", "high"]);
    std::fs::write(&path, policy.to_string()).unwrap();
    f.page_unit("p1", "plain", true);
    f.modify(
        "unit",
        "p1",
        json!({"kind": "rust", "implementer": {"runtime": "claude", "model": "opus", "effort": "xhigh"}}),
    );
    let e = refused_first(&mut f, "p1");
    assert_eq!(
        e,
        (
            "effort_not_allowed".to_owned(),
            "implementer".to_owned(),
            json!({"allowed": ["low", "medium", "high"]})
        )
    );
    assert_eq!(ready_of(&mut f, "p1").unwrap_err(), e);
    assert!(f.bodies("validate", "ready_unit").is_empty(), "no validate");
    // At high the look goes on.
    f.modify(
        "unit",
        "p1",
        json!({"implementer": {"runtime": "claude", "model": "opus", "effort": "high"}}),
    );
    let (v, _) = f.ok(&f.req("unit", "p1"));
    assert_eq!(v["verdict"], "accept", "{v}");
}

// spec: specs/ap/unit-review.md#R28
// spec: specs/ap/unit-review.md#R29
// spec: specs/ap/unit.md#R56
#[test]
fn r28_program_first_the_store_s_criteria_of_ready_unit_refuse_a_look_but_page_not_reviewed() {
    let mut f = F::new();
    // A contract page without an accepting review fails `page_not_reviewed` alone: no refusal.
    let revision = f.revisions[&k("unit", "u1")];
    let (v, _) = f.ok(&f.req("unit", "u1"));
    assert_eq!(v["verdict"], "accept", "{v}");
    let validates = f.bodies("validate", "ready_unit");
    assert_eq!(validates.len(), 1);
    let body = &validates[0];
    let start = &f.bodies("apply", "start_unit_review")[0];
    // The parameters `ap unit ready` applies, as the Lead, with the revision read.
    assert_eq!(
        body["parameters"],
        json!({"unit": oid("unit", "u1"), "intent": oid("intent", "widgets"),
            "page_digest": start["parameters"]["head"]})
    );
    assert_eq!(
        body["expected"],
        json!([{"id": oid("unit", "u1"), "revision": format!("r#{revision}")}])
    );
    let rid = start["request_id"]
        .as_str()
        .unwrap()
        .trim_end_matches("-start");
    assert_eq!(body["request_id"], json!(format!("{rid}-ready")));
    assert_eq!(
        (&body["role"], &body["agent"]),
        (&json!("lead"), &json!("lead"))
    );
    // Another criterion fails: the first in the store's order, every failed code but `page_not_reviewed`.
    f.ready_fails = vec!["deferred"];
    let e = refused_first(&mut f, "u1");
    assert_eq!(
        e,
        (
            "deferred".into(),
            "unit".into(),
            json!({"failed": ["deferred"]})
        )
    );
    f.ready_fails = vec!["intent_not_open_for_units", "deferred"];
    let e = refused_first(&mut f, "u1");
    assert_eq!(
        e,
        (
            "intent_not_open_for_units".into(),
            "unit".into(),
            json!({"failed": ["intent_not_open_for_units", "deferred"]})
        )
    );
    // `ap unit ready` refuses the same criterion first.
    assert_eq!(
        ready_of(&mut f, "u1").unwrap_err().0,
        "intent_not_open_for_units"
    );
    f.ready_fails = vec![];
    // A refusal of the validate itself is passed on (R5).
    f.ready_refused = Some("revision_conflict");
    let e = refused_first(&mut f, "u1");
    assert_eq!(
        (e.0.as_str(), e.1.as_str(), &e.2["code"]),
        ("revision_conflict", "ready", &json!("revision_conflict"))
    );
    f.ready_refused = None;
    // A unit that is not `draft` and a plan look validate no `ready_unit`.
    let before = f.bodies("validate", "ready_unit").len();
    f.page_unit("r1", "contract", true);
    f.modify("unit", "r1", json!({"state": "ready", "specs": []}));
    let (v, _) = f.ok(&f.req("unit", "r1"));
    assert_eq!(v["verdict"], "accept", "{v}");
    plan_fixture(&mut f);
    f.ok(&f.req("intent", "widgets"));
    assert_eq!(f.bodies("validate", "ready_unit").len(), before);
}

// spec: specs/ap/unit-review.md#R30
// spec: specs/ap/unit.md#R26
// spec: specs/ap/unit.md#R58
#[test]
fn r30_program_first_status_129_on_the_base_is_not_runnable_on_a_look_and_on_ready() {
    let mut f = F::new();
    let e = refused_look(
        &mut f,
        "u1",
        json!([{"check": "exit 129", "kind": "fails_on_base"}]),
    );
    assert_eq!(
        (
            code(&e),
            &e.detail["index"],
            &e.detail["status"],
            &e.detail["check"]
        ),
        (
            ("acceptance_not_runnable".into(), "acceptance".into()),
            &json!(1),
            &json!(129),
            &json!("exit 129")
        )
    );
    // 2 and 128 stay failures on the base.
    for status in [2, 128] {
        f.modify(
            "unit",
            "u1",
            json!({"acceptance": [{"check": format!("exit {status}"), "kind": "fails_on_base"}]}),
        );
        let (v, _) = f.ok(&f.req("unit", "u1"));
        assert_eq!(v["verdict"], "accept", "{status}");
    }
    // `ap unit ready` reads 129 alike, and 2 as a failure on the base.
    f.page_unit("p1", "plain", true);
    f.modify(
        "unit",
        "p1",
        json!({"acceptance": [{"check": "exit 129", "kind": "fails_on_base"}]}),
    );
    let e = ready_of(&mut f, "p1").unwrap_err();
    assert_eq!(
        (e.0.as_str(), e.1.as_str(), &e.2["status"]),
        ("acceptance_not_runnable", "acceptance", &json!(129))
    );
    f.modify(
        "unit",
        "p1",
        json!({"acceptance": [{"check": "exit 2", "kind": "fails_on_base"}]}),
    );
    assert_eq!(ready_of(&mut f, "p1").unwrap()["state"], "ready");
}

// spec: specs/ap/unit-review.md#R30
// spec: specs/ap/unit-review.md#R31
// spec: specs/ap/unit.md#R59
#[test]
fn r31_program_first_the_look_of_ap_unit_write_runs_what_it_ran_but_status_129() {
    let mut f = F::new();
    // A draft page without specs, of an intent without a design: the look under `dispatch` is made.
    f.modify("unit", "u1", json!({"specs": []}));
    f.modify("intent", "widgets", json!({"design": null}));
    f.ready_fails = vec!["deferred"];
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let r = json!({"request_id": format!("wr{n}"), "agent": "ap-write", "session": "p-u1", "unit": "u1"});
    let (v, _) = execute_as(&mut f, Some(STORE), &r, "dispatch").unwrap();
    assert_eq!(v["verdict"], "accept", "{v}");
    assert!(f.bodies("validate", "ready_unit").is_empty(), "no validate");
    assert_eq!(
        f.bodies("apply", "start_unit_review")[0]["role"],
        "dispatch"
    );
    // Status 129 on the base is not runnable for it too.
    f.modify(
        "unit",
        "u1",
        json!({"acceptance": [{"check": "exit 129", "kind": "fails_on_base"}]}),
    );
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    let r = json!({"request_id": format!("wr{n}"), "agent": "ap-write", "session": "p-u1", "unit": "u1"});
    let e = execute_as(&mut f, Some(STORE), &r, "dispatch").unwrap_err();
    assert_eq!(
        (e.code.as_str(), &e.detail["status"], e.after),
        ("acceptance_not_runnable", &json!(129), None)
    );
}

/// A key form of `ap unit review` on the scratch store: its words, then `--store`.
fn keyed(f: &mut F, words: &[&str]) -> Result<(Value, u8), Box<Refusal>> {
    let mut argv: Vec<OsString> = words.iter().map(OsString::from).collect();
    argv.extend(["--store", STORE].map(OsString::from));
    key_form(f, &argv)
}
fn keyed_ok(f: &mut F, words: &[&str]) -> Value {
    keyed(f, words)
        .unwrap_or_else(|e| panic!("refused: {e:?}"))
        .0
}
/// The section of earlier reports with these reviews, in this order.
fn earlier_section(reviews: &[&Value]) -> String {
    let lines: String = reviews
        .iter()
        .map(|v| {
            format!(
                "- {}: {}\n",
                v["review"].as_str().unwrap(),
                v["report"].as_str().unwrap()
            )
        })
        .collect();
    format!(
        "\n## Earlier reports (claims of earlier reviewers; check them, do not trust them)\n\n{lines}\nDigest: "
    )
}
fn earlier_section_again(reviews: &[&Value], reason: &str, cap: &str) -> String {
    let lines: String = reviews
        .iter()
        .map(|v| {
            format!(
                "- {}: {}\n",
                v["review"].as_str().unwrap(),
                v["report"].as_str().unwrap()
            )
        })
        .collect();
    format!(
        "\n## Earlier reports (claims of earlier reviewers; check them, do not trust them)\n\n{lines}\n## Again\n\n{reason}\n{cap}\n\nDigest: "
    )
}

// spec: specs/ap/unit-review.md#R32
#[test]
fn r32_key_form_resumes_the_newest_session_three_times_then_gives_earlier_reports() {
    let mut f = F::new();
    let me = ["u1", "--session", "lead-1"];
    // No review: a new session, with neither the repair frame nor earlier reports.
    f.answer("verdict", Some("repair"));
    let first = keyed_ok(&mut f, &me);
    f.answer("verdict", None);
    let start = f.bodies("apply", "start_unit_review")[0].clone();
    let rid = start["request_id"].as_str().unwrap();
    assert!(
        rid.starts_with("uk-") && rid.ends_with("-start") && rid.len() == 41,
        "{rid}"
    );
    assert_eq!(
        (&start["agent"], &start["session"]),
        (&json!("lead"), &json!("lead-1"))
    );
    let prompt = prompt_of(&f, &first);
    assert!(!prompt.contains(REPAIR_LOOK) && !prompt.contains("## Earlier reports"));
    let dir = f.dir().join("work").join(first["review"].as_str().unwrap());
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    // The newest closed review's session looks again, in the same directory, twice more.
    let second = keyed_ok(&mut f, &me);
    assert_eq!(second["session"], first["session"]);
    assert_eq!(f.seen("cwd").trim(), dir.to_str().unwrap());
    assert!(prompt_of(&f, &second).contains(&format!("\n{REPAIR_LOOK}\nDigest: ")));
    f.tick(5);
    f.amend("u1");
    let third = keyed_ok(&mut f, &me);
    assert_eq!(third["session"], first["session"]);
    // Its fourth look would be `resume_limit` (with `--again` past the 3-round cap): a new session
    // with the earlier reports instead.
    let me_again = [
        "u1",
        "--session",
        "lead-1",
        "--again",
        "re-review after amendment",
    ];
    f.tick(5);
    let d4 = f.restructure("u1");
    let fourth = keyed_ok(&mut f, &me_again);
    assert_ne!(fourth["session"], first["session"]);
    let prompt = prompt_of(&f, &fourth);
    assert!(!prompt.contains(REPAIR_LOOK));
    assert!(
        prompt.contains(&earlier_section_again(
            &[&first, &second, &third],
            "re-review after amendment",
            &format!("Past the cap: plan digest none -> {d4}")
        )),
        "{prompt}"
    );
    // That new session is then the newest: it is resumed.
    f.tick(5);
    let d5 = f.restructure("u1");
    let fifth = keyed_ok(&mut f, &me_again);
    assert_eq!(fifth["session"], fourth["session"]);
    // Two more sessions of three looks each: the earlier reports are the newest five.
    f.tick(5);
    let d6 = f.restructure("u1");
    let sixth = keyed_ok(&mut f, &me_again);
    assert_eq!(sixth["session"], fourth["session"]);
    f.tick(5);
    let d7 = f.restructure("u1");
    let seventh = keyed_ok(&mut f, &me_again);
    assert!(![&first["session"], &fourth["session"]].contains(&&seventh["session"]));
    assert!(prompt_of(&f, &seventh).contains(&earlier_section_again(
        &[&second, &third, &fourth, &fifth, &sixth],
        "re-review after amendment",
        &format!("Past the cap: plan digest {d6} -> {d7}")
    )));
    let _ = d5;
    // The answer's list is the list of R20, every look of the subject.
    assert_eq!(seventh["reviews"].as_array().unwrap().len(), 7);
}

// spec: specs/ap/unit-review.md#R32
#[test]
fn r32_key_form_gives_earlier_where_a_resume_would_be_refused() {
    let mut f = F::new();
    let me = ["u1", "--session", "lead-1"];
    f.answer("verdict", Some("repair"));
    let first = keyed_ok(&mut f, &me);
    f.answer("verdict", None);
    let report = first["report"].as_str().unwrap().to_owned();
    let path = format!("{report}.run.json");
    let kept = std::fs::read(&path).unwrap();
    // A record whose cwd is no working directory of a review of the unit (R8): earlier, not a refusal.
    let mut rec = record(&report);
    rec["cwd"] = json!(f.p("another-directory"));
    std::fs::write(&path, rec.to_string()).unwrap();
    f.tick(5);
    f.amend("u1");
    let v = keyed_ok(&mut f, &me);
    assert_ne!(v["session"], first["session"]);
    assert!(prompt_of(&f, &v).contains(&earlier_section(&[&first])));
    // The newest closed review is now that new look, its record unreadable: earlier again.
    std::fs::write(&path, &kept).unwrap();
    let newest = format!("{}.run.json", v["report"].as_str().unwrap());
    std::fs::write(&newest, "not JSON").unwrap();
    f.tick(5);
    f.amend("u1");
    let w = keyed_ok(&mut f, &me);
    assert!(![&first["session"], &v["session"]].contains(&&w["session"]));
    assert!(prompt_of(&f, &w).contains(&earlier_section(&[&first, &v])));
    // The record's account is no longer in the policy's accounts: a new session on the policy's.
    let policy: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("policy.json")).unwrap()).unwrap();
    let mut moved = policy.clone();
    moved["accounts"]["claude"] = json!([f.p("a2")]);
    moved["reviews"]["account"] = json!(f.p("a2"));
    std::fs::write(f.t.join("policy.json"), moved.to_string()).unwrap();
    let me_again = [
        "u1",
        "--session",
        "lead-1",
        "--again",
        "re-review after amendment",
    ];
    f.tick(5);
    let dx = f.restructure("u1");
    let x = keyed_ok(&mut f, &me_again);
    assert!(![&first["session"], &v["session"], &w["session"]].contains(&&x["session"]));
    assert_eq!(
        record(x["report"].as_str().unwrap())["account"],
        json!(f.p("a2"))
    );
    assert!(prompt_of(&f, &x).contains(&earlier_section_again(
        &[&first, &v, &w],
        "re-review after amendment",
        &format!("Past the cap: plan digest none -> {dx}")
    )));
    std::fs::write(f.t.join("policy.json"), policy.to_string()).unwrap();
    // A stage of the record whose unit still lives (`run_still_active` at admission): earlier.
    let rec = record(x["report"].as_str().unwrap());
    let unit = rec["unit"].as_str().unwrap().to_owned();
    f.alive.insert(unit.clone());
    f.tick(5);
    f.restructure("u1");
    let y = keyed_ok(&mut f, &me_again);
    assert_ne!(y["session"], x["session"]);
    f.alive.remove(&unit);
    // While a review of the unit runs, no resume: the call goes on as a look without `resume`
    // does, and is refused as the request form with the same `earlier` is.
    f.tick(5);
    f.amend("u1");
    f.restructure("u1");
    f.die_after = Some("close_run");
    let e = keyed(&mut f, &me_again).unwrap_err();
    assert_eq!(e.after, Some("start"));
    f.die_after = None;
    f.dead = false;
    let running = f
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let closed = y["reviews"].as_array().unwrap().iter();
    let reported: Vec<Value> = closed
        .filter(|r| r["status"] == "closed")
        .map(|r| r["review"].clone())
        .collect();
    assert_eq!(reported.len(), 5);
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!(reported[reported.len() - 5..]);
    r["again"] = json!("re-review after amendment");
    let want = f.refusal(&r);
    let e = keyed(&mut f, &me_again).unwrap_err();
    assert_eq!((code(&e), &e.after), (code(&want), &want.after));
    assert_ne!(code(&e).0, "resume_not_possible");
    let mut r = f.req("unit", "u1");
    r["finish"] = json!(running);
    f.ok(&r);
}

// spec: specs/ap/unit-review.md#R32
#[test]
fn r32_key_form_of_an_intent_and_the_refusals_of_the_request_form() {
    let mut f = F::new();
    f.env.retain(|(k, _)| k != "CLAUDE_CODE_SESSION_ID");
    let e = keyed(&mut f, &["u1"]).unwrap_err();
    assert_eq!(
        (code(&e), e.after, &e.unit, &e.reviews),
        (
            ("usage".into(), "session".into()),
            None,
            &None,
            &Value::Null
        )
    );
    for words in [
        &[][..],
        &["u1", "--intent", "widgets"],
        &["--intent"],
        &["u1", "u2"],
        &["u1", "--resume", "x"],
        &["u1", "--session", "a", "--session", "b"],
        &["u1", "--agent"],
    ] {
        let e = keyed(&mut f, words).unwrap_err();
        assert_eq!(code(&e), ("usage".into(), "args".into()), "{words:?}");
    }
    // The request form's refusals for the same members, before any call.
    let e = keyed(&mut f, &["u1", "--session", "a b"]).unwrap_err();
    let mut r = f.req("unit", "u1");
    r["session"] = json!("a b");
    assert_eq!(code(&e), code(&f.refusal(&r)));
    assert_eq!(code(&e), ("invalid_input".into(), "session".into()));
    let e = keyed(&mut f, &["u/1", "--session", "lead-1"]).unwrap_err();
    assert_eq!(code(&e), ("invalid_input".into(), "unit".into()));
    assert!(f.calls.is_empty(), "{:?}", f.calls);
    let e = keyed(&mut f, &["u9", "--session", "lead-1"]).unwrap_err();
    assert_eq!(
        (code(&e), e.unit.as_deref()),
        (("unknown_unit".into(), "unit".into()), Some("u9"))
    );
    // The session of the environment and the agent of `--agent`.
    f.env
        .push(("CLAUDE_CODE_SESSION_ID".into(), "lead-1".into()));
    keyed_ok(&mut f, &["--agent", "lead-b", "u1"]);
    let start = f.bodies("apply", "start_unit_review").pop().unwrap();
    assert_eq!(
        (&start["agent"], &start["session"]),
        (&json!("lead-b"), &json!("lead-1"))
    );
    // A plan: the same rule over the plan's reviews.
    let mut f = F::new();
    plan_fixture(&mut f);
    let me = ["--intent", "widgets", "--session", "lead-1"];
    let first = keyed_ok(&mut f, &me);
    assert_eq!(
        (&first["kind"], &first["intent"]),
        (&json!("plan"), &json!("widgets"))
    );
    let second = keyed_ok(&mut f, &me);
    assert_eq!(second["session"], first["session"]);
    assert!(prompt_of(&f, &second).contains(REPAIR_LOOK));
    let e = keyed(
        &mut f,
        &["--intent", "no-such-intent", "--session", "lead-1"],
    )
    .unwrap_err();
    assert_eq!(code(&e), ("unknown_intent".into(), "intent".into()));
}

// spec: specs/ap/unit-review.md#R32
#[test]
fn r32_key_form_of_the_command_reads_no_standard_input() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["unit", "review", "u1", "--store", "/invented/none"])
        .env_remove("ONT_ROLE")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // The pipe stays open and empty while the call runs: a read of it would never end.
    let stdin = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    let e: Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(
        (out.status.code(), &e["error"]["code"], &e["error"]["field"]),
        (Some(2), &json!("usage"), &json!("session"))
    );
    let help = String::from_utf8(
        Command::new(env!("CARGO_BIN_EXE_ap"))
            .args(["unit", "--help"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    assert!(
        help.contains(
            "ap unit review <key>|--intent <intent> [--store <path>] [--session <id>] [--agent <name>]"
        ),
        "{help}"
    );
    assert!(
        help.contains(
            "ap unit review <key>|--intent <intent> [--store <path>] [--session <id>] [--agent <name>] [--again <reason>]\n"
        ),
        "{help}"
    );
}

/// The files of the reviews directory's `prompts`.
fn prompts(f: &F) -> usize {
    std::fs::read_dir(f.dir().join("prompts"))
        .map(Iterator::count)
        .unwrap_or(0)
}
/// What a look refused by R33 must leave as it was: the validates and applies of `start_unit_review`,
/// the fetches of the clone and the prompt files.
fn spent(f: &F) -> (usize, usize, usize, usize) {
    let fetches = f.git.iter().filter(|a| a.iter().any(|w| w == "fetch"));
    (
        f.bodies("validate", "start_unit_review").len(),
        f.bodies("apply", "start_unit_review").len(),
        fetches.count(),
        prompts(f),
    )
}
fn already(e: &Refusal, review: &Value) {
    assert_eq!(
        (code(e), e.after, &e.unit),
        (
            ("already_reviewed".into(), "unit".into()),
            None,
            &Some("u1".to_owned())
        ),
        "{e:?}"
    );
    assert_eq!(
        (
            &e.detail["review"],
            &e.detail["report"],
            &e.detail["verdict"]
        ),
        (&review["review"], &review["report"], &review["verdict"]),
        "{e:?}"
    );
    assert!(e.detail["closed_at"].is_string(), "{e:?}");
}

// spec: specs/ap/unit-review.md#R33
#[test]
fn r33_a_look_at_a_digest_with_a_closed_review_is_refused_before_the_fetch() {
    let mut f = F::new();
    let first = first_look(&mut f, "accept");
    assert_eq!(first["verdict"], "accept");
    let before = spent(&f);
    let e = f.refusal(&f.req("unit", "u1"));
    already(&e, &first);
    assert_eq!(e.reviews.as_array().unwrap().len(), 1, "{e:?}");
    assert_eq!(spent(&f), before);
    // The key form is refused the same, and spends nothing either.
    let e = keyed(&mut f, &["u1", "--session", "lead-1"]).unwrap_err();
    already(&e, &first);
    assert_eq!(spent(&f), before);
    // A repair at a new digest: the next look is refused naming that repair, the newest.
    f.tick(5);
    f.amend("u1");
    let second = first_look(&mut f, "repair");
    assert_eq!(second["verdict"], "repair");
    let before = spent(&f);
    let e = f.refusal(&f.req("unit", "u1"));
    already(&e, &second);
    assert_eq!(e.reviews.as_array().unwrap().len(), 2, "{e:?}");
    assert_eq!(spent(&f), before);
    // A review abandoned at a new digest never counts: the next look runs.
    f.tick(5);
    f.amend("u1");
    let cut = cut_after_start(&mut f);
    let (v, _) = f.ok(&ending(&f, "abandon", &cut));
    assert_eq!(v["verdict"], "abandoned");
    let (third, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!(
        (status, &third["verdict"]),
        (0, &json!("accept")),
        "{third}"
    );
}

// spec: specs/ap/unit-review.md#R33
#[test]
fn r33_again_lets_the_look_run_and_is_written_after_the_frames() {
    const FRAME: &str = include_str!("../src/unit/frames/reviewer.md");
    let mut f = F::new();
    f.unit("dep", "plain", false);
    f.modify("unit", "dep", json!({"state": "merged"}));
    f.modify("unit", "u1", json!({"depends_on": [oid("unit", "dep")]}));
    first_look(&mut f, "accept");
    let reason = "the base moved under the page";
    let section = format!("\n## Again\n\n{reason}\n");
    // The prompt holds the section after the frame and before the dependencies and the digest.
    let holds = |f: &F, v: &Value| {
        let review = f.get("review", v["review"].as_str().unwrap());
        let bytes = std::fs::read(review["prompt"].as_str().unwrap()).unwrap();
        assert_eq!(review["prompt_sha256"], json!(sha(&bytes)));
        let prompt = String::from_utf8(bytes).unwrap();
        let at = prompt.find(&section).unwrap_or_else(|| panic!("{prompt}"));
        let frame = prompt.find(FRAME).unwrap();
        let deps = prompt.find("\n## Pages of the dependencies\n").unwrap();
        let digest = prompt.rfind("\nDigest: ").unwrap();
        assert!(frame < at && at < deps && deps < digest, "{prompt}");
        assert_eq!(at + section.len(), deps, "{prompt}");
        prompt
    };
    let mut r = f.req("unit", "u1");
    r["again"] = json!(reason);
    let (v, status) = f.ok(&r);
    assert_eq!((status, &v["verdict"]), (0, &json!("accept")), "{v}");
    holds(&f, &v);
    // The key form's `--again` stands for the member; it resumes as R32 chooses.
    let v = keyed_ok(&mut f, &["u1", "--session", "lead-1", "--again", reason]);
    assert_eq!(v["verdict"], "accept", "{v}");
    let prompt = holds(&f, &v);
    assert!(prompt.contains(REPAIR_LOOK), "{prompt}");
    // `again` of the wrong form, or beside `abandon` or `finish`, before any call.
    let before = f.calls.len();
    for bad in [
        json!(""),
        json!("x".repeat(601)),
        json!("a\nb"),
        json!("a\rb"),
        json!(42),
    ] {
        let mut r = f.req("unit", "u1");
        r["again"] = bad.clone();
        let e = f.refusal(&r);
        assert_eq!(code(&e), ("invalid_input".into(), "again".into()), "{bad}");
    }
    let mut r = f.req("unit", "u1");
    r["again"] = json!("x".repeat(601));
    assert_eq!(f.refusal(&r).detail, json!({"bytes": 601, "limit": 600}));
    for which in ["abandon", "finish"] {
        let mut r = ending(&f, which, "no-such-review");
        r["again"] = json!(reason);
        assert_eq!(
            code(&f.refusal(&r)),
            ("invalid_input".into(), "again".into()),
            "{which}"
        );
    }
    assert_eq!(f.calls.len(), before, "refused before any call");
    let e = keyed(
        &mut f,
        &["u1", "--session", "lead-1", "--again", "x", "--again", "y"],
    )
    .unwrap_err();
    assert_eq!(code(&e), ("usage".into(), "args".into()));
}

// spec: specs/ap/unit-review.md#R34
#[test]
fn r34_hard_three_round_review_cap_for_pages_and_plans_with_again_override() {
    assert_eq!(ap::unit::page_review::MAX_REVIEW_ROUNDS, 3);

    // 1. Page reviews: 3 closed accept/repair reviews allowed (abandoned does not count),
    // 4th without `--again` refused `review_round_cap` before fetch/prompt/start,
    // 4th WITH `--again <reason>` succeeds and records `## Again`.
    let mut f = F::new();
    let r1 = first_look(&mut f, "repair");
    assert_eq!(r1["verdict"], "repair");
    f.tick(5);
    f.amend("u1");
    let r2 = first_look(&mut f, "repair");
    assert_eq!(r2["verdict"], "repair");
    // An abandoned review does NOT count toward the 3-round cap.
    f.tick(5);
    f.amend("u1");
    let cut = cut_after_start(&mut f);
    let (ab, _) = f.ok(&ending(&f, "abandon", &cut));
    assert_eq!(ab["verdict"], "abandoned");
    // 3rd closed accept/repair review still allowed.
    let r3 = first_look(&mut f, "accept");
    assert_eq!(r3["verdict"], "accept");
    // Amend to a new digest so `already_reviewed` does not fire; 4th review hits `review_round_cap`.
    f.tick(5);
    f.amend("u1");
    let d4 = f.restructure("u1");
    let before = spent(&f);
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after, &e.unit, &e.detail),
        (
            ("review_round_cap".into(), "unit".into()),
            None,
            &Some("u1".to_owned()),
            &json!({"closed": 3, "limit": 3, "missing": ["again"]})
        )
    );
    assert_eq!(
        spent(&f),
        before,
        "no fetch, prompt or start on cap refusal"
    );
    // Key form without `--again` is also refused `review_round_cap`.
    let e = keyed(&mut f, &["u1", "--session", "lead-1"]).unwrap_err();
    assert_eq!(code(&e), ("review_round_cap".into(), "unit".into()));
    assert_eq!(spent(&f), before);
    // Key form WITH `--again <reason>` and changed `plan_digest` overrides the cap and writes `## Again`.
    let r4 = keyed_ok(
        &mut f,
        &[
            "u1",
            "--session",
            "lead-1",
            "--again",
            "Lead approved extra round after architecture pivot",
        ],
    );
    assert_eq!(r4["verdict"], "accept");
    assert!(
        prompt_of(&f, &r4).contains(&format!(
            "## Again\n\nLead approved extra round after architecture pivot\nPast the cap: plan digest none -> {d4}\n"
        ))
    );

    // 2. Plan looks (intent subject): accepts do not count; 3 closed repairs since the newest accept refuse a
    // new look `review_round_cap` (field `intent`), and `again` passes only by naming a request of the user
    // said after the newest repair (a changed digest alone does not).
    let mut pf = F::new();
    plan_fixture(&mut pf);
    let me = ["--intent", "widgets", "--session", "lead-1"];
    for _ in 0..3 {
        let v = keyed_ok(&mut pf, &me);
        assert_eq!(
            (&v["kind"], &v["verdict"]),
            (&json!("plan"), &json!("accept"))
        );
        pf.tick(5);
    }
    let plan_review = |pf: &mut F, key: &str, verdict: &str, closed: &str| {
        pf.put(
            "review",
            key,
            json!({"kind": "plan", "intent": oid("intent", "widgets"), "status": "closed",
                "verdict": verdict, "head": "1".repeat(64), "started_at": closed, "closed_at": closed}),
        );
    };
    for (n, at) in [
        "2030-01-01T01:00:00Z",
        "2030-01-01T02:00:00Z",
        "2030-01-01T03:00:00Z",
    ]
    .iter()
    .enumerate()
    {
        plan_review(&mut pf, &format!("plan-repair-{n}"), "repair", at);
    }
    // A revoked look keeps its verdict and still counts.
    pf.put(
        "review",
        "plan-repair-0",
        json!({"kind": "plan", "intent": oid("intent", "widgets"), "status": "revoked",
            "verdict": "repair", "head": "1".repeat(64), "started_at": "2030-01-01T01:00:00Z",
            "closed_at": "2030-01-01T01:00:00Z"}),
    );
    let before = spent(&pf);
    let e = keyed(&mut pf, &me).unwrap_err();
    assert_eq!(
        (code(&e), e.after, &e.intent, &e.detail),
        (
            ("review_round_cap".into(), "intent".into()),
            None,
            &Some("widgets".to_owned()),
            &json!({"repairs": 3, "limit": 3, "newest": "2030-01-01T03:00:00Z"})
        )
    );
    assert_eq!(spent(&pf), before);
    // A reason that names no word of the user said after the newest repair is refused `again`.
    let word = |said: &str, route: Value| {
        let mut w = json!({"words": "Look at the plan once more.", "kind": "order", "status": "current",
            "said_at": said});
        w.as_object_mut()
            .unwrap()
            .extend(route.as_object().unwrap().clone());
        w
    };
    let routed = json!({"route": "intent", "intent": oid("intent", "widgets")});
    pf.put(
        "request",
        "rq-old",
        word("2030-01-01T02:30:00Z", routed.clone()),
    );
    pf.put(
        "request",
        "rq-elsewhere",
        word(
            "2030-01-01T04:00:00Z",
            json!({"route": "subject", "subject": oid("intent", "other")}),
        ),
    );
    pf.put(
        "request",
        "rq-new",
        word(
            "2030-01-01T04:00:00Z",
            json!({"route": "subject", "subject": oid("intent", "widgets")}),
        ),
    );
    for (key, why) in [
        ("rq-old", "said_before_the_newest_repair"),
        ("rq-elsewhere", "not_routed_here"),
    ] {
        let again = [&me[..], &["--again", key]].concat();
        let e = keyed(&mut pf, &again).unwrap_err();
        assert_eq!(code(&e), ("review_round_cap".into(), "again".into()));
        assert_eq!(e.detail["again"], why, "{key}");
        assert_eq!(spent(&pf), before);
    }
    let again = [
        &me[..],
        &["--again", "rq-new: the user asked for one more look"],
    ]
    .concat();
    let p4 = keyed_ok(&mut pf, &again);
    assert_eq!(p4["kind"], "plan");
    assert!(prompt_of(&pf, &p4).contains("## Again\n\nrq-new: the user asked for one more look\n"));
    // A newer accepting look starts the count again: no cap without `again`.
    pf.tick(5);
    plan_review(
        &mut pf,
        "plan-accept-late",
        "accept",
        "2031-01-01T00:00:00Z",
    );
    let v = keyed_ok(&mut pf, &me);
    assert_eq!(v["kind"], "plan");
}

// spec: specs/ap/unit-review.md#R34
#[test]
fn r34_plan_look_delegated_decision_passes_cap_and_queues_question_idempotently() {
    use sha2::{Digest, Sha256};
    let mut pf = F::new();
    plan_fixture(&mut pf);
    let me = ["--intent", "widgets", "--session", "lead-1"];
    for (n, at) in [
        "2030-01-01T01:00:00Z",
        "2030-01-01T02:00:00Z",
        "2030-01-01T03:00:00Z",
    ]
    .iter()
    .enumerate()
    {
        pf.put(
            "review",
            &format!("plan-repair-{n}"),
            json!({"kind": "plan", "intent": oid("intent", "widgets"), "status": "closed",
                "verdict": "repair", "head": "1".repeat(64), "started_at": at, "closed_at": at}),
        );
    }
    pf.put(
        "request",
        "rq-del-ok",
        json!({"words": "Delegated to design lead", "kind": "delegation", "status": "current",
            "words_verified": true, "route": "intent", "intent": oid("intent", "widgets")}),
    );
    pf.put(
        "request",
        "rq-del-stale",
        json!({"words": "Old delegation", "kind": "delegation", "status": "superseded",
            "words_verified": true, "route": "intent", "intent": oid("intent", "widgets")}),
    );
    pf.put(
        "decision",
        "dec-plan-bad-basis",
        json!({"kind": "approval_with_reason", "basis": "review-cap owner/repo#12",
            "intent": oid("intent", "widgets"), "at": "2030-01-01T04:00:00Z",
            "request": oid("request", "rq-del-ok")}),
    );
    pf.put(
        "decision",
        "dec-plan-old",
        json!({"kind": "approval_with_reason", "basis": "review-cap intent:widgets",
            "intent": oid("intent", "widgets"), "at": "2030-01-01T03:00:00Z",
            "request": oid("request", "rq-del-ok")}),
    );
    pf.put(
        "decision",
        "dec-plan-stale-del",
        json!({"kind": "approval_with_reason", "basis": "review-cap intent:widgets",
            "intent": oid("intent", "widgets"), "at": "2030-01-01T04:00:00Z",
            "request": oid("request", "rq-del-stale")}),
    );
    pf.put(
        "decision",
        "dec-plan-other",
        json!({"kind": "approval_with_reason", "basis": "review-cap intent:widgets",
            "intent": oid("intent", "other"), "at": "2030-01-01T04:00:00Z",
            "request": oid("request", "rq-del-ok")}),
    );
    pf.put(
        "decision",
        "dec-plan-ok",
        json!({"kind": "approval_with_reason", "basis": "review-cap intent:widgets\none more look",
            "intent": oid("intent", "widgets"), "at": "2030-01-01T04:00:00Z",
            "request": oid("request", "rq-del-ok")}),
    );

    let before = spent(&pf);
    for (dec, why) in [
        ("dec-plan-bad-basis", "not_a_delegated_decision"),
        ("dec-plan-old", "decided_before_the_newest_repair"),
        ("dec-plan-stale-del", "delegation_not_current"),
        ("dec-plan-other", "not_routed_here"),
    ] {
        let again = [&me[..], &["--again", dec]].concat();
        let e = keyed(&mut pf, &again).unwrap_err();
        assert_eq!(code(&e), ("review_round_cap".into(), "again".into()));
        assert_eq!(e.detail["again"], why, "{dec}");
        assert_eq!(spent(&pf), before);
    }
    assert!(pf.bodies("apply", "ask_question").is_empty());

    // Passing delegated decision queues ask_question BEFORE start_unit_review.
    let again = [
        &me[..],
        &["--again", "dec-plan-ok: delegate allowed one more look"],
    ]
    .concat();
    let p = keyed_ok(&mut pf, &again);
    assert_eq!(p["kind"], "plan");
    let q_hash = format!("{:x}", Sha256::digest(b"dec-plan-ok"));
    let q_key = format!("q-cap-{}", &q_hash[..32]);
    let qs = pf.bodies("apply", "ask_question");
    assert_eq!(qs.len(), 1);
    assert_eq!(qs[0]["parameters"]["question"], oid("question", &q_key));
    assert_eq!(qs[0]["parameters"]["intent"], oid("intent", "widgets"));
    assert_eq!(qs[0]["parameters"]["from"], "ap-unit-review");
    assert_eq!(qs[0]["parameters"]["to"], "user");
    assert_eq!(qs[0]["parameters"]["class"], "decision");
    assert_eq!(
        qs[0]["parameters"]["text"],
        "Delegate decision dec-plan-ok passed the repair cap of intent:widgets after 3 repairs; confirm or revoke."
    );
    assert_eq!(qs[0]["parameters"]["default_answer"], "confirm");
    assert_eq!(
        qs[0]["parameters"]["readback"],
        "ont get decision dec-plan-ok"
    );
    assert_eq!(qs[0]["parameters"]["undo"], "revoke review dec-plan-ok");
    assert!(
        qs[0]["request_id"]
            .as_str()
            .is_some_and(|id| id.ends_with("-q-cap"))
    );

    // Ordering check: ask_question call occurred before start_unit_review apply.
    let applies: Vec<&str> = pf
        .calls
        .iter()
        .filter(|(p, a, _)| p == "ont" && a.starts_with(&["action".into(), "apply".into()]))
        .map(|(_, _, b)| b["action_type"].as_str().unwrap())
        .collect();
    let ask_pos = applies.iter().position(|a| *a == "ask_question").unwrap();
    let start_pos = applies
        .iter()
        .position(|a| *a == "start_unit_review")
        .unwrap();
    assert!(ask_pos < start_pos, "{applies:?}");

    // Second pass with the same decision hits `question_exists` and still succeeds idempotently.
    pf.tick(5);
    let p2 = keyed_ok(&mut pf, &again);
    assert_eq!(p2["kind"], "plan");
    assert_eq!(pf.bodies("apply", "ask_question").len(), 2);

    // When `start_unit_review` is refused at validate (duplicate_running_review), no ask_question is applied.
    pf.put(
        "review",
        "plan-running",
        json!({"kind": "plan", "intent": oid("intent", "widgets"), "status": "running",
            "head": p2["digest"], "started_at": "2030-01-01T05:00:00Z"}),
    );
    let asks_before = pf.bodies("apply", "ask_question").len();
    let e = keyed(&mut pf, &again).unwrap_err();
    assert_eq!(
        code(&e),
        ("duplicate_running_review".into(), "start".into())
    );
    assert_eq!(pf.bodies("apply", "ask_question").len(), asks_before);
}

// spec: specs/ap/unit-review.md#R35
#[test]
fn r35_start_writes_runtime_family_and_writer_author_and_close_run_writes_duration() {
    // 1. Page look without writer records: settled runtime "claude" (absent in policy),
    //    family "anthropic", author_run/author_family absent.
    let mut f = F::new();
    f.ok(&f.req("unit", "u1"));
    let p = &f.bodies("apply", "start_unit_review")[0]["parameters"];
    assert_eq!(p["runtime"], "claude");
    assert_eq!(p["family"], "anthropic");
    assert!(p.get("author_run").is_none(), "{p}");
    assert!(p.get("author_family").is_none(), "{p}");

    // 2. Page look with writer records under `writer.directory`: picks last numeric launch with a
    //    `run_object.key` (skipping a newer record whose `run_object.key` is null).
    let mut f = F::new();
    let pages = f.t.join("pages");
    let u_pages = pages.join("u1");
    std::fs::create_dir_all(&u_pages).unwrap();
    let mut pol: Value =
        serde_json::from_slice(&std::fs::read(f.t.join("policy.json")).unwrap()).unwrap();
    pol["writer"] = json!({"directory": pages});
    std::fs::write(f.t.join("policy.json"), pol.to_string()).unwrap();
    std::fs::write(
        u_pages.join("1.amend.json.run.json"),
        json!({"model": "opus", "run_object": {"key": "run-w1"}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        u_pages.join("2.amend.json.run.json"),
        json!({"model": "gpt-6.2-sol", "run_object": {"key": "run-w2"}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        u_pages.join("10.amend.json.run.json"),
        json!({"model": "gemini-4-neon-high", "run_object": {"key": null}}).to_string(),
    )
    .unwrap();
    f.ok(&f.req("unit", "u1"));
    let p = &f.bodies("apply", "start_unit_review")[0]["parameters"];
    assert_eq!(p["runtime"], "claude");
    assert_eq!(p["family"], "anthropic");
    assert_eq!(p["author_run"], oid("run", "run-w2"));
    assert_eq!(p["author_family"], "openai");

    // 3. Plan look carries runtime and family, never author_run/author_family.
    let mut pf = F::new();
    plan_fixture(&mut pf);
    pf.ok(&pf.req("intent", "widgets"));
    let p = &pf.bodies("apply", "start_unit_review")[0]["parameters"];
    assert_eq!(p["runtime"], "claude");
    assert_eq!(p["family"], "anthropic");
    assert!(p.get("author_run").is_none(), "{p}");
    assert!(p.get("author_family").is_none(), "{p}");

    // 4. R17 `close_run` writes `duration_seconds` from record start/end (or wall clock if end is null).
    let mut f = F::new();
    f.die_after = Some("start_run");
    let _ = f.refusal(&f.req("unit", "u1"));
    (f.dead, f.die_after) = (false, None);
    let key = f.reviews_of("unit", "u1").pop().unwrap().0;
    let rec_path = f.dir().join(format!("{key}.md.run.json"));
    let mut rec: Value = serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
    // F::wall() is EPOCH (2026-11-18T00:00:00Z) + f.clock; advance clock and set start before it.
    f.tick(240);
    rec["start"] = json!("2026-11-18T00:01:00Z");
    rec["end"] = Value::Null;
    rec["state"] = json!("running");
    std::fs::write(&rec_path, rec.to_string()).unwrap();
    let rec_read: Value = serde_json::from_slice(&std::fs::read(&rec_path).unwrap()).unwrap();
    let wall_secs = EPOCH + f.clock;
    let expected = wall_secs
        .saturating_sub(ap::run::parse_rfc3339(rec_read["start"].as_str().unwrap()).unwrap());
    let (v, _) = f.ok(&ending(&f, "abandon", &key));
    assert_eq!(v["run_closed"], "applied");
    let close = f.bodies("apply", "close_run").pop().unwrap();
    assert_eq!(close["parameters"]["duration_seconds"], json!(expected));
}

fn enable_pc(f: &F, stages: bool) {
    let path = f.t.join("policy.json");
    let mut pol: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let mut pc = json!({"ssh": "u@pc-1", "work": f.p("pccheck"), "busy_load": 1.0});
    if stages {
        pc["stages"] = json!({"ssh": "stage@pc-1", "work": f.p("pcwork")});
    }
    pol["hosts"] = json!({"pc": pc});
    std::fs::write(path, pol.to_string()).unwrap();
}

// spec: specs/ap/unit-review.md#R36
#[test]
fn pc_fresh_claude_page_look_with_repo_asks_for_pc_with_verifier_and_keeps_origin() {
    let mut f = F::new();
    enable_pc(&f, true);
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!(
        (status, &v["verdict"], &v["host"], &v["host_reason"]),
        (0, &json!("accept"), &json!("pc"), &Value::Null),
        "{v}"
    );
    let key = v["review"].as_str().unwrap();
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(
        (&rec["host"], &rec["host_reason"], &rec["account"]),
        (&json!("pc"), &Value::Null, &json!("pc-stage"))
    );
    // The store's review object keeps no host / host_reason; start_run gets verifier and host pc.
    let review = f.get("review", key);
    assert!(review.get("host").is_none() && review.get("host_reason").is_none());
    let start_run = &f.bodies("apply", "start_run")[0]["parameters"];
    assert_eq!(
        (&start_run["role"], &start_run["host"], &start_run["uses"]),
        (
            &json!("verifier"),
            &oid("host", "pc"),
            &oid("account", "pc-stage")
        )
    );
    // The copy stays a top-level worktree with a commit and its GitHub origin before remove_tree.
    assert_eq!(f.cwd_git.len(), 1);
    let (cwd, top, head, origin) = &f.cwd_git[0];
    assert_eq!(cwd, top);
    assert!(!head.is_empty());
    assert_eq!(
        ap::check::github(origin),
        Some("invented/widgets".to_owned()),
        "{origin}"
    );
    assert!(
        f.git.iter().any(|a| a.ends_with(&[
            "remote".to_owned(),
            "add".to_owned(),
            "origin".to_owned(),
            "https://github.com/invented/widgets.git".to_owned()
        ])),
        "{:?}",
        f.git
    );
    assert!(!f.dir().join("work").join(key).exists());
}

// spec: specs/ap/unit-review.md#R36
#[test]
fn pc_resumed_plan_and_no_repo_looks_do_not_ask_for_pc() {
    // 1. Resumed look stays local and does not ask for PC.
    let mut f = F::new();
    f.answer("verdict", Some("repair"));
    let first = f.ok(&f.req("unit", "u1")).0;
    f.answer("verdict", None);
    f.tick(5);
    f.amend("u1");
    enable_pc(&f, true);
    let (res, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(status, 0);
    assert!(res.get("host").is_none() && res.get("host_reason").is_none());
    assert!(f.tailscale_calls.is_empty());
    let rec = record(res["report"].as_str().unwrap());
    assert!(rec.get("host").is_none());
    let last_run = f.bodies("apply", "start_run").pop().unwrap();
    assert_eq!(last_run["parameters"]["role"], "reviewer");

    // 2. Plan look of two repositories (their clones in read_only) does not ask for PC.
    let mut pf = F::new();
    plan_fixture(&mut pf);
    second_repository(&mut pf);
    enable_pc(&pf, true);
    let (plan_v, status) = pf.ok(&pf.req("intent", "widgets"));
    assert_eq!(status, 0);
    assert!(plan_v.get("host").is_none() && pf.tailscale_calls.is_empty());
    assert!(
        record(plan_v["report"].as_str().unwrap())
            .get("host")
            .is_none()
    );
    assert_eq!(
        f_last_run_role(&pf),
        "reviewer",
        "plan look stays under reviewer"
    );

    // 3. Page look of a unit without a repository (cwd an empty directory) stays local.
    let mut nf = F::new();
    nf.page_unit("u2", "contract", false);
    enable_pc(&nf, true);
    let (no_repo, status) = nf.ok(&nf.req("unit", "u2"));
    assert_eq!(status, 0);
    assert!(no_repo.get("host").is_none() && nf.tailscale_calls.is_empty());
    assert!(
        record(no_repo["report"].as_str().unwrap())
            .get("host")
            .is_none()
    );
    assert_eq!(f_last_run_role(&nf), "reviewer");
}

/// A second repository `invented/gadgets` in the policy's `repositories`, its clone made as `clone` is, named
/// by the plan's unit `b`: the plan of `plan_fixture` then names two repositories.
fn second_repository(f: &mut F) {
    git(
        &f.t,
        &[
            "clone",
            "--quiet",
            f.t.join("origin").to_str().unwrap(),
            "clone2",
        ],
    );
    let path = f.t.join("policy.json");
    let mut pol: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    pol["repositories"]["invented/gadgets"] = json!({"clone": f.p("clone2")});
    std::fs::write(path, pol.to_string()).unwrap();
    f.modify("unit", "b", json!({"repository": "invented/gadgets"}));
}

// spec: specs/ap/unit-review.md#R36
#[test]
fn pc_fresh_plan_look_of_one_repository_asks_for_pc_in_a_copy_of_its_clone() {
    let mut f = F::new();
    plan_fixture(&mut f);
    enable_pc(&f, true);
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!(
        (status, &v["kind"], &v["host"], &v["host_reason"]),
        (0, &json!("plan"), &json!("pc"), &Value::Null),
        "{v}"
    );
    let key = v["review"].as_str().unwrap();
    let rec = record(v["report"].as_str().unwrap());
    assert_eq!(
        (&rec["host"], &rec["host_reason"], &rec["account"]),
        (&json!("pc"), &Value::Null, &json!("pc-stage"))
    );
    // The clone is the working directory, not a path read beside it.
    assert!(rec["limits"].get("read_only").is_none(), "{rec}");
    let start_run = &f.bodies("apply", "start_run")[0]["parameters"];
    assert_eq!(
        (&start_run["role"], &start_run["host"]),
        (&json!("verifier"), &oid("host", "pc"))
    );
    // A plan look stores no base; the store's review keeps no host.
    let start = &f.bodies("apply", "start_unit_review")[0];
    assert!(start["parameters"].get("base").is_none(), "{start}");
    let review = f.get("review", key);
    assert!(review.get("host").is_none() && review.get("host_reason").is_none());
    // The text names the working directory at the fetched commit.
    let commit = git(&f.t.join("clone"), &["rev-parse", "origin/main"]);
    let prompt = std::fs::read_to_string(review["prompt"].as_str().unwrap()).unwrap();
    let line =
        format!("- invented/widgets: the working directory (cwd), origin/main at {commit}\n");
    assert!(prompt.contains(&line), "{prompt}");
    // The copy is a top-level worktree at that commit with its GitHub origin.
    assert_eq!(f.cwd_git.len(), 1);
    let (cwd, top, head, origin) = &f.cwd_git[0];
    assert_eq!((cwd, head), (top, &commit));
    assert_eq!(
        ap::check::github(origin),
        Some("invented/widgets".to_owned()),
        "{origin}"
    );
    assert!(!f.dir().join("work").join(key).exists());
}

// spec: specs/ap/unit-review.md#R36
#[test]
fn pc_fresh_plan_look_of_two_repositories_does_not_ask_for_pc() {
    let mut f = F::new();
    plan_fixture(&mut f);
    second_repository(&mut f);
    enable_pc(&f, true);
    let (v, status) = f.ok(&f.req("intent", "widgets"));
    assert_eq!((status, &v["kind"]), (0, &json!("plan")), "{v}");
    assert!(
        v.get("host").is_none() && f.tailscale_calls.is_empty(),
        "{v}"
    );
    let rec = record(v["report"].as_str().unwrap());
    assert!(rec.get("host").is_none(), "{rec}");
    assert_eq!(
        rec["limits"]["read_only"],
        json!([f.p("clone2"), f.p("clone")]),
        "{rec}"
    );
    assert_eq!(f_last_run_role(&f), "reviewer");
    let review = f.get("review", v["review"].as_str().unwrap());
    let prompt = std::fs::read_to_string(review["prompt"].as_str().unwrap()).unwrap();
    for (name, clone) in [("gadgets", "clone2"), ("widgets", "clone")] {
        let line = format!("- invented/{name}: clone {}, origin/main at ", f.p(clone));
        assert!(prompt.contains(&line), "{prompt}");
    }
    assert!(f.cwd_git.is_empty());
}

fn f_last_run_role(f: &F) -> String {
    f.bodies("apply", "start_run").pop().unwrap()["parameters"]["role"]
        .as_str()
        .unwrap()
        .to_owned()
}

// spec: specs/ap/unit-review.md#R36
#[test]
fn pc_placement_fallbacks_keep_verifier_and_host_reason_in_record_and_answer() {
    for (label, setup, expected_reason) in [
        (
            "ping_refused",
            Box::new(|f: &mut F| f.pc_ping_refused = true) as Box<dyn FnOnce(&mut F)>,
            "pc_unreachable",
        ),
        (
            "busy_load",
            Box::new(|f: &mut F| f.pc_load = "9.50".into()),
            "pc_busy",
        ),
        (
            "memory_low",
            Box::new(|f: &mut F| f.pc_mem_kb = "1024".into()),
            "pc_memory_low",
        ),
    ] {
        let mut f = F::new();
        enable_pc(&f, true);
        setup(&mut f);
        let (v, status) = f.ok(&f.req("unit", "u1"));
        assert_eq!(
            (status, &v["verdict"], &v["host"], &v["host_reason"]),
            (
                0,
                &json!("accept"),
                &json!("local"),
                &json!(expected_reason)
            ),
            "{label}: {v}"
        );
        let rec = record(v["report"].as_str().unwrap());
        assert_eq!(
            (&rec["host"], &rec["host_reason"]),
            (&json!("local"), &json!(expected_reason)),
            "{label}"
        );
        // R62 / fallback launch runs locally under ONT_ROLE=verifier.
        assert_eq!(f_last_run_role(&f), "verifier", "{label}");
        assert!(
            f.launch_envs
                .last()
                .unwrap()
                .iter()
                .any(|(k, v)| k == "ONT_ROLE" && v == "verifier"),
            "{label}: {:?}",
            f.launch_envs
        );
    }
}

// spec: specs/ap/unit-review.md#R36
#[test]
fn pc_free_gates_runtime_read_only_size_and_unreadable_policy_without_refusal() {
    // 1. Direct pc::free checks.
    let mut f = F::new();
    let small_file = f.t.join("small.md");
    let big_file = f.t.join("big.md");
    std::fs::write(&small_file, "ok").unwrap();
    std::fs::write(&big_file, vec![b'x'; (1 << 20) + 1]).unwrap();
    let small = vec![small_file.to_string_lossy().into_owned()];
    let big = vec![big_file.to_string_lossy().into_owned()];
    let dir = vec![f.t.to_string_lossy().into_owned()];

    // No hosts in policy -> false.
    assert!(!ap::unit::pc::free(
        &f,
        &json!({"role": "reviewer"}),
        &small
    ));
    // hosts.pc without stages -> false.
    enable_pc(&f, false);
    assert!(!ap::unit::pc::free(
        &f,
        &json!({"role": "reviewer"}),
        &small
    ));
    // hosts.pc.stages present: claude / null with regular <= 1 MiB file -> true.
    enable_pc(&f, true);
    assert!(ap::unit::pc::free(&f, &json!({"role": "reviewer"}), &small));
    assert!(ap::unit::pc::free(
        &f,
        &json!({"role": "reviewer", "runtime": "claude"}),
        &small
    ));
    // `agy` and `codex` reviewers ask as Claude's do (`specs/ap/run.md` R79).
    for runtime in ["agy", "codex"] {
        assert!(ap::unit::pc::free(
            &f,
            &json!({"role": "reviewer", "runtime": runtime}),
            &small
        ));
    }
    assert!(!ap::unit::pc::free(
        &f,
        &json!({"role": "reviewer", "resume": {"record": "/x"}}),
        &small
    ));
    assert!(!ap::unit::pc::free(&f, &json!({"role": "reviewer"}), &big));
    assert!(!ap::unit::pc::free(&f, &json!({"role": "reviewer"}), &dir));

    // 2. Malformed hosts in policy -> do not ask, never refuse the look.
    let path = f.t.join("policy.json");
    let mut pol: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    pol["hosts"] = json!({"pc": "malformed"});
    std::fs::write(&path, pol.to_string()).unwrap();
    assert!(!ap::unit::pc::free(
        &f,
        &json!({"role": "reviewer"}),
        &small
    ));
    let (v, status) = f.ok(&f.req("unit", "u1"));
    assert_eq!(status, 0);
    assert!(v.get("host").is_none() && f.tailscale_calls.is_empty());
    assert_eq!(f_last_run_role(&f), "reviewer");
}

// spec: specs/ap/unit-run.md#R45
#[test]
fn pc_free_asks_what_the_admission_of_ap_run_accepts() {
    let f = F::new();
    enable_pc(&f, true);
    let small_file = f.t.join("small.md");
    std::fs::write(&small_file, "ok").unwrap();
    let small = vec![small_file.to_string_lossy().into_owned()];
    let asks = |req: Value| ap::unit::pc::free(&f, &req, &small);
    for role in ["reviewer", "writer"] {
        assert!(asks(json!({"role": role})), "{role}");
        assert!(asks(json!({"role": role, "runtime": null})), "{role}");
        assert!(asks(json!({"role": role, "runtime": "claude"})), "{role}");
    }
    for role in ["implementer", "fixer"] {
        assert!(!asks(json!({"role": role, "runtime": "claude"})), "{role}");
    }
    assert!(!asks(json!({})));
    assert!(!asks(json!({"role": "reviewer", "mcp_config": "/x"})));
    assert!(!asks(json!({"role": "reviewer", "expect": {"file": "/x"}})));
    // `agy` and `codex` reviewers and writers ask too, their implementers and fixers never (R79).
    for runtime in ["agy", "codex"] {
        for role in ["reviewer", "writer"] {
            assert!(
                asks(json!({"role": role, "runtime": runtime})),
                "{runtime} {role}"
            );
        }
        for role in ["implementer", "fixer"] {
            assert!(
                !asks(json!({"role": role, "runtime": runtime})),
                "{runtime} {role}"
            );
        }
    }
    assert!(!asks(
        json!({"role": "writer", "runtime": "agy", "resume": {"record": "/x"}})
    ));
    assert!(!asks(
        json!({"role": "reviewer", "runtime": "codex", "mcp_config": "/x"})
    ));
    assert!(!asks(json!({"role": "reviewer", "runtime": "other"})));
}

// spec: specs/ap/unit-review.md#R36
#[test]
fn pc_earlier_report_size_and_cut_finish_and_agy_page_look() {
    // 1. Fresh Claude page look with a small earlier report asks for PC; one over 1 MiB stays local.
    let mut f = F::new();
    let first = first_look(&mut f, "repair");
    let first_key = first["review"].as_str().unwrap().to_owned();
    let report = first["report"].as_str().unwrap().to_owned();
    f.tick(5);
    f.amend("u1");
    enable_pc(&f, true);

    let mut r = f.req("unit", "u1");
    r["earlier"] = json!([first_key]);
    let (with_small, status) = f.ok(&r);
    assert_eq!(
        (status, &with_small["host"], &with_small["host_reason"]),
        (0, &json!("pc"), &Value::Null),
        "{with_small}"
    );

    f.tick(5);
    f.amend("u1");
    std::fs::write(&report, vec![b'x'; (1 << 20) + 1]).unwrap();
    let ts_before = f.tailscale_calls.len();
    let mut r = f.req("unit", "u1");
    r["earlier"] = json!([first_key]);
    let (with_big, status) = f.ok(&r);
    assert_eq!(status, 0);
    assert!(with_big.get("host").is_none());
    assert_eq!(f.tailscale_calls.len(), ts_before);

    // 2. A cut PC look completed with `finish` keeps `host` and `host_reason` in its answer.
    let mut cf = F::new();
    enable_pc(&cf, true);
    cf.die_after = Some("close_run");
    let _ = cf.refusal(&cf.req("unit", "u1"));
    (cf.dead, cf.die_after) = (false, None);
    let running = cf
        .reviews_of("unit", "u1")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let (fin, status) = cf.ok(&ending(&cf, "finish", &running));
    assert_eq!(
        (status, &fin["verdict"], &fin["host"], &fin["host_reason"]),
        (0, &json!("accept"), &json!("pc"), &Value::Null),
        "{fin}"
    );

    // 3. A fresh agy page look of a unit with a repository asks for the PC (`specs/ap/run.md` R79):
    // its placement ran, and its launch there is the first attempt of the look. The stand-in PC
    // answers in Claude's words, which an `agy` look does not read, so the way back (R62) ran it
    // here once, on its own account.
    let mut af = F::new();
    af.agy_policy(json!({}));
    enable_pc(&af, true);
    let mut r = af.req("unit", "u1");
    r["reviewer"] = json!({"runtime": "agy", "model": "gemini-4-neon-high", "effort": "high"});
    let (agy_v, status) = af.ok(&r);
    assert_eq!(status, 0, "{agy_v}");
    assert!(
        af.tailscale_calls
            .iter()
            .any(|c| c.last().is_some_and(|w| w.contains("ap-stage-probe"))),
        "{:?}",
        af.tailscale_calls
    );
    let rec = record(agy_v["report"].as_str().unwrap());
    assert_eq!(rec["runtime"], "agy");
    assert_eq!(rec["host"], agy_v["host"]);
    assert_eq!(rec["attempts"][0]["host"], "pc", "{rec}");
    assert_eq!(rec["attempts"][0]["account"], "pc-stage");
    // As on the PC for Claude, the run is a verifier's (`ont_role`).
    assert_eq!(f_last_run_role(&af), "verifier");
}

// ---- A plan look after a repair look converges (R14, R24) --------------------------------------

const PLAN_REPAIR: &str = include_str!("../src/unit/frames/plan-repair.md");

/// A plan look of `widgets` from the request `r` whose reviewer answers `verdict` and, after the digest, `body`.
fn plan_look(f: &mut F, with: Option<(&str, Value)>, verdict: &str, body: &str) -> Value {
    let r = match with {
        Some((member, value)) => plan_req(f, member, value),
        None => f.req("intent", "widgets"),
    };
    f.answer("verdict", Some(verdict));
    f.answer("body", Some(body));
    let (v, status) = f.ok(&r);
    f.answer("verdict", None);
    f.answer("body", None);
    f.tick(5);
    assert_eq!(status, 0, "{v}");
    v
}
fn plan_req(f: &F, member: &str, value: Value) -> Value {
    let mut r = f.req("intent", "widgets");
    r[member] = value;
    r
}
fn marks_applied(f: &F) -> usize {
    f.actions()
        .iter()
        .filter(|a| a.starts_with("mark_"))
        .count()
}

// spec: specs/ap/unit-review.md#R14
// spec: specs/ap/unit-review.md#R24
#[test]
fn plan_repair_look_new_blocking_point_on_unchanged_text_closes_accept() {
    let mut f = F::new();
    plan_fixture(&mut f);
    // A first plan look keeps the verdict of its first line, whatever its lines.
    let first = plan_look(
        &mut f,
        None,
        "repair",
        "blocking dependency: unit b uses a later unit\nnote: invented\n",
    );
    assert_eq!(first["verdict"], "repair", "{first}");
    assert!(first.get("verdict_read").is_none(), "{first}");
    assert!(!prompt_of(&f, &first).contains(PLAN_REPAIR));
    // The look resumed after it judges the earlier point closed and raises new points on the unchanged
    // plan: they are notes, so it closes `accept` and the plan is marked.
    let body = "earlier dependency: closed\nearlier note: open: still invented\n\
        blocking conflict: a new point on unchanged text\n- blocking dependency: another new point\n";
    let second = plan_look(
        &mut f,
        Some(("resume", first["review"].clone())),
        "repair",
        body,
    );
    assert_eq!(
        (&second["verdict"], &second["verdict_read"]),
        (
            &json!("accept"),
            &json!({"stated": "repair", "read": "accept"})
        ),
        "{second}"
    );
    assert_eq!(second["session"], first["session"]);
    assert_eq!(second["marks"], json!({"applied": 5, "failed": []}));
    let key = second["review"].as_str().unwrap();
    assert_eq!(f.get("review", key)["verdict"], "accept");
    let close = f.bodies("apply", "close_unit_review").pop().unwrap();
    assert_eq!(close["parameters"]["verdict"], "accept");
    // Its frame replaces `repair-look.md` and names the earlier repair look.
    let prompt = prompt_of(&f, &second);
    let frame = format!(
        "{PLAN_REVIEWER}\n{PLAN_REPAIR}\nThe earlier repair look: review `{}`.\n\nDigest: ",
        first["review"].as_str().unwrap()
    );
    assert!(prompt.contains(&frame), "{prompt}");
    assert!(!prompt.contains(REPAIR_LOOK));
    // After that accept a look is no longer after a repair look: its first line holds.
    let me = ["--intent", "widgets", "--session", "lead-1"];
    f.answer("verdict", Some("repair"));
    f.answer("body", Some("blocking dependency: invented\n"));
    let third = keyed_ok(&mut f, &me);
    f.answer("verdict", None);
    f.answer("body", None);
    f.tick(5);
    assert_eq!(third["verdict"], "repair", "{third}");
    assert!(third.get("verdict_read").is_none() && third.get("marks").is_none());
    let prompt = prompt_of(&f, &third);
    assert!(prompt.contains(REPAIR_LOOK) && !prompt.contains(PLAN_REPAIR));
    // The key form after that repair: the session looked three times, so a new one with the earlier reports;
    // it converges too, and a first line that agrees gives no `verdict_read`.
    f.answer(
        "body",
        Some("earlier dependency: closed\nnote: a new point\n"),
    );
    let fourth = keyed_ok(&mut f, &me);
    f.answer("body", None);
    assert_ne!(fourth["session"], first["session"]);
    assert_eq!(fourth["verdict"], "accept", "{fourth}");
    assert!(fourth.get("verdict_read").is_none(), "{fourth}");
    assert_eq!(fourth["marks"], json!({"applied": 5, "failed": []}));
    let prompt = prompt_of(&f, &fourth);
    let frame = format!(
        "{PLAN_REVIEWER}\n{PLAN_REPAIR}\nThe earlier repair look: review `{}`.\n\n## Earlier reports",
        third["review"].as_str().unwrap()
    );
    assert!(prompt.contains(&frame), "{prompt}");
    // A request form after a repair look without `resume` or `earlier` gives the reviewer no earlier report:
    // not a plan repair look, its first line holds.
    let fifth = plan_look(&mut f, None, "repair", "note: x\n");
    let sixth = plan_look(&mut f, None, "repair", "note: x\n");
    assert_eq!(
        (&fifth["verdict"], &sixth["verdict"]),
        (&json!("repair"), &json!("repair"))
    );
    assert!(!prompt_of(&f, &sixth).contains(PLAN_REPAIR));
    // A page repair look keeps the verdict of its first line.
    let mut g = F::new();
    let page = first_look(&mut g, "repair");
    g.tick(5);
    g.amend("u1");
    g.tick(5);
    g.answer("verdict", Some("repair"));
    g.answer("body", Some("earlier check: closed\nnote: invented\n"));
    let (v, _) = g.ok(&resume(&g, &page["review"]));
    assert_eq!(v["verdict"], "repair", "{v}");
    assert!(v.get("verdict_read").is_none());
    let prompt = prompt_of(&g, &v);
    assert!(prompt.contains(REPAIR_LOOK) && !prompt.contains(PLAN_REPAIR));
}

// spec: specs/ap/unit-review.md#R14
#[test]
fn plan_repair_look_earlier_point_open_closes_repair() {
    let mut f = F::new();
    plan_fixture(&mut f);
    let first = plan_look(
        &mut f,
        None,
        "repair",
        "blocking unreached_criterion: c2 has no unit\nblocking conflict: c and d\n",
    );
    let before = marks_applied(&f);
    // A fresh session with the earlier report: an earlier point open keeps it `repair`, whatever its first line;
    // an open line in a list is read the same.
    let body =
        "earlier conflict: closed\n- earlier unreached_criterion: open: c2 still has no unit\n";
    let earlier = Some(("earlier", json!([first["review"]])));
    let second = plan_look(&mut f, earlier, "accept", body);
    assert_ne!(second["session"], first["session"]);
    assert_eq!(
        (&second["verdict"], &second["verdict_read"]),
        (
            &json!("repair"),
            &json!({"stated": "accept", "read": "repair"})
        ),
        "{second}"
    );
    assert!(second.get("marks").is_none());
    assert_eq!(marks_applied(&f), before);
    assert_eq!(
        f.get("review", second["review"].as_str().unwrap())["verdict"],
        "repair"
    );
    // Each kind of the plan frame, resumed.
    for kind in ["dependency", "conflict", "unguarded_effect"] {
        let mut g = F::new();
        plan_fixture(&mut g);
        let first = plan_look(&mut g, None, "repair", "note: x\n");
        let v = plan_look(
            &mut g,
            Some(("resume", first["review"].clone())),
            "accept",
            &format!("2. earlier {kind}: open: x\n"),
        );
        assert_eq!(v["verdict"], "repair", "{kind}: {v}");
    }
    // A look cut after its stage is finished by the same rule: its prompt held the frame.
    f.answer("body", Some("earlier conflict: open: c and d\n"));
    f.die_after = Some("close_run");
    let e = f.refusal(&plan_req(&f, "earlier", json!([second["review"]])));
    assert_eq!(e.after, Some("start"));
    (f.dead, f.die_after) = (false, None);
    f.answer("body", None);
    let running = f
        .reviews_of("intent", "widgets")
        .into_iter()
        .find(|(_, r)| r["status"] == "running")
        .unwrap()
        .0;
    let (v, status) = f.ok(&plan_req(&f, "finish", json!(running)));
    assert_eq!(
        (status, &v["verdict"], &v["verdict_read"]),
        (
            0,
            &json!("repair"),
            &json!({"stated": "accept", "read": "repair"})
        ),
        "{v}"
    );
    assert!(v.get("marks").is_none());
}

// spec: specs/ap/unit-review.md#R14
// spec: specs/ap/unit-review.md#R24
#[test]
fn plan_repair_look_always_blocking_kind_closes_repair() {
    assert!(
        PLAN_REPAIR.contains("`earlier <kind>: closed`")
            && PLAN_REPAIR.contains("`earlier <kind>: open`")
    );
    for kind in ["credential", "private_data", "irreversible", "criteria"] {
        assert!(
            PLAN_REPAIR.contains(&format!("`blocking {kind}:`")),
            "{kind}"
        );
    }
    assert!(PLAN_REPAIR.contains("`note:`"));
    for (kind, verdict) in [
        ("credential", "accept"),
        ("private_data", "accept"),
        ("irreversible", "repair"),
        ("criteria", "accept"),
    ] {
        let mut f = F::new();
        plan_fixture(&mut f);
        let first = plan_look(&mut f, None, "repair", "blocking dependency: invented\n");
        let body =
            format!("earlier dependency: closed\nblocking {kind}: a new point on unchanged text\n");
        let v = plan_look(
            &mut f,
            Some(("resume", first["review"].clone())),
            verdict,
            &body,
        );
        assert_eq!(v["verdict"], "repair", "{kind}: {v}");
        let read = (verdict != "repair").then(|| json!({"stated": verdict, "read": "repair"}));
        assert_eq!(v.get("verdict_read"), read.as_ref(), "{kind}: {v}");
        assert!(v.get("marks").is_none(), "{kind}");
    }
}

/// Set up a page unit `u1` with 3 closed looks (`repair`, `repair`, `accept`).
fn three_page_looks(f: &mut F) -> (Value, Value, Value) {
    let r1 = first_look(f, "repair");
    f.tick(5);
    f.amend("u1");
    let r2 = first_look(f, "repair");
    f.tick(5);
    f.amend("u1");
    let r3 = first_look(f, "accept");
    (r1, r2, r3)
}

// spec: specs/ap/unit-review.md#R34
#[test]
fn r34_a_fourth_look_needs_a_changed_plan_digest_or_a_routed_user_request() {
    let mut f = F::new();
    three_page_looks(&mut f);

    // 4th look passes with `again` after `restructure` (plan digest changed from none -> d4).
    f.tick(5);
    let d4 = f.restructure("u1");
    let mut r4 = f.req("unit", "u1");
    r4["again"] = json!("restructured after third look");
    let (v4, _) = f.ok(&r4);
    assert_eq!(v4["verdict"], "accept");
    assert!(prompt_of(&f, &v4).contains(&format!(
        "## Again\n\nrestructured after third look\nPast the cap: plan digest none -> {d4}\n"
    )));

    // 5th look with `again` and no new change is refused (reference is the newest closed look).
    f.tick(5);
    let before = spent(&f);
    let mut r5 = f.req("unit", "u1");
    r5["again"] = json!("no new change");
    let e = f.refusal(&r5);
    assert_eq!(
        (code(&e), e.after, &e.detail),
        (
            ("review_round_cap".into(), "unit".into()),
            None,
            &json!({"closed": 4, "limit": 3, "missing": ["plan_digest", "user_request"]})
        )
    );
    assert_eq!(spent(&f), before);

    // Every `user_request` rejection reason is reported in `detail["user_request"]`.
    let last_closed = f.get("review", v4["review"].as_str().unwrap())["closed_at"]
        .as_str()
        .unwrap()
        .to_owned();
    let old_stamp = last_closed.clone();
    f.tick(5);
    let new_stamp = stamp(f.clock);
    let put_req = |f: &mut F, key: &str, status: &str, verified: bool, route: Value, at: &str| {
        let mut obj = json!({
            "status": status,
            "words_verified": verified,
            "recorded_at": at,
        });
        for (k, v) in route.as_object().unwrap() {
            obj[k] = v.clone();
        }
        f.put("request", key, obj);
    };
    put_req(
        &mut f,
        "req-not-current",
        "superseded",
        true,
        json!({"route": "intent", "intent": oid("intent", "widgets")}),
        &new_stamp,
    );
    put_req(
        &mut f,
        "req-unverified",
        "current",
        false,
        json!({"route": "intent", "intent": oid("intent", "widgets")}),
        &new_stamp,
    );
    put_req(
        &mut f,
        "req-other-intent",
        "current",
        true,
        json!({"route": "intent", "intent": oid("intent", "other")}),
        &new_stamp,
    );
    put_req(
        &mut f,
        "req-old",
        "current",
        true,
        json!({"route": "intent", "intent": oid("intent", "widgets")}),
        &old_stamp,
    );
    for (req_key, expected_reason) in [
        ("req-missing", "unknown"),
        ("req-not-current", "not_current"),
        ("req-unverified", "words_not_verified"),
        ("req-other-intent", "not_routed_to_the_intent"),
        ("req-old", "not_after_the_last_look"),
    ] {
        let mut req = f.req("unit", "u1");
        req["again"] = json!("checking request reason");
        req["user_request"] = json!(req_key);
        let e = f.refusal(&req);
        assert_eq!(
            (code(&e), &e.detail["user_request"], &e.detail["missing"]),
            (
                ("review_round_cap".into(), "unit".into()),
                &json!(expected_reason),
                &json!(["plan_digest", "user_request"])
            ),
            "{req_key}: {e:?}"
        );
    }

    // Valid request with `route: "intent"` lets the 5th look pass and writes the cap line.
    put_req(
        &mut f,
        "req-intent-ok",
        "current",
        true,
        json!({"route": "intent", "intent": oid("intent", "widgets")}),
        &new_stamp,
    );
    let mut r5_ok = f.req("unit", "u1");
    r5_ok["again"] = json!("user asked for another look");
    r5_ok["user_request"] = json!("req-intent-ok");
    let (v5, _) = f.ok(&r5_ok);
    assert_eq!(v5["verdict"], "accept");
    assert!(prompt_of(&f, &v5).contains(
        "## Again\n\nuser asked for another look\nPast the cap: user request req-intent-ok\n"
    ));

    // Valid request with `route: "subject"` via key form `--user-request` lets the 6th look pass.
    f.tick(5);
    let stamp6 = stamp(f.clock);
    put_req(
        &mut f,
        "req-subject-ok",
        "current",
        true,
        json!({"route": "subject", "subject": oid("intent", "widgets")}),
        &stamp6,
    );
    let v6 = keyed_ok(
        &mut f,
        &[
            "u1",
            "--session",
            "lead-1",
            "--again",
            "subject routed request",
            "--user-request",
            "req-subject-ok",
        ],
    );
    assert_eq!(v6["verdict"], "accept");
    assert!(prompt_of(&f, &v6).contains(
        "## Again\n\nsubject routed request\nPast the cap: user request req-subject-ok\n"
    ));

    // A second `--user-request` is `usage`.
    let e = keyed(
        &mut f,
        &[
            "u1",
            "--session",
            "lead-1",
            "--again",
            "dup flag",
            "--user-request",
            "req-intent-ok",
            "--user-request",
            "req-subject-ok",
        ],
    )
    .unwrap_err();
    assert_eq!(code(&e), ("usage".into(), "args".into()));

    // A withheld log answer shows no digest change even after `restructure`.
    f.tick(5);
    f.restructure("u1");
    f.log_withheld = 1;
    let mut r7 = f.req("unit", "u1");
    r7["again"] = json!("log withheld");
    let e = f.refusal(&r7);
    assert_eq!(
        (code(&e), &e.detail["missing"]),
        (
            ("review_round_cap".into(), "unit".into()),
            &json!(["plan_digest", "user_request"])
        )
    );
    f.log_withheld = 0;

    // A unit without an `intent` has no routed user request.
    let mut uf = F::new();
    three_page_looks(&mut uf);
    uf.modify("unit", "u1", json!({"intent": null}));
    uf.tick(5);
    let u_stamp = stamp(uf.clock);
    uf.put(
        "request",
        "req-orphan",
        json!({
            "status": "current",
            "words_verified": true,
            "route": "intent",
            "intent": oid("intent", "widgets"),
            "recorded_at": u_stamp,
        }),
    );
    let mut ru = uf.req("unit", "u1");
    ru["again"] = json!("no intent on unit");
    ru["user_request"] = json!("req-orphan");
    let e = uf.refusal(&ru);
    assert_eq!(
        (code(&e), &e.detail["user_request"]),
        (
            ("review_round_cap".into(), "unit".into()),
            &json!("not_routed_to_the_intent")
        )
    );
}

// spec: specs/ap/unit-review.md#R34
#[test]
fn r34_again_alone_is_refused_past_the_third_look() {
    let mut f = F::new();
    three_page_looks(&mut f);
    f.tick(5);
    f.amend("u1");
    let before = spent(&f);

    // Without `again`: missing `["again"]`.
    let e = f.refusal(&f.req("unit", "u1"));
    assert_eq!(
        (code(&e), e.after, &e.detail),
        (
            ("review_round_cap".into(), "unit".into()),
            None,
            &json!({"closed": 3, "limit": 3, "missing": ["again"]})
        )
    );
    assert_eq!(spent(&f), before);

    // With `again` alone after `F::amend` (objective changed, `plan_digest` kept): refused.
    let mut r = f.req("unit", "u1");
    r["again"] = json!("just trying again");
    let e = f.refusal(&r);
    assert_eq!(
        (code(&e), e.after, &e.detail),
        (
            ("review_round_cap".into(), "unit".into()),
            None,
            &json!({"closed": 3, "limit": 3, "missing": ["plan_digest", "user_request"]})
        )
    );
    assert_eq!(spent(&f), before);

    // Key form with `--again` alone is also refused before any fetch, prompt or start.
    let e = keyed(
        &mut f,
        &[
            "u1",
            "--session",
            "lead-1",
            "--again",
            "key form again alone",
        ],
    )
    .unwrap_err();
    assert_eq!(
        (code(&e), e.after, &e.detail),
        (
            ("review_round_cap".into(), "unit".into()),
            None,
            &json!({"closed": 3, "limit": 3, "missing": ["plan_digest", "user_request"]})
        )
    );
    assert_eq!(spent(&f), before);

    // Omitted `plan_digest` and explicit `plan_digest: null` on `amend_unit` inside the historical
    // cutoff (`submitted_at <= started_at` of the 3rd look) preserve the previous value (R64/R65/R73):
    // neither clears `d_init`, so the 4th look is still refused `review_round_cap`.
    let mut af = F::new();
    let d_init = af.restructure("u1");
    let _ = first_look(&mut af, "repair");
    af.tick(5);
    af.amend("u1"); // omits `plan_digest`
    let _ = first_look(&mut af, "repair");
    af.tick(5);
    af.amend("u1"); // omits `plan_digest`, before the 3rd look
    af.tick(5);
    af.log_rows.push(json!({
        "action_type": "amend_unit",
        "outcome": "applied",
        "submitted_at": stamp(af.clock),
        "parameters": {"unit": oid("unit", "u1"), "plan_digest": null},
    }));
    af.tick(5);
    let _ = first_look(&mut af, "accept"); // 3rd look starts AFTER omitted & null rows!
    af.tick(5);
    af.amend("u1");
    let mut ra = af.req("unit", "u1");
    ra["again"] = json!("omitted and null plan_digest before third look");
    let e = af.refusal(&ra);
    assert_eq!(
        (code(&e), &e.detail["missing"]),
        (
            ("review_round_cap".into(), "unit".into()),
            &json!(["plan_digest", "user_request"])
        ),
        "omitted and null plan_digest on amend_unit must preserve {d_init}"
    );

    // Equal `submitted_at` tie-break: two `amend_unit` rows at the exact same second resolve to
    // the newer row (newest-first order in `ont log`), so no false change is reported.
    let mut tf = F::new();
    tf.restructure("u1");
    tf.restructure("u1"); // same clock second as previous restructure!
    three_page_looks(&mut tf);
    tf.tick(5);
    tf.amend("u1");
    let mut rt = tf.req("unit", "u1");
    rt["again"] = json!("equal timestamp tie break");
    let e = tf.refusal(&rt);
    assert_eq!(
        (code(&e), &e.detail["missing"]),
        (
            ("review_round_cap".into(), "unit".into()),
            &json!(["plan_digest", "user_request"])
        )
    );
}

// spec: specs/ap/policy.md#R22
// spec: specs/ap/unit-review.md#R8
#[test]
fn cross_family_page_resume_reselects_healthy_or_fails_closed() {
    let setup = |f: &mut F, a1_used: Option<f64>, a2_used: Option<f64>| {
        let pages_dir = f.t.join("pages").join("u1");
        std::fs::create_dir_all(&pages_dir).unwrap();
        std::fs::write(
            pages_dir.join("1.amend.json.run.json"),
            json!({
                "runtime": "agy",
                "model": "gemini-helium-medium",
                "run_object": {"key": "run-writer-1"}
            })
            .to_string(),
        )
        .unwrap();
        let path = f.t.join("policy.json");
        let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        policy["models"]["allowed"] = json!(["opus", "gpt-6.2-sol", "gemini-helium-high"]);
        policy["accounts"] = json!({
            "claude/opus": [f.p("a1")],
            "claude/gpt-6.2-sol": [f.p("a2")],
            "agy/gemini-helium-high": [f.p("ag")]
        });
        policy["reviews"]["runtime"] = json!("claude");
        policy["reviews"]["model"] = json!("opus");
        policy["reviews"]["effort"] = json!("high");
        policy["reviews"]["account"] = json!(f.p("a1"));
        policy["reviews"]["models"] = json!(["opus", "gpt-6.2-sol", "gemini-helium-high"]);
        policy["writer"] = json!({
            "runtime": "agy",
            "model": "gemini-helium-medium",
            "effort": "medium",
            "directory": f.p("pages")
        });
        policy["routing"] = json!({
            "cross_family": true,
            "order": [["agy", "gemini-helium-high"], ["claude", "opus"]],
            "large_lines": 500,
            "map": {
                "default": {
                    "small": {"implementer": ["agy", "gemini-helium-high"], "verifier": ["claude", "opus"]},
                    "large": {"implementer": ["agy", "gemini-helium-high"], "verifier": ["claude", "opus"]}
                }
            },
            "bar": {"rate": 0.34, "window_days": 14, "min_merged": 5}
        });
        f.objects.get_mut(&k("unit", "u1")).unwrap()["implementer"] = json!({
            "runtime": "agy",
            "model": "gemini-helium-high",
            "effort": "high"
        });
        f.objects.get_mut(&k("unit", "u1")).unwrap()["verifier"] = json!({
            "runtime": "claude",
            "model": "opus",
            "effort": "high"
        });
        policy["quota_routing"] = json!({
            "min_remaining_percent": 15,
            "tiers": {
                "review_large": [
                    {"runtime": "claude", "model": "opus", "effort": "high"},
                    {"runtime": "claude", "model": "gpt-6.2-sol", "effort": "high"},
                    {"runtime": "agy", "model": "gemini-helium-high", "effort": "high"}
                ]
            }
        });
        std::fs::write(path, policy.to_string()).unwrap();
        let at = stamp(f.clock);
        for (acct, used) in [("a1", a1_used), ("a2", a2_used)] {
            f.objects.remove(&k("run", acct));
            if let Some(u) = used {
                f.put(
                    "run",
                    acct,
                    json!({
                        "runtime": "claude",
                        "account": acct,
                        "started_at": at,
                        "ended_at": at,
                        "limit": json!({"window": "five_hour", "utilization": u}).to_string()
                    }),
                );
            }
        }
    };

    // 1. Healthy cross-family resumed reviewer (70% >= 15%, anthropic != google) resumes session.
    let mut f = F::new();
    setup(&mut f, Some(0.30), Some(0.40));
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    let (second, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(status, 0, "{second}");
    assert_eq!(second["session"], first["session"], "{second}");

    // 2. Exhausted resumed reviewer (a1 at 5%) with healthy cross-family alternative (a2 at 55%):
    // drops resume and re-selects fresh cross-family candidate (`gpt-6.2-sol` on `a2`).
    let mut f = F::new();
    setup(&mut f, Some(0.30), Some(0.45));
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    setup(&mut f, Some(0.95), Some(0.45));
    let (second, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(status, 0, "{second}");
    assert_ne!(second["session"], first["session"], "{second}");
    let look = f.get("review", second["review"].as_str().unwrap());
    let stage = record(look["report"].as_str().unwrap());
    assert_eq!(stage["model"], "gpt-6.2-sol", "{stage}");
    assert_eq!(stage["account"], f.p("a2"), "{stage}");

    // 3. Exhausted resumed reviewer (a1 at 5%) AND unmeasured alternative (a2 = None):
    // fails closed with `cross_family_unavailable` before any review start or stage launch.
    let mut f = F::new();
    setup(&mut f, Some(0.30), None);
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    setup(&mut f, Some(0.95), None);
    let actions = f.actions();
    let launches = f.launches;
    let refused = f.refusal(&resume(&f, &first["review"]));
    assert_eq!(refused.code, "cross_family_unavailable", "{refused:?}");
    assert_eq!(f.actions(), actions);
    assert_eq!(f.launches, launches);

    // 4. Unmeasured resumed reviewer (a1 = None) AND exhausted alternative (a2 at 5%):
    // fails closed with `cross_family_unavailable`.
    let mut f = F::new();
    setup(&mut f, Some(0.30), Some(0.95));
    let first = first_look(&mut f, "repair");
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    setup(&mut f, None, Some(0.95));
    let refused = f.refusal(&resume(&f, &first["review"]));
    assert_eq!(refused.code, "cross_family_unavailable", "{refused:?}");

    // 5. Resumed model outside reviewer tiers (`tier_for == None`, e.g. `haiku`) drops resume
    // even when its account is healthy and cross-family: re-selects a valid reviewer-tier model
    // when available, or fails closed `cross_family_unavailable` when the fresh request is also
    // outside reviewer tiers.
    let mut f = F::new();
    setup(&mut f, Some(0.30), Some(0.45));
    let first = first_look(&mut f, "repair");
    let first_report = first["report"].as_str().unwrap();
    let rec_path = format!("{first_report}.run.json");
    let mut rec = record(first_report);
    rec["model"] = json!("haiku");
    std::fs::write(&rec_path, rec.to_string()).unwrap();
    let policy_path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&policy_path).unwrap()).unwrap();
    policy["models"]["allowed"] = json!(["opus", "gpt-6.2-sol", "gemini-helium-high", "haiku"]);
    policy["reviews"]["models"] = json!(["opus", "gpt-6.2-sol", "gemini-helium-high", "haiku"]);
    policy["accounts"]["claude/haiku"] = json!([f.p("a1")]);
    std::fs::write(&policy_path, policy.to_string()).unwrap();
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    // 5a. Static reviews.model is still `opus` (in `review_large`, healthy): drops `haiku` resume
    // and starts a fresh `opus` session.
    let (second, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(status, 0, "{second}");
    assert_ne!(second["session"], first["session"], "{second}");
    let look = f.get("review", second["review"].as_str().unwrap());
    let stage = record(look["report"].as_str().unwrap());
    assert_eq!(stage["model"], "opus", "{stage}");
    // 5b. When the fresh request also asks for `haiku` (`tier_for == None`): fails closed.
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&policy_path).unwrap()).unwrap();
    policy["reviews"]["model"] = json!("haiku");
    std::fs::write(&policy_path, policy.to_string()).unwrap();
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    let actions = f.actions();
    let launches = f.launches;
    let refused = f.refusal(&resume(&f, &first["review"]));
    assert_eq!(refused.code, "cross_family_unavailable", "{refused:?}");
    assert_eq!(refused.detail["reason"], "tier_unavailable", "{refused:?}");
    assert_eq!(f.actions(), actions);
    assert_eq!(f.launches, launches);
}

// spec: specs/ap/policy.md#R22
// spec: specs/ap/unit-review.md#R8
#[test]
fn cross_family_page_look_without_writer_record_enforces_policy_writer_family() {
    let configure = |f: &mut F, writer: Option<Value>, static_model: &str, tiers: Value| {
        // Deliberately create NO `<n>.amend.json.run.json` writer record (e.g. Lead-written page).
        let path = f.t.join("policy.json");
        let mut policy: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        policy["models"]["allowed"] = json!(["opus", "gpt-6.2-sol", "gemini-helium-high"]);
        policy["accounts"] = json!({
            "claude/gemini-helium-high": [f.p("a1")],
            "claude/opus": [f.p("a2")],
            "agy/gemini-helium-high": [f.p("ag")]
        });
        policy["reviews"]["runtime"] = json!("claude");
        policy["reviews"]["model"] = json!(static_model);
        policy["reviews"]["effort"] = json!("high");
        policy["reviews"]["account"] = json!(f.p("a1"));
        policy["reviews"]["models"] = json!(["opus", "gpt-6.2-sol", "gemini-helium-high"]);
        match writer {
            Some(w) => policy["writer"] = w,
            None => {
                policy.as_object_mut().unwrap().remove("writer");
            }
        }
        policy["routing"] = json!({
            "cross_family": true,
            "order": [["agy", "gemini-helium-high"], ["claude", "opus"]],
            "large_lines": 500,
            "map": {
                "default": {
                    "small": {"implementer": ["agy", "gemini-helium-high"], "verifier": ["claude", "opus"]},
                    "large": {"implementer": ["agy", "gemini-helium-high"], "verifier": ["claude", "opus"]}
                }
            },
            "bar": {"rate": 0.34, "window_days": 14, "min_merged": 5}
        });
        f.objects.get_mut(&k("unit", "u1")).unwrap()["implementer"] = json!({
            "runtime": "agy",
            "model": "gemini-helium-high",
            "effort": "high"
        });
        f.objects.get_mut(&k("unit", "u1")).unwrap()["verifier"] = json!({
            "runtime": "claude",
            "model": "opus",
            "effort": "high"
        });
        policy["quota_routing"] = json!({
            "min_remaining_percent": 15,
            "tiers": tiers
        });
        std::fs::write(path, policy.to_string()).unwrap();
        let at = stamp(f.clock);
        for (acct, used) in [("a1", 0.30), ("a2", 0.35)] {
            f.put(
                "run",
                acct,
                json!({
                    "runtime": "claude",
                    "account": acct,
                    "started_at": at,
                    "ended_at": at,
                    "limit": json!({"window": "five_hour", "utilization": used}).to_string()
                }),
            );
        }
    };

    // 1. No `.amend.json.run.json` record, `policy.writer.model` is google (`gemini-helium-medium`)
    // on runtime `agy`: static reviewer `claude/gemini-helium-high` (different runtime from `agy`,
    // SAME family `google`) MUST be avoided via `policy.writer.model` fallback family, selecting
    // cross-family `claude/opus` instead.
    let mut f = F::new();
    let pages = f.p("pages");
    configure(
        &mut f,
        Some(json!({
            "runtime": "agy",
            "model": "gemini-helium-medium",
            "effort": "medium",
            "directory": pages
        })),
        "gemini-helium-high",
        json!({
            "review_large": [
                {"runtime": "claude", "model": "gemini-helium-high", "effort": "high"},
                {"runtime": "claude", "model": "opus", "effort": "high"}
            ]
        }),
    );
    let first = first_look(&mut f, "repair");
    let first_stage = record(first["report"].as_str().unwrap());
    assert_eq!(first_stage["model"], "opus", "{first_stage}");
    assert_eq!(first_stage["account"], f.p("a2"), "{first_stage}");

    // 2. Resuming that healthy cross-family `opus` look with NO writer record still has
    // `avoid.family == Some("google")` and resumes cleanly.
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    let (resumed, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(status, 0, "{resumed}");
    assert_eq!(resumed["session"], first["session"], "{resumed}");

    // 2b. Rewriting the resumed record to same-family `claude/gemini-helium-high` (different
    // runtime from `agy`, same family `google`) with NO writer record drops resume and re-selects
    // fresh cross-family `opus`.
    let first_report = first["report"].as_str().unwrap();
    let rec_path = format!("{first_report}.run.json");
    let mut rec = record(first_report);
    rec["model"] = json!("gemini-helium-high");
    rec["account"] = json!(f.p("a1"));
    std::fs::write(&rec_path, rec.to_string()).unwrap();
    f.tick(5);
    f.amend("u1");
    f.tick(5);
    let (reselected, status) = f.ok(&resume(&f, &first["review"]));
    assert_eq!(status, 0, "{reselected}");
    assert_ne!(reselected["session"], first["session"], "{reselected}");
    let reselected_stage = record(reselected["report"].as_str().unwrap());
    assert_eq!(reselected_stage["model"], "opus", "{reselected_stage}");

    // 3. When ONLY a same-family candidate (`claude/gemini-helium-high`, different runtime from
    // `agy`) is in `review_large` and no `.amend.json.run.json` exists, fresh look fails closed.
    let mut f = F::new();
    let pages = f.p("pages");
    configure(
        &mut f,
        Some(json!({
            "runtime": "agy",
            "model": "gemini-helium-medium",
            "effort": "medium",
            "directory": pages
        })),
        "gemini-helium-high",
        json!({
            "review_large": [
                {"runtime": "claude", "model": "gemini-helium-high", "effort": "high"}
            ]
        }),
    );
    let actions = f.actions();
    let launches = f.launches;
    let refused = f.refusal(&f.req("unit", "u1"));
    assert_eq!(refused.code, "cross_family_unavailable", "{refused:?}");
    assert_eq!(f.actions(), actions);
    assert_eq!(f.launches, launches);

    // 4. When `policy.writer` is present with missing or unknown `writer.model` family and no
    // `.amend.json.run.json` exists, fail closed with `cross_family_unavailable`
    // (`reason: "author_family_unknown"`).
    for bad_writer in [
        json!({"runtime": "agy", "directory": "/tmp/pages-missing-model"}),
        json!({"runtime": "agy", "model": "custom-unknown-model", "directory": "/tmp/pages-unknown-model"}),
    ] {
        let mut f = F::new();
        configure(
            &mut f,
            Some(bad_writer),
            "opus",
            json!({
                "review_large": [
                    {"runtime": "claude", "model": "opus", "effort": "high"}
                ]
            }),
        );
        let actions = f.actions();
        let launches = f.launches;
        let refused = f.refusal(&f.req("unit", "u1"));
        assert_eq!(refused.code, "cross_family_unavailable", "{refused:?}");
        assert_eq!(
            refused.detail["reason"], "author_family_unknown",
            "{refused:?}"
        );
        assert_eq!(f.actions(), actions);
        assert_eq!(f.launches, launches);
    }

    // 5. When `policy.writer` is absent altogether, fallback writer family is `anthropic` (and
    // runtime `claude`), so `claude/opus` fails closed when no non-anthropic candidate is healthy.
    let mut f = F::new();
    configure(
        &mut f,
        None,
        "opus",
        json!({
            "review_large": [
                {"runtime": "claude", "model": "opus", "effort": "high"}
            ]
        }),
    );
    let refused = f.refusal(&f.req("unit", "u1"));
    assert_eq!(refused.code, "cross_family_unavailable", "{refused:?}");
    assert_ne!(
        refused.detail["reason"], "author_family_unknown",
        "{refused:?}"
    );
}
