//! `ap wave brief`, `ap wave result` and `ap wave plan` (`specs/ap/wave.md` R1 to R8) against fakes: a fake `ont`
//! store answering `get`, `render`, `fn`, and `action apply` for `add_unit`, `amend_unit`,
//! `ready_unit`, `start_run`, and `close_run`; a scratch Git repository and clone; and the fake
//! `claude` CLI for `--write` verification without a page look.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]
use ap::host::{Answer, Host, Reply, System};
use ap::wave::{
    Command as WaveCommand, PlanArgs, brief, brief_text, parse, plan, result, result_text,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    ffi::OsString,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::atomic::{AtomicU32, Ordering},
};

static NEXT: AtomicU32 = AtomicU32::new(0);
const FAKE_CLAUDE: &str = include_str!("fixtures/fake-claude.sh");
const STORE: &str = "/invented/scratch/store";
const BWRAP: &str = "/usr/bin/bwrap";
const EPOCH: u64 = 1_794_960_000;

fn oid(kind: &str, key: &str) -> Value {
    json!({"object_type": kind, "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": key})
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

type Key = (String, String);
fn k(kind: &str, key: &str) -> Key {
    (kind.to_owned(), key.to_owned())
}

struct F {
    t: PathBuf,
    objects: BTreeMap<Key, Value>,
    revisions: BTreeMap<Key, u64>,
    applied: BTreeMap<String, (Value, Value)>,
    calls: Vec<(String, Vec<String>, Value)>,
    env: Vec<(String, String)>,
    store_url: Option<OsString>,
    deliver_request: Option<Value>,
    deliver_record: Option<Value>,
    writer_answers: VecDeque<Value>,
    groups: BTreeMap<String, u32>,
    alive: BTreeSet<String>,
    sql_briefs: BTreeMap<String, Vec<Value>>,
    sql_questions: BTreeMap<String, Vec<Value>>,
    sql_results: BTreeMap<String, Vec<Value>>,
}

impl F {
    fn new() -> Self {
        let t = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "ap-wave-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&t);
        for d in ["bin", "a1", "w1", "origin", "home/.ssh", "deliver"] {
            std::fs::create_dir_all(t.join(d)).unwrap();
        }
        let fake = t.join("bin/claude");
        std::fs::write(&fake, FAKE_CLAUDE).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(t.join("bin/mode-w1"), "typed").unwrap();

        let origin = t.join("origin");
        git(&origin, &["init", "--quiet", "-b", "main"]);
        std::fs::create_dir_all(origin.join("src")).unwrap();
        std::fs::create_dir_all(origin.join("specs")).unwrap();
        std::fs::write(origin.join("AGENTS.md"), "# Invented\n").unwrap();
        std::fs::write(origin.join("src/lib.rs"), "// invented\n").unwrap();
        std::fs::write(origin.join("specs/demo.md"), "- R1: Demo requirement.\n").unwrap();
        git(&origin, &["add", "-A"]);
        git(&origin, &["commit", "--quiet", "-m", "init"]);
        git(&t, &["clone", "--quiet", origin.to_str().unwrap(), "clone"]);
        git(
            &t,
            &[
                "clone",
                "--quiet",
                origin.to_str().unwrap(),
                "deliver/widgets",
            ],
        );

        let design_path = t.join("design.md");
        let design_text = "# Wave 8b Design\n\nSection 11.1.\n";
        std::fs::write(&design_path, design_text).unwrap();
        let design_sha = sha(design_text.as_bytes());

        let mut f = Self {
            t,
            objects: BTreeMap::new(),
            revisions: BTreeMap::new(),
            applied: BTreeMap::new(),
            calls: vec![],
            env: vec![
                ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
                ("HOME".into(), "/root".into()),
                ("LANG".into(), "C.UTF-8".into()),
            ],
            store_url: None,
            deliver_request: None,
            deliver_record: None,
            writer_answers: VecDeque::new(),
            groups: BTreeMap::new(),
            alive: BTreeSet::new(),
            sql_briefs: BTreeMap::new(),
            sql_questions: BTreeMap::new(),
            sql_results: BTreeMap::new(),
        };
        let policy = json!({
            "models": {"allowed": ["sonnet", "opus"], "never": []},
            "accounts": {"claude": [f.p("a1")], "claude/writer": [f.p("w1")]},
            "repositories": {"invented/widgets": {"clone": f.p("clone")}},
            "reviews": {
                "model": "sonnet",
                "effort": "high",
                "account": f.p("a1"),
                "permission_mode": "auto",
                "directory": f.p("reviews"),
                "task": "invented-task"
            },
            "units": {"directory": f.p("units")},
            "writer": {
                "model": "opus",
                "effort": "high",
                "permission_mode": "auto",
                "directory": f.p("pages")
            }
        });
        std::fs::write(f.t.join("policy.json"), policy.to_string()).unwrap();

        f.put(
            "intent",
            "widgets-intent",
            json!({
                "status": "confirmed",
                "outcome": "Every widget works.",
                "first_user": "An invented operator.",
                "design": design_path.to_string_lossy(),
                "plan_design": design_sha,
            }),
        );
        f.put(
            "wave",
            "w8b",
            json!({
                "intent": oid("intent", "widgets-intent"),
                "number": 8,
                "priority": 1,
                "design_path": design_path.to_string_lossy(),
                "design_heading": "Wave 8b Design",
                "design_digest": design_sha,
                "limits": "auto",
                "state": "running",
                "opened_at": "2026-12-15T00:00:00Z",
            }),
        );
        f
    }

    fn p(&self, rel: &str) -> String {
        self.t.join(rel).to_string_lossy().into_owned()
    }

    fn write_plan(&self, name: &str, v: &Value) -> String {
        let path = self.t.join(name);
        std::fs::write(&path, serde_json::to_vec_pretty(v).unwrap()).unwrap();
        path.to_string_lossy().into_owned()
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

    fn actions(&self) -> Vec<String> {
        self.calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1.len() > 1 && c.1[..2] == ["action", "apply"])
            .map(|c| c.2["action_type"].as_str().unwrap().to_owned())
            .collect()
    }

    fn bodies(&self, action: &str) -> Vec<Value> {
        self.calls
            .iter()
            .filter(|c| c.0 == "ont" && c.1.len() > 1 && c.1[..2] == ["action", "apply"])
            .filter(|c| c.2["action_type"] == action)
            .map(|c| c.2.clone())
            .collect()
    }

    fn wrap(fields: &Value) -> Value {
        fields
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
            .collect()
    }

    fn ont(&mut self, args: &[String], input: &Value) -> Answer {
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
                    &json!({"status": "ok", "now": EPOCH, "result": {"objects": [object]}}),
                )
            }
            "fn" => {
                let name = args[1].as_str();
                let wave = input["parameters"]["wave"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let answer = match name {
                    "sql_wave_brief" => {
                        json!(self.sql_briefs.get(&wave).cloned().unwrap_or_default())
                    }
                    "sql_open_questions" => {
                        json!(self.sql_questions.get(&wave).cloned().unwrap_or_default())
                    }
                    "sql_wave_result" => {
                        json!(self.sql_results.get(&wave).cloned().unwrap_or_default())
                    }
                    other => panic!("unexpected fn {other}"),
                };
                reply(
                    true,
                    &json!({"function": name, "domain": "work", "answer": answer, "elapsed_ms": 1}),
                )
            }
            "search" => {
                // The live bars of the routing map (`specs/ap/routing.md` R6): none.
                assert_eq!(input["object_type"], "finding", "{input}");
                reply(
                    true,
                    &json!({"status": "ok", "result": {"basis": {"qualified": true},
                    "objects": [], "continuation": null}}),
                )
            }
            "render" => reply(
                true,
                &json!({"status": "ok", "markdown": "| Key |\n| --- |\n", "rows": 0, "truncated": false}),
            ),
            "action" if args[1] == "apply" => self.apply(input),
            other => panic!("unexpected ont {other} {args:?}"),
        }
    }

    fn apply(&mut self, body: &Value) -> Answer {
        let action = body["action_type"].as_str().unwrap().to_owned();
        let p = &body["parameters"];
        let derived = format!(
            "{}/{}",
            body["agent"].as_str().unwrap(),
            body["request_id"].as_str().unwrap()
        );
        let content = json!([action, p]);
        if let Some((first, edits)) = self.applied.get(&derived) {
            return if *first == content {
                reply(
                    true,
                    &json!({"status": "ok", "result": {"outcome": "already_applied", "edits": edits}}),
                )
            } else {
                reply(false, &refused("request_id_reused", json!({})))
            };
        }
        let edits = match action.as_str() {
            "add_unit" => {
                assert_eq!(body["role"], "lead", "add_unit must claim lead: {body}");
                let key = p["unit"]["native_key"].as_str().unwrap().to_owned();
                if self.objects.contains_key(&k("unit", &key)) {
                    return reply(false, &refused("revision_conflict", json!({})));
                }
                let mut u = p.clone();
                u.as_object_mut().unwrap().remove("unit");
                u["state"] = json!("draft");
                u["added_at"] = json!("2026-12-15T00:00:00Z");
                u["amended_at"] = json!("2026-12-15T00:00:00Z");
                u["rounds"] = json!(0);
                u["writers"] = json!([]);
                self.put("unit", &key, u);
                json!([{"change": "initial", "id": oid("unit", &key)}])
            }
            "amend_unit" => {
                let key = p["unit"]["native_key"].as_str().unwrap().to_owned();
                let mut set = p.clone();
                set.as_object_mut().unwrap().remove("unit");
                set["amended_at"] = json!("2026-12-15T00:01:00Z");
                self.modify("unit", &key, set);
                json!([{"change": "update", "id": oid("unit", &key)}])
            }
            "ready_unit" => {
                assert_eq!(body["role"], "lead", "ready_unit must claim lead: {body}");
                let key = p["unit"]["native_key"].as_str().unwrap().to_owned();
                if self.get("unit", &key)["state"] != "draft" {
                    return reply(
                        false,
                        &refused("submission_criteria", json!({"failed": ["unit_not_draft"]})),
                    );
                }
                self.modify(
                    "unit",
                    &key,
                    json!({"state": "ready", "ready_at": "2026-12-15T00:02:00Z"}),
                );
                json!([{"change": "update", "id": oid("unit", &key)}])
            }
            "start_run" => {
                let key = format!(
                    "run-{}",
                    self.objects.keys().filter(|(t, _)| t == "run").count() + 1
                );
                let mut r = p.clone();
                r["status"] = json!("running");
                r["started_at"] = json!("2026-12-15T00:00:00Z");
                self.put("run", &key, r);
                json!([{"change": "initial", "id": oid("run", &key)}])
            }
            "close_run" => {
                let key = p["run"]["native_key"].as_str().unwrap().to_owned();
                self.modify(
                    "run",
                    &key,
                    json!({"status": "closed", "state": p["state"], "ended_at": "2026-12-15T00:00:01Z"}),
                );
                json!([{"change": "update", "id": oid("run", &key)}])
            }
            other => panic!("unexpected action {other}"),
        };
        self.applied.insert(derived, (content, edits.clone()));
        reply(
            true,
            &json!({"status": "ok", "result": {"outcome": "applied", "edits": edits}}),
        )
    }
}

impl Drop for F {
    fn drop(&mut self) {
        for pgid in self.groups.values() {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{pgid}")])
                .stderr(std::process::Stdio::null())
                .status();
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
                let unit = args.last().unwrap();
                let (success, stdout) = match args[0].as_str() {
                    "stop" => {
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
            "systemd-run" => {
                let at = args.iter().position(|a| a == "--").unwrap();
                let mut command = args[at + 1..].to_vec();
                if let Some(from) = command.iter().position(|a| a == BWRAP) {
                    let to = from + command[from..].iter().position(|a| a == "--").unwrap();
                    command.drain(from..=to);
                }
                Host.call(&command[0], &command[1..], input, ms)
            }
            BWRAP => Ok(Reply {
                success: true,
                exit: None,
                bytes: vec![],
                stdout: b"bubblewrap 0.0.0\n".to_vec(),
            }),
            _ => Host.call(program, args, input, ms),
        }
    }

    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        if path == "/etc/agent-platform/deliver.json" {
            return match &self.deliver_request {
                Some(v) => Ok(serde_json::to_vec(v).unwrap()),
                None => Err(std::io::ErrorKind::NotFound.into()),
            };
        }
        if path.ends_with("/last.json")
            && let Some(record) = &self.deliver_record
        {
            return Ok(serde_json::to_vec(record).unwrap());
        }
        Host.read(path)
    }

    fn launch(
        &mut self,
        argv: &[String],
        env: &[(String, String)],
        cwd: &str,
        files: [std::fs::File; 3],
    ) -> std::io::Result<Child> {
        let answer = self
            .writer_answers
            .pop_front()
            .expect("writer answer queued");
        let text = format!("{answer}\n");
        std::fs::write(self.t.join("bin/object"), text).unwrap();
        let at = argv.iter().position(|a| a == "--").unwrap();
        let unit = argv[..at]
            .iter()
            .find_map(|a| a.strip_prefix("--unit="))
            .unwrap()
            .to_owned();
        let mut at = at;
        if argv[at + 1] == BWRAP {
            at = at + 1 + argv[at + 1..].iter().position(|a| a == "--").unwrap();
        }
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

    fn units(&self) -> bool {
        true
    }
    fn home(&self) -> Option<PathBuf> {
        Some(self.t.join("home"))
    }
    fn policy_file(&self) -> Option<PathBuf> {
        Some(self.t.join("policy.json"))
    }
    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn store_url_env(&self) -> Option<OsString> {
        self.store_url.clone()
    }
}

fn unit_block(key: &str, deps: &[&str], with_acceptance: bool) -> Value {
    let mut b = json!({
        "unit": key,
        "repository": "invented/widgets",
        "class": "plain",
        "kind": "rust",
        "objective": format!("Build {key}."),
        "use": format!("Run {key} after deploy."),
        "write_set": ["src/lib.rs"],
        "depends_on": deps,
        "specs": ["specs/demo.md#R1"],
        "interface": "1. Demo interface.",
        "invariants": "Always holds.",
        "not_built": "Nothing else.",
        "read_first": ["src/lib.rs:1-1"],
        "notes": "Fable 2026-12-15T00:00Z: Reading: demo card.",
        "estimate_lines": 50,
        "implementer": {"runtime": "claude", "model": "opus", "effort": "high"},
        "verifier": {"runtime": "claude", "model": "sonnet", "effort": "high"},
    });
    if with_acceptance {
        b["acceptance"] = json!([{"check": "test -f src/lib.rs", "kind": "invariant"}]);
    } else {
        b["acceptance"] = json!([]);
    }
    b
}

fn plan_args(wave: &str, plan_file: &str) -> PlanArgs {
    PlanArgs {
        wave: wave.into(),
        plan_file: plan_file.into(),
        store: Some(STORE.into()),
        session: Some("lead-session-1".into()),
        agent: None,
        dry_run: false,
        write: false,
    }
}

// spec: specs/ap/wave.md#R1
// spec: specs/ap/wave.md#R2
#[test]
fn wave_brief_returns_json_and_text_from_sql_functions() {
    let words = |w: &[&str]| w.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(matches!(
        parse(&words(&["brief", "w8b", "--store", "/s", "--text"])),
        Ok(WaveCommand::Brief(b)) if b.wave == "w8b" && b.store.as_deref() == Some("/s") && b.text
    ));
    assert!(matches!(
        parse(&words(&["plan", "w8b", "plan.json", "--dry-run", "--write", "--session", "s1", "--agent", "lead"])),
        Ok(WaveCommand::Plan(p)) if p.wave == "w8b" && p.plan_file == "plan.json" && p.dry_run && p.write
    ));
    for bad in [
        &[][..],
        &["brief"],
        &["brief", "w8b", "--store", "rel"],
        &["brief", "w8b", "--text", "--text"],
        &["plan", "w8b"],
        &["plan", "w8b", "p.json", "extra"],
        &["unknown", "w8b"],
    ] {
        let e = parse(&words(bad)).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }

    let mut f = F::new();
    f.sql_briefs.insert(
        "w8b".into(),
        vec![json!({
            "wave": "w8b",
            "intent_key": "widgets-intent",
            "number": 8,
            "priority": 1,
            "state": "running",
            "design_path": "docs/design.md",
            "design_heading": "Wave 8b",
            "design_digest": "a".repeat(64),
            "plan_digest": "",
            "lead_session": "s1",
            "lead_lease_until": "2026-12-16T00:00:00Z",
            "limits": "auto",
            "limits_extra": "",
            "opened_at": "2026-12-15T00:00:00Z",
            "ended_at": "",
            "end_reason": "",
            "units": 2,
            "units_open": 1,
            "units_merged": 1,
            "open_questions": 1,
            "open_user_questions": 1,
            "decisions": 0,
            "active_holds": 0
        })],
    );
    f.sql_questions.insert(
        "w8b".into(),
        vec![json!({
            "question": "q1",
            "to": "user",
            "from": "lead",
            "class": "scope",
            "text": "Keep flag?",
            "default_answer": "yes",
            "command": "",
            "readback": "",
            "undo": "",
            "due_at": "2026-12-16T00:00:00Z",
            "asked_at": "2026-12-15T00:00:00Z",
            "intent_key": "widgets-intent",
            "wave_key": "w8b",
            "unit_key": "u1"
        })],
    );

    let out = brief(&mut f, Some(STORE), "w8b").unwrap();
    assert_eq!(out["wave"], "w8b");
    assert_eq!(out["brief"]["intent_key"], "widgets-intent");
    assert_eq!(out["open_questions"].as_array().unwrap().len(), 1);
    assert!(f.actions().is_empty(), "brief must be read-only");

    let txt = brief_text(&out);
    assert!(txt.contains("wave w8b intent=widgets-intent number=8 priority=1 state=running"));
    assert!(
        txt.contains(
            "question q1 to=user class=scope unit=u1 due=2026-12-16T00:00:00Z: Keep flag?"
        )
    );

    // Unknown wave is refused.
    let err = brief(&mut f, Some(STORE), "missing").unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("unknown_wave", "wave"));
}

// spec: specs/ap/wave.md#R8
#[test]
fn wave_result_reads_brief_and_result_rows_read_only() {
    let words = |w: &[&str]| w.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(matches!(
        parse(&words(&["result", "w8b", "--store", "/s", "--text"])),
        Ok(WaveCommand::Result(b)) if b.wave == "w8b" && b.store.as_deref() == Some("/s") && b.text
    ));
    assert!(matches!(
        parse(&words(&["result", "w8b"])),
        Ok(WaveCommand::Result(b)) if b.wave == "w8b" && b.store.is_none() && !b.text
    ));
    for bad in [
        &["result"][..],
        &["result", "w8b", "w9"],
        &["result", "w8b", "--store", "rel"],
        &["result", "w8b", "--store"],
        &["result", "w8b", "--text", "--text"],
        &["result", "w8b", "--store", "/a", "--store", "/b"],
        &["result", "w8b", "--dry-run"],
    ] {
        let e = parse(&words(bad)).unwrap_err();
        assert_eq!((e.code, e.field.as_str()), ("usage", "args"), "{bad:?}");
    }

    let mut f = F::new();
    let brief_row = json!({
        "wave": "w8b",
        "intent_key": "widgets-intent",
        "number": 8,
        "priority": 1,
        "state": "done",
        "design_path": "docs/design.md",
        "design_heading": "Wave 8b",
        "design_digest": "a".repeat(64),
        "plan_digest": "",
        "lead_session": "",
        "lead_lease_until": "",
        "limits": "auto",
        "limits_extra": "",
        "opened_at": "2026-12-15T00:00:00Z",
        "ended_at": "2026-12-16T00:00:00Z",
        "end_reason": "all units merged",
        "units": 2,
        "units_open": 0,
        "units_merged": 2,
        "open_questions": 0,
        "open_user_questions": 0,
        "decisions": 1,
        "active_holds": 0
    });
    f.sql_briefs.insert("w8b".into(), vec![brief_row.clone()]);
    let rows = vec![
        json!({"kind": "decision", "key": "d1", "state": "recorded", "detail": "Keep the flag.", "at": "2026-12-15T01:00:00Z"}),
        json!({"kind": "question", "key": "q1", "state": "answered", "detail": "yes", "at": "2026-12-15T02:00:00Z"}),
        json!({"kind": "unit", "key": "u1", "state": "merged", "detail": "b".repeat(40), "at": "2026-12-15T03:00:00Z"}),
        json!({"kind": "unit", "key": "u2", "state": "merged", "detail": null, "at": "2026-12-15T04:00:00Z"}),
    ];
    f.sql_results.insert("w8b".into(), rows.clone());

    let out = result(&mut f, Some(STORE), "w8b").unwrap();
    assert_eq!(
        out,
        json!({"status": "ok", "wave": "w8b", "brief": brief_row, "rows": rows})
    );
    // Strictly read-only: only the two SQL functions are called, nothing is applied.
    assert!(f.actions().is_empty(), "result must be read-only");
    let called: Vec<(String, String, Value)> = f
        .calls
        .iter()
        .map(|c| (c.0.clone(), c.1.join(" "), c.2["parameters"].clone()))
        .collect();
    assert!(
        called
            .iter()
            .all(|c| c.0 == "ont" && c.1.starts_with("fn ")),
        "{called:?}"
    );
    for name in ["sql_wave_brief", "sql_wave_result"] {
        assert!(
            called
                .iter()
                .any(|c| c.1.starts_with(&format!("fn {name}")) && c.2 == json!({"wave": "w8b"})),
            "{name} not called with the wave: {called:?}"
        );
    }

    let txt = result_text(&out);
    assert_eq!(txt, result_text(&out), "text is deterministic");
    let unit_line = format!(
        "unit u1 state=merged at=2026-12-15T03:00:00Z: {}",
        "b".repeat(40)
    );
    let lines: Vec<&str> = txt.lines().collect();
    assert_eq!(
        lines,
        vec![
            "wave w8b intent=widgets-intent number=8 priority=1 state=done",
            "opened=2026-12-15T00:00:00Z ended=2026-12-16T00:00:00Z end_reason=all units merged",
            "counts units=2 open=0 merged=2 decisions=1 holds=0 open_questions=0 user_questions=0 rows=4",
            "decision d1 state=recorded at=2026-12-15T01:00:00Z: Keep the flag.",
            "question q1 state=answered at=2026-12-15T02:00:00Z: yes",
            unit_line.as_str(),
            "unit u2 state=merged at=2026-12-15T04:00:00Z: -",
        ]
    );

    // A known wave with no result rows still answers, and says so in text.
    f.sql_briefs
        .insert("w9".into(), vec![json!({"wave": "w9", "state": "planned"})]);
    let empty = result(&mut f, Some(STORE), "w9").unwrap();
    assert_eq!(empty["rows"], json!([]));
    assert!(result_text(&empty).ends_with("rows none\n"));

    // Unknown wave is refused before sql_wave_result is read.
    let before = f.calls.len();
    let err = result(&mut f, Some(STORE), "missing").unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("unknown_wave", "wave"));
    assert_eq!(f.calls.len(), before + 1, "only sql_wave_brief is read");
    assert!(f.actions().is_empty());
}

// spec: specs/ap/wave.md#R3
// spec: specs/ap/roles.md#R8
// spec: specs/ap/roles.md#R9
#[test]
fn wave_plan_refuses_stage_role_door_and_pc_principal() {
    let mut f = F::new();
    let plan_path = f.write_plan("p.json", &json!({"units": [unit_block("u1", &[], true)]}));

    // Non-lead ONT_ROLE (stage roles and service roles) refused before any store call.
    for role in [
        "stage",
        "implementer",
        "fixer",
        "verifier",
        "reviewer",
        "writer",
        "dispatch",
    ] {
        f.env.push(("ONT_ROLE".into(), role.into()));
        let err = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            ("role_not_admitted", "ONT_ROLE"),
            "{role}"
        );
        f.env.pop();
    }

    // Active stage door refused.
    f.env.push(("AP_DOOR".into(), "/tmp/door.sock".into()));
    let err = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("role_not_admitted", "AP_DOOR")
    );
    f.env.pop();

    // PC principal markers refused.
    f.env
        .push(("ONT_PRINCIPAL".into(), "ts:user@github".into()));
    let err = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("role_not_admitted", "principal")
    );
    f.env.pop();

    f.env.push(("AP_CHECK_HOST".into(), "pc".into()));
    let err = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("role_not_admitted", "principal")
    );
    f.env.pop();

    // Remote PC mode (AP_STORE_URL without --store) refused.
    f.store_url = Some(OsString::from("http://100.95.133.99:7432"));
    let mut remote_args = plan_args("w8b", &plan_path);
    remote_args.store = None;
    let err = plan(&mut f, &remote_args).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("remote_mode_unsupported", "verb")
    );
    f.store_url = None;

    assert!(
        f.calls.is_empty(),
        "refusals must happen before any store call"
    );

    // Explicit ONT_ROLE=lead is admitted and applies as role lead.
    f.env.push(("ONT_ROLE".into(), "lead".into()));
    let (summary, status) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(status, 0);
    assert_eq!(summary["added"], json!(["u1"]));
    assert_eq!(summary["readied"], json!(["u1"]));
}

// spec: specs/ap/wave.md#R4
#[test]
fn wave_plan_validates_plan_file_and_wave() {
    let mut f = F::new();
    // Missing plan file.
    let err = plan(&mut f, &plan_args("w8b", "/nonexistent/plan.json")).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("plan_unreadable", "plan_file")
    );

    // Wave mismatch inside JSON.
    let mismatch = f.write_plan("bad-wave.json", &json!({"wave": "other", "units": []}));
    let err = plan(&mut f, &plan_args("w8b", &mismatch)).unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("invalid_input", "wave"));

    // Duplicate unit keys.
    let dup = f.write_plan(
        "dup.json",
        &json!({"units": [unit_block("u1", &[], true), unit_block("u1", &[], true)]}),
    );
    let err = plan(&mut f, &plan_args("w8b", &dup)).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("invalid_input", "units.1.unit")
    );

    // Dependency cycle.
    let cyc = f.write_plan(
        "cyc.json",
        &json!({"units": [unit_block("u1", &["u2"], true), unit_block("u2", &["u1"], true)]}),
    );
    let err = plan(&mut f, &plan_args("w8b", &cyc)).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("dependency_cycle", "units")
    );

    // Unknown wave.
    let ok_plan = f.write_plan("ok.json", &json!({"units": []}));
    let err = plan(&mut f, &plan_args("no-such-wave", &ok_plan)).unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("unknown_wave", "wave"));

    // Done wave.
    f.modify("wave", "w8b", json!({"state": "done"}));
    let err = plan(&mut f, &plan_args("w8b", &ok_plan)).unwrap_err();
    assert_eq!((err.code, err.field.as_str()), ("wave_done", "wave"));
}

// spec: specs/ap/wave.md#R5
// spec: specs/ap/wave.md#R6
#[test]
fn wave_plan_adds_drafts_and_readies_only_when_deps_merged() {
    let mut f = F::new();
    // List u2 before u1 in the plan to verify topological add ordering as well as dep-gated ready.
    let mut u2 = unit_block("u2", &["u1"], true);
    u2.as_object_mut().unwrap().remove("use");
    u2["use_check"] = json!("Run u2 after u1 merges.");
    let plan_doc = json!({
        "wave": "w8b",
        "units": [u2, unit_block("u1", &[], true)]
    });
    let plan_path = f.write_plan("plan-w8b.json", &plan_doc);
    let expected_sha = sha(&std::fs::read(&plan_path).unwrap());

    // First run: both added as draft; u1 readied; u2 stays draft in waiting_deps.
    let (s1, code1) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(code1, 0, "{s1}");
    assert_eq!(s1["wave"], "w8b");
    assert_eq!(s1["plan_sha256"], expected_sha);
    assert_eq!(s1["added"], json!(["u1", "u2"]));
    assert_eq!(s1["existing"], json!([]));
    assert_eq!(s1["readied"], json!(["u1"]));
    assert_eq!(s1["waiting_deps"], json!(["u2"]));
    assert_eq!(s1["errors"], json!([]));
    assert_eq!(f.get("unit", "u1")["state"], "ready");
    assert_eq!(f.get("unit", "u1")["wave"], 8);
    assert_eq!(f.get("unit", "u2")["state"], "draft");
    assert_eq!(f.get("unit", "u2")["use"], "Run u2 after u1 merges.");

    // Second run before u1 merges: idempotent, no errors, u2 still waiting.
    let (s2, code2) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(code2, 0, "{s2}");
    assert_eq!(s2["added"], json!([]));
    assert_eq!(s2["existing"], json!(["u1", "u2"]));
    assert_eq!(s2["readied"], json!([]));
    assert_eq!(s2["waiting_deps"], json!(["u2"]));
    assert_eq!(s2["errors"], json!([]));

    // Simulate u1 merging -> third run readies u2!
    f.modify("unit", "u1", json!({"state": "merged"}));
    let (s3, code3) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(code3, 0, "{s3}");
    assert_eq!(s3["added"], json!([]));
    assert_eq!(s3["existing"], json!(["u1", "u2"]));
    assert_eq!(s3["readied"], json!(["u2"]));
    assert_eq!(s3["waiting_deps"], json!([]));
    assert_eq!(s3["errors"], json!([]));
    assert_eq!(f.get("unit", "u2")["state"], "ready");

    // Fourth run: complete no-op.
    let (s4, code4) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(code4, 0, "{s4}");
    assert_eq!(s4["added"], json!([]));
    assert_eq!(s4["existing"], json!(["u1", "u2"]));
    assert_eq!(s4["readied"], json!([]));
    assert_eq!(s4["waiting_deps"], json!([]));
}

// spec: specs/ap/wave.md#R6
#[test]
fn wave_plan_waits_on_depends_delivered_until_installed() {
    let mut f = F::new();
    let head = git(&f.t.join("deliver/widgets"), &["rev-parse", "HEAD"]);
    f.put(
        "unit",
        "u-prev",
        json!({
            "lane": "objective",
            "class": "plain",
            "intent": oid("intent", "widgets-intent"),
            "objective": "Previous unit.",
            "repository": "invented/widgets",
            "state": "merged",
            "merged_commit": head,
        }),
    );
    let mut u_next = unit_block("u-next", &["u-prev"], true);
    u_next["depends_delivered"] = json!(["u-prev"]);
    let plan_path = f.write_plan("deliv.json", &json!({"units": [u_next]}));

    // Without delivery record, u-next stays draft in waiting_deps even though u-prev is merged.
    let (s1, c1) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(c1, 0, "{s1}");
    assert_eq!(s1["added"], json!(["u-next"]));
    assert_eq!(s1["readied"], json!([]));
    assert_eq!(s1["waiting_deps"], json!(["u-next"]));
    assert_eq!(f.get("unit", "u-next")["state"], "draft");

    // Record delivery covering invented/widgets at `head` -> u-next is readied.
    f.deliver_request = Some(json!({
        "repository": "invented/widgets",
        "state": f.p("deliver"),
    }));
    f.deliver_record = Some(json!({
        "end": "installed",
        "target": "/usr/local/bin/ap",
        "tip": head,
    }));
    let (s2, c2) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(c2, 0, "{s2}");
    assert_eq!(s2["existing"], json!(["u-next"]));
    assert_eq!(s2["readied"], json!(["u-next"]));
    assert_eq!(s2["waiting_deps"], json!([]));
    assert_eq!(f.get("unit", "u-next")["state"], "ready");
}

// spec: specs/ap/wave.md#R7
#[test]
fn wave_plan_flags_empty_acceptance_needs_writer_and_write_flag_skips_page_look() {
    let mut f = F::new();
    let plan_path = f.write_plan(
        "writer.json",
        &json!({"units": [unit_block("u-empty", &[], false)]}),
    );

    // Dry-run makes zero store writes.
    let mut dry = plan_args("w8b", &plan_path);
    dry.dry_run = true;
    let (sd, cd) = plan(&mut f, &dry).unwrap();
    assert_eq!(cd, 0, "{sd}");
    assert_eq!(sd["dry_run"], true);
    assert_eq!(sd["added"], json!(["u-empty"]));
    assert_eq!(sd["needs_writer"], json!(["u-empty"]));
    assert!(f.actions().is_empty(), "dry-run must not apply actions");

    // Without --write: adds draft, leaves draft in needs_writer, does not ready.
    let (s1, c1) = plan(&mut f, &plan_args("w8b", &plan_path)).unwrap();
    assert_eq!(c1, 0, "{s1}");
    assert_eq!(s1["added"], json!(["u-empty"]));
    assert_eq!(s1["readied"], json!([]));
    assert_eq!(s1["needs_writer"], json!(["u-empty"]));
    assert_eq!(f.get("unit", "u-empty")["state"], "draft");

    // With --write: invokes `ap unit write` (no page look for repo unit), then readies!
    f.writer_answers.push_back(json!({
        "interface": "1. Filled by writer.",
        "acceptance": [{"check": "test -f src/lib.rs", "kind": "invariant"}],
        "write_set": ["src/lib.rs"]
    }));
    let mut with_write = plan_args("w8b", &plan_path);
    with_write.write = true;
    let (s2, c2) = plan(&mut f, &with_write).unwrap();
    assert_eq!(c2, 0, "{s2}");
    assert_eq!(s2["existing"], json!(["u-empty"]));
    assert_eq!(s2["readied"], json!(["u-empty"]));
    assert_eq!(s2["needs_writer"], json!([]));
    assert_eq!(f.get("unit", "u-empty")["state"], "ready");
    assert!(
        f.bodies("start_unit_review").is_empty(),
        "repo unit must not run a page look"
    );
}

/// A block of a compiled plan (R9): no free-text `use`, a typed `use_check` of the kind `owed`.
fn compiled_block(key: &str, deps: &[&str]) -> Value {
    let mut b = unit_block(key, deps, true);
    b.as_object_mut().unwrap().remove("use");
    b["use_check"] = json!({"kind": "owed", "event": format!("{key}_used")});
    b
}
impl F {
    /// The plan `doc` written as `name`, its digest stored as the wave's `plan_digest`: the wave compiled.
    fn compiled(&mut self, name: &str, doc: &Value) -> String {
        let path = self.write_plan(name, doc);
        let digest = sha(&std::fs::read(&path).unwrap());
        self.modify("wave", "w8b", json!({"plan_digest": digest}));
        path
    }
}

// spec: specs/ap/wave.md#R9
#[test]
fn wave_plan_refuses_a_compiled_plan_that_is_not_strict() {
    let cases: Vec<(&str, Value, &str, Value)> = vec![
        (
            "open",
            json!({"open": ["Which widget first?"], "units": [compiled_block("u1", &[])]}),
            "open",
            json!(["Which widget first?"]),
        ),
        (
            "block open",
            json!({"units": [{"open": "Who uses it?"}]}),
            "units.0.open",
            json!("Who uses it?"),
        ),
        (
            "objective",
            json!({"units": [{"objective": " "}]}),
            "units.0.objective",
            Value::Null,
        ),
        (
            "no acceptance",
            json!({"units": [{"acceptance": null}]}),
            "units.0.acceptance",
            Value::Null,
        ),
        (
            "empty acceptance",
            json!({"units": [{"acceptance": []}]}),
            "units.0.acceptance",
            Value::Null,
        ),
        (
            "acceptance kind",
            json!({"units": [{"acceptance": [{"check": "true", "kind": "manual"}]}]}),
            "units.0.acceptance",
            Value::Null,
        ),
        (
            "free text use",
            json!({"units": [{"use": "Run it."}]}),
            "units.0.use",
            json!("free_text"),
        ),
        (
            "no use_check",
            json!({"units": [{"use_check": null}]}),
            "units.0.use_check",
            json!("missing"),
        ),
        (
            "text use_check",
            json!({"units": [{"use_check": "Run u1 after deploy."}]}),
            "units.0.use_check",
            json!("not_typed"),
        ),
        (
            "unknown kind",
            json!({"units": [{"use_check": {"kind": "manual"}}]}),
            "units.0.use_check",
            json!("kind"),
        ),
        (
            "owed without event",
            json!({"units": [{"use_check": {"kind": "owed", "event": ""}}]}),
            "units.0.use_check",
            json!("event"),
        ),
        (
            "owed too long",
            json!({"units": [{"use_check": {"kind": "owed", "event": "e".repeat(201)}}]}),
            "units.0.use_check",
            json!("event"),
        ),
        (
            "owed other member",
            json!({"units": [{"use_check": {"kind": "owed", "event": "e", "argv": ["/bin/true"]}}]}),
            "units.0.use_check",
            json!("unknown_member_argv"),
        ),
    ];
    for (name, change, field, detail) in cases {
        let mut f = F::new();
        let mut doc = json!({"units": [compiled_block("u1", &[])]});
        // A change of `units` changes the first block's members; any other member is the plan's.
        for (k, v) in change.as_object().unwrap() {
            if k == "units" && v[0].get("unit").is_none() {
                for (m, x) in v[0].as_object().unwrap() {
                    doc["units"][0][m] = x.clone();
                }
            } else {
                doc[k] = v.clone();
            }
        }
        let path = f.compiled("plan.json", &doc);
        let err = plan(&mut f, &plan_args("w8b", &path)).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str(), err.detail.clone()),
            ("plan_not_compiled", field, detail),
            "{name}"
        );
        assert!(f.actions().is_empty(), "{name}: {:?}", f.actions());
        assert!(!f.t.join("units/waves/w8b.json").exists(), "{name}");
    }
    // A plan not of the stored digest.
    let mut f = F::new();
    let path = f.compiled("plan.json", &json!({"units": [compiled_block("u1", &[])]}));
    let other = f.write_plan("other.json", &json!({"units": [compiled_block("u2", &[])]}));
    let err = plan(&mut f, &plan_args("w8b", &other)).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("plan_digest_mismatch", "plan_file")
    );
    assert!(f.actions().is_empty());
    // The stored digest's plan passes; a store and a command check are typed as well.
    let mut doc = json!({"units": [compiled_block("u1", &[]), compiled_block("u2", &["u1"]),
        compiled_block("u3", &["u1"])]});
    doc["units"][1]["use_check"] = json!({"kind": "command", "argv": ["/usr/bin/true"]});
    doc["units"][2]["use_check"] =
        json!({"kind": "store", "fn": "sql_wave_brief", "pointer": "", "equals": true});
    let path = f.compiled("plan.json", &doc);
    let (s, code) = plan(&mut f, &plan_args("w8b", &path)).unwrap();
    assert_eq!(code, 0, "{s}");
    assert_eq!(s["added"], json!(["u1", "u2", "u3"]));
    assert_eq!(s["errors"], json!([]));
}

// spec: specs/ap/wave.md#R9
// spec: specs/ap/wave.md#R5
// spec: specs/ap/wave.md#R11
#[test]
fn wave_plan_admits_an_owed_use_check_and_keeps_the_compiled_plan() {
    let mut f = F::new();
    let doc =
        json!({"wave": "w8b", "units": [compiled_block("u1", &[]), compiled_block("u2", &["u1"])]});
    let path = f.compiled("plan-w8b.json", &doc);
    // A dry run keeps no copy.
    let mut dry = plan_args("w8b", &path);
    dry.dry_run = true;
    let (sd, cd) = plan(&mut f, &dry).unwrap();
    assert_eq!(cd, 0, "{sd}");
    assert!(!f.t.join("units/waves/w8b.json").exists());
    let (s, code) = plan(&mut f, &plan_args("w8b", &path)).unwrap();
    assert_eq!(code, 0, "{s}");
    assert_eq!(s["added"], json!(["u1", "u2"]));
    assert_eq!(s["readied"], json!(["u1"]));
    assert_eq!(s["errors"], json!([]));
    assert_eq!(
        f.get("unit", "u2")["use"],
        r#"use_check: {"event":"u2_used","kind":"owed"}"#
    );
    // The copy `ap work` reads: the plan's bytes, mode 0600, its directory 0700.
    let kept = f.t.join("units/waves/w8b.json");
    assert_eq!(std::fs::read(&kept).unwrap(), std::fs::read(&path).unwrap());
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&kept), 0o600);
    assert_eq!(mode(&f.t.join("units/waves")), 0o700);
    assert!(!f.t.join("units/waves/w8b.json.new").exists());
}

// spec: specs/ap/wave.md#R7
// spec: specs/ap/wave.md#R9
#[test]
fn wave_plan_of_a_compiled_wave_never_falls_back_to_the_writer() {
    let mut f = F::new();
    let mut block = compiled_block("u1", &[]);
    block["acceptance"] = json!([]);
    let path = f.compiled("plan.json", &json!({"units": [block]}));
    let mut with_write = plan_args("w8b", &path);
    with_write.write = true;
    let err = plan(&mut f, &with_write).unwrap_err();
    assert_eq!(err.code, "plan_not_compiled");
    assert!(f.actions().is_empty());
    assert!(f.writer_answers.is_empty());
}

// spec: specs/ap/wave.md#R10
#[test]
fn wave_plan_fills_the_omitted_tiers_from_the_routing_map() {
    let mut doc = json!({"units": [compiled_block("u1", &[]), compiled_block("u2", &["u1"])]});
    for k in ["implementer", "verifier"] {
        doc["units"][0].as_object_mut().unwrap().remove(k);
    }
    // u2 names its implementer, the map fills only its verifier.
    doc["units"][1].as_object_mut().unwrap().remove("verifier");
    // Without the member `routing` an omitted tier is refused.
    let mut f = F::new();
    let path = f.compiled("plan.json", &doc);
    let err = plan(&mut f, &plan_args("w8b", &path)).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str(), err.detail.clone()),
        (
            "plan_not_compiled",
            "units.0.implementer",
            json!("no_routing")
        )
    );
    assert!(f.actions().is_empty());
    // With it: the row of the kind, else `default`, at effort `high`.
    let mut f = F::new();
    let policy_path = f.t.join("policy.json");
    let mut policy: Value = serde_json::from_slice(&std::fs::read(&policy_path).unwrap()).unwrap();
    policy["routing"] = json!({"order": [["claude", "sonnet"], ["claude", "opus"]],
        "large_lines": 400,
        "map": {
            "default": {"small": {"implementer": ["claude", "sonnet"], "verifier": ["claude", "opus"]},
                "large": {"implementer": ["claude", "opus"], "verifier": ["claude", "opus"]}}},
        "bar": {"rate": 0.4, "window_days": 7, "min_merged": 3}});
    std::fs::write(&policy_path, policy.to_string()).unwrap();
    let path = f.compiled("plan.json", &doc);
    let (s, code) = plan(&mut f, &plan_args("w8b", &path)).unwrap();
    assert_eq!(code, 0, "{s}");
    assert_eq!(s["added"], json!(["u1", "u2"]));
    assert_eq!(s["errors"], json!([]));
    let u1 = f.get("unit", "u1");
    assert_eq!(
        (u1["implementer"].clone(), u1["verifier"].clone()),
        (
            json!({"runtime": "claude", "model": "sonnet", "effort": "high"}),
            json!({"runtime": "claude", "model": "opus", "effort": "high"})
        )
    );
    let u2 = f.get("unit", "u2");
    assert_eq!(
        u2["implementer"],
        json!({"runtime": "claude", "model": "opus", "effort": "high"})
    );
    assert_eq!(
        u2["verifier"],
        json!({"runtime": "claude", "model": "opus", "effort": "high"})
    );
}

// spec: specs/ap/wave.md#R12
// spec: specs/ap/wave.md#R6
#[test]
fn wave_plan_readies_no_draft_of_a_blocked_wave() {
    let mut f = F::new();
    f.modify("wave", "w8b", json!({"state": "blocked"}));
    let path = f.write_plan(
        "plan.json",
        &json!({"units": [unit_block("u1", &[], true)]}),
    );
    let (s, code) = plan(&mut f, &plan_args("w8b", &path)).unwrap();
    assert_eq!(code, 0, "{s}");
    assert_eq!(s["added"], json!(["u1"]));
    assert_eq!(s["readied"], json!([]));
    assert_eq!(s["wave_blocked"], json!(["u1"]));
    assert_eq!(f.get("unit", "u1")["state"], "draft");
    assert!(f.bodies("ready_unit").is_empty());
    // The wave running again: the next run readies it.
    f.modify("wave", "w8b", json!({"state": "running"}));
    let (s, code) = plan(&mut f, &plan_args("w8b", &path)).unwrap();
    assert_eq!(code, 0, "{s}");
    assert_eq!(s["readied"], json!(["u1"]));
    assert_eq!(s["wave_blocked"], json!([]));
    // A wave without a plan_digest keeps no copy and reads a free-text `use` as before.
    assert!(!f.t.join("units/waves").exists());
    assert_eq!(f.get("unit", "u1")["use"], "Run u1 after deploy.");
}
