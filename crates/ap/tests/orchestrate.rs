//! Integration and unit tests for the durable event orchestrator (`ap orchestrate`,
//! `specs/ap/orchestrate.md` R1 to R12).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]

use ap::host::{Answer, Failure, Reply, System};
use ap::orchestrate::{
    AutomationRule, DELIVER_RUN, DELIVER_TERMINAL, DeliverClass, DurableState, EmitRequest,
    EventKind, LEAD_START, Orchestrator, OutboxEntry, RiskTier, RuleCondition, SessionAffinity,
    SessionState, StartRequest, StepRequest, UNIT_USED, UseCheck, UseCheckSource, classify_deliver,
    default_quota_weekly_low_rule, effect_request_id, iso_week_year, parse_use_check,
    rule_effect_role, rule_effect_role_for_euid, use_check_command, use_check_service,
    use_check_unit_args,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn f_sha(key: &str) -> String {
    let mut h = Sha256::new();
    h.update(key.as_bytes());
    let d = h.finalize();
    let hex: String = d.iter().map(|b| format!("{b:02x}")).collect();
    format!("finding_sha12:{}", &hex[..12])
}

fn f_ev(key: &str) -> String {
    format!("finding-urgent:{}", f_sha(key))
}
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ap-orch-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn sample_start(id: &str) -> StartRequest {
    StartRequest {
        id: id.to_owned(),
        unit: Some("u-orch-1".to_owned()),
        intent: Some("i-v2".to_owned()),
        risk_tier: RiskTier::Medium,
        runtime: "claude".to_owned(),
        model: "claude-opus-4-6".to_owned(),
        effort: "high".to_owned(),
        account: "/var/lib/agent-platform/accounts/a".to_owned(),
        start_running: false,
    }
}

fn run_ap_cli(args: &[&str], stdin_body: Option<&Value>) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ap"));
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_body.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().unwrap();
    if let Some(body) = stdin_body {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(body.to_string().as_bytes()).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

// spec: specs/ap/orchestrate.md#R1
// spec: specs/ap/orchestrate.md#R3
// spec: specs/ap/orchestrate.md#R4
#[test]
fn idempotent_step_run_replay_deduplicates_ledger() {
    let dir = TempDir::new("replay");
    let orch = Orchestrator::new(dir.path());

    let (sess, existed) = orch
        .start_session(&sample_start("sess-1"), t(1_795_000_000))
        .unwrap();
    assert!(!existed);
    assert_eq!(sess.state, SessionState::Queued);
    assert_eq!(sess.risk_tier, RiskTier::Medium);
    assert_eq!(sess.ledger_seq, 1);

    // First execution records seq 2.
    let first = orch
        .step_run(
            "sess-1",
            "idem-build-1",
            "cargo_check",
            "ok",
            json!({"artifacts": ["ap"], "warnings": 0}),
            t(1_795_000_010),
        )
        .unwrap();
    assert!(!first.replayed);
    assert_eq!(first.event.seq, 2);
    assert_eq!(first.event.kind, EventKind::StepRun);
    assert_eq!(first.session.state, SessionState::Running);
    assert_eq!(first.session.ledger_seq, 2);

    // Replay with the same (session, idempotency_key) short-circuits and returns cached result.
    let replay = orch
        .step_run(
            "sess-1",
            "idem-build-1",
            "cargo_check",
            "different_outcome_ignored",
            json!({"different": true}),
            t(1_795_000_020),
        )
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.event.seq, first.event.seq);
    assert_eq!(replay.event.outcome, "ok");
    assert_eq!(replay.event.payload_digest, first.event.payload_digest);
    assert_eq!(
        replay.event.payload,
        json!({"artifacts": ["ap"], "warnings": 0})
    );
    assert_eq!(replay.session.ledger_seq, 2);

    // Durable ledger on disk has exactly 2 events (session_start + 1 step_run, no duplicate!).
    let ledger = orch.ledger().unwrap();
    assert_eq!(ledger.len(), 2);
    assert_eq!(ledger[0].seq, 1);
    assert_eq!(ledger[1].seq, 2);
}

// spec: specs/ap/orchestrate.md#R5
#[test]
fn signal_wait_and_signal_recv_zero_compute_suspend_resume() {
    let dir = TempDir::new("signal");
    let orch = Orchestrator::new(dir.path());

    orch.start_session(&sample_start("sess-sig"), t(1_795_000_000))
        .unwrap();

    // Suspend on human approval signal (zero compute).
    let wait = orch
        .signal_wait(
            "sess-sig",
            "lead_approval",
            Some("wait-approval-1"),
            Some("await_approval"),
            t(1_795_000_005),
        )
        .unwrap();
    assert!(!wait.replayed);
    assert!(wait.suspended);
    assert!(wait.zero_compute);
    assert_eq!(wait.session.state, SessionState::WaitingSignal);
    assert_eq!(wait.session.signal_kind.as_deref(), Some("lead_approval"));

    // While waiting, running a new step is refused until woken.
    let err = orch
        .step_run(
            "sess-sig",
            "step-while-waiting",
            "noop",
            "ok",
            json!({}),
            t(1_795_000_006),
        )
        .unwrap_err();
    assert_eq!(err.code, "session_waiting_signal");

    // Wrong signal kind is refused.
    let mismatch = orch
        .signal_recv(
            "sess-sig",
            "ci_passed",
            json!({}),
            None,
            None,
            t(1_795_000_007),
        )
        .unwrap_err();
    assert_eq!(mismatch.code, "signal_mismatch");

    // Delivering matching signal wakes the session cleanly.
    let woken = orch
        .signal_recv(
            "sess-sig",
            "lead_approval",
            json!({"approved_by": "lead", "commit": "abc1234"}),
            Some("recv-approval-1"),
            Some(SessionState::Running),
            t(1_795_000_010),
        )
        .unwrap();
    assert!(woken.woken);
    assert!(!woken.replayed);
    assert_eq!(woken.event.kind, EventKind::SignalRecv);
    assert_eq!(woken.session.state, SessionState::Running);
    assert_eq!(woken.session.signal_kind, None);

    // After waking, steps proceed normally.
    let post = orch
        .step_run(
            "sess-sig",
            "step-after-wake",
            "merge",
            "ok",
            json!({"merged": true}),
            t(1_795_000_015),
        )
        .unwrap();
    assert!(!post.replayed);
    assert_eq!(post.session.state, SessionState::Running);
}

// spec: specs/ap/orchestrate.md#R2
#[test]
fn l3_session_affinity_immutable_across_steps_signals_and_ticks() {
    let dir = TempDir::new("affinity");
    let orch = Orchestrator::new(dir.path());

    let (started, _) = orch
        .start_session(&sample_start("sess-l3"), t(1_795_000_000))
        .unwrap();
    let pinned: SessionAffinity = started.affinity();

    // Restarting same session id with different model/account is refused `affinity_immutable`.
    let mut mutated = sample_start("sess-l3");
    mutated.model = "claude-sonnet-4-6".to_owned();
    let err = orch.start_session(&mutated, t(1_795_000_001)).unwrap_err();
    assert_eq!(err.code, "affinity_immutable");

    // Step attempting to override affinity is refused `affinity_immutable`.
    let step_override = StepRequest {
        session: "sess-l3".to_owned(),
        kind: "step_run".to_owned(),
        idempotency_key: Some("k1".to_owned()),
        step_name: Some("work".to_owned()),
        outcome: Some("ok".to_owned()),
        signal_kind: None,
        payload: json!({}),
        runtime: None,
        model: None,
        effort: Some("low".to_owned()),
        account: None,
    };
    let err2 = orch
        .execute_step(&step_override, t(1_795_000_002))
        .unwrap_err();
    assert_eq!(err2.code, "affinity_immutable");

    // Suspend, wake via inbox event + tick, and fire an Automate rule on the session.
    orch.signal_wait("sess-l3", "pr_ready", None, None, t(1_795_000_003))
        .unwrap();
    orch.upsert_rule(AutomationRule {
        name: "on-pr-ready".to_owned(),
        event_kind: "github_pr".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: None,
        request: None,
    })
    .unwrap();
    orch.emit_event(
        &EmitRequest {
            id: Some("evt-pr-1".to_owned()),
            event_kind: "github_pr".to_owned(),
            session: Some("sess-l3".to_owned()),
            signal_kind: Some("pr_ready".to_owned()),
            payload: json!({"pr": 42}),
        },
        t(1_795_000_010),
    )
    .unwrap();
    let tick = orch.tick(t(1_795_000_011)).unwrap();
    assert_eq!(tick.signals_delivered, 1);
    assert_eq!(tick.rules_fired, 1);

    // Pinned affinity is byte-for-byte identical after suspend, inbox wake, and Automate rule firing.
    let status = orch.status().unwrap();
    let after = status.sessions.iter().find(|s| s.id == "sess-l3").unwrap();
    assert_eq!(after.affinity(), pinned);
    assert_eq!(after.state, SessionState::Queued);
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R7
#[test]
fn automate_rule_matching_cooldown_and_fallback() {
    let dir = TempDir::new("automate");
    let orch = Orchestrator::new(dir.path());
    orch.start_session(&sample_start("sess-auto"), t(1_795_000_000))
        .unwrap();

    let mut match_fields = BTreeMap::new();
    match_fields.insert("severity".to_owned(), json!("urgent"));
    orch.upsert_rule(AutomationRule {
        name: "urgent-triage".to_owned(),
        event_kind: "finding_opened".to_owned(),
        condition: RuleCondition {
            always: false,
            match_fields,
            contains_field: Some("summary".to_owned()),
            contains_value: Some("disk".to_owned()),
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: Some("notify:local".to_owned()),
        enabled: true,
        cooldown_seconds: 300,
        last_fired_at: None,
        max_retries: None,
        request: None,
    })
    .unwrap();

    // 1. Unmatched condition (info severity) -> does not fire.
    orch.emit_event(
        &EmitRequest {
            id: Some("e-info".to_owned()),
            event_kind: "finding_opened".to_owned(),
            session: Some("sess-auto".to_owned()),
            signal_kind: None,
            payload: json!({"severity": "info", "summary": "disk ok"}),
        },
        t(1_795_000_010),
    )
    .unwrap();
    let r1 = orch.tick(t(1_795_000_011)).unwrap();
    assert_eq!(r1.events_processed, 1);
    assert_eq!(r1.rules_fired, 0);
    assert_eq!(r1.cooldown_skipped, 0);

    // 2. Matching event fires primary effect and starts cooldown.
    orch.emit_event(
        &EmitRequest {
            id: Some("e-urgent-1".to_owned()),
            event_kind: "finding_opened".to_owned(),
            session: Some("sess-auto".to_owned()),
            signal_kind: None,
            payload: json!({"severity": "urgent", "summary": "disk below 10 GiB"}),
        },
        t(1_795_000_020),
    )
    .unwrap();
    let r2 = orch.tick(t(1_795_000_025)).unwrap();
    assert_eq!(r2.rules_fired, 1);
    assert_eq!(r2.executions[0].status, "fired");
    assert_eq!(r2.executions[0].action, "notify:local");

    // 3. Second matching event within 300s cooldown is skipped with `cooldown_skipped`.
    orch.emit_event(
        &EmitRequest {
            id: Some("e-urgent-2".to_owned()),
            event_kind: "finding_opened".to_owned(),
            session: Some("sess-auto".to_owned()),
            signal_kind: None,
            payload: json!({"severity": "urgent", "summary": "disk still low"}),
        },
        t(1_795_000_100),
    )
    .unwrap();
    let r3 = orch.tick(t(1_795_000_100)).unwrap();
    assert_eq!(r3.rules_fired, 0);
    assert_eq!(r3.cooldown_skipped, 1);
    assert_eq!(r3.executions[0].status, "cooldown_skipped");

    // 4. After cooldown expires (> 325s), a failing primary effect retries up to max_retries (default 3)
    // and then runs fallback_action once, staging its outbox line once!
    orch.emit_event(
        &EmitRequest {
            id: Some("e-urgent-3".to_owned()),
            event_kind: "finding_opened".to_owned(),
            session: Some("sess-auto".to_owned()),
            signal_kind: None,
            payload: json!({
                "severity": "urgent",
                "summary": "disk critical",
                "simulate_effect_failure": true
            }),
        },
        t(1_795_000_400),
    )
    .unwrap();
    let r4 = orch.tick(t(1_795_000_400)).unwrap();
    assert_eq!(r4.rules_fired, 0);
    assert_eq!(r4.fallback_fired, 0);
    assert_eq!(r4.executions[0].status, "effect_failed");
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    // Retries 1 & 2 still fail without firing fallback or adding duplicate effect_failed.
    for tick_at in [1_795_000_401, 1_795_000_402] {
        let retry = orch.tick(t(tick_at)).unwrap();
        assert_eq!(retry.fallback_fired, 0);
        assert!(retry.executions.is_empty());
    }

    // Retry 3 (max_retries exhausted) runs fallback once and stages its outbox line once.
    let r_fb = orch.tick(t(1_795_000_403)).unwrap();
    assert_eq!(r_fb.rules_fired, 0);
    assert_eq!(r_fb.fallback_fired, 1);
    assert_eq!(r_fb.executions[0].status, "fallback_fired");
    assert_eq!(r_fb.executions[0].action, "notify:local");
    let outbox = fs::read_to_string(dir.path().join("outbox.jsonl")).unwrap();
    assert_eq!(outbox.lines().count(), 2);

    // Fallback is not retried on subsequent ticks.
    let r_done = orch.tick(t(1_795_000_404)).unwrap();
    assert!(r_done.idle);
}

// spec: specs/ap/orchestrate.md#R8
#[test]
fn empty_inbox_idle_tick_does_zero_work_and_zero_writes() {
    let dir = TempDir::new("idle");
    let absent_sub = dir.path().join("uninitialized");
    let orch = Orchestrator::new(&absent_sub);

    // Idle tick on non-existent state dir performs zero writes and does not create files.
    let idle1 = orch.tick(t(1_795_000_000)).unwrap();
    assert!(idle1.idle);
    assert_eq!(idle1.events_processed, 0);
    assert!(!absent_sub.exists());

    // After starting a session, an idle tick with empty inbox leaves state.json mtime/bytes untouched.
    orch.start_session(&sample_start("sess-idle"), t(1_795_000_010))
        .unwrap();
    let state_bytes_before = fs::read(absent_sub.join("state.json")).unwrap();
    let ledger_len_before = orch.ledger().unwrap().len();

    let idle2 = orch.tick(t(1_795_000_020)).unwrap();
    assert!(idle2.idle);
    assert_eq!(idle2.events_processed, 0);
    assert_eq!(idle2.ready_sessions, vec!["sess-idle".to_owned()]);
    assert_eq!(
        fs::read(absent_sub.join("state.json")).unwrap(),
        state_bytes_before
    );
    assert_eq!(orch.ledger().unwrap().len(), ledger_len_before);
}

// spec: specs/ap/orchestrate.md#R1
// spec: specs/ap/orchestrate.md#R7
// spec: specs/ap/orchestrate.md#R8
// spec: specs/ap/orchestrate.md#R9
#[test]
fn cli_end_to_end_and_systemd_units_match_contract() {
    let dir = TempDir::new("cli");
    let sd = dir.path().to_str().unwrap();

    // 1. start
    let (code, out, err) = run_ap_cli(
        &["orchestrate", "start", "--state-dir", sd],
        Some(&json!({
            "id": "cli-sess-1",
            "unit": "u-cli",
            "intent": "i-cli",
            "risk_tier": "high",
            "runtime": "agy",
            "model": "gemini-3.1-pro",
            "effort": "high",
            "account": "/root/.agy-accounts/a"
        })),
    );
    assert_eq!(code, 0, "stderr: {err}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["status"], "ok");
    assert_eq!(v["session"]["state"], "queued");

    // 2. step (step_run) + replay
    let step_body = json!({
        "session": "cli-sess-1",
        "kind": "step_run",
        "idempotency_key": "cli-k1",
        "step_name": "verify",
        "outcome": "ok",
        "payload": {"passed": 10}
    });
    let (c1, o1, _) = run_ap_cli(
        &["orchestrate", "step", "--state-dir", sd],
        Some(&step_body),
    );
    assert_eq!(c1, 0);
    let v1: Value = serde_json::from_str(o1.trim()).unwrap();
    assert_eq!(v1["replayed"], false);

    let (c2, o2, _) = run_ap_cli(
        &["orchestrate", "step", "--state-dir", sd],
        Some(&step_body),
    );
    assert_eq!(c2, 0);
    let v2: Value = serde_json::from_str(o2.trim()).unwrap();
    assert_eq!(v2["replayed"], true);
    assert_eq!(v2["event"]["seq"], v1["event"]["seq"]);

    // 3. step (signal_wait) -> signal
    let (c3, o3, _) = run_ap_cli(
        &["orchestrate", "step", "--state-dir", sd],
        Some(&json!({
            "session": "cli-sess-1",
            "kind": "signal_wait",
            "signal_kind": "gate_green"
        })),
    );
    assert_eq!(c3, 0);
    let v3: Value = serde_json::from_str(o3.trim()).unwrap();
    assert_eq!(v3["suspended"], true);

    let (c4, o4, _) = run_ap_cli(
        &["orchestrate", "signal", "--state-dir", sd],
        Some(&json!({
            "session": "cli-sess-1",
            "signal_kind": "gate_green",
            "payload": {"checks": "green"}
        })),
    );
    assert_eq!(c4, 0);
    let v4: Value = serde_json::from_str(o4.trim()).unwrap();
    assert_eq!(v4["woken"], true);

    // 4. emit + tick + status
    let (c5, _, _) = run_ap_cli(
        &["orchestrate", "emit", "--state-dir", sd],
        Some(&json!({"event_kind": "heartbeat", "payload": {"ok": true}})),
    );
    assert_eq!(c5, 0);

    let (c6, o6, _) = run_ap_cli(&["orchestrate", "tick", "--state-dir", sd], None);
    assert_eq!(c6, 0);
    let v6: Value = serde_json::from_str(o6.trim()).unwrap();
    assert_eq!(v6["idle"], false);
    assert_eq!(v6["events_processed"], 1);

    let (c7, o7, _) = run_ap_cli(&["orchestrate", "status", "--state-dir", sd], None);
    assert_eq!(c7, 0);
    let v7: Value = serde_json::from_str(o7.trim()).unwrap();
    assert_eq!(v7["sessions_count"], 1);
    assert_eq!(v7["inbox_depth"], 0);
    assert_eq!(v7["ledger_count"], 4);

    // 5. Verify systemd unit files match R9 confinement and 5-minute sweep fallback.
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let svc = fs::read_to_string(repo_root.join("deploy/ap-orchestrate.service")).unwrap();
    assert!(svc.contains("ExecStart=/usr/local/bin/ap orchestrate tick"));
    assert!(svc.contains("CPUQuota=15%"));
    assert!(svc.contains("Environment=ONT_ROLE=dispatch"));
    assert!(svc.contains("NoNewPrivileges=yes"));
    assert!(svc.contains("UMask=0077"));
    assert!(svc.contains("StateDirectory=agent-platform/orchestrator"));
    let timer = fs::read_to_string(repo_root.join("deploy/ap-orchestrate.timer")).unwrap();
    assert!(timer.contains("OnUnitInactiveSec=5min"));
}

struct RecordedCall {
    program: String,
    args: Vec<String>,
    input: Value,
    env: Vec<(String, String)>,
}

#[derive(Default)]
struct FakeOnt {
    calls: Vec<RecordedCall>,
    replies: VecDeque<(bool, Value)>,
    /// A program whose next call passes `Host::call`'s bound (`process_failed`, cause `timeout`).
    timeout_program: Option<&'static str>,
    /// The level reads (R21, R22, R23): `ont search` of these object types answers these objects
    /// without a scripted reply; other searches pop one.
    searches: BTreeMap<String, Vec<Value>>,
    /// `ont fn sql_wave_exceptions`: the rows of each wave (none when absent), unscripted.
    wave_rows: BTreeMap<String, Vec<Value>>,
    /// With `hosts`, `systemctl`, `systemd-run` and `ap` answer without a scripted reply:
    /// `systemctl show` prints `units[<unit>]` (not-found when absent), `systemd-run` succeeds
    /// unless `systemd_run_fails`, and `ap` answers `ap_reply` (success when none).
    hosts: bool,
    units: BTreeMap<String, String>,
    systemd_run_fails: bool,
    ap_reply: Option<(bool, Value)>,
    /// The policy file `crate::lead::policy` reads.
    policy: Option<PathBuf>,
}

impl FakeOnt {
    fn push_ok(&mut self, body: Value) {
        self.replies.push_back((true, body));
    }

    fn push_refused(&mut self, body: Value) {
        self.replies.push_back((false, body));
    }
}

impl System for FakeOnt {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        self.calls.push(RecordedCall {
            program: program.to_owned(),
            args: args.to_vec(),
            input: input.clone(),
            env: Vec::new(),
        });
        if self.timeout_program == Some(program) {
            self.timeout_program = None;
            return Err(Failure {
                code: "process_failed",
                field: program.to_owned(),
                detail: json!({"cause": "timeout", "ms": 330_000, "bound_ms": 330_000}),
            });
        }
        if let Some(reply) = self.auto_reply(program, args, input) {
            return Ok(reply);
        }
        self.scripted()
    }

    fn call_env(
        &mut self,
        program: &str,
        args: &[String],
        input: &Value,
        _ms: u64,
        env: &[(&str, &str)],
    ) -> Answer {
        self.calls.push(RecordedCall {
            program: program.to_owned(),
            args: args.to_vec(),
            input: input.clone(),
            env: env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        });
        if let Some(reply) = self.auto_reply(program, args, input) {
            return Ok(reply);
        }
        self.scripted()
    }

    /// A fixed home without files, so the sandbox view of a `use_check` is the same on every host.
    fn home(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/nonexistent-ap-orchestrate-test-home"))
    }

    fn policy_file(&self) -> Option<PathBuf> {
        self.policy.clone()
    }

    fn pause(&mut self, _duration: Duration) {}
}

fn json_reply(success: bool, body: &Value) -> Reply {
    let bytes = serde_json::to_vec(body).unwrap();
    Reply {
        success,
        exit: Some(if success { 0 } else { 3 }),
        bytes: bytes.clone(),
        stdout: bytes,
    }
}

impl FakeOnt {
    fn scripted(&mut self) -> Answer {
        let (success, body) = self
            .replies
            .pop_front()
            .expect("FakeOnt ran out of scripted replies");
        Ok(json_reply(success, &body))
    }

    /// The unscripted answers of the level reads and the hosts, when set.
    fn auto_reply(&self, program: &str, args: &[String], input: &Value) -> Option<Reply> {
        if program == "ont" && args.first().map(String::as_str) == Some("search") {
            let objects = self.searches.get(input["object_type"].as_str()?)?;
            return Some(json_reply(
                true,
                &json!({"status": "ok", "result": {
                    "objects": objects, "basis": {"qualified": true}, "continuation": null
                }}),
            ));
        }
        if program == "ont"
            && args.first().map(String::as_str) == Some("fn")
            && args.get(1).map(String::as_str) == Some("sql_wave_exceptions")
        {
            let wave = input["parameters"]["wave"].as_str()?;
            let rows = self.wave_rows.get(wave).cloned().unwrap_or_default();
            return Some(json_reply(
                true,
                &fn_answer("sql_wave_exceptions", json!(rows)),
            ));
        }
        if !self.hosts {
            return None;
        }
        match program {
            "systemctl" if args.first().map(String::as_str) == Some("show") => {
                let text = self.units.get(&args[1]).cloned().unwrap_or_else(|| {
                    "LoadState=not-found\nActiveState=inactive\nResult=success\nExecMainStatus=0\n"
                        .to_owned()
                });
                Some(Reply {
                    success: true,
                    exit: Some(0),
                    bytes: text.clone().into_bytes(),
                    stdout: text.into_bytes(),
                })
            }
            "systemctl" => Some(json_reply(true, &Value::Null)),
            "systemd-run" => Some(json_reply(!self.systemd_run_fails, &Value::Null)),
            "/usr/local/bin/ap" => {
                let (ok, body) = self
                    .ap_reply
                    .clone()
                    .unwrap_or((true, json!({"status": "ok"})));
                Some(json_reply(ok, &body))
            }
            _ => None,
        }
    }
}

/// The `systemctl show` text of a unit in `active` state `active` with `result` and `status`.
fn unit_show(active: &str, result: &str, status: i32) -> String {
    format!("LoadState=loaded\nActiveState={active}\nResult={result}\nExecMainStatus={status}\n")
}

/// One object of an `ont search` answer whose head holds `fields` (each a value).
fn search_obj(kind: &str, key: &str, fields: &Value) -> Value {
    let wrapped: serde_json::Map<String, Value> = fields
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
        .collect();
    json!({
        "id": {
            "object_type": kind,
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key
        },
        "head": {"fields": wrapped}
    })
}

fn finding_obj(
    key: &str,
    severity: &str,
    kind: &str,
    detector: &str,
    summary: &str,
    first_seen_at: &str,
) -> Value {
    json!({
        "id": {
            "object_type": "finding",
            "namespace": {"instance": "vps://palantirkc", "account": "root"},
            "native_key": key
        },
        "head": {
            "fields": {
                "severity": {"kind": "value", "value": severity},
                "kind": {"kind": "value", "value": kind},
                "detector": {"kind": "value", "value": detector},
                "summary": {"kind": "value", "value": summary},
                "first_seen_at": {"kind": "value", "value": first_seen_at},
            }
        }
    })
}

fn store_rule(name: &str, event_kind: &str, fallback: Option<&str>) -> AutomationRule {
    AutomationRule {
        name: name.to_owned(),
        event_kind: event_kind.to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: fallback.map(str::to_owned),
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: None,
        request: None,
    }
}

// spec: specs/ap/orchestrate.md#R6
#[test]
fn rule_refuses_effect_outside_closed_list_and_keeps_legacy_readable() {
    let dir = TempDir::new("closed-effect");
    let orch = Orchestrator::new(dir.path());

    for bad in [
        "page_lead",
        "open_finding",
        "emit:alert",
        "notify:email",
        "fail:boom",
    ] {
        let mut r = store_rule("bad-primary", "finding_urgent", None);
        r.effect_action = bad.to_owned();
        let err = orch.upsert_rule(r).unwrap_err();
        assert_eq!(err.code, "invalid_effect", "bad effect {bad}");
        assert_eq!(err.field, "effect_action");
    }

    let bad_fb = store_rule("bad-fb", "finding_urgent", Some("open_finding"));
    let err_fb = orch.upsert_rule(bad_fb).unwrap_err();
    assert_eq!(err_fb.code, "invalid_effect");
    assert_eq!(err_fb.field, "fallback_action");

    // CLI refuses unknown effect_action with exit 2 and invalid_effect.
    let sd = dir.path().to_str().unwrap();
    let (code, _out, err_json) = run_ap_cli(
        &["orchestrate", "rule", "--state-dir", sd],
        Some(&json!({
            "name": "cli-bad",
            "event_kind": "finding_urgent",
            "effect_action": "open_finding",
            "enabled": true
        })),
    );
    assert_eq!(code, 2, "stderr: {err_json}");
    let v: Value = serde_json::from_str(err_json.trim()).unwrap();
    assert_eq!(v["error"]["code"], "invalid_effect");

    // Legacy free-string effect already persisted in state.json stays readable and is reported `not_executed`.
    let mut legacy_state = DurableState::default();
    legacy_state.rules.insert(
        "legacy-rule".to_owned(),
        AutomationRule {
            name: "legacy-rule".to_owned(),
            event_kind: "custom_ev".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: "legacy_free_string".to_owned(),
            fallback_action: None,
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: None,
            request: None,
        },
    );
    fs::write(
        dir.path().join("state.json"),
        serde_json::to_vec_pretty(&legacy_state).unwrap(),
    )
    .unwrap();
    let st = orch.status_at(t(1_795_000_000)).unwrap();
    assert_eq!(st.rules_count, 1);
    assert_eq!(st.rules[0].effect_action, "legacy_free_string");

    orch.emit_event(
        &EmitRequest {
            id: Some("ev-legacy".to_owned()),
            event_kind: "custom_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({}),
        },
        t(1_795_000_001),
    )
    .unwrap();
    let mut fake = FakeOnt::default();
    let tick = orch.tick_with(&mut fake, t(1_795_000_002)).unwrap();
    assert_eq!(tick.rules_fired, 0);
    assert_eq!(tick.executions[0].status, "not_executed");
    assert!(!dir.path().join("outbox.jsonl").exists());
    assert!(fake.calls.is_empty());
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R7
// spec: specs/ap/orchestrate.md#R10
// spec: specs/ap/orchestrate.md#R12
#[test]
fn urgent_finding_notifies_once_and_skips_repeat_next_tick() {
    let dir = TempDir::new("urgent-once");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    let mut fake = FakeOnt::default();
    // Tick 1: two pages via continuation.
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "drift", "watch:host", "disk > 90%", "2026-12-08T01:00:00Z")],
            "continuation": "page-2"
        }
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-2", "urgent", "incident", "watch:services", "ap-work failed", "2026-12-08T02:00:00Z")],
            "continuation": null
        }
    }));

    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert!(!r1.idle);
    assert_eq!(r1.events_processed, 2);
    assert_eq!(r1.rules_fired, 2);
    assert_eq!(fake.calls.len(), 2);
    assert_eq!(fake.calls[0].program, "ont");
    assert_eq!(
        fake.calls[0].args,
        ["search", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(
        fake.calls[0].env,
        [("ONT_ROLE".to_owned(), "dispatch".to_owned())]
    );
    assert_eq!(
        fake.calls[0].input,
        json!({
            "object_type": "finding",
            "where": {
                "all": [
                    {"eq": ["state", "open"]},
                    {"eq": ["severity", "urgent"]}
                ]
            },
            "limit": 100
        })
    );
    assert_eq!(
        fake.calls[1].env,
        [("ONT_ROLE".to_owned(), "dispatch".to_owned())]
    );
    assert_eq!(
        fake.calls[1].input,
        json!({
            "object_type": "finding",
            "where": {
                "all": [
                    {"eq": ["state", "open"]},
                    {"eq": ["severity", "urgent"]}
                ]
            },
            "limit": 100,
            "continuation": "page-2"
        })
    );

    let outbox_path = dir.path().join("outbox.jsonl");
    let mode = fs::metadata(&outbox_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let lines: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].id, "n1");
    assert_eq!(lines[1].id, "n2");
    assert_eq!(lines[0].event, f_ev("f-1"));
    assert_eq!(lines[1].event, f_ev("f-2"));
    assert!(!lines[0].text.contains("disk > 90%"));
    assert!(lines[0].text.contains(&f_sha("f-1")));
    assert_eq!(lines[0].rule, "urgent-notify");

    // Synthetic events are never persisted in `inbox`.
    let st = orch.status_at(t(1_796_000_010)).unwrap();
    assert_eq!(st.inbox_depth, 0);

    // Tick 2: same findings still open urgent -> no new outbox line, idle tick.
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [
                finding_obj("f-1", "urgent", "drift", "watch:host", "disk > 90%", "2026-12-08T01:00:00Z"),
                finding_obj("f-2", "urgent", "incident", "watch:services", "ap-work failed", "2026-12-08T02:00:00Z")
            ],
            "continuation": null
        }
    }));
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert!(r2.idle);
    assert_eq!(r2.events_processed, 0);
    assert_eq!(r2.rules_fired, 0);
    assert_eq!(fs::read_to_string(&outbox_path).unwrap().lines().count(), 2);
}

// spec: specs/ap/orchestrate.md#R10
#[test]
fn severity_drop_then_reescalation_notifies_again() {
    let dir = TempDir::new("reescalate");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    let mut fake = FakeOnt::default();
    let urgent_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-esc", "urgent", "drift", "watch:login", "session expired", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    });
    let empty_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [],
            "continuation": null
        }
    });

    // Tick 1: open urgent -> 1 outbox line.
    fake.push_ok(urgent_reply.clone());
    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r1.rules_fired, 1);

    // Tick 2: severity drops to act (not open-urgent) -> dropped from state.notified.
    fake.push_ok(empty_reply);
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert!(r2.idle);
    let state_after_drop: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(state_after_drop.notified.is_empty());

    // Tick 3: re-escalates to urgent -> notifies again!
    fake.push_ok(urgent_reply.clone());
    let r3 = orch.tick_with(&mut fake, t(1_796_000_600)).unwrap();
    assert_eq!(r3.rules_fired, 1);
    let lines: Vec<String> = fs::read_to_string(dir.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 2);

    // Tick 4: remains urgent -> no 3rd line.
    fake.push_ok(urgent_reply);
    let r4 = orch.tick_with(&mut fake, t(1_796_000_900)).unwrap();
    assert!(r4.idle);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
#[test]
fn transactional_outbox_crash_before_commit_loses_nothing() {
    let dir = TempDir::new("tx-crash-before-commit");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    // 1. Before commit (e.g., store failure before state save): nothing staged or written.
    let mut fake = FakeOnt::default();
    fake.push_refused(json!({"status": "refused", "code": "store_refused"}));
    let r_fail = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r_fail.rules_fired, 0);
    assert!(!dir.path().join("outbox.jsonl").exists());
    let st_before: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st_before.outbox_pending.is_empty());
    assert_eq!(st_before.outbox_seq, 0);
    assert!(st_before.notified.is_empty());

    // 2. Store recovers while delivery is blocked -> commit still lands in state.json BEFORE delivery.
    let outbox_path = dir.path().join("outbox.jsonl");
    fs::create_dir_all(&outbox_path).unwrap();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", "crash before commit", "2026-12-08T09:55:00Z")],
            "continuation": null
        }
    }));
    let r_commit = orch.tick_with(&mut fake, t(1_796_000_100)).unwrap();
    assert_eq!(r_commit.rules_fired, 1);
    assert!(
        r_commit
            .executions
            .iter()
            .any(|e| e.status == "effect_failed")
    );
    let st_committed: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st_committed.outbox_pending.len(), 1);
    assert_eq!(st_committed.outbox_pending[0].id, "n1");
    assert_eq!(st_committed.outbox_seq, 1);
    assert!(st_committed.notified.contains_key("f-1"));

    // 3. Simulate crash after n1 was appended (before outbox_pending cleared): replay skips n1.
    fs::remove_dir_all(&outbox_path).unwrap();
    fs::write(
        &outbox_path,
        format!(
            "{}\n",
            serde_json::to_string(&st_committed.outbox_pending[0]).unwrap()
        ),
    )
    .unwrap();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", "crash before commit", "2026-12-08T09:55:00Z")],
            "continuation": null
        }
    }));
    let r_replay = orch.tick_with(&mut fake, t(1_796_000_200)).unwrap();
    assert!(!r_replay.idle);
    assert_eq!(r_replay.rules_fired, 0);
    let entries: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "n1");
    let st_done: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st_done.outbox_pending.is_empty());
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
// spec: specs/ap/orchestrate.md#R11
#[test]
fn transactional_outbox_crash_after_commit_before_any_append() {
    let dir = TempDir::new("tx-crash-after-commit");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    orch.upsert_rule(store_rule("weekly-digest", "weekly_digest", None))
        .unwrap();
    orch.upsert_rule(store_rule("inbox-rule", "custom_ev", None))
        .unwrap();
    orch.emit_event(
        &EmitRequest {
            id: Some("evt-1".to_owned()),
            event_kind: "custom_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"text": "hello"}),
        },
        t(1_796_000_000),
    )
    .unwrap();

    // Block delivery so Tick 1 commits state.json and fails delivery before any append.
    let outbox_path = dir.path().join("outbox.jsonl");
    fs::create_dir_all(&outbox_path).unwrap();

    let urgent_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", "after commit", "2026-12-08T09:55:00Z")],
            "continuation": null
        }
    });
    let mut fake = FakeOnt::default();
    fake.push_ok(urgent_reply.clone());
    fake.push_ok(json!({
        "status": "ok",
        "result": {"kind": "aggregation", "groups": [], "basis": {"qualified": true}}
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));

    let now = utc_secs(2026, 12, 8, 12);
    let r1 = orch.tick_with(&mut fake, now).unwrap();
    assert_eq!(r1.rules_fired, 3);
    let st_committed: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st_committed.outbox_pending.len(), 3);
    assert_eq!(st_committed.outbox_seq, 3);
    assert_eq!(st_committed.last_digest_week.as_deref(), Some("2026-W50"));
    assert!(st_committed.notified.contains_key("f-1"));
    assert!(st_committed.inbox[0].processed);

    // Unblock outbox.jsonl (still empty, 0 lines appended) -> replay delivers all 3 lines once.
    fs::remove_dir_all(&outbox_path).unwrap();
    fake.push_ok(urgent_reply.clone());
    let r2 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 13))
        .unwrap();
    assert!(!r2.idle);
    assert_eq!(r2.rules_fired, 0);
    let entries: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].id, "n1");
    assert_eq!(entries[1].id, "n2");
    assert_eq!(entries[2].id, "n3");

    // Re-stage crash right after appending all 3 before clearing outbox_pending -> id check prevents duplicates.
    let mut st_crash: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st_crash.outbox_pending.is_empty());
    st_crash.outbox_pending = entries;
    fs::write(
        dir.path().join("state.json"),
        serde_json::to_vec_pretty(&st_crash).unwrap(),
    )
    .unwrap();
    fake.push_ok(urgent_reply);
    let r3 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 14))
        .unwrap();
    assert!(!r3.idle);
    assert_eq!(fs::read_to_string(&outbox_path).unwrap().lines().count(), 3);
}

fn utc_secs(y: i64, m: u32, d: u32, hh: u64) -> SystemTime {
    // Civil to epoch days for test timestamps.
    let y_adj = y - i64::from(m <= 2);
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let m_adj = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    t(u64::try_from(days).unwrap() * 86_400 + hh * 3600)
}

// spec: specs/ap/orchestrate.md#R11
#[test]
fn weekly_digest_once_per_iso_week_across_year_boundary_and_missed_monday() {
    assert_eq!(iso_week_year(utc_secs(2024, 12, 29, 12)), "2024-W52");
    assert_eq!(iso_week_year(utc_secs(2024, 12, 30, 0)), "2025-W01");
    assert_eq!(iso_week_year(utc_secs(2025, 1, 1, 12)), "2025-W01");
    assert_eq!(iso_week_year(utc_secs(2025, 1, 8, 9)), "2025-W02");

    let dir = TempDir::new("digest");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("weekly-digest", "weekly_digest", None))
        .unwrap();

    let agg_reply = json!({
        "status": "ok",
        "result": {
            "kind": "aggregation",
            "groups": [
                {"key": {"severity": "info"}, "count": 3},
                {"key": {"severity": "act"}, "count": 12},
                {"key": {"severity": "urgent"}, "count": 1}
            ],
            "basis": {"qualified": true}
        }
    });
    let mut act_objs = Vec::new();
    for i in (1..=12).rev() {
        act_objs.push(finding_obj(
            &format!("act-{i:02}"),
            "act",
            "drift",
            "watch:host",
            "secret-summary-never-printed-in-digest",
            &format!("2024-12-{i:02}T00:00:00Z"),
        ));
    }
    let act_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": act_objs,
            "continuation": null
        }
    });

    // Tick 1: Monday 2024-12-30 (ISO 2025-W01) -> fires digest:2025-W01 with 10 oldest act keys.
    let mut fake = FakeOnt::default();
    fake.push_ok(agg_reply.clone());
    fake.push_ok(act_reply.clone());
    let r1 = orch
        .tick_with(&mut fake, utc_secs(2024, 12, 30, 1))
        .unwrap();
    assert_eq!(r1.rules_fired, 1);
    assert_eq!(
        fake.calls[0].args,
        ["aggregate", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(
        fake.calls[0].env,
        [("ONT_ROLE".to_owned(), "dispatch".to_owned())]
    );
    assert_eq!(
        fake.calls[0].input,
        json!({
            "object_type": "finding",
            "where": {"eq": ["state", "open"]},
            "group_by": ["severity"],
            "metrics": ["count"]
        })
    );
    assert_eq!(
        fake.calls[1].args,
        ["search", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(
        fake.calls[1].env,
        [("ONT_ROLE".to_owned(), "dispatch".to_owned())]
    );
    assert_eq!(
        fake.calls[1].input,
        json!({
            "object_type": "finding",
            "where": {
                "all": [
                    {"eq": ["state", "open"]},
                    {"eq": ["severity", "act"]}
                ]
            },
            "limit": 100
        })
    );

    let outbox_lines: Vec<OutboxEntry> = fs::read_to_string(dir.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(outbox_lines.len(), 1);
    assert_eq!(outbox_lines[0].event, "digest:2025-W01");
    assert!(outbox_lines[0].text.contains("urgent=1 act=12 info=3"));
    assert!(outbox_lines[0].text.contains(&f_sha("act-01")));
    assert!(outbox_lines[0].text.contains(&f_sha("act-10")));
    assert!(!outbox_lines[0].text.contains("act-01"));
    assert!(!outbox_lines[0].text.contains(&f_sha("act-11")));
    assert!(!outbox_lines[0].text.contains("secret-summary"));

    // Tick 2: Wednesday 2025-01-01 (new calendar year, STILL ISO 2025-W01) -> zero ont calls, idle!
    fake.calls.clear();
    let r2 = orch.tick_with(&mut fake, utc_secs(2025, 1, 1, 12)).unwrap();
    assert!(r2.idle);
    assert!(fake.calls.is_empty());

    // Tick 3: Wednesday 2025-01-08 (missed Monday 2025-01-06, ISO 2025-W02) -> fires digest:2025-W02!
    fake.push_ok(agg_reply);
    fake.push_ok(act_reply);
    let r3 = orch.tick_with(&mut fake, utc_secs(2025, 1, 8, 9)).unwrap();
    assert_eq!(r3.rules_fired, 1);
    assert_eq!(r3.executions[0].event_id, "digest:2025-W02");
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

// spec: specs/ap/orchestrate.md#R8
#[test]
fn no_enabled_store_rule_makes_zero_ont_calls_and_keeps_r8_idle() {
    let dir = TempDir::new("r8-no-store");
    let absent = dir.path().join("absent");
    let orch_absent = Orchestrator::with_store(&absent, "/nonexistent/store");
    let mut fake = FakeOnt::default();
    let r0 = orch_absent.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert!(r0.idle);
    assert!(fake.calls.is_empty());
    assert!(!absent.exists());

    // State exists with a session, a disabled store rule, and a non-store rule, empty inbox.
    let orch = Orchestrator::with_store(dir.path(), "/nonexistent/store");
    orch.start_session(&sample_start("s-r8"), t(1_796_000_000))
        .unwrap();
    let mut disabled_urgent = store_rule("disabled-urgent", "finding_urgent", None);
    disabled_urgent.enabled = false;
    orch.upsert_rule(disabled_urgent).unwrap();
    orch.upsert_rule(store_rule("pr-only", "github_pr", None))
        .unwrap();

    let state_before = fs::read(dir.path().join("state.json")).unwrap();
    let r1 = orch.tick_with(&mut fake, t(1_796_000_010)).unwrap();
    assert!(r1.idle);
    assert_eq!(r1.events_processed, 0);
    assert!(fake.calls.is_empty());
    assert_eq!(
        fs::read(dir.path().join("state.json")).unwrap(),
        state_before
    );
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
// spec: specs/ap/orchestrate.md#R11
#[test]
fn store_refusal_records_evaluation_failed_and_appends_nothing() {
    let dir = TempDir::new("store-refusal");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule(
        "urgent-notify",
        "finding_urgent",
        Some("notify:local"),
    ))
    .unwrap();
    orch.upsert_rule(store_rule(
        "weekly-digest",
        "weekly_digest",
        Some("notify:local"),
    ))
    .unwrap();

    let mut fake = FakeOnt::default();
    fake.push_refused(json!({"status": "refused", "code": "role_not_admitted"}));
    fake.push_refused(json!({"status": "refused", "code": "role_not_admitted"}));

    let r = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert!(!r.idle);
    assert_eq!(r.rules_fired, 0);
    assert_eq!(r.fallback_fired, 0);
    assert_eq!(r.executions.len(), 2);
    assert_eq!(r.executions[0].status, "evaluation_failed");
    assert_eq!(r.executions[1].status, "evaluation_failed");
    assert!(!dir.path().join("outbox.jsonl").exists());

    // last_digest_week was NOT set because the digest failed.
    let saved: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved.last_digest_week, None);
}

// spec: specs/ap/orchestrate.md#R8
#[test]
fn status_shows_rule_runs_and_outbox_recent_bounded() {
    let dir = TempDir::new("status-outbox");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    let mut unused = store_rule("unused-rule", "weekly_digest", None);
    unused.enabled = false;
    orch.upsert_rule(unused).unwrap();

    // Seed an older (> 24h) entry and verify it is excluded from outbox_recent.
    let old_entry = OutboxEntry {
        id: "n0".to_owned(),
        at: "2026-12-06T00:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-old".to_owned(),
        text: "too old".to_owned(),
    };
    fs::write(
        dir.path().join("outbox.jsonl"),
        format!("{}\n", serde_json::to_string(&old_entry).unwrap()),
    )
    .unwrap();

    // Emit 4 findings with a long multi-byte summary so only newest 3 <= 200 bytes appear.
    let long_summary = "가".repeat(90); // 270 UTF-8 bytes
    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [
                finding_obj("f-1", "urgent", "note", "d", &long_summary, "2026-12-08T01:00:00Z"),
                finding_obj("f-2", "urgent", "note", "d", "second", "2026-12-08T02:00:00Z"),
                finding_obj("f-3", "urgent", "note", "d", "third", "2026-12-08T03:00:00Z"),
                finding_obj("f-4", "urgent", "note", "d", "fourth", "2026-12-08T04:00:00Z")
            ],
            "continuation": null
        }
    }));

    let now = utc_secs(2026, 12, 8, 12);
    let r = orch.tick_with(&mut fake, now).unwrap();
    assert_eq!(r.rules_fired, 4);

    let st = orch.status_at(now).unwrap();
    assert_eq!(st.rule_runs["urgent-notify"].fired, 4);
    assert_eq!(
        st.rule_runs["urgent-notify"].last_fired_at.as_deref(),
        Some("2026-12-08T12:00:00Z")
    );
    assert_eq!(st.rule_runs["unused-rule"].fired, 0);
    assert_eq!(st.rule_runs["unused-rule"].last_fired_at, None);

    assert_eq!(st.outbox_recent.len(), 3);
    assert_eq!(st.outbox_recent[0].event, f_ev("f-4"));
    assert_eq!(st.outbox_recent[1].event, f_ev("f-3"));
    assert_eq!(st.outbox_recent[2].event, f_ev("f-2"));

    let dir2 = TempDir::new("status-trunc");
    let orch2 = Orchestrator::with_store(dir2.path(), "/fake/sql-store");
    orch2
        .upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    let mut fake2 = FakeOnt::default();
    fake2.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-long", "urgent", "note", "d", &long_summary, "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    // Use current wall-clock time so CLI `ap orchestrate status` (which reads SystemTime::now())
    // always evaluates the 24 h window deterministically without a hardcoded date.
    let cli_now = SystemTime::now();
    orch2.tick_with(&mut fake2, cli_now).unwrap();
    let raw_entry: OutboxEntry = serde_json::from_str(
        fs::read_to_string(dir2.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert!(!raw_entry.text.contains(&long_summary));
    assert!(!raw_entry.text.contains("f-long"));
    assert!(raw_entry.text.contains(&f_sha("f-long")));
    let st2 = orch2.status_at(cli_now).unwrap();
    assert_eq!(st2.outbox_recent.len(), 1);
    assert!(st2.outbox_recent[0].text.len() <= 200);
    assert!(st2.outbox_recent[0].text.contains(&f_sha("f-long")));
    assert!(!st2.outbox_recent[0].text.contains("f-long"));
    assert!(!st2.outbox_recent[0].text.contains(&long_summary));

    // Verify CLI status JSON includes rule_runs and outbox_recent, and accepts --store.
    let sd2 = dir2.path().to_str().unwrap();
    let (c, out, err) = run_ap_cli(
        &[
            "orchestrate",
            "status",
            "--state-dir",
            sd2,
            "--store",
            "/fake/sql-store",
        ],
        None,
    );
    assert_eq!(c, 0, "stderr: {err}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["rule_runs"]["urgent-notify"]["fired"], 1);
    assert_eq!(v["outbox_recent"].as_array().unwrap().len(), 1);

    // Verify CLI tick forwards --store as --sql-store to ont.
    let cli_dir = TempDir::new("cli-store");
    let bin_dir = TempDir::new("fake-ont-bin");
    let ont_log = cli_dir.path().join("ont-args.txt");
    let ont_script = bin_dir.path().join("ont");
    fs::write(
        &ont_script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" > \"{}\"\necho '{{\"status\":\"ok\",\"result\":{{\"basis\":{{\"qualified\":true}},\"objects\":[],\"continuation\":null}}}}'\n",
            ont_log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&ont_script, fs::Permissions::from_mode(0o755)).unwrap();
    let csd = cli_dir.path().to_str().unwrap();
    let (cr, _, cerr) = run_ap_cli(
        &["orchestrate", "rule", "--state-dir", csd],
        Some(&json!({
            "name": "cli-urgent",
            "event_kind": "finding_urgent",
            "effect_action": "notify:local",
            "enabled": true
        })),
    );
    assert_eq!(cr, 0, "stderr: {cerr}");
    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let new_path = format!(
        "{}:{}",
        bin_dir.path().display(),
        orig_path.to_string_lossy()
    );
    let out_tick = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args([
            "orchestrate",
            "tick",
            "--state-dir",
            csd,
            "--store",
            "/tmp/custom-sql-store",
        ])
        .env("PATH", new_path)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out_tick.status.success());
    let logged_args = fs::read_to_string(&ont_log).unwrap();
    assert_eq!(
        logged_args.trim(),
        "search --sql-store /tmp/custom-sql-store"
    );
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
#[test]
fn transactional_outbox_crash_after_k_of_n_appends_over_50_and_multi_rule() {
    // Part A: n = 55 open urgent findings -> commit before deliver, crash after k = 30 appends.
    let dir = TempDir::new("tx-crash-55-findings");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    let mut objs = Vec::new();
    for i in 1..=55 {
        objs.push(finding_obj(
            &format!("f-{i:02}"),
            "urgent",
            "drift",
            "watch:host",
            "wave",
            "2026-12-08T09:55:00Z",
        ));
    }
    let reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": objs,
            "continuation": null
        }
    });

    let outbox_path = dir.path().join("outbox.jsonl");
    fs::create_dir_all(&outbox_path).unwrap();
    let mut fake = FakeOnt::default();
    fake.push_ok(reply.clone());
    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r1.rules_fired, 55);
    let st1: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st1.outbox_pending.len(), 55);
    assert_eq!(st1.notified.len(), 55);

    // Simulate crash after k = 30 of 55 appends.
    fs::remove_dir_all(&outbox_path).unwrap();
    let mut partial = String::new();
    for entry in &st1.outbox_pending[..30] {
        partial.push_str(&serde_json::to_string(entry).unwrap());
        partial.push('\n');
    }
    fs::write(&outbox_path, partial).unwrap();

    fake.push_ok(reply.clone());
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert!(!r2.idle);
    assert_eq!(r2.rules_fired, 0);
    let delivered: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(delivered.len(), 55);
    for (idx, entry) in delivered.iter().enumerate() {
        assert_eq!(entry.id, format!("n{}", idx + 1));
    }

    fake.push_ok(reply);
    let r3 = orch.tick_with(&mut fake, t(1_796_000_600)).unwrap();
    assert!(r3.idle);

    // Part B: 55 enabled rules on one inbox event (r01 with cooldown_seconds = 60 -> round-3 #3).
    let dir_m = TempDir::new("tx-crash-55-rules");
    let orch_m = Orchestrator::with_store(dir_m.path(), "/fake/sql-store");
    for i in 1..=55 {
        let mut r = store_rule(&format!("r{i:02}"), "multi_ev", None);
        if i == 1 {
            r.cooldown_seconds = 60;
        }
        orch_m.upsert_rule(r).unwrap();
    }
    orch_m
        .emit_event(
            &EmitRequest {
                id: Some("evt-multi".to_owned()),
                event_kind: "multi_ev".to_owned(),
                session: None,
                signal_kind: None,
                payload: json!({"text": "fanout"}),
            },
            t(1_796_000_000),
        )
        .unwrap();

    let outbox_m = dir_m.path().join("outbox.jsonl");
    fs::create_dir_all(&outbox_m).unwrap();
    let rm1 = orch_m.tick(t(1_796_000_010)).unwrap();
    assert_eq!(rm1.rules_fired, 55);
    let stm1: DurableState =
        serde_json::from_slice(&fs::read(dir_m.path().join("state.json")).unwrap()).unwrap();
    assert!(stm1.inbox[0].processed);
    assert_eq!(stm1.rules["r01"].last_fired_at, Some(1_796_000_010));
    assert_eq!(stm1.outbox_pending.len(), 55);

    // Simulate crash after k = 51 of 55 appends (so n1 is > 50 lines from the tail!).
    fs::remove_dir_all(&outbox_m).unwrap();
    let mut partial_m = String::new();
    for entry in &stm1.outbox_pending[..51] {
        partial_m.push_str(&serde_json::to_string(entry).unwrap());
        partial_m.push('\n');
    }
    fs::write(&outbox_m, partial_m).unwrap();

    // Replay within r01's 60s cooldown: no bogus cooldown_skipped and no cascading duplicates!
    let rm2 = orch_m.tick(t(1_796_000_020)).unwrap();
    assert!(!rm2.idle);
    assert_eq!(rm2.cooldown_skipped, 0);
    assert_eq!(rm2.rules_fired, 0);
    let delivered_m: Vec<OutboxEntry> = fs::read_to_string(&outbox_m)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(delivered_m.len(), 55);
    for (idx, entry) in delivered_m.iter().enumerate() {
        assert_eq!(entry.id, format!("n{}", idx + 1));
        assert_eq!(entry.rule, format!("r{:02}", idx + 1));
    }
    let stm2: DurableState =
        serde_json::from_slice(&fs::read(dir_m.path().join("state.json")).unwrap()).unwrap();
    assert!(stm2.outbox_pending.is_empty());
    assert_eq!(
        stm2.rule_runs
            .iter()
            .filter(|e| e.status == "cooldown_skipped")
            .count(),
        0
    );
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
#[test]
fn transactional_outbox_reescalation_after_resolve_with_pending_undelivered() {
    let dir = TempDir::new("tx-reesc-pending");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    let f1_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", "esc", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    });
    let empty_reply = json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    });
    let mut fake = FakeOnt::default();

    // Tick 1: f-1 is urgent while outbox.jsonl is corrupt -> commits n1 into outbox_pending and notified["f-1"].
    let outbox_path = dir.path().join("outbox.jsonl");
    fs::write(&outbox_path, "corrupt-line\n").unwrap();
    fake.push_ok(f1_reply.clone());
    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r1.rules_fired, 1);
    let st1: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st1.outbox_pending.len(), 1);
    assert_eq!(st1.outbox_pending[0].id, "n1");
    assert!(st1.notified.contains_key("f-1"));

    // Tick 2: f-1 resolves while outbox.jsonl is still corrupt -> notified drops f-1, n1 stays pending!
    fake.push_ok(empty_reply);
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert!(!r2.idle);
    let st2: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st2.notified.is_empty());
    assert_eq!(st2.outbox_pending.len(), 1);
    assert_eq!(st2.outbox_pending[0].id, "n1");

    // Outbox is repaired, then Tick 3 sees f-1 re-escalate -> commits n2 alongside pending n1, delivers both!
    fs::write(&outbox_path, "").unwrap();
    fake.push_ok(f1_reply.clone());
    let r3 = orch.tick_with(&mut fake, t(1_796_000_600)).unwrap();
    assert_eq!(r3.rules_fired, 1);
    let delivered: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(delivered.len(), 2);
    assert_eq!(delivered[0].id, "n1");
    assert_eq!(delivered[1].id, "n2");
    assert_eq!(delivered[0].event, f_ev("f-1"));
    assert_eq!(delivered[1].event, f_ev("f-1"));

    // Re-stage crash after delivering n1 & n2 before clearing outbox_pending -> id check prevents duplicates.
    let mut st3: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st3.outbox_pending.is_empty());
    st3.outbox_pending = delivered;
    fs::write(
        dir.path().join("state.json"),
        serde_json::to_vec_pretty(&st3).unwrap(),
    )
    .unwrap();
    fake.push_ok(f1_reply);
    orch.tick_with(&mut fake, t(1_796_000_900)).unwrap();
    assert_eq!(fs::read_to_string(&outbox_path).unwrap().lines().count(), 2);
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R11
#[test]
fn transactional_outbox_two_digest_rules_crash_between_deliveries() {
    let dir = TempDir::new("tx-two-digests");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("digest-a", "weekly_digest", None))
        .unwrap();
    orch.upsert_rule(store_rule("digest-b", "weekly_digest", None))
        .unwrap();

    // Tick 1: block delivery so commit happens before delivery with both digest rules and last_digest_week set.
    let outbox_path = dir.path().join("outbox.jsonl");
    fs::create_dir_all(&outbox_path).unwrap();

    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {"kind": "aggregation", "groups": [], "basis": {"qualified": true}}
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));

    let r1 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 12))
        .unwrap();
    assert_eq!(r1.rules_fired, 2);
    let st1: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st1.last_digest_week.as_deref(), Some("2026-W50"));
    assert_eq!(st1.outbox_pending.len(), 2);
    assert_eq!(st1.outbox_pending[0].rule, "digest-a");
    assert_eq!(st1.outbox_pending[1].rule, "digest-b");

    // Simulate crash right after appending digest-a (n1), before digest-b (n2).
    fs::remove_dir_all(&outbox_path).unwrap();
    fs::write(
        &outbox_path,
        format!(
            "{}\n",
            serde_json::to_string(&st1.outbox_pending[0]).unwrap()
        ),
    )
    .unwrap();

    // Tick 2 in the same week: zero ont calls, skips n1, appends n2 (digest-b)!
    fake.calls.clear();
    let r2 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 13))
        .unwrap();
    assert!(!r2.idle);
    assert!(fake.calls.is_empty());
    let entries: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, "n1");
    assert_eq!(entries[0].rule, "digest-a");
    assert_eq!(entries[1].id, "n2");
    assert_eq!(entries[1].rule, "digest-b");
    let st2: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st2.outbox_pending.is_empty());
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
#[test]
fn truncation_of_outbox_then_reescalation_notifies() {
    let dir = TempDir::new("trunc-reescalate");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    let f0 = finding_obj(
        "f-0",
        "urgent",
        "drift",
        "watch:host",
        "f0",
        "2026-12-08T01:00:00Z",
    );
    let f1 = finding_obj(
        "f-1",
        "urgent",
        "drift",
        "watch:host",
        "f1",
        "2026-12-08T01:05:00Z",
    );
    let both_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [f0.clone(), f1],
            "continuation": null
        }
    });
    let f0_only_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [f0],
            "continuation": null
        }
    });

    // 1. f-0 and f-1 fire -> 2 lines in outbox.jsonl.
    let mut fake = FakeOnt::default();
    fake.push_ok(both_reply.clone());
    assert_eq!(
        orch.tick_with(&mut fake, t(1_796_000_000))
            .unwrap()
            .rules_fired,
        2
    );

    // 2. f-1 resolves -> dropped from state.notified.
    fake.push_ok(f0_only_reply.clone());
    assert!(orch.tick_with(&mut fake, t(1_796_000_300)).unwrap().idle);

    // 3. Manual truncation trims outbox.jsonl to retain only its last 1 line ([f-1]).
    let outbox_path = dir.path().join("outbox.jsonl");
    let existing_lines: Vec<String> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(existing_lines.len(), 2);
    fs::write(&outbox_path, format!("{}\n", existing_lines[1])).unwrap();

    // 4. f-1 re-escalates -> MUST notify again despite [f-1] remaining after trim.
    fake.push_ok(both_reply.clone());
    let r_trimmed = orch.tick_with(&mut fake, t(1_796_000_600)).unwrap();
    assert_eq!(r_trimmed.rules_fired, 1);
    let after_trimmed: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(after_trimmed.len(), 2);
    assert_eq!(after_trimmed[1].event, f_ev("f-1"));

    // 5. f-1 resolves again, outbox is manually truncated to empty, then f-1 re-escalates -> notifies.
    fake.push_ok(f0_only_reply);
    assert!(orch.tick_with(&mut fake, t(1_796_000_900)).unwrap().idle);
    fs::write(&outbox_path, "").unwrap();
    fake.push_ok(both_reply.clone());
    let r_empty = orch.tick_with(&mut fake, t(1_796_001_200)).unwrap();
    assert_eq!(r_empty.rules_fired, 1);
    let after_empty: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(after_empty.len(), 1);
    assert_eq!(after_empty[0].event, f_ev("f-1"));

    // 6. Manual truncation while pending lines exist re-appends pending lines cleanly without suppressing any,
    // and replay when one of those lines is already in the file skips that line via id check.
    let dir_pend = TempDir::new("trunc-pending");
    let orch_p = Orchestrator::with_store(dir_pend.path(), "/fake/sql-store");
    orch_p
        .upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    let outbox_p = dir_pend.path().join("outbox.jsonl");
    fs::create_dir_all(&outbox_p).unwrap();
    let mut fake_p = FakeOnt::default();
    fake_p.push_ok(both_reply.clone());
    orch_p.tick_with(&mut fake_p, t(1_796_000_000)).unwrap();
    let st_p: DurableState =
        serde_json::from_slice(&fs::read(dir_pend.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st_p.outbox_pending.len(), 2);
    // Simulate n1 delivered then outbox manually truncated to empty before replay.
    fs::remove_dir_all(&outbox_p).unwrap();
    fs::write(&outbox_p, "").unwrap();
    fake_p.push_ok(both_reply.clone());
    orch_p.tick_with(&mut fake_p, t(1_796_000_300)).unwrap();
    let reappended: Vec<OutboxEntry> = fs::read_to_string(&outbox_p)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(reappended.len(), 2);
    assert_eq!(reappended[0].id, "n1");
    assert_eq!(reappended[1].id, "n2");
    // Now test id check when n1 is already in outbox and [n1, n2] are pending.
    fs::write(
        &outbox_p,
        format!("{}\n", serde_json::to_string(&reappended[0]).unwrap()),
    )
    .unwrap();
    let mut st_rep: DurableState =
        serde_json::from_slice(&fs::read(dir_pend.path().join("state.json")).unwrap()).unwrap();
    st_rep.outbox_pending = reappended;
    fs::write(
        dir_pend.path().join("state.json"),
        serde_json::to_vec_pretty(&st_rep).unwrap(),
    )
    .unwrap();
    fake_p.push_ok(both_reply);
    orch_p.tick_with(&mut fake_p, t(1_796_000_600)).unwrap();
    let after_id_check: Vec<OutboxEntry> = fs::read_to_string(&outbox_p)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(after_id_check.len(), 2);
    assert_eq!(after_id_check[0].id, "n1");
    assert_eq!(after_id_check[1].id, "n2");
}

// spec: specs/ap/orchestrate.md#R5
// spec: specs/ap/orchestrate.md#R6
#[test]
fn transactional_outbox_corrupt_or_unreadable_keeps_pending_and_records_effect_failed_once() {
    // 1. Partial EOF last line from a crash mid-write is ignored when reading status_at.
    let dir_partial = TempDir::new("outbox-partial");
    let orch_p = Orchestrator::with_store(dir_partial.path(), "/fake/sql-store");
    let valid_line = OutboxEntry {
        id: "n1".to_owned(),
        at: "2026-12-08T10:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-1".to_owned(),
        text: "[urgent] f-1".to_owned(),
    };
    let partial_content = format!(
        "{}\n{{\"id\":\"n2\",\"at\":\"2026-12-08T10:01:00Z\",\"rule\":\"urgent",
        serde_json::to_string(&valid_line).unwrap()
    );
    fs::write(dir_partial.path().join("outbox.jsonl"), &partial_content).unwrap();
    let st_p = orch_p.status_at(utc_secs(2026, 12, 8, 12)).unwrap();
    assert_eq!(st_p.outbox_recent.len(), 1);
    assert_eq!(st_p.outbox_recent[0].event, f_ev("f-1"));
    assert_eq!(
        fs::read_to_string(dir_partial.path().join("outbox.jsonl")).unwrap(),
        partial_content
    );

    // 2. Corrupt outbox at deliver time keeps lines in outbox_pending (even with fallback_action set),
    // records effect_failed once per tick, still delivers session signals, and delivers once repaired!
    let dir_corrupt = TempDir::new("outbox-corrupt");
    let orch_c = Orchestrator::with_store(dir_corrupt.path(), "/fake/sql-store");
    orch_c
        .start_session(&sample_start("sess-c"), t(1_796_000_000))
        .unwrap();
    orch_c
        .signal_wait("sess-c", "wake_now", None, None, t(1_796_000_001))
        .unwrap();
    orch_c
        .upsert_rule(store_rule("r1-alert", "alert_ev", Some("notify:local")))
        .unwrap();
    orch_c
        .upsert_rule(store_rule("r2-alert", "alert_ev", None))
        .unwrap();
    let outbox_c = dir_corrupt.path().join("outbox.jsonl");
    fs::write(&outbox_c, "not-valid-json\n").unwrap();
    orch_c
        .emit_event(
            &EmitRequest {
                id: Some("ev-alert".to_owned()),
                event_kind: "alert_ev".to_owned(),
                session: None,
                signal_kind: None,
                payload: json!({"text": "alert"}),
            },
            t(1_796_000_002),
        )
        .unwrap();
    orch_c
        .emit_event(
            &EmitRequest {
                id: Some("ev-sig".to_owned()),
                event_kind: "signal_ev".to_owned(),
                session: Some("sess-c".to_owned()),
                signal_kind: Some("wake_now".to_owned()),
                payload: json!({"ok": true}),
            },
            t(1_796_000_003),
        )
        .unwrap();

    let mut fake_c = FakeOnt::default();
    let rc1 = orch_c.tick_with(&mut fake_c, t(1_796_000_010)).unwrap();
    assert_eq!(rc1.events_processed, 2);
    assert_eq!(rc1.rules_fired, 2);
    assert_eq!(rc1.fallback_fired, 0);
    assert_eq!(rc1.signals_delivered, 1);
    assert_eq!(
        rc1.executions
            .iter()
            .filter(|e| e.status == "effect_failed")
            .count(),
        1
    );
    assert_eq!(fs::read_to_string(&outbox_c).unwrap(), "not-valid-json\n");
    let st_err = orch_c.status_at(t(1_796_000_011)).unwrap_err();
    assert_eq!(st_err.code, "outbox_corrupt");
    let saved_c1: DurableState =
        serde_json::from_slice(&fs::read(dir_corrupt.path().join("state.json")).unwrap()).unwrap();
    assert!(saved_c1.inbox.iter().all(|e| e.processed));
    assert_eq!(saved_c1.sessions["sess-c"].state, SessionState::Queued);
    assert_eq!(saved_c1.outbox_pending.len(), 2);

    // Tick 2 while outbox.jsonl is still corrupt: lines stay pending, no duplicate effect_failed recorded.
    let state_before_rc2 = fs::read(dir_corrupt.path().join("state.json")).unwrap();
    let rc2 = orch_c.tick_with(&mut fake_c, t(1_796_000_020)).unwrap();
    assert!(!rc2.idle);
    assert_eq!(rc2.rules_fired, 0);
    assert_eq!(rc2.fallback_fired, 0);
    assert!(rc2.executions.is_empty());
    assert_eq!(
        fs::read(dir_corrupt.path().join("state.json")).unwrap(),
        state_before_rc2
    );
    let saved_c2: DurableState =
        serde_json::from_slice(&fs::read(dir_corrupt.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved_c2.outbox_pending.len(), 2);

    // Repair outbox.jsonl with n1 already written (crash recovery): skips n1 and delivers n2!
    fs::write(
        &outbox_c,
        format!(
            "{}\n",
            serde_json::to_string(&saved_c2.outbox_pending[0]).unwrap()
        ),
    )
    .unwrap();
    let rc3 = orch_c.tick_with(&mut fake_c, t(1_796_000_030)).unwrap();
    assert!(!rc3.idle);
    let delivered_c: Vec<OutboxEntry> = fs::read_to_string(&outbox_c)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(delivered_c.len(), 2);
    assert_eq!(delivered_c[0].id, "n1");
    assert_eq!(delivered_c[1].id, "n2");
    let saved_c3: DurableState =
        serde_json::from_slice(&fs::read(dir_corrupt.path().join("state.json")).unwrap()).unwrap();
    assert!(saved_c3.outbox_pending.is_empty());

    // 3. Unreadable outbox (a directory) while dropping an old finding and polling a new one
    // commits notified & outbox_pending, records effect_failed once (not fallback_fired), and delivers signals.
    let dir_unreadable = TempDir::new("outbox-dir");
    let orch_u = Orchestrator::with_store(dir_unreadable.path(), "/fake/sql-store");
    orch_u
        .start_session(&sample_start("sess-u"), t(1_796_000_000))
        .unwrap();
    orch_u
        .signal_wait("sess-u", "go", None, None, t(1_796_000_001))
        .unwrap();
    orch_u
        .upsert_rule(store_rule(
            "urgent-notify",
            "finding_urgent",
            Some("notify:local"),
        ))
        .unwrap();
    let mut fake_u = FakeOnt::default();
    fake_u.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-old", "urgent", "note", "d", "old", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    orch_u.tick_with(&mut fake_u, t(1_796_000_010)).unwrap();
    fs::remove_file(dir_unreadable.path().join("outbox.jsonl")).unwrap();
    fs::create_dir_all(dir_unreadable.path().join("outbox.jsonl")).unwrap();
    orch_u
        .emit_event(
            &EmitRequest {
                id: Some("ev-sig-u".to_owned()),
                event_kind: "signal_ev".to_owned(),
                session: Some("sess-u".to_owned()),
                signal_kind: Some("go".to_owned()),
                payload: json!({}),
            },
            t(1_796_000_020),
        )
        .unwrap();
    fake_u.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-new", "urgent", "note", "d", "new", "2026-12-08T02:00:00Z")],
            "continuation": null
        }
    }));
    let ru = orch_u.tick_with(&mut fake_u, t(1_796_000_030)).unwrap();
    assert_eq!(ru.rules_fired, 1);
    assert_eq!(ru.fallback_fired, 0);
    assert_eq!(ru.signals_delivered, 1);
    assert_eq!(
        ru.executions
            .iter()
            .filter(|e| e.status == "effect_failed")
            .count(),
        1
    );
    let saved_u: DurableState =
        serde_json::from_slice(&fs::read(dir_unreadable.path().join("state.json")).unwrap())
            .unwrap();
    assert!(!saved_u.notified.contains_key("f-old"));
    assert!(saved_u.notified.contains_key("f-new"));
    assert_eq!(saved_u.outbox_pending.len(), 1);
    assert_eq!(saved_u.sessions["sess-u"].state, SessionState::Queued);
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
#[test]
fn transactional_outbox_pending_bounded_at_500() {
    let dir = TempDir::new("tx-bound-500");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    let mut objs = Vec::new();
    for i in 1..=505 {
        objs.push(finding_obj(
            &format!("f-{i:03}"),
            "urgent",
            "drift",
            "watch:host",
            "bound",
            "2026-12-08T09:55:00Z",
        ));
    }
    let reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": objs,
            "continuation": null
        }
    });

    let mut fake = FakeOnt::default();
    fake.push_ok(reply.clone());
    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r1.rules_fired, 500);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        500
    );

    fake.push_ok(reply.clone());
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert_eq!(r2.rules_fired, 5);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        505
    );

    fake.push_ok(reply);
    let r3 = orch.tick_with(&mut fake, t(1_796_000_600)).unwrap();
    assert!(r3.idle);
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R8
#[test]
fn unmatched_synthetic_and_legacy_store_rules_stay_idle_and_bounded() {
    // 1. Unmatched synthetic event changes nothing: no state rewrite, idle stays true.
    let dir = TempDir::new("unmatched-syn");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    let mut match_fields = BTreeMap::new();
    match_fields.insert("detector".to_owned(), json!("watch:host"));
    orch.upsert_rule(AutomationRule {
        name: "host-only".to_owned(),
        event_kind: "finding_urgent".to_owned(),
        condition: RuleCondition {
            always: false,
            match_fields,
            contains_field: None,
            contains_value: None,
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: None,
        request: None,
    })
    .unwrap();
    let state_before = fs::read(dir.path().join("state.json")).unwrap();
    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-login", "urgent", "drift", "watch:login", "login alert", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    let r = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert!(r.idle);
    assert_eq!(r.events_processed, 0);
    assert_eq!(r.rules_fired, 0);
    assert_eq!(
        fs::read(dir.path().join("state.json")).unwrap(),
        state_before
    );
    assert!(!dir.path().join("outbox.jsonl").exists());

    // 2. Enabled legacy free-string rules on finding_urgent & weekly_digest record `not_executed`
    // at most once per (rule, event) and do not grow state.rule_runs on subsequent ticks.
    let dir_leg = TempDir::new("legacy-syn");
    let orch_leg = Orchestrator::with_store(dir_leg.path(), "/fake/sql-store");
    let mut legacy_state = DurableState::default();
    legacy_state.rules.insert(
        "legacy-urgent".to_owned(),
        AutomationRule {
            name: "legacy-urgent".to_owned(),
            event_kind: "finding_urgent".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: "legacy_page".to_owned(),
            fallback_action: None,
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: None,
            request: None,
        },
    );
    legacy_state.rules.insert(
        "legacy-digest".to_owned(),
        AutomationRule {
            name: "legacy-digest".to_owned(),
            event_kind: "weekly_digest".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: "legacy_mail".to_owned(),
            fallback_action: None,
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: None,
            request: None,
        },
    );
    fs::write(
        dir_leg.path().join("state.json"),
        serde_json::to_vec_pretty(&legacy_state).unwrap(),
    )
    .unwrap();

    let urgent_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "note", "d", "urgent", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    });
    let agg_reply = json!({
        "status": "ok",
        "result": {
            "kind": "aggregation",
            "groups": [{"key": {"severity": "urgent"}, "count": 1}],
            "basis": {"qualified": true}
        }
    });
    let act_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [],
            "continuation": null
        }
    });

    let mut fake_leg = FakeOnt::default();
    fake_leg.push_ok(urgent_reply.clone());
    fake_leg.push_ok(agg_reply.clone());
    fake_leg.push_ok(act_reply.clone());
    let r1 = orch_leg
        .tick_with(&mut fake_leg, utc_secs(2026, 12, 8, 12))
        .unwrap();
    assert!(!r1.idle);
    assert_eq!(r1.executions.len(), 2);
    assert!(r1.executions.iter().all(|e| e.status == "not_executed"));
    let after_t1 = fs::read(dir_leg.path().join("state.json")).unwrap();
    let saved_t1: DurableState = serde_json::from_slice(&after_t1).unwrap();
    assert_eq!(saved_t1.rule_runs.len(), 2);

    // Tick 2 & Tick 3 in same week with same urgent finding: rule_runs does NOT grow and state is not rewritten.
    for offset in [300, 600] {
        fake_leg.push_ok(urgent_reply.clone());
        fake_leg.push_ok(agg_reply.clone());
        fake_leg.push_ok(act_reply.clone());
        let rn = orch_leg
            .tick_with(
                &mut fake_leg,
                utc_secs(2026, 12, 8, 12) + Duration::from_secs(offset),
            )
            .unwrap();
        assert!(rn.idle);
        assert_eq!(rn.events_processed, 0);
        assert_eq!(
            fs::read(dir_leg.path().join("state.json")).unwrap(),
            after_t1
        );
    }
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
#[test]
fn store_refusal_does_not_advance_last_fired_at_or_suppress_recovery() {
    let dir = TempDir::new("refusal-no-cd");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    let mut rule = store_rule("urgent-cd", "finding_urgent", Some("notify:local"));
    rule.cooldown_seconds = 3600;
    orch.upsert_rule(rule).unwrap();

    // t = 0: store refuses with store_busy past all 5 retries (6 calls total).
    let mut fake = FakeOnt::default();
    for _ in 0..6 {
        fake.push_refused(json!({"status": "refused", "code": "store_busy"}));
    }
    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r1.fallback_fired, 0);
    assert_eq!(r1.rules_fired, 0);
    assert_eq!(r1.executions.len(), 1);
    assert_eq!(r1.executions[0].status, "evaluation_failed");
    let saved1: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved1.rules["urgent-cd"].last_fired_at, None);

    // t = 300 (well inside 3600s cooldown): store recovers -> real alert must fire immediately!
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-rec", "urgent", "incident", "watch:host", "recovered", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert_eq!(r2.rules_fired, 1);
    assert_eq!(r2.cooldown_skipped, 0);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

// spec: specs/ap/orchestrate.md#R10
// spec: specs/ap/orchestrate.md#R11
#[test]
fn missing_or_null_basis_treated_as_store_refusal_preserving_notified() {
    let dir = TempDir::new("basis-qual");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    orch.upsert_rule(store_rule("weekly-digest", "weekly_digest", None))
        .unwrap();

    let mut fake = FakeOnt::default();
    // Tick 1: f-1 is notified, digest succeeds.
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "note", "d", "stay", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "kind": "aggregation",
            "groups": [],
            "basis": {"qualified": true}
        }
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let r1 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 12))
        .unwrap();
    assert_eq!(r1.rules_fired, 2);

    // Tick 2: search missing `basis` in next week + aggregate missing `basis`.
    fake.push_ok(json!({
        "status": "ok",
        "result": {"objects": [], "continuation": null}
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"kind": "aggregation", "groups": []}
    }));
    let r2 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 15, 12))
        .unwrap();
    assert_eq!(r2.rules_fired, 0);
    assert_eq!(r2.executions.len(), 2);
    assert!(
        r2.executions
            .iter()
            .all(|e| e.status == "evaluation_failed")
    );
    let saved2: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(saved2.notified.contains_key("f-1"));
    assert_eq!(saved2.last_digest_week.as_deref(), Some("2026-W50"));

    // Tick 3: search `basis: null` + aggregate `basis: null` (still failing -> no duplicate failure record).
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": null, "objects": [], "continuation": null}
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"kind": "aggregation", "groups": [], "basis": null}
    }));
    let r3 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 15, 13))
        .unwrap();
    assert_eq!(r3.rules_fired, 0);
    assert!(r3.executions.is_empty());
    let saved3: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(saved3.notified.contains_key("f-1"));

    // Tick 4: store recovers with qualified basis and f-1 still open -> f-1 NOT re-notified; digest fires once.
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "note", "d", "stay", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"kind": "aggregation", "groups": [], "basis": {"qualified": true}}
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let r4 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 15, 14))
        .unwrap();
    assert_eq!(r4.rules_fired, 1);
    assert_eq!(r4.executions[0].event_id, "digest:2026-W51");
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
#[test]
fn per_rule_notified_allows_rule_on_cooldown_to_fire_after_cooldown() {
    let dir = TempDir::new("per-rule-notified");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("r1-fast", "finding_urgent", None))
        .unwrap();
    let mut r2 = store_rule("r2-slow", "finding_urgent", None);
    r2.cooldown_seconds = 300;
    orch.upsert_rule(r2).unwrap();

    let mut fake = FakeOnt::default();
    // t = 0: f-1 arrives -> both r1-fast and r2-slow fire; r2-slow enters 300s cooldown.
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "note", "d", "first", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    let t1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(t1.rules_fired, 2);

    // t = 100: f-2 arrives -> r1-fast fires for f-2, r2-slow is cooldown_skipped.
    let both_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [
                finding_obj("f-1", "urgent", "note", "d", "first", "2026-12-08T01:00:00Z"),
                finding_obj("f-2", "urgent", "note", "d", "second", "2026-12-08T01:01:00Z")
            ],
            "continuation": null
        }
    });
    fake.push_ok(both_reply.clone());
    let t2 = orch.tick_with(&mut fake, t(1_796_000_100)).unwrap();
    assert_eq!(t2.rules_fired, 1);
    assert_eq!(t2.cooldown_skipped, 1);

    // t = 300: r2-slow cooldown expired -> r2-slow MUST still fire for f-2 while r1-fast stays silent!
    fake.push_ok(both_reply.clone());
    let t3 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert_eq!(t3.rules_fired, 1);
    assert_eq!(t3.cooldown_skipped, 0);
    assert_eq!(t3.executions.len(), 1);
    assert_eq!(t3.executions[0].rule, "r2-slow");
    assert_eq!(t3.executions[0].event_id, "finding-urgent:f-2");

    let outbox: Vec<OutboxEntry> = fs::read_to_string(dir.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(outbox.len(), 4);

    // t = 600: both rules have now notified both findings -> idle.
    fake.push_ok(both_reply);
    let t4 = orch.tick_with(&mut fake, t(1_796_000_600)).unwrap();
    assert!(t4.idle);
    assert_eq!(t4.events_processed, 0);
}

// spec: specs/ap/orchestrate.md#R6
#[test]
fn non_eof_corrupt_last_lines_without_newline_fail_as_outbox_corrupt_and_are_never_erased() {
    let valid_line = "{\"at\":\"2026-12-08T09:59:00Z\",\"rule\":\"urgent-notify\",\"event\":\"finding-urgent:f-0\",\"text\":\"[urgent] f-0\"}\n";
    for (tag, corrupt_tail, with_fallback) in [
        ("data-error", "{\"corrupt\":true}", true),
        ("syntax-error", "{not-valid-json", false),
        (
            "trailing-garbage",
            "{\"at\":\"2026-12-08T10:00:00Z\",\"rule\":\"urgent-notify\",\"event\":\"finding-urgent:f-1\",\"text\":\"[urgent] f-1\"}BAD",
            true,
        ),
    ] {
        let dir = TempDir::new(tag);
        let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
        let fb = if with_fallback {
            Some("notify:local")
        } else {
            None
        };
        orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", fb))
            .unwrap();
        let outbox_path = dir.path().join("outbox.jsonl");
        let raw = format!("{valid_line}{corrupt_tail}");
        fs::write(&outbox_path, &raw).unwrap();

        let err = orch.status_at(t(1_796_000_000)).unwrap_err();
        assert_eq!(err.code, "outbox_corrupt", "status failed for {tag}");

        let mut fake = FakeOnt::default();
        fake.push_ok(json!({
            "status": "ok",
            "result": {
                "basis": {"qualified": true},
                "objects": [finding_obj("f-2", "urgent", "note", "d", "new", "2026-12-08T10:01:00Z")],
                "continuation": null
            }
        }));
        let report = orch.tick_with(&mut fake, t(1_796_000_010)).unwrap();
        assert_eq!(report.fallback_fired, 0, "tag={tag}");
        assert_eq!(report.rules_fired, 1, "tag={tag}");
        assert_eq!(
            report
                .executions
                .iter()
                .filter(|e| e.status == "effect_failed")
                .count(),
            1,
            "tag={tag}"
        );
        let saved: DurableState =
            serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
        assert_eq!(saved.outbox_pending.len(), 1, "tag={tag}");
        assert_eq!(
            fs::read_to_string(&outbox_path).unwrap(),
            raw,
            "corrupt outbox content must never be shortened or erased for {tag}"
        );
    }
}

// spec: specs/ap/orchestrate.md#R10
#[test]
fn prunes_deleted_renamed_and_repurposed_rules_from_notified() {
    let dir = TempDir::new("prune-notified-rules");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("r1", "finding_urgent", None))
        .unwrap();

    let f1_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", "still open", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    });
    let mut fake = FakeOnt::default();

    // 1. r1 notifies f-1 initially.
    fake.push_ok(f1_reply.clone());
    assert_eq!(
        orch.tick_with(&mut fake, utc_secs(2026, 12, 8, 12))
            .unwrap()
            .rules_fired,
        1
    );

    // 2. Delete r1 from state.rules while f-1 stays open -> tick prunes r1 -> recreate r1 -> f-1 notifies again.
    let state_path = dir.path().join("state.json");
    let mut st: DurableState = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    st.rules.remove("r1");
    fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();

    let r_del = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 13))
        .unwrap();
    assert!(r_del.idle);
    let st_after_del: DurableState =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(st_after_del.notified.is_empty());

    orch.upsert_rule(store_rule("r1", "finding_urgent", None))
        .unwrap();
    fake.push_ok(f1_reply.clone());
    let r_recreate_del = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 14))
        .unwrap();
    assert_eq!(r_recreate_del.rules_fired, 1);
    assert_eq!(r_recreate_del.executions[0].rule, "r1");

    // 3. Rename r1 -> r2 in state.rules while f-1 stays open -> tick prunes r1 & notifies r2 -> recreate r1 -> f-1 notifies again.
    let mut st: DurableState = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    let mut r2 = st.rules.remove("r1").unwrap();
    r2.name = "r2".to_owned();
    st.rules.insert("r2".to_owned(), r2);
    fs::write(&state_path, serde_json::to_vec_pretty(&st).unwrap()).unwrap();

    fake.push_ok(f1_reply.clone());
    let r_ren = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 15))
        .unwrap();
    assert_eq!(r_ren.rules_fired, 1);
    assert_eq!(r_ren.executions[0].rule, "r2");
    let st_after_ren: DurableState =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(!st_after_ren.notified["f-1"].contains_key("r1"));
    assert!(st_after_ren.notified["f-1"].contains_key("r2"));

    orch.upsert_rule(store_rule("r1", "finding_urgent", None))
        .unwrap();
    fake.push_ok(f1_reply.clone());
    let r_recreate_ren = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 16))
        .unwrap();
    assert_eq!(r_recreate_ren.rules_fired, 1);
    assert_eq!(r_recreate_ren.executions[0].rule, "r1");

    // 4. Repurpose r1 to weekly_digest while f-1 stays open -> tick prunes r1 -> switch r1 back to finding_urgent -> f-1 notifies again.
    orch.upsert_rule(store_rule("r1", "weekly_digest", None))
        .unwrap();
    fake.push_ok(f1_reply.clone());
    fake.push_ok(json!({
        "status": "ok",
        "result": {"kind": "aggregation", "groups": [], "basis": {"qualified": true}}
    }));
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let r_rep = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 17))
        .unwrap();
    assert_eq!(r_rep.rules_fired, 1);
    assert_eq!(r_rep.executions[0].event_id, "digest:2026-W50");
    let st_after_rep: DurableState =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    assert!(!st_after_rep.notified["f-1"].contains_key("r1"));

    orch.upsert_rule(store_rule("r1", "finding_urgent", None))
        .unwrap();
    fake.push_ok(f1_reply);
    let r_recreate_rep = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 18))
        .unwrap();
    assert_eq!(r_recreate_rep.rules_fired, 1);
    assert_eq!(r_recreate_rep.executions[0].rule, "r1");
    assert_eq!(r_recreate_rep.executions[0].event_id, "finding-urgent:f-1");
}

// spec: specs/ap/orchestrate.md#R6
#[test]
fn outbox_eof_fragment_before_reappend_tolerated_by_status_and_tick() {
    let dir = TempDir::new("eof-reappend");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    // Seed state.json with n1 pending for f-1, and outbox.jsonl with a mid-write EOF crash
    // fragment (no trailing newline).
    let pending_n1 = OutboxEntry {
        id: "n1".to_owned(),
        at: "2026-12-08T10:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-1".to_owned(),
        text: "[urgent] f-1 (incident/watch:host): disk full".to_owned(),
    };
    let mut st: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    st.outbox_seq = 1;
    st.outbox_pending = vec![pending_n1];
    st.notified.insert(
        "f-1".to_owned(),
        BTreeMap::from([("urgent-notify".to_owned(), "urgent".to_owned())]),
    );
    fs::write(
        dir.path().join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();
    let outbox_path = dir.path().join("outbox.jsonl");
    fs::write(&outbox_path, "{\"id\":\"n1\",\"at\":\"2026-12-").unwrap();

    // Tick 2 re-appends n1 after a `\n`, leaving the crash fragment as a non-last line.
    let mut fake = FakeOnt::default();
    let f1_only = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", "disk full", "2026-12-08T09:55:00Z")],
            "continuation": null
        }
    });
    fake.push_ok(f1_only);
    let r2 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 10))
        .unwrap();
    assert!(!r2.idle);
    assert!(
        !r2.executions.iter().any(|e| e.status == "effect_failed"),
        "unexpected effect_failed: {:?}",
        r2.executions
    );

    // status_at succeeds with the non-last EOF fragment present and returns n1.
    let status = orch.status_at(utc_secs(2026, 12, 8, 11)).unwrap();
    assert_eq!(status.outbox_recent.len(), 1);
    assert_eq!(status.outbox_recent[0].id, "n1");
    assert_eq!(status.outbox_recent[0].event, f_ev("f-1"));

    // Next tick with a new urgent finding f-2 delivers n2 cleanly without outbox_corrupt.
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [
                finding_obj("f-1", "urgent", "incident", "watch:host", "disk full", "2026-12-08T09:55:00Z"),
                finding_obj("f-2", "urgent", "incident", "watch:host", "oom", "2026-12-08T10:05:00Z")
            ],
            "continuation": null
        }
    }));
    let r3 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 11))
        .unwrap();
    assert_eq!(r3.rules_fired, 1);
    assert!(
        !r3.executions.iter().any(|e| e.status == "effect_failed"),
        "unexpected effect_failed on tick 3: {:?}",
        r3.executions
    );
    let st3: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st3.outbox_pending.is_empty());

    let status_after = orch.status_at(utc_secs(2026, 12, 8, 12)).unwrap();
    assert_eq!(status_after.outbox_recent.len(), 2);
    assert_eq!(status_after.outbox_recent[0].id, "n2");
    assert_eq!(status_after.outbox_recent[1].id, "n1");

    // Every non-EOF malformed line (even non-last) still fails as outbox_corrupt.
    let raw = fs::read_to_string(&outbox_path).unwrap();
    fs::write(&outbox_path, format!("{{not-valid-json\n{raw}")).unwrap();
    let err = orch.status_at(utc_secs(2026, 12, 8, 12)).unwrap_err();
    assert_eq!(err.code, "outbox_corrupt");
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
// spec: specs/ap/orchestrate.md#R11
#[test]
fn outbox_500_slot_limit_skips_whole_event_preserving_digest_and_notified() {
    // Part A: 499 urgent findings + 2 weekly_digest rules in 2026-W50.
    // 499 + 2 = 501 > 500, so the entire weekly_digest event is skipped without setting
    // last_digest_week or firing digest-a alone.
    let dir = TempDir::new("slot-all-at-once");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    orch.upsert_rule(store_rule("digest-a", "weekly_digest", None))
        .unwrap();
    orch.upsert_rule(store_rule("digest-b", "weekly_digest", None))
        .unwrap();

    let mut objs = Vec::new();
    for i in 1..=499 {
        objs.push(finding_obj(
            &format!("f-{i:03}"),
            "urgent",
            "drift",
            "watch:host",
            "slot",
            "2026-12-08T09:00:00Z",
        ));
    }
    let urgent_reply = json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": objs, "continuation": null}
    });
    let agg_reply = json!({
        "status": "ok",
        "result": {"kind": "aggregation", "groups": [], "basis": {"qualified": true}}
    });
    let act_reply = json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    });

    let mut fake = FakeOnt::default();
    fake.push_ok(urgent_reply.clone());
    fake.push_ok(agg_reply.clone());
    fake.push_ok(act_reply.clone());
    let r1 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 12))
        .unwrap();
    assert_eq!(r1.rules_fired, 499);
    let st1: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st1.last_digest_week, None);
    assert!(st1.outbox_pending.is_empty());

    // Tick 2 in the same week: outbox_pending is 0 -> both digest-a and digest-b fire together!
    fake.push_ok(urgent_reply);
    fake.push_ok(agg_reply);
    fake.push_ok(act_reply);
    let r2 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 13))
        .unwrap();
    assert_eq!(r2.rules_fired, 2);
    let st2: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st2.last_digest_week.as_deref(), Some("2026-W50"));
    let outbox_lines: Vec<OutboxEntry> = fs::read_to_string(dir.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(outbox_lines.len(), 501);
    assert_eq!(outbox_lines[499].rule, "digest-a");
    assert_eq!(outbox_lines[500].rule, "digest-b");

    // Part B: Single inbox event needing 501 slots when outbox_pending is empty is skipped whole.
    let dir_b = TempDir::new("slot-inbox-501");
    let orch_b = Orchestrator::with_store(dir_b.path(), "/fake/sql-store");
    for i in 1..=501 {
        orch_b
            .upsert_rule(store_rule(&format!("r{i:03}"), "fanout_ev", None))
            .unwrap();
    }
    orch_b
        .emit_event(
            &EmitRequest {
                id: Some("ev-501".to_owned()),
                event_kind: "fanout_ev".to_owned(),
                session: None,
                signal_kind: None,
                payload: json!({"text": "too big"}),
            },
            t(1_796_000_000),
        )
        .unwrap();
    let rb = orch_b.tick(t(1_796_000_010)).unwrap();
    assert_eq!(rb.events_processed, 0);
    assert_eq!(rb.rules_fired, 0);
    let stb: DurableState =
        serde_json::from_slice(&fs::read(dir_b.path().join("state.json")).unwrap()).unwrap();
    assert!(!stb.inbox[0].processed);
    assert!(!dir_b.path().join("outbox.jsonl").exists());

    // Part C: Finding_urgent event matching 2 rules when 499 slots are used skips both without
    // touching `notified`.
    let dir_c = TempDir::new("slot-urgent-2rules");
    let orch_c = Orchestrator::with_store(dir_c.path(), "/fake/sql-store");
    for i in 1..=499 {
        orch_c
            .upsert_rule(store_rule(&format!("i{i:03}"), "fill_ev", None))
            .unwrap();
    }
    orch_c
        .upsert_rule(store_rule("u1", "finding_urgent", None))
        .unwrap();
    orch_c
        .upsert_rule(store_rule("u2", "finding_urgent", None))
        .unwrap();
    orch_c
        .emit_event(
            &EmitRequest {
                id: Some("ev-499".to_owned()),
                event_kind: "fill_ev".to_owned(),
                session: None,
                signal_kind: None,
                payload: json!({"text": "fill"}),
            },
            t(1_796_000_000),
        )
        .unwrap();
    let mut fake_c = FakeOnt::default();
    let f1_reply = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "note", "d", "u", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    });
    fake_c.push_ok(f1_reply.clone());
    let rc1 = orch_c.tick_with(&mut fake_c, t(1_796_000_010)).unwrap();
    assert_eq!(rc1.rules_fired, 499);
    let stc1: DurableState =
        serde_json::from_slice(&fs::read(dir_c.path().join("state.json")).unwrap()).unwrap();
    assert!(stc1.notified.is_empty());

    fake_c.push_ok(f1_reply);
    let rc2 = orch_c.tick_with(&mut fake_c, t(1_796_000_020)).unwrap();
    assert_eq!(rc2.rules_fired, 2);
    let stc2: DurableState =
        serde_json::from_slice(&fs::read(dir_c.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(stc2.notified["f-1"].len(), 2);
}

// spec: specs/ap/orchestrate.md#R6
#[test]
fn state_rollback_raises_outbox_seq_and_dedup_checks_rule_and_event() {
    // Part A: Restoring an earlier state.json copy after outbox.jsonl has n1 must raise
    // outbox_seq above 1 and deliver f-2 with n2 (never suppressing f-2).
    let dir = TempDir::new("rollback-seq");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    let state_backup = fs::read(dir.path().join("state.json")).unwrap();

    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "note", "d", "first", "2026-12-08T01:00:00Z")],
            "continuation": null
        }
    }));
    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r1.rules_fired, 1);

    // Restore state.json copy (outbox_seq = 0, notified = {}) while outbox.jsonl retains n1 (f-1).
    fs::write(dir.path().join("state.json"), state_backup).unwrap();

    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-2", "urgent", "note", "d", "second", "2026-12-08T02:00:00Z")],
            "continuation": null
        }
    }));
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert_eq!(r2.rules_fired, 1);

    let outbox: Vec<OutboxEntry> = fs::read_to_string(dir.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(outbox.len(), 2);
    assert_eq!(outbox[0].id, "n1");
    assert_eq!(outbox[0].event, f_ev("f-1"));
    assert_eq!(outbox[1].id, "n2");
    assert_eq!(outbox[1].event, f_ev("f-2"));

    // Part B: Even if a pending entry shares id "n1" with an existing line in outbox.jsonl for a
    // different (rule, event), delivery must NOT suppress it.
    let dir_b = TempDir::new("dedup-rule-event");
    let orch_b = Orchestrator::with_store(dir_b.path(), "/fake/sql-store");
    let existing_n1 = OutboxEntry {
        id: "n1".to_owned(),
        at: "2026-12-08T10:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: f_ev("f-1"),
        text: format!("[urgent] {} (incident/watch:services)", f_sha("f-1")),
    };
    fs::write(
        dir_b.path().join("outbox.jsonl"),
        format!("{}\n", serde_json::to_string(&existing_n1).unwrap()),
    )
    .unwrap();
    let st_b = DurableState {
        outbox_seq: 1,
        outbox_pending: vec![OutboxEntry {
            id: "n1".to_owned(),
            at: "2026-12-08T10:05:00Z".to_owned(),
            rule: "urgent-notify".to_owned(),
            event: "finding-urgent:f-2".to_owned(),
            text: "[urgent] f-2".to_owned(),
        }],
        ..Default::default()
    };
    fs::write(
        dir_b.path().join("state.json"),
        serde_json::to_vec_pretty(&st_b).unwrap(),
    )
    .unwrap();
    let rb = orch_b.tick(t(1_796_000_600)).unwrap();
    assert!(!rb.idle);
    let outbox_b: Vec<OutboxEntry> = fs::read_to_string(dir_b.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(outbox_b.len(), 2);
    assert_eq!(outbox_b[0].event, f_ev("f-1"));
    assert_eq!(outbox_b[1].event, f_ev("f-2"));
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R10
// spec: specs/ap/orchestrate.md#R11
#[test]
fn fallback_runs_only_after_bounded_retries_and_store_refusal_records_evaluation_failed() {
    let dir = TempDir::new("fallback-bounded");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");

    // 1. max_retries outside 1..=5 is refused with invalid_input (`retries.md:79-80`).
    for bad in [0u8, 6u8] {
        let mut r = store_rule("bad-retries", "custom_ev", Some("notify:local"));
        r.max_retries = Some(bad);
        let err = orch.upsert_rule(r).unwrap_err();
        assert_eq!(err.code, "invalid_input");
        assert_eq!(err.field, "max_retries");
    }

    // 2. Store condition read failure records `evaluation_failed` (never `fallback_fired`),
    // even when fallback_action is configured (`history.md:48`).
    orch.upsert_rule(store_rule(
        "urgent-notify",
        "finding_urgent",
        Some("notify:local"),
    ))
    .unwrap();
    let mut fake = FakeOnt::default();
    for _ in 0..6 {
        fake.push_refused(json!({"status": "refused", "code": "store_busy"}));
    }
    let r_eval = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r_eval.fallback_fired, 0);
    assert_eq!(r_eval.executions.len(), 1);
    assert_eq!(r_eval.executions[0].status, "evaluation_failed");
    assert!(!dir.path().join("outbox.jsonl").exists());

    // 3. Primary effect failure with max_retries = 2 retries twice before running fallback once
    // and staging its outbox line once; fallback is never retried (`effect-fallback.md:13`).
    let mut r_fb = store_rule("retry-fb", "custom_ev", Some("notify:local"));
    r_fb.max_retries = Some(2);
    orch.upsert_rule(r_fb).unwrap();
    orch.emit_event(
        &EmitRequest {
            id: Some("ev-retry-fb".to_owned()),
            event_kind: "custom_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"text": "primary boom", "simulate_effect_failure": true}),
        },
        t(1_796_000_010),
    )
    .unwrap();

    // Recover store for finding_urgent while custom_ev runs attempt 0 -> 1 -> 2.
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let t0 = orch.tick_with(&mut fake, t(1_796_000_020)).unwrap();
    assert_eq!(t0.fallback_fired, 0);
    assert_eq!(t0.executions.len(), 1);
    assert_eq!(t0.executions[0].status, "effect_failed");
    assert!(!dir.path().join("outbox.jsonl").exists());

    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let t1 = orch.tick_with(&mut fake, t(1_796_000_030)).unwrap();
    assert_eq!(t1.fallback_fired, 0);
    assert!(t1.executions.is_empty());
    assert!(!dir.path().join("outbox.jsonl").exists());

    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let t2 = orch.tick_with(&mut fake, t(1_796_000_040)).unwrap();
    assert_eq!(t2.fallback_fired, 1);
    assert_eq!(t2.executions.len(), 1);
    assert_eq!(t2.executions[0].status, "fallback_fired");
    let lines: Vec<OutboxEntry> = fs::read_to_string(dir.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].event, "[redacted_legacy_outbox_entry]");
    assert_eq!(lines[0].text, "[redacted_legacy_outbox_entry]");

    // Subsequent tick is idle; fallback is not retried.
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let t3 = orch.tick_with(&mut fake, t(1_796_000_050)).unwrap();
    assert!(t3.idle);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    // 4. Non-retryable error runs fallback immediately and stages once.
    orch.emit_event(
        &EmitRequest {
            id: Some("ev-nonretry".to_owned()),
            event_kind: "custom_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({
                "text": "nonretryable boom",
                "simulate_effect_failure": true,
                "non_retryable": true
            }),
        },
        t(1_796_000_060),
    )
    .unwrap();
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    let t_nr = orch.tick_with(&mut fake, t(1_796_000_070)).unwrap();
    assert_eq!(t_nr.fallback_fired, 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R8
#[test]
fn failure_history_records_on_transition_only_and_caps_rule_runs() {
    // Part A: 20 consecutive ticks with corrupt outbox.jsonl record only 1 effect_failed
    // and never rewrite state.json on ticks 2..=20.
    let dir = TempDir::new("bounded-corrupt");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("r1", "custom_ev", None))
        .unwrap();
    let outbox_path = dir.path().join("outbox.jsonl");
    fs::write(&outbox_path, "not-valid-json\n").unwrap();
    orch.emit_event(
        &EmitRequest {
            id: Some("ev-1".to_owned()),
            event_kind: "custom_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"text": "alert"}),
        },
        t(1_796_000_000),
    )
    .unwrap();

    let first_fail = orch.tick(t(1_796_000_010)).unwrap();
    assert_eq!(first_fail.rules_fired, 1);
    assert_eq!(
        first_fail
            .executions
            .iter()
            .filter(|e| e.status == "effect_failed")
            .count(),
        1
    );
    let state_bytes_after_t1 = fs::read(dir.path().join("state.json")).unwrap();
    let st1: DurableState = serde_json::from_slice(&state_bytes_after_t1).unwrap();
    assert_eq!(st1.rule_runs.len(), 2); // fired + effect_failed

    for i in 2..=20 {
        let r = orch.tick(t(1_796_000_010 + i * 300)).unwrap();
        assert!(r.executions.is_empty(), "tick {i} must not repeat failure");
        assert_eq!(
            fs::read(dir.path().join("state.json")).unwrap(),
            state_bytes_after_t1,
            "tick {i} must not rewrite state.json"
        );
    }

    // Repair outbox, deliver, then corrupt again -> records a new transition effect_failed.
    fs::write(&outbox_path, "").unwrap();
    orch.tick(t(1_796_010_000)).unwrap();
    fs::write(&outbox_path, "not-valid-json\n").unwrap();
    orch.emit_event(
        &EmitRequest {
            id: Some("ev-2".to_owned()),
            event_kind: "custom_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"text": "alert-2"}),
        },
        t(1_796_010_100),
    )
    .unwrap();
    let second_fail = orch.tick(t(1_796_010_200)).unwrap();
    assert_eq!(
        second_fail
            .executions
            .iter()
            .filter(|e| e.status == "effect_failed")
            .count(),
        1
    );

    // Part B: 10 consecutive store refusals record only 1 evaluation_failed, until recovery.
    let dir_s = TempDir::new("bounded-store-refusal");
    let orch_s = Orchestrator::with_store(dir_s.path(), "/fake/sql-store");
    orch_s
        .upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    let mut fake = FakeOnt::default();
    fake.push_refused(json!({"status": "refused", "code": "role_not_admitted"}));
    let rs1 = orch_s.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(rs1.executions.len(), 1);
    assert_eq!(rs1.executions[0].status, "evaluation_failed");
    let st_s1 = fs::read(dir_s.path().join("state.json")).unwrap();
    for i in 2..=10 {
        fake.push_refused(json!({"status": "refused", "code": "role_not_admitted"}));
        let rsn = orch_s
            .tick_with(&mut fake, t(1_796_000_000 + i * 300))
            .unwrap();
        assert!(rsn.executions.is_empty());
        assert_eq!(fs::read(dir_s.path().join("state.json")).unwrap(), st_s1);
    }
    // Recover then fail again -> records a new evaluation_failed transition.
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    assert!(orch_s.tick_with(&mut fake, t(1_796_005_000)).unwrap().idle);
    fake.push_refused(json!({"status": "refused", "code": "role_not_admitted"}));
    let rs_rec_fail = orch_s.tick_with(&mut fake, t(1_796_005_300)).unwrap();
    assert_eq!(rs_rec_fail.executions.len(), 1);
    assert_eq!(rs_rec_fail.executions[0].status, "evaluation_failed");

    // Part C: rule_runs is capped at 500 entries, keeping the newest 500.
    let dir_cap = TempDir::new("cap-rule-runs");
    let orch_cap = Orchestrator::with_store(dir_cap.path(), "/fake/sql-store");
    orch_cap
        .upsert_rule(store_rule("cap-rule", "cap_ev", None))
        .unwrap();
    for batch in 0..2 {
        for i in 1..=255 {
            let n = batch * 255 + i;
            orch_cap
                .emit_event(
                    &EmitRequest {
                        id: Some(format!("cap-{n:03}")),
                        event_kind: "cap_ev".to_owned(),
                        session: None,
                        signal_kind: None,
                        payload: json!({"text": format!("msg-{n:03}")}),
                    },
                    t(1_796_000_000 + u64::try_from(n).unwrap()),
                )
                .unwrap();
        }
        orch_cap
            .tick(t(1_796_001_000 + u64::try_from(batch).unwrap()))
            .unwrap();
    }
    let st_cap: DurableState =
        serde_json::from_slice(&fs::read(dir_cap.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st_cap.rule_runs.len(), 500);
    assert_eq!(st_cap.rule_runs.first().unwrap().event_id, "cap-011");
    assert_eq!(st_cap.rule_runs.last().unwrap().event_id, "cap-510");
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R9
#[test]
fn orchestrator_files_and_service_enforce_0600_mode() {
    let dir = TempDir::new("mode-0600");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");

    orch.start_session(&sample_start("sess-mode"), t(1_796_000_000))
        .unwrap();
    orch.upsert_rule(store_rule("mode-rule", "mode_ev", None))
        .unwrap();
    orch.emit_event(
        &EmitRequest {
            id: Some("ev-mode-1".to_owned()),
            event_kind: "mode_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"text": "secret summary"}),
        },
        t(1_796_000_010),
    )
    .unwrap();
    orch.tick(t(1_796_000_020)).unwrap();

    for name in [
        "state.json",
        "ledger.jsonl",
        "outbox.jsonl",
        "orchestrate.lock",
    ] {
        let mode = fs::metadata(dir.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "{name} must be created with mode 0600");
    }

    // Even if files already exist with looser permissions (0644), daemon operations reset them to
    // 0600 on create, append, and atomic replace.
    for name in [
        "state.json",
        "ledger.jsonl",
        "outbox.jsonl",
        "orchestrate.lock",
    ] {
        fs::set_permissions(dir.path().join(name), fs::Permissions::from_mode(0o644)).unwrap();
    }
    orch.step_run(
        "sess-mode",
        "step-mode-1",
        "work",
        "ok",
        json!({}),
        t(1_796_000_030),
    )
    .unwrap();
    orch.emit_event(
        &EmitRequest {
            id: Some("ev-mode-2".to_owned()),
            event_kind: "mode_ev".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"text": "secret summary 2"}),
        },
        t(1_796_000_040),
    )
    .unwrap();
    orch.tick(t(1_796_000_050)).unwrap();

    for name in [
        "state.json",
        "ledger.jsonl",
        "outbox.jsonl",
        "orchestrate.lock",
    ] {
        let mode = fs::metadata(dir.path().join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "{name} must stay mode 0600 after replace/write"
        );
    }

    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let svc = fs::read_to_string(repo_root.join("deploy/ap-orchestrate.service")).unwrap();
    assert!(svc.contains("UMask=0077"));
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R8
#[test]
fn outbox_utf8_mid_character_eof_fragment_tolerated_by_status_and_tick() {
    let dir = TempDir::new("eof-utf8-reappend");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    let baseline_state = fs::read(dir.path().join("state.json")).unwrap();

    // Seed state.json with n1 pending for f-1 containing multi-byte UTF-8 Korean text,
    // and outbox.jsonl with that line cut 1 byte into '디' (no trailing newline).
    let summary_ko = "디스크 가득 참";
    let pending_n1 = OutboxEntry {
        id: "n1".to_owned(),
        at: "2026-12-08T10:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-1".to_owned(),
        text: format!("[urgent] f-1 (incident/watch:host): {summary_ko}"),
    };
    let mut st: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    st.outbox_seq = 1;
    st.outbox_pending = vec![pending_n1.clone()];
    st.notified.insert(
        "f-1".to_owned(),
        BTreeMap::from([("urgent-notify".to_owned(), "urgent".to_owned())]),
    );
    fs::write(
        dir.path().join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();

    let full_bytes = serde_json::to_vec(&pending_n1).unwrap();
    let ko_first = "디".as_bytes();
    let cut_pos = full_bytes
        .windows(ko_first.len())
        .position(|w| w == ko_first)
        .unwrap();
    let fragment = &full_bytes[..cut_pos + 1];
    assert!(
        std::str::from_utf8(fragment).is_err(),
        "fragment must end mid-UTF-8 character"
    );
    let outbox_path = dir.path().join("outbox.jsonl");
    fs::write(&outbox_path, fragment).unwrap();

    // status_at before re-append must tolerate the mid-UTF-8 EOF fragment.
    let pre_status = orch.status_at(utc_secs(2026, 12, 8, 10)).unwrap();
    assert!(pre_status.outbox_recent.is_empty());

    // Tick 2 re-appends n1 after a `\n`, leaving the mid-UTF-8 crash fragment on line 1.
    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", summary_ko, "2026-12-08T09:55:00Z")],
            "continuation": null
        }
    }));
    let r2 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 10))
        .unwrap();
    assert!(!r2.idle);
    assert!(
        !r2.executions.iter().any(|e| e.status == "effect_failed"),
        "unexpected effect_failed: {:?}",
        r2.executions
    );

    // status_at succeeds with the non-last mid-UTF-8 crash fragment present and returns sanitized n1.
    let status = orch.status_at(utc_secs(2026, 12, 8, 11)).unwrap();
    assert_eq!(status.outbox_recent.len(), 1);
    assert_eq!(status.outbox_recent[0].id, "n1");
    assert_eq!(status.outbox_recent[0].event, f_ev("f-1"));
    assert!(!status.outbox_recent[0].text.contains(summary_ko));

    // Next tick with a new urgent finding f-2 delivers n2 cleanly without outbox_corrupt.
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [
                finding_obj("f-1", "urgent", "incident", "watch:host", summary_ko, "2026-12-08T09:55:00Z"),
                finding_obj("f-2", "urgent", "incident", "watch:host", "oom", "2026-12-08T10:05:00Z")
            ],
            "continuation": null
        }
    }));
    let r3 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 11))
        .unwrap();
    assert_eq!(r3.rules_fired, 1);
    assert!(
        !r3.executions.iter().any(|e| e.status == "effect_failed"),
        "unexpected effect_failed on tick 3: {:?}",
        r3.executions
    );
    let st3: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(st3.outbox_pending.is_empty());

    let status_after = orch.status_at(utc_secs(2026, 12, 8, 12)).unwrap();
    assert_eq!(status_after.outbox_recent.len(), 2);
    assert_eq!(status_after.outbox_recent[0].id, "n2");
    assert_eq!(status_after.outbox_recent[1].id, "n1");

    // Rolled-back state.json still scans max_outbox_seq_in_file across the mid-UTF-8 fragment
    // and raises outbox_seq above n2 -> n3.
    fs::write(dir.path().join("state.json"), baseline_state).unwrap();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-3", "urgent", "incident", "watch:host", "cpu", "2026-12-08T12:05:00Z")],
            "continuation": null
        }
    }));
    let r4 = orch
        .tick_with(&mut fake, utc_secs(2026, 12, 8, 13))
        .unwrap();
    assert_eq!(r4.rules_fired, 1);
    let st4: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(st4.outbox_seq, 3);
    let status_rollback = orch.status_at(utc_secs(2026, 12, 8, 14)).unwrap();
    assert_eq!(status_rollback.outbox_recent.len(), 3);
    assert_eq!(status_rollback.outbox_recent[0].id, "n3");

    // Non-EOF invalid UTF-8 inside a terminated JSON line still fails as outbox_corrupt.
    let mut corrupt_line =
        b"{\"id\":\"n9\",\"at\":\"2026-12-08T10:00:00Z\",\"rule\":\"r\",\"event\":\"e\",\"text\":\""
            .to_vec();
    corrupt_line.push(ko_first[0]);
    corrupt_line.extend_from_slice(b"\"}\n");
    fs::write(&outbox_path, corrupt_line).unwrap();
    let err = orch.status_at(utc_secs(2026, 12, 8, 14)).unwrap_err();
    assert_eq!(err.code, "outbox_corrupt");
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R8
// spec: specs/ap/orchestrate.md#R10
#[test]
fn cooldown_skipped_recorded_once_and_status_counts_survive_rule_runs_cap() {
    // Part A: Cooldown rule fires once on f-1, then 300 ticks with f-2 and f-3 open inside
    // cooldown -> cooldown_skipped recorded once per (rule, event), state.json not rewritten on
    // idle cooldown ticks, and status shows fired >= 1 with last_fired_at set.
    let dir = TempDir::new("cooldown-300-ticks");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    let mut cd_rule = store_rule("urgent-notify", "finding_urgent", None);
    cd_rule.cooldown_seconds = 86_400;
    orch.upsert_rule(cd_rule).unwrap();

    let t0 = utc_secs(2026, 12, 8, 0);
    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "incident", "watch:host", "first", "2026-12-08T00:00:00Z")],
            "continuation": null
        }
    }));
    let r0 = orch.tick_with(&mut fake, t0).unwrap();
    assert_eq!(r0.rules_fired, 1);

    let open_three = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [
                finding_obj("f-1", "urgent", "incident", "watch:host", "first", "2026-12-08T00:00:00Z"),
                finding_obj("f-2", "urgent", "incident", "watch:host", "second", "2026-12-08T00:01:00Z"),
                finding_obj("f-3", "urgent", "incident", "watch:host", "third", "2026-12-08T00:02:00Z")
            ],
            "continuation": null
        }
    });
    fake.push_ok(open_three.clone());
    let r1 = orch
        .tick_with(&mut fake, t0 + Duration::from_secs(60))
        .unwrap();
    assert_eq!(r1.cooldown_skipped, 2);
    assert_eq!(r1.executions.len(), 2);
    let state_after_first_skip = fs::read(dir.path().join("state.json")).unwrap();

    for i in 2..=301 {
        fake.push_ok(open_three.clone());
        let ri = orch
            .tick_with(&mut fake, t0 + Duration::from_secs(60 * i))
            .unwrap();
        assert!(ri.idle, "cooldown repeat tick {i} must be idle");
        assert_eq!(ri.cooldown_skipped, 0);
        assert!(ri.executions.is_empty());
        assert_eq!(
            fs::read(dir.path().join("state.json")).unwrap(),
            state_after_first_skip,
            "state.json must not be rewritten on idle cooldown tick {i}"
        );
    }

    let st_after_300 = orch.status_at(t0 + Duration::from_secs(60 * 301)).unwrap();
    assert!(st_after_300.rule_runs["urgent-notify"].fired >= 1);
    assert_eq!(st_after_300.rule_runs["urgent-notify"].fired, 1);
    assert_eq!(
        st_after_300.rule_runs["urgent-notify"]
            .last_fired_at
            .as_deref(),
        Some("2026-12-08T00:00:00Z")
    );

    // Part B: Evicting urgent-notify's "fired" record from the 500-entry rule_runs cap must not
    // erase fired or last_fired_at in status.
    orch.upsert_rule(store_rule("noise-rule", "noise_ev", None))
        .unwrap();
    for batch in 0..2 {
        for i in 1..=255 {
            let n = batch * 255 + i;
            orch.emit_event(
                &EmitRequest {
                    id: Some(format!("noise-{n:03}")),
                    event_kind: "noise_ev".to_owned(),
                    session: None,
                    signal_kind: None,
                    payload: json!({"text": format!("noise-{n:03}")}),
                },
                t0 + Duration::from_secs(20_000 + u64::try_from(n).unwrap()),
            )
            .unwrap();
        }
        fake.push_ok(open_three.clone());
        orch.tick_with(
            &mut fake,
            t0 + Duration::from_secs(21_000 + u64::try_from(batch).unwrap()),
        )
        .unwrap();
    }
    let state_evicted: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(state_evicted.rule_runs.len(), 500);
    assert!(
        !state_evicted
            .rule_runs
            .iter()
            .any(|e| e.rule == "urgent-notify" && e.status == "fired"),
        "test precondition: urgent-notify fired record must be evicted from rule_runs"
    );
    let st_evicted = orch.status_at(t0 + Duration::from_secs(22_000)).unwrap();
    assert_eq!(st_evicted.rule_runs["urgent-notify"].fired, 1);
    assert_eq!(
        st_evicted.rule_runs["urgent-notify"]
            .last_fired_at
            .as_deref(),
        Some("2026-12-08T00:00:00Z")
    );

    // Part C: Legacy not_executed-once check must not depend on the capped rule_runs log either.
    let dir_leg = TempDir::new("legacy-not-exec-evict");
    let orch_leg = Orchestrator::with_store(dir_leg.path(), "/fake/sql-store");
    let mut leg_state = DurableState::default();
    leg_state.rules.insert(
        "legacy-urgent".to_owned(),
        AutomationRule {
            name: "legacy-urgent".to_owned(),
            event_kind: "finding_urgent".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: "legacy_page".to_owned(),
            fallback_action: None,
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: None,
            request: None,
        },
    );
    leg_state.rules.insert(
        "noise-rule".to_owned(),
        store_rule("noise-rule", "noise_ev", None),
    );
    fs::write(
        dir_leg.path().join("state.json"),
        serde_json::to_vec_pretty(&leg_state).unwrap(),
    )
    .unwrap();

    let one_urgent = json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-1", "urgent", "note", "d", "legacy", "2026-12-08T00:00:00Z")],
            "continuation": null
        }
    });
    let mut fake_leg = FakeOnt::default();
    fake_leg.push_ok(one_urgent.clone());
    let rl1 = orch_leg.tick_with(&mut fake_leg, t0).unwrap();
    assert_eq!(rl1.executions.len(), 1);
    assert_eq!(rl1.executions[0].status, "not_executed");

    for batch in 0..2 {
        for i in 1..=255 {
            let n = batch * 255 + i;
            orch_leg
                .emit_event(
                    &EmitRequest {
                        id: Some(format!("leg-noise-{n:03}")),
                        event_kind: "noise_ev".to_owned(),
                        session: None,
                        signal_kind: None,
                        payload: json!({"text": format!("msg-{n:03}")}),
                    },
                    t0 + Duration::from_secs(100 + u64::try_from(n).unwrap()),
                )
                .unwrap();
        }
        fake_leg.push_ok(one_urgent.clone());
        orch_leg
            .tick_with(
                &mut fake_leg,
                t0 + Duration::from_secs(1_000 + u64::try_from(batch).unwrap()),
            )
            .unwrap();
    }
    let state_leg_bytes = fs::read(dir_leg.path().join("state.json")).unwrap();
    let state_leg: DurableState = serde_json::from_slice(&state_leg_bytes).unwrap();
    assert_eq!(state_leg.rule_runs.len(), 500);
    assert!(
        !state_leg
            .rule_runs
            .iter()
            .any(|e| e.rule == "legacy-urgent"),
        "test precondition: legacy-urgent not_executed record must be evicted from rule_runs"
    );

    fake_leg.push_ok(one_urgent);
    let rl_after = orch_leg
        .tick_with(&mut fake_leg, t0 + Duration::from_secs(2_000))
        .unwrap();
    assert!(rl_after.idle);
    assert!(rl_after.executions.is_empty());
    assert_eq!(
        fs::read(dir_leg.path().join("state.json")).unwrap(),
        state_leg_bytes
    );
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/watch.md#R40
#[test]
fn default_quota_weekly_low_rule_turns_each_event_into_one_notify_local_line() {
    let rule = default_quota_weekly_low_rule();
    assert_eq!(rule.name, "quota-weekly-low-notify");
    assert_eq!(rule.event_kind, "quota_weekly_low");
    assert_eq!(rule.effect_action, "notify:local");
    assert!(rule.condition.always && rule.enabled);

    let dir = TempDir::new("quota-weekly-low");
    let orch = Orchestrator::new(dir.path());
    orch.upsert_rule(rule).unwrap();
    let req = EmitRequest {
        id: Some("quota-weekly-low-agy-c-2026-12-12T00:00:00Z".to_owned()),
        event_kind: "quota_weekly_low".to_owned(),
        session: None,
        signal_kind: None,
        payload: json!({"runtime": "agy", "account": "c", "remaining_pct": 16, "resets_at": "2026-12-12T00:00:00Z"}),
    };
    orch.emit_event(&req, t(1_795_000_000)).unwrap();
    orch.emit_event(&req, t(1_795_000_001)).unwrap();
    orch.tick(t(1_795_000_002)).unwrap();
    let outbox = fs::read_to_string(dir.path().join("outbox.jsonl")).unwrap();
    assert_eq!(outbox.lines().count(), 1, "{outbox}");
    let line: OutboxEntry = serde_json::from_str(outbox.lines().next().unwrap()).unwrap();
    assert_eq!(line.rule, "quota-weekly-low-notify");
    let acct_hash = "acct_sha12:2e7d2c03a950";
    assert_eq!(
        line.event,
        format!("quota-weekly-low-agy-{acct_hash}-2026-12-12T00:00:00Z")
    );
    assert_eq!(
        line.text,
        format!("quota_weekly_low: agy {acct_hash} 16% left, resets 2026-12-12T00:00:00Z")
    );
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/work.md#R9
#[test]
fn default_unit_stalled_rule_formats_and_deduplicates_by_revision() {
    let rule = ap::orchestrate::default_unit_stalled_rule();
    assert_eq!(rule.name, "unit-stalled-notify");
    assert_eq!(rule.event_kind, "unit_stalled");
    assert_eq!(rule.effect_action, "notify:local");
    assert!(rule.condition.always && rule.enabled);

    let dir = TempDir::new("unit-stalled");
    let orch = Orchestrator::new(dir.path());
    orch.upsert_rule(rule).unwrap();
    let req = EmitRequest {
        id: Some("unit_stalled:demo-unit:r#7".to_owned()),
        event_kind: "unit_stalled".to_owned(),
        session: None,
        signal_kind: None,
        payload: json!({
            "unit": "demo-unit",
            "state": "accepted",
            "revision": "r#7",
            "cause": "merge_check_failed"
        }),
    };
    orch.emit_event(&req, t(1_795_000_000)).unwrap();
    orch.emit_event(&req, t(1_795_000_001)).unwrap();
    orch.tick(t(1_795_000_002)).unwrap();
    let outbox = fs::read_to_string(dir.path().join("outbox.jsonl")).unwrap();
    assert_eq!(outbox.lines().count(), 1, "{outbox}");
    let line: OutboxEntry = serde_json::from_str(outbox.lines().next().unwrap()).unwrap();
    assert_eq!(line.rule, "unit-stalled-notify");
    assert_eq!(line.event, "unit_stalled:demo-unit:r#7");
    assert_eq!(
        line.text,
        "unit_stalled: demo-unit state=accepted revision=r#7 cause=merge_check_failed"
    );
}

/// The answer of `ont get` for one object whose head holds `fields` (each a value).
fn get_answer(kind: &str, key: &str, fields: &Value) -> Value {
    let wrapped: serde_json::Map<String, Value> = fields
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
        .collect();
    json!({
        "status": "ok",
        "result": {
            "objects": [{
                "id": {
                    "object_type": kind,
                    "namespace": {"instance": "vps://palantirkc", "account": "root"},
                    "native_key": key
                },
                "head": "r#1",
                "observations": [{"revision": "r#1", "fields": wrapped}]
            }]
        }
    })
}

fn used_rule(name: &str, event_kind: &str) -> AutomationRule {
    AutomationRule {
        effect_action: UNIT_USED.to_owned(),
        ..store_rule(name, event_kind, Some("notify:local"))
    }
}

fn emit_unit_event(orch: &Orchestrator, id: &str, kind: &str, payload: Value, at: u64) {
    orch.emit_event(
        &EmitRequest {
            id: Some(id.to_owned()),
            event_kind: kind.to_owned(),
            session: None,
            signal_kind: None,
            payload,
        },
        t(at),
    )
    .unwrap();
}

fn applied_answer(outcome: &str) -> Value {
    json!({"status": "ok", "result": {"outcome": outcome, "edits": []}})
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R12
// spec: specs/ap/orchestrate.md#R21
#[test]
// spec: specs/ap/orchestrate.md#R15
fn effect_unit_used_runs_use_check_and_skips_free_text() {
    let dir = TempDir::new("unit-used");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(used_rule("unit-used-on-install", "merge_installed"))
        .unwrap();

    // The closed lists: `unit:used` names only its two event kinds, and is never a fallback.
    let err = orch
        .upsert_rule(used_rule("used-on-finding", "finding_urgent"))
        .unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("invalid_input", "event_kind")
    );
    let mut bad_fb = store_rule("bad-fb-used", "merge_installed", None);
    bad_fb.fallback_action = Some(UNIT_USED.to_owned());
    let err = orch.upsert_rule(bad_fb).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("invalid_effect", "fallback_action")
    );

    assert_eq!(
        use_check_command("Run it.\nuse_check: ap --version "),
        Some("ap --version")
    );
    assert!(
        parse_use_check("ap --version").is_err(),
        "free text is no typed check"
    );
    assert_eq!(use_check_command("- use_check: true"), Some("true"));
    assert_eq!(use_check_command("see use_check: x in the notes"), None);
    assert_eq!(use_check_command("use_check:   "), None);

    // 0. The rule reads the store on each tick; an inbox event of its kind is not its input: the
    //    event is consumed by no effect of the rule and leaves no record of it.
    emit_unit_event(
        &orch,
        "ev-inbox",
        "merge_installed",
        json!({"unit": "u-inbox"}),
        1_795_999_990,
    );
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.searches.insert("unit".to_owned(), Vec::new());
    let tick = orch.tick_with(&mut fake, t(1_795_999_995)).unwrap();
    assert!(tick.executions.is_empty(), "{:?}", tick.executions);
    assert_eq!(fake.calls.len(), 1, "one level read, nothing else");
    assert_eq!(
        fake.calls[0].args,
        ["search", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(fake.calls[0].input["object_type"], "unit");
    assert_eq!(
        fake.calls[0].input["where"],
        json!({"all": [{"in": ["state", ["merged", "done"]]}, {"unresolved": "used_at"}]})
    );
    assert_eq!(
        fake.calls[0].env,
        [("ONT_ROLE".to_owned(), "dispatch".to_owned())]
    );

    // 1. A merged unit whose notes declare a typed command use_check, listed by the read. The
    //    first tick finds no transient unit and starts one with `systemd-run --no-block`: nothing
    //    is recorded and no attempt is spent.
    let check = r#"{"kind":"command","argv":["/usr/local/bin/ap","--version"]}"#;
    let page = json!({"state": "merged", "use": "The teacher's next lesson run.", "notes": format!("first line\nuse_check: {check}")});
    let service = use_check_service("u-check", check);
    assert!(
        service.starts_with("ap-use-check-") && service.ends_with(".service"),
        "{service}"
    );
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    let rows = used_tick(&orch, &mut fake, "u-check", &page, 1_796_000_010);
    assert!(rows.is_empty(), "{rows:?}");
    let programs: Vec<&str> = fake.calls.iter().map(|c| c.program.as_str()).collect();
    assert_eq!(programs, ["ont", "ont", "systemctl", "systemd-run"]);
    assert_eq!(
        fake.calls[1].args,
        ["get", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(fake.calls[1].input["id"]["native_key"], "u-check");
    assert_eq!(
        fake.calls[2].args[..2],
        ["show".to_owned(), service.clone()]
    );
    let host = &fake.calls[3];
    let argv = vec!["/usr/local/bin/ap".to_owned(), "--version".to_owned()];
    assert_eq!(host.args, use_check_unit_args(&service, &argv));
    assert!(host.args.iter().any(|w| w == "--no-block"));
    assert!(
        !host
            .args
            .iter()
            .any(|w| w == "--wait" || w == "bash" || w == "-c")
    );
    let state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(state.effect_attempts.is_empty());
    assert!(state.event_rule_done.is_empty());

    // 2. While the unit runs a later tick records nothing and starts nothing.
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.units
        .insert(service.clone(), unit_show("activating", "success", 0));
    let rows = used_tick(&orch, &mut fake, "u-check", &page, 1_796_000_070);
    assert!(rows.is_empty(), "{rows:?}");
    assert!(!fake.calls.iter().any(|c| c.program == "systemd-run"));

    // 3. Once it exited 0, a later tick reads its end: record_use applies with the check, request
    //    id `effect_request_id(<rule>, level:use:<unit>)`, then the transient unit is stopped.
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.units
        .insert(service.clone(), unit_show("active", "success", 0));
    fake.push_ok(applied_answer("applied"));
    let rows = used_tick(&orch, &mut fake, "u-check", &page, 1_796_000_130);
    assert_eq!(rows, [row("fired", "unit:used", "applied")]);
    let apply = fake
        .calls
        .iter()
        .find(|c| c.input["action_type"] == "record_use")
        .unwrap();
    assert_eq!(
        apply.args,
        [
            "action",
            "apply",
            "--client",
            "ap",
            "--sql-store",
            "/fake/sql-store"
        ]
    );
    let sent = apply.input["request_id"].as_str().unwrap();
    assert_eq!(
        sent,
        effect_request_id("unit-used-on-install", "level:use:u-check")
    );
    assert!(ont_admits_request_id(sent), "{sent}");
    assert_eq!(apply.input["role"], rule_effect_role());
    assert_eq!(apply.input["parameters"]["unit"]["native_key"], "u-check");
    assert_eq!(
        apply.input["parameters"]["evidence"],
        format!("use_check: {check}; exit 0")
    );
    let last = fake.calls.last().unwrap();
    assert_eq!(
        (last.program.as_str(), last.args.as_slice()),
        ("systemctl", ["stop".to_owned(), service.clone()].as_slice())
    );
    let state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(state.inbox.iter().all(|e| e.processed));
    // The case is done for the rule; its marks stay while the read lists it.
    assert!(state.event_rule_done["level:use:u-check"].contains("unit-used-on-install"));

    // 4. The read lists the unit again (its use not yet visible): the rule is done with it.
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    let rows = used_tick(&orch, &mut fake, "u-check", &page, 1_796_000_140);
    assert!(rows.is_empty());
    fake.replies.clear();
    assert_eq!(fake.calls.len(), 1, "the read only");

    // 5. A check that exits non-zero never records use: effect_failed, then the fallback line;
    //    the failed unit is reset. A used unit and one not merged are skipped after one read.
    let fail = r#"{"kind":"command","argv":["/usr/bin/false"]}"#;
    let fail_page = json!({"state": "merged", "use": format!("use_check: {fail}")});
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.units.insert(
        use_check_service("u-fail", fail),
        unit_show("failed", "exit-code", 3),
    );
    let rows = used_tick(&orch, &mut fake, "u-fail", &fail_page, 1_796_000_150);
    assert_eq!(
        rows,
        [
            row("effect_failed", "unit:used", "use_check_exit_3"),
            row("fallback_fired", "notify:local", "use_check_exit_3"),
        ]
    );
    assert!(
        fake.calls
            .iter()
            .any(|c| c.program == "systemctl" && c.args[0] == "reset-failed")
    );
    assert!(
        !fake
            .calls
            .iter()
            .any(|c| c.input["action_type"] == "record_use")
    );
    let outbox = fs::read_to_string(dir.path().join("outbox.jsonl")).unwrap();
    assert!(
        outbox.contains("[fallback] unit:used u-fail: use_check_exit_3"),
        "{outbox}"
    );
    let true_check = r#"use_check: {"kind":"command","argv":["/usr/bin/true"]}"#;
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    let rows = used_tick(
        &orch,
        &mut fake,
        "u-used",
        &json!({"state": "merged", "use": true_check, "used_at": "2026-12-01T00:00:00Z"}),
        1_796_000_160,
    );
    assert_eq!(rows, [row("skipped", "unit:used", "already_used")]);
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    let rows = used_tick(
        &orch,
        &mut fake,
        "u-open",
        &json!({"state": "accepted", "use": true_check}),
        1_796_000_170,
    );
    assert_eq!(rows, [row("skipped", "unit:used", "unit_not_merged")]);

    // 6. A free-text use is not listed by the read: nothing runs.
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.searches.insert(
        "unit".to_owned(),
        vec![search_obj(
            "unit",
            "u-free",
            &json!({"state": "done", "use": "The teacher uses it in Thursday's lesson.", "notes": "no check"}),
        )],
    );
    let tick = orch.tick_with(&mut fake, t(1_796_000_180)).unwrap();
    assert!(tick.executions.is_empty());
    assert_eq!(fake.calls.len(), 1);

    // 7. A store failure of the effect is tried again on a later tick, effect_failed recorded once.
    let busy_page = json!({"state": "merged", "use": true_check});
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.searches.insert(
        "unit".to_owned(),
        vec![search_obj("unit", "u-busy", &busy_page)],
    );
    fake.push_ok(json!("not an answer"));
    let tick = orch.tick_with(&mut fake, t(1_796_000_190)).unwrap();
    assert_eq!(tick.executions.len(), 1);
    assert_eq!(
        tick.executions[0].reason.as_deref(),
        Some("store_answer_unreadable")
    );
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.units.insert(
        use_check_service("u-busy", r#"{"kind":"command","argv":["/usr/bin/true"]}"#),
        unit_show("active", "success", 0),
    );
    fake.push_ok(applied_answer("applied"));
    let rows = used_tick(&orch, &mut fake, "u-busy", &busy_page, 1_796_000_200);
    assert_eq!(rows, [row("fired", "unit:used", "applied")]);

    // 8. Attempts started by ticks that never finished end the effect once the budget
    //    `1 + max_retries` is spent, without running it or recording use.
    let mut state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    state.effect_attempts.insert(
        "level:use:u-cut".to_owned(),
        BTreeMap::from([("unit-used-on-install".to_owned(), 4)]),
    );
    fs::write(
        dir.path().join("state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let mut fake = FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    fake.searches.insert(
        "unit".to_owned(),
        vec![search_obj("unit", "u-cut", &busy_page)],
    );
    let tick = orch.tick_with(&mut fake, t(1_796_000_210)).unwrap();
    assert_eq!(fake.calls.len(), 1, "the read only");
    assert_eq!(tick.executions[0].status, "effect_failed");
    assert_eq!(
        tick.executions[0].reason.as_deref(),
        Some("attempts_exhausted")
    );
    assert_eq!(tick.executions[1].status, "fallback_fired");

    // 9. A read that fails records evaluation_failed once until one answers.
    for at in [1_796_000_220, 1_796_000_230] {
        let mut fake = FakeOnt::default();
        fake.push_refused(json!({"status": "refused", "code": "store_unavailable"}));
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        let rows: Vec<(&str, &str)> = tick
            .executions
            .iter()
            .map(|e| (e.event_id.as_str(), e.status.as_str()))
            .collect();
        if at == 1_796_000_220 {
            assert_eq!(
                rows,
                [("store-refused:level:unit:used", "evaluation_failed")]
            );
        } else {
            assert!(rows.is_empty(), "{rows:?}");
        }
    }
    let state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(
        !state.rule_runs.iter().any(|r| r.event_id == "ev-inbox"),
        "no record of the rule on an inbox event"
    );
}

/// The `ont fn` answer line of a function.
fn fn_answer(name: &str, answer: Value) -> Value {
    json!({"function": name, "domain": "work", "answer": answer, "elapsed_ms": 3})
}

/// Lists `unit` with `fields` in the level read of `unit:used` (R21), scripts its `ont get` with
/// the same fields first, ticks with `fake` at `at`, and gives the tick's `(status, action,
/// reason)` rows.
fn used_tick(
    orch: &Orchestrator,
    fake: &mut FakeOnt,
    unit: &str,
    fields: &Value,
    at: u64,
) -> Vec<(String, String, Option<String>)> {
    fake.searches
        .insert("unit".to_owned(), vec![search_obj("unit", unit, fields)]);
    fake.replies
        .push_front((true, get_answer("unit", unit, fields)));
    let tick = orch.tick_with(fake, t(at)).unwrap();
    tick.executions
        .iter()
        .map(|e| (e.status.clone(), e.action.clone(), e.reason.clone()))
        .collect()
}

fn row(status: &str, action: &str, reason: &str) -> (String, String, Option<String>) {
    (
        status.to_owned(),
        action.to_owned(),
        Some(reason.to_owned()),
    )
}

// spec: specs/ap/orchestrate.md#R21
#[test]
fn effect_unit_used_typed_store_and_host_command() {
    // The parser: exactly two kinds, no other member, no shell.
    assert_eq!(
        parse_use_check(
            r#"{"kind":"store","fn":"sql_next_units","args":{"limit":1},"pointer":"/0/key","equals":"u-a"}"#
        ),
        Ok(UseCheck::Store {
            source: UseCheckSource::Function("sql_next_units".to_owned()),
            args: json!({"limit": 1}),
            pointer: "/0/key".to_owned(),
            equals: json!("u-a"),
        })
    );
    assert_eq!(
        parse_use_check(r#"{"kind":"store","view":"units_used","pointer":"","equals":null}"#),
        Ok(UseCheck::Store {
            source: UseCheckSource::View("units_used".to_owned()),
            args: json!({}),
            pointer: String::new(),
            equals: Value::Null,
        })
    );
    assert_eq!(
        parse_use_check(r#"{"kind":"command","argv":["/usr/local/bin/ap","--version"]}"#),
        Ok(UseCheck::Command {
            argv: vec!["/usr/local/bin/ap".to_owned(), "--version".to_owned()],
        })
    );
    // `grep bash` names a shell only as data, not followed by `-c`: admitted.
    assert!(
        parse_use_check(r#"{"kind":"command","argv":["/usr/bin/grep","bash","/etc/shells"]}"#)
            .is_ok()
    );
    for bad in [
        "ap --version",
        "[]",
        r#"{"kind":"shell","argv":["/bin/true"]}"#,
        r#"{"kind":"command","argv":[]}"#,
        r#"{"kind":"command","argv":["ap","--version"]}"#,
        r#"{"kind":"command","argv":["/bin/sh","-c","ap --version"]}"#,
        r#"{"kind":"command","argv":["/usr/bin/bash","-lc","true"]}"#,
        r#"{"kind":"command","argv":["/usr/bin/env","bash"]}"#,
        r#"{"kind":"command","argv":["/usr/bin/timeout","5","/bin/bash","-c","true"]}"#,
        r#"{"kind":"command","argv":["/bin/true",1]}"#,
        r#"{"kind":"command","argv":["/bin/true"],"shell":true}"#,
        r#"{"kind":"command","argv":"/bin/true"}"#,
        r#"{"kind":"store","pointer":"/a","equals":1}"#,
        r#"{"kind":"store","fn":"f","view":"v","pointer":"/a","equals":1}"#,
        r#"{"kind":"store","fn":"f","pointer":"a","equals":1}"#,
        r#"{"kind":"store","fn":"f","pointer":"/a"}"#,
        r#"{"kind":"store","fn":"--help","pointer":"/a","equals":1}"#,
        r#"{"kind":"store","fn":"f","args":[1],"pointer":"/a","equals":1}"#,
    ] {
        assert!(parse_use_check(bad).is_err(), "{bad}");
    }
    // The kind `owed`: an event named in text, no other member.
    assert_eq!(
        parse_use_check(r#"{"kind":"owed","event":"the teacher's Thursday lesson"}"#),
        Ok(UseCheck::Owed {
            event: "the teacher's Thursday lesson".to_owned(),
        })
    );
    for bad in [
        r#"{"kind":"owed"}"#,
        r#"{"kind":"owed","event":"  "}"#,
        r#"{"kind":"owed","event":1}"#,
        r#"{"kind":"owed","event":"x","argv":["/bin/true"]}"#,
    ] {
        assert!(parse_use_check(bad).is_err(), "{bad}");
    }
    // The transient unit: outside the stage sandbox, started without waiting, run once and kept
    // loaded with its result, read-only file system, 300 seconds of its own, argv passed after
    // `--` without a shell.
    let argv = vec!["/usr/local/bin/ap".to_owned(), "--version".to_owned()];
    assert_eq!(
        use_check_unit_args("ap-use-check-0123456789abcdef.service", &argv),
        [
            "--unit",
            "ap-use-check-0123456789abcdef.service",
            "--no-block",
            "--quiet",
            "-p",
            "Type=oneshot",
            "-p",
            "RemainAfterExit=yes",
            "-p",
            "TimeoutStartSec=300",
            "-p",
            "ProtectSystem=strict",
            "-p",
            "ReadOnlyPaths=/",
            "-p",
            "PrivateTmp=yes",
            "-p",
            "NoNewPrivileges=yes",
            "--",
            "/usr/local/bin/ap",
            "--version",
        ]
    );
    // One name per unit and check, the same on every tick.
    assert_eq!(use_check_service("u-a", "x"), use_check_service("u-a", "x"));
    assert_ne!(use_check_service("u-a", "x"), use_check_service("u-b", "x"));

    let dir = TempDir::new("unit-used-typed");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(used_rule("unit-used-on-install", "merge_installed"))
        .unwrap();
    let merged = |page: &str| json!({"state": "merged", "use": page});
    let hosts = || FakeOnt {
        hosts: true,
        ..FakeOnt::default()
    };
    let store_check = r#"{"kind":"store","fn":"sql_next_units","args":{"limit":1},"pointer":"/rows/0/key","equals":"u-store"}"#;

    // 1. Store: `ont fn` against `--sql-store`, the pointer matches, record_use applies.
    let mut fake = hosts();
    fake.push_ok(fn_answer(
        "sql_next_units",
        json!({"rows": [{"key": "u-store"}]}),
    ));
    fake.push_ok(applied_answer("applied"));
    let page = merged(&format!(
        "The teacher's next lesson.\n- use_check: {store_check}"
    ));
    let rows = used_tick(&orch, &mut fake, "u-store", &page, 1_796_100_000);
    assert_eq!(rows, [row("fired", "unit:used", "applied")]);
    assert_eq!(fake.calls.len(), 4);
    assert_eq!(fake.calls[2].program, "ont");
    assert_eq!(
        fake.calls[2].args,
        ["fn", "sql_next_units", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(fake.calls[2].input, json!({"parameters": {"limit": 1}}));
    let apply = &fake.calls[3];
    assert_eq!(apply.input["action_type"], "record_use");
    assert_eq!(
        apply.input["parameters"]["evidence"],
        format!("use_check: {store_check}; matched")
    );

    // 2. Store: a value that differs is no use: effect_failed, the fallback line (its action is
    //    the fallback's own), no record_use.
    let mut fake = hosts();
    fake.push_ok(fn_answer(
        "sql_next_units",
        json!({"rows": [{"key": "u-other"}]}),
    ));
    let page = merged(&format!("use_check: {store_check}"));
    let rows = used_tick(&orch, &mut fake, "u-miss", &page, 1_796_100_100);
    assert_eq!(
        rows,
        [
            row("effect_failed", "unit:used", "use_check_mismatch"),
            row("fallback_fired", "notify:local", "use_check_mismatch"),
        ]
    );
    assert_eq!(fake.calls.len(), 3);

    // 3. Store view: `ont render`; a pointer that resolves to nothing is no use.
    let view_check = r#"{"kind":"store","view":"units_used","args":{"unit":"u-view"},"pointer":"/rows","equals":1}"#;
    let mut fake = hosts();
    fake.push_ok(json!({"status": "ok", "markdown": "", "truncated": false}));
    let page = merged(&format!("use_check: {view_check}"));
    let rows = used_tick(&orch, &mut fake, "u-view", &page, 1_796_100_200);
    assert_eq!(
        rows[0],
        row("effect_failed", "unit:used", "use_check_pointer_absent")
    );
    assert_eq!(
        fake.calls[2].args,
        ["render", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(
        fake.calls[2].input,
        json!({"view": "units_used", "args": {"unit": "u-view"}})
    );
    // ... and one whose value at the pointer equals `equals` records use.
    let mut fake = hosts();
    fake.push_ok(json!({"status": "ok", "markdown": "| Key |", "rows": 1, "truncated": false}));
    fake.push_ok(applied_answer("applied"));
    let page = merged(&format!("use_check: {view_check}"));
    let rows = used_tick(&orch, &mut fake, "u-view2", &page, 1_796_100_300);
    assert_eq!(rows, [row("fired", "unit:used", "applied")]);

    // 4. Command: argv runs in a transient systemd unit with the read-only flags, never a shell,
    //    started on one tick; exit 0, read on a later tick, records use. The tick never waits on
    //    the check: no call of the first tick is `--wait` or carries the check's bound.
    let cmd_check = r#"{"kind":"command","argv":["/usr/local/bin/ap","--version"]}"#;
    let page = json!({"state": "done", "use": "The lesson run.", "notes": format!("* use_check: {cmd_check}")});
    let service = use_check_service("u-cmd", cmd_check);
    let mut fake = hosts();
    let rows = used_tick(&orch, &mut fake, "u-cmd", &page, 1_796_100_400);
    assert!(rows.is_empty());
    let host = fake
        .calls
        .iter()
        .find(|c| c.program == "systemd-run")
        .unwrap();
    assert_eq!(host.args, use_check_unit_args(&service, &argv));
    assert!(host.args.iter().any(|w| w == "ProtectSystem=strict"));
    assert!(host.args.iter().any(|w| w == "ReadOnlyPaths=/"));
    assert!(
        !host
            .args
            .iter()
            .any(|w| w == "bash" || w == "sh" || w == "-c" || w == "--wait")
    );
    assert_eq!(host.input, Value::Null);
    let mut fake = hosts();
    fake.units
        .insert(service.clone(), unit_show("active", "success", 0));
    fake.push_ok(applied_answer("applied"));
    let rows = used_tick(&orch, &mut fake, "u-cmd", &page, 1_796_100_460);
    assert_eq!(rows, [row("fired", "unit:used", "applied")]);
    let apply = fake
        .calls
        .iter()
        .find(|c| c.input["action_type"] == "record_use")
        .unwrap();
    assert_eq!(
        apply.input["parameters"]["evidence"],
        format!("use_check: {cmd_check}; exit 0")
    );

    // 5. Command: a non-zero exit and a check past its own bound (`Result=timeout`) never record
    //    use; a transient unit that cannot start is tried again on a later tick.
    let page = merged(&format!("use_check: {cmd_check}"));
    let mut fake = hosts();
    fake.units.insert(
        use_check_service("u-exit", cmd_check),
        unit_show("failed", "exit-code", 3),
    );
    let rows = used_tick(&orch, &mut fake, "u-exit", &page, 1_796_100_500);
    assert_eq!(
        rows[0],
        row("effect_failed", "unit:used", "use_check_exit_3")
    );
    let mut fake = hosts();
    fake.units.insert(
        use_check_service("u-slow", cmd_check),
        unit_show("failed", "timeout", 0),
    );
    let rows = used_tick(&orch, &mut fake, "u-slow", &page, 1_796_100_600);
    assert_eq!(
        rows,
        [
            row("effect_failed", "unit:used", "use_check_timeout"),
            row("fallback_fired", "notify:local", "use_check_timeout"),
        ]
    );
    let mut fake = FakeOnt {
        hosts: true,
        systemd_run_fails: true,
        ..FakeOnt::default()
    };
    let rows = used_tick(&orch, &mut fake, "u-nostart", &page, 1_796_100_650);
    assert_eq!(
        rows,
        [row("effect_failed", "unit:used", "transient_unit_failed")]
    );

    // 6. A malformed typed use_check (here a shell wrapper) is refused without running anything.
    for (i, bad) in [
        r#"{"kind":"command","argv":["/bin/bash","-c","/usr/local/bin/ap --version"]}"#,
        r#"{"kind":"command","argv":[]}"#,
        r#"{"kind":"command","argv":["ap"]}"#,
        "/usr/local/bin/ap --version",
        r#"{"kind":"store","fn":"sql_next_units","pointer":"rows"}"#,
        r#"{"kind":"owed"}"#,
    ]
    .iter()
    .enumerate()
    {
        let unit = format!("u-bad-{i}");
        let mut fake = hosts();
        let page = merged(&format!("use_check: {bad}"));
        let rows = used_tick(
            &orch,
            &mut fake,
            &unit,
            &page,
            1_796_100_700 + i as u64 * 10,
        );
        assert_eq!(
            rows[0],
            row("effect_failed", "unit:used", "invalid_use_check"),
            "{bad}"
        );
        assert_eq!(fake.calls.len(), 2, "{bad}: only the read and the unit");
    }

    // 7. An owed use (`{"kind":"owed"}`): valid, nothing applied, skipped `use_owed`; the read
    //    keeps listing it (sql_units_owing_use keeps it) and the rule, done with it, calls nothing
    //    more than the read.
    let owed = r#"{"kind":"owed","event":"the teacher's Thursday lesson"}"#;
    let page = merged(&format!("use_check: {owed}"));
    let mut fake = hosts();
    let rows = used_tick(&orch, &mut fake, "u-owed", &page, 1_796_100_800);
    assert_eq!(rows, [row("skipped", "unit:used", "use_owed")]);
    assert_eq!(fake.calls.len(), 2);
    let mut fake = hosts();
    let rows = used_tick(&orch, &mut fake, "u-owed", &page, 1_796_100_900);
    assert!(rows.is_empty());
    assert_eq!(fake.calls.len(), 1);

    // No record_use was sent but for a verified match or exit 0.
    let state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    let fired: Vec<&str> = state
        .rule_runs
        .iter()
        .filter(|r| r.status == "fired")
        .map(|r| r.event_id.as_str())
        .collect();
    assert_eq!(
        fired,
        ["level:use:u-store", "level:use:u-view2", "level:use:u-cmd"]
    );
}

/// The rule of `ont action apply` for a request id (`valid_request_id` of the engine).
fn ont_admits_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

// spec: specs/ap/orchestrate.md#R21
#[test]
fn effect_request_id_is_admitted_by_ont_and_deterministic() {
    // An admitted `<rule>-<event_id>` is kept as it is.
    assert_eq!(
        effect_request_id("unit-used-on-install", "ev-a"),
        "unit-used-on-install-ev-a"
    );
    let long_event = "merge-installed-academy-ops-v4-cli-ontology-01";
    let cases = [
        ("unit-used-on-install", "merge-installed:u-demo"),
        ("unit-used-on-install", long_event),
        ("unit-used-on-run", "run/closed#1"),
        ("r", &"x".repeat(128)),
        ("rule:with/colon#", "ev"),
    ];
    for (rule, ev) in cases {
        let id = effect_request_id(rule, ev);
        assert!(ont_admits_request_id(&id), "{rule} {ev} -> {id}");
        assert_eq!(id, effect_request_id(rule, ev), "deterministic");
    }
    // Over 64 bytes `<rule>-<event_id>` is mapped, and two events sharing a long prefix differ.
    assert!(format!("unit-used-on-install-{long_event}").len() > 64);
    assert_ne!(
        effect_request_id("unit-used-on-install", long_event),
        effect_request_id(
            "unit-used-on-install",
            "merge-installed-academy-ops-v4-cli-ontology-02"
        )
    );
    // Sanitizing alone would make these equal; the digest keeps them apart.
    assert_ne!(effect_request_id("r", "a:b"), effect_request_id("r", "a/b"));
    assert_ne!(
        effect_request_id("a", "b:c"),
        effect_request_id("a-b", ":c")
    );
}

// spec: specs/ap/orchestrate.md#R21
#[test]
fn declared_orchestrate_rules_ship_disabled_and_register() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bytes = fs::read(repo_root.join("deploy/orchestrate-rules.json")).unwrap();
    let file: Value = serde_json::from_slice(&bytes).unwrap();
    let rules = file["rules"].as_array().unwrap();
    let mut kinds: Vec<&str> = Vec::new();
    let dir = TempDir::new("declared-rules");
    let orch = Orchestrator::new(dir.path());
    for r in rules {
        assert!(r["purpose"].as_str().is_some_and(|p| !p.is_empty()), "{r}");
        let rule: AutomationRule = serde_json::from_value(r.clone()).unwrap();
        assert!(!rule.enabled, "rule {} ships disabled", rule.name);
        let want = match rule.event_kind.as_str() {
            "unit_merged" => DELIVER_RUN,
            "wave_exception" => LEAD_START,
            _ => UNIT_USED,
        };
        assert_eq!(rule.effect_action, want);
        // The lead:start rule names the request it takes a wave by; no other rule names one.
        assert_eq!(rule.request.is_some(), want == LEAD_START, "{}", rule.name);
        assert_eq!(rule.fallback_action.as_deref(), Some("notify:local"));
        kinds.push(r["event_kind"].as_str().unwrap());
        orch.upsert_rule(rule).unwrap();
    }
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        [
            "merge_installed",
            "run_closed_for_use",
            "unit_merged",
            "wave_exception"
        ]
    );
    // Registered disabled, the rules leave an event unprocessed by no effect and the tick calls nothing.
    emit_unit_event(
        &orch,
        "ev-x",
        "merge_installed",
        json!({"unit": "u-x"}),
        1_796_000_000,
    );
    emit_unit_event(
        &orch,
        "ev-m",
        "unit_merged",
        json!({"unit": "u-x"}),
        1_796_000_000,
    );
    let mut fake = FakeOnt::default();
    let tick = orch.tick_with(&mut fake, t(1_796_000_010)).unwrap();
    assert!(tick.executions.is_empty());
    assert!(fake.calls.is_empty());
}

/// The host of a `deliver:run` test: `systemctl` (the start the door asks for, and the state of the
/// delivery service it shows), `ont` (the applies of the finding), and the two files the door
/// reads, the fixed request and the record of `ap deliver`, both held here: nothing of the host.
struct DeliverHost {
    calls: Vec<RecordedCall>,
    active: &'static str,
    exit: i32,
    invocation_id: Option<&'static str>,
    record: Option<Vec<u8>>,
    start_exit: i32,
    store: VecDeque<(bool, Value)>,
    /// The merges landed and not installed the level read of `deliver:run` lists.
    merges: Vec<Value>,
    /// Optional override for `/etc/agent-platform/deliver.json`.
    deliver_req: Option<Value>,
    /// Optional `gh api .../check-runs` responses keyed by commit SHA (or default fallback).
    gh_ci_by_sha: BTreeMap<String, Value>,
    gh_ci_default: Option<Value>,
}

const TEST_SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TEST_SHA_C: &str = "c0ffee0000000000000000000000000000000000";
const TEST_SHA_D: &str = "dddddddddddddddddddddddddddddddddddddddd";
const INCIDENT_A_SHA: &str = "5f96b5a57b1853736ccef42942923036353db932";

impl DeliverHost {
    fn new(record: Option<Value>) -> Self {
        Self {
            calls: Vec::new(),
            active: "inactive",
            exit: 0,
            invocation_id: None,
            record: record.map(|r| serde_json::to_vec(&r).unwrap()),
            start_exit: 0,
            store: VecDeque::new(),
            merges: Vec::new(),
            deliver_req: None,
            gh_ci_by_sha: BTreeMap::new(),
            gh_ci_default: None,
        }
    }
    fn with_ci_gate(mut self) -> Self {
        self.deliver_req = Some(json!({
            "repository": "o/r",
            "state": "/fake/deliver",
            "ci_gate": {"required_check": "rust", "app_id": 15368}
        }));
        self
    }
    fn ci_runs(&mut self, sha: &str, runs: Value) {
        let arr = runs.as_array().unwrap().len();
        self.gh_ci_by_sha.insert(
            sha.to_owned(),
            json!({"total_count": arr, "check_runs": runs}),
        );
    }
    fn gh_calls(&self) -> usize {
        self.calls.iter().filter(|c| c.program == "gh").count()
    }
    /// The merge of `unit` landed and not installed: listed by the level read from now on.
    fn merged(&mut self, unit: &str) {
        self.merged_sha(unit, TEST_SHA_C);
    }
    fn merged_sha(&mut self, unit: &str, sha: &str) {
        self.merges.push(search_obj(
            "merge",
            &format!("m-{unit}"),
            &json!({
                "status": "closed", "outcome": "landed", "merged_commit": sha,
                "unit": {"object_type": "unit", "native_key": unit}
            }),
        ));
    }
    fn ended(&mut self, record: Value, exit: i32) {
        self.active = "inactive";
        self.exit = exit;
        self.record = Some(serde_json::to_vec(&record).unwrap());
    }
    fn ended_id(&mut self, record: Option<Value>, exit: i32, id: Option<&'static str>) {
        self.active = "inactive";
        self.exit = exit;
        self.invocation_id = id;
        self.record = record.map(|r| serde_json::to_vec(&r).unwrap());
    }
    fn starts(&self) -> usize {
        self.calls
            .iter()
            .filter(|c| {
                c.program == "systemctl" && c.args.first().map(String::as_str) == Some("start")
            })
            .count()
    }
    fn applies(&self) -> Vec<&Value> {
        self.calls
            .iter()
            .filter(|c| c.program == "ont" && c.args.first().map(String::as_str) != Some("search"))
            .map(|c| &c.input)
            .collect()
    }
}

impl System for DeliverHost {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        self.calls.push(RecordedCall {
            program: program.to_owned(),
            args: args.to_vec(),
            input: input.clone(),
            env: Vec::new(),
        });
        let reply = |success: bool, exit: i32, bytes: Vec<u8>| {
            Ok(Reply {
                success,
                exit: Some(exit),
                bytes: bytes.clone(),
                stdout: bytes,
            })
        };
        if program == "gh" {
            let endpoint = args.get(1).map(String::as_str).unwrap_or("");
            let body = self
                .gh_ci_by_sha
                .iter()
                .find(|(sha, _)| endpoint.contains(sha.as_str()))
                .map(|(_, v)| v.clone())
                .or_else(|| self.gh_ci_default.clone())
                .unwrap_or_else(|| json!({"total_count": 0, "check_runs": []}));
            return reply(true, 0, serde_json::to_vec(&body).unwrap());
        }
        if program == "systemctl" {
            if args.first().map(String::as_str) == Some("start") {
                return reply(self.start_exit == 0, self.start_exit, Vec::new());
            }
            let inv = self
                .invocation_id
                .map(|id| format!("InvocationID={id}\n"))
                .unwrap_or_default();
            let shown = format!(
                "ActiveState={}\nExecMainStatus={}\n{inv}",
                self.active, self.exit
            );
            return reply(true, 0, shown.into_bytes());
        }
        if args.first().map(String::as_str) == Some("search") {
            assert_eq!(
                input["object_type"], "merge",
                "DeliverHost reads merges alone"
            );
            let body = json!({"status": "ok", "result": {
                "objects": self.merges, "basis": {"qualified": true}, "continuation": null
            }});
            return reply(true, 0, serde_json::to_vec(&body).unwrap());
        }
        let (success, body) = self
            .store
            .pop_front()
            .expect("DeliverHost ran out of store replies");
        reply(
            success,
            if success { 0 } else { 2 },
            serde_json::to_vec(&body).unwrap(),
        )
    }

    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        let missing = || std::io::Error::from(std::io::ErrorKind::NotFound);
        if path == ap::door::DELIVER_REQUEST {
            if let Some(req) = &self.deliver_req {
                return Ok(serde_json::to_vec(req).unwrap());
            }
            return Ok(br#"{"repository":"o/r","state":"/fake/deliver"}"#.to_vec());
        }
        if path == "/fake/deliver/last.json" {
            return self.record.clone().ok_or_else(missing);
        }
        Err(missing())
    }
}

fn deliver_rule() -> AutomationRule {
    AutomationRule {
        effect_action: DELIVER_RUN.to_owned(),
        max_retries: Some(2),
        ..store_rule("deliver-run-on-merge", "unit_merged", Some("notify:local"))
    }
}

/// A record of `ap deliver` (`specs/ap/deliver.md` R35) of `end` and `code`, its `at` the second
/// `at`, the pair's target, no step's member; `extra` replaces members.
fn deliver_record(at: u64, end: &str, code: Option<&str>, extra: Value) -> Value {
    let mut r = json!({
        "at": at, "by": "timer", "repository": "o/r", "target": "/usr/local/bin/ap",
        "tip": TEST_SHA_C, "from": "beef", "end": end, "outcome": null, "code": code,
        "detail": null, "install": "ap.c0ffee.1", "attempt": 1, "installers": [],
        "units": null, "etc": null, "merges": null,
    });
    for (k, v) in extra.as_object().unwrap() {
        r[k] = v.clone();
    }
    r
}

fn state_of(dir: &Path) -> DurableState {
    serde_json::from_slice(&fs::read(dir.join("state.json")).unwrap()).unwrap()
}

fn statuses(tick: &ap::orchestrate::TickReport) -> Vec<(String, Option<String>)> {
    tick.executions
        .iter()
        .map(|e| (e.status.clone(), e.reason.clone()))
        .collect()
}

fn st(status: &str, reason: &str) -> (String, Option<String>) {
    (status.to_owned(), Some(reason.to_owned()))
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_classify_every_end_of_deliver_and_the_compound_success() {
    let class =
        |r: Value, exit: Option<i32>| classify_deliver(exit, &serde_json::to_vec(&r).unwrap());
    let rec = |end: &str, code: Option<&str>, extra: Value| deliver_record(1, end, code, extra);
    let ok = |end: &str, engine: bool| DeliverClass::Success {
        end: end.to_owned(),
        engine,
    };
    let terminal = |reason: &str| DeliverClass::Terminal(reason.to_owned());

    // Success: `current` or `installed`, every check clean, the exit 0 or unknown.
    assert_eq!(
        class(rec("current", None, json!({})), Some(0)),
        ok("current", false)
    );
    assert_eq!(
        class(rec("installed", None, json!({})), None),
        ok("installed", false)
    );
    let clean = json!({
        "units": [{"name": "a.service", "before": null, "after": "x", "result": "written", "enabled": null},
                  {"name": "b.timer", "before": "x", "after": "x", "result": "host_differs", "enabled": true}],
        "code": "units_host_differs",
        "etc": {"repository": "o/r", "from": null, "tip": "e", "result": "same", "code": null, "detail": null},
        "merges": {"marked": 2, "already": 1, "unrecorded": 0, "failed": 0, "error": null},
    });
    assert_eq!(
        class(rec("installed", None, clean.clone()), Some(0)),
        ok("installed", false)
    );
    let mut etc_installed = clean.clone();
    etc_installed["etc"]["result"] = json!("installed");
    assert_eq!(
        class(rec("current", None, etc_installed), Some(0)),
        ok("current", false)
    );
    // The engine installed alone (R67): a success that owes the second pass.
    let engine = json!({"target": "/usr/local/bin/ont"});
    assert_eq!(
        class(rec("installed", None, engine.clone()), Some(0)),
        ok("installed", true)
    );
    assert_eq!(
        class(rec("current", None, engine), Some(0)),
        ok("current", false)
    );

    // The compound checks of a success (K8 a, b, c): each failure is terminal.
    for end in ["current", "installed"] {
        let row_failed = json!({"units": [{"name": "a.service", "before": null, "after": null, "result": "failed", "enabled": null}]});
        assert_eq!(
            class(rec(end, None, row_failed), Some(0)),
            terminal(&format!("{end}:units_failed"))
        );
        assert_eq!(
            class(
                rec(end, Some("units_failed"), json!({"units": []})),
                Some(0)
            ),
            terminal(&format!("{end}:units_failed"))
        );
        for result in ["fetch_failed", "not_accepted", "failed", "differs"] {
            let etc = json!({"etc": {"repository": "o/r", "from": null, "tip": null, "result": result, "code": null, "detail": null}});
            assert_eq!(
                class(rec(end, None, etc), Some(0)),
                terminal(&format!("{end}:etc_{result}"))
            );
        }
        let merges = json!({"merges": {"marked": 0, "already": 0, "unrecorded": 0, "failed": 1, "error": "store_refused"}});
        assert_eq!(
            class(rec(end, None, merges), Some(0)),
            terminal(&format!("{end}:merges_failed"))
        );
        assert_eq!(
            class(rec(end, None, json!({})), Some(4)),
            terminal(&format!("{end}:exit_4"))
        );
    }

    // Transient: a refusal another attempt or the build lock causes, whatever the exit (2 or 3).
    for code in ["attempt_running", "busy", "build_busy"] {
        for exit in [Some(2), Some(3), None] {
            assert_eq!(
                class(rec("refused", Some(code), json!({})), exit),
                DeliverClass::Transient(code.to_owned())
            );
        }
    }

    // Terminal: every other refusal of R35.
    for code in [
        "not_accepted",
        "pair_differs",
        "suppressed",
        "attempts_exhausted",
        "invalid_input",
        "past_not_on_chain",
        "engine_differs",
        "schema_differs",
        "store_refused",
        "store_unreadable",
        "held_by_rollback",
        "attempt_exists",
        "disk_low",
    ] {
        assert_eq!(
            class(rec("refused", Some(code), json!({})), Some(2)),
            terminal(&format!("refused:{code}"))
        );
    }
    assert_eq!(
        class(rec("refused", None, json!({})), Some(2)),
        terminal("refused")
    );
    // Terminal: the ends that are no success, with and without a code.
    for end in ["failed", "failed_restored", "not_started", "unrecorded"] {
        assert_eq!(class(rec(end, None, json!({})), Some(3)), terminal(end));
        assert_eq!(
            class(rec(end, Some("ap_exit_1"), json!({})), Some(4)),
            terminal(&format!("{end}:ap_exit_1"))
        );
    }
    // Terminal: the codes that end a call with nothing installed (R46, R58), whatever the end.
    for code in [
        "schema_install_failed",
        "migrate_failed",
        "roles_install_failed",
    ] {
        assert_eq!(
            class(rec("failed", Some(code), json!({})), Some(4)),
            terminal(&format!("failed:{code}"))
        );
        assert_eq!(
            class(rec("current", Some(code), json!({})), Some(0)),
            terminal(&format!("current:{code}"))
        );
    }
    // Terminal: a record that is not JSON, or names no end of R35.
    assert_eq!(
        classify_deliver(Some(0), b"not json"),
        terminal("record_unreadable")
    );
    assert_eq!(classify_deliver(Some(5), b"not json"), terminal("exit_5"));
    assert_eq!(classify_deliver(None, b""), terminal("record_unreadable"));
    assert_eq!(
        class(json!({"end": "sideways"}), Some(0)),
        terminal("record_unreadable")
    );
    assert_eq!(class(json!({"code": "busy"}), Some(2)), terminal("exit_2"));
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_deliver_run_watches_unit_merged_alone_and_is_no_fallback() {
    let dir = TempDir::new("deliver-rule");
    let orch = Orchestrator::new(dir.path());
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    for kind in ["merge_installed", "finding_urgent", "deliver_terminal"] {
        let mut rule = deliver_rule();
        rule.name = format!("deliver-on-{kind}");
        rule.event_kind = kind.to_owned();
        let err = orch.upsert_rule(rule).unwrap_err();
        assert_eq!(
            (err.code, err.field.as_str()),
            ("invalid_input", "event_kind")
        );
    }
    let mut rule = store_rule("deliver-fb", "unit_merged", None);
    rule.fallback_action = Some(DELIVER_RUN.to_owned());
    let err = orch.upsert_rule(rule).unwrap_err();
    assert_eq!(
        (err.code, err.field.as_str()),
        ("invalid_effect", "fallback_action")
    );
}

// spec: specs/ap/orchestrate.md#R22
// spec: specs/ap/door.md#R14
#[test]
fn r22_a_merge_asks_for_one_delivery_without_waiting_and_later_merges_coalesce() {
    let dir = TempDir::new("deliver-coalesce");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_000_000;
    // An inbox event of the rule's kind asks for nothing: the rule reads the store, the merges
    // landed and not installed, and consumes no event.
    emit_unit_event(
        &orch,
        "ev-merged",
        "unit_merged",
        json!({"unit": "u-1"}),
        t0,
    );
    let mut h = DeliverHost::new(Some(deliver_record(1, "current", None, json!({}))));
    let tick = orch.tick_with(&mut h, t(t0 + 5)).unwrap();
    assert!(tick.executions.is_empty());
    assert_eq!(h.starts(), 0);
    assert_eq!(h.calls.len(), 1);
    assert_eq!(h.calls[0].args[0], "search");
    assert_eq!(
        h.calls[0].input["where"],
        json!({"all": [
            {"eq": ["status", "closed"]},
            {"eq": ["outcome", "landed"]},
            {"unresolved": "installed_at"}
        ]})
    );
    assert!(
        state_of(dir.path())
            .rule_runs
            .iter()
            .all(|r| r.event_id != "ev-merged")
    );
    h.calls.clear();
    h.merged("u-1");

    // The tick asks the door once and returns: the start is queued, not waited for.
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("fired", "requested")]);
    assert_eq!(tick.executions[0].action, DELIVER_RUN);
    assert_eq!(h.starts(), 1);
    let start = h.calls.iter().find(|c| c.args[0] == "start").unwrap();
    assert_eq!(start.program, "systemctl");
    assert_eq!(start.args, ["start", "--no-block", "ap-deliver.service"]);
    assert!(h.applies().is_empty());
    let pending = orch.status().unwrap().deliver_run.unwrap();
    assert_eq!(
        (pending.event.as_str(), pending.pass, pending.requested),
        ("level:merge:m-u-1", 1, true)
    );
    assert!(!pending.again);

    // While the service runs, a second and a third merge fold into the one delivery.
    h.active = "activating";
    h.merged("u-2");
    h.merged("u-3");
    let tick = orch.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert_eq!(
        statuses(&tick),
        [st("fired", "coalesced"), st("fired", "coalesced")]
    );
    assert_eq!(h.starts(), 1);
    let pending = orch.status().unwrap().deliver_run.unwrap();
    assert_eq!(
        pending.coalesced,
        ["level:merge:m-u-2", "level:merge:m-u-3"]
    );
    assert!(pending.again);
    // A tick while it runs changes nothing and asks nothing more.
    let before = fs::read(dir.path().join("state.json")).unwrap();
    let tick = orch.tick_with(&mut h, t(t0 + 40)).unwrap();
    assert!(tick.executions.is_empty());
    assert_eq!(h.starts(), 1);
    assert_eq!(fs::read(dir.path().join("state.json")).unwrap(), before);

    // It ends installed: delivered, and one more delivery follows for the merges folded in.
    h.ended(deliver_record(2, "installed", None, json!({})), 0);
    let tick = orch.tick_with(&mut h, t(t0 + 50)).unwrap();
    assert_eq!(
        statuses(&tick),
        [
            st("delivered", "installed"),
            st("deliver_requested", "again")
        ]
    );
    assert_eq!(h.starts(), 2);
    let pending = orch.status().unwrap().deliver_run.unwrap();
    assert_eq!(
        (pending.event.as_str(), pending.pass, pending.again),
        ("level:merge:m-u-3", 1, false)
    );

    // That one ends current: nothing is pending, the tick is idle again, no finding was opened.
    h.ended(deliver_record(3, "current", None, json!({})), 0);
    let tick = orch.tick_with(&mut h, t(t0 + 60)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "current")]);
    assert!(orch.status().unwrap().deliver_run.is_none());
    let tick = orch.tick_with(&mut h, t(t0 + 70)).unwrap();
    assert!(tick.idle);
    assert_eq!(h.starts(), 2);
    assert!(h.applies().is_empty());
    assert!(
        state_of(dir.path())
            .inbox
            .iter()
            .all(|e| e.event_kind != DELIVER_TERMINAL)
    );
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_a_first_pass_that_installed_the_engine_runs_the_second_pass() {
    let dir = TempDir::new("deliver-engine");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_000_000;
    let mut h = DeliverHost::new(None);
    h.merged("u-e");
    orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(h.starts(), 1);

    let engine = json!({"target": "/usr/local/bin/ont", "from": "old-tree", "to": "new-tree"});
    h.ended(deliver_record(2, "installed", None, engine.clone()), 0);
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(
        statuses(&tick),
        [
            st("delivered", "installed_engine"),
            st("deliver_requested", "second_pass")
        ]
    );
    assert_eq!(h.starts(), 2);
    assert_eq!(orch.status().unwrap().deliver_run.unwrap().pass, 2);

    // A second pass that installed the engine again concludes: no third pass.
    h.ended(deliver_record(3, "installed", None, engine), 0);
    let tick = orch.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed_engine")]);
    assert_eq!(h.starts(), 2);
    assert!(orch.status().unwrap().deliver_run.is_none());

    // The usual case: the second pass installs the pair.
    h.merged("u-f");
    orch.tick_with(&mut h, t(t0 + 41)).unwrap();
    h.ended(
        deliver_record(
            4,
            "installed",
            None,
            json!({"target": "/usr/local/bin/ont"}),
        ),
        0,
    );
    orch.tick_with(&mut h, t(t0 + 50)).unwrap();
    h.ended(deliver_record(5, "installed", None, json!({})), 0);
    let tick = orch.tick_with(&mut h, t(t0 + 60)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 4);
    assert!(orch.status().unwrap().deliver_run.is_none());
    assert!(h.applies().is_empty());
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_a_busy_delivery_is_asked_again_then_left_to_the_timer_without_a_finding() {
    let dir = TempDir::new("deliver-busy");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_000_000;
    let mut h = DeliverHost::new(None);
    h.merged("u-b");
    orch.tick_with(&mut h, t(t0 + 10)).unwrap();

    let mut at = 10;
    for (n, code) in ["busy", "attempt_running"].iter().enumerate() {
        at += 1;
        h.ended(deliver_record(at, "refused", Some(code), json!({})), 2);
        let tick = orch.tick_with(&mut h, t(t0 + at * 100)).unwrap();
        assert_eq!(statuses(&tick), [st("deliver_retry", code)]);
        // Not asked in the tick that read the refusal: on the next one.
        assert_eq!(h.starts(), n + 1);
        let tick = orch.tick_with(&mut h, t(t0 + at * 100 + 1)).unwrap();
        assert_eq!(
            statuses(&tick),
            [st("deliver_requested", &format!("retry_{}", n + 1))]
        );
        assert_eq!(h.starts(), n + 2);
    }
    // Past the rule's two retries the timer is left to deliver it: no finding, no event, no line.
    h.ended(
        deliver_record(99, "refused", Some("build_busy"), json!({})),
        3,
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10_000)).unwrap();
    assert_eq!(statuses(&tick), [st("skipped", "left_to_timer:build_busy")]);
    assert_eq!(tick.fallback_fired, 0);
    assert_eq!(h.starts(), 3);
    assert!(orch.status().unwrap().deliver_run.is_none());
    assert!(h.applies().is_empty());
    let state = state_of(dir.path());
    assert!(state.inbox.iter().all(|e| e.event_kind != DELIVER_TERMINAL));
    assert!(state.outbox_pending.is_empty());
    assert!(!dir.path().join("outbox.jsonl").exists());
}

/// One delivery that ends with `record` and `exit`, after one request: the tick that reads its
/// end, the host and the state after it. The store answers `store` in order.
fn deliver_once(
    tag: &str,
    record: Option<Value>,
    exit: i32,
    store: Vec<(bool, Value)>,
) -> (ap::orchestrate::TickReport, DeliverHost, DurableState) {
    let dir = TempDir::new(tag);
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_000_000;
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.merged("u-t");
    orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    match record {
        Some(r) => h.ended(r, exit),
        None => {
            h.active = "failed";
            h.exit = exit;
        }
    }
    h.store = store.into();
    let tick = orch.tick_with(&mut h, t(t0 + 1_000)).unwrap();
    (tick, h, state_of(dir.path()))
}

// spec: specs/ap/orchestrate.md#R22
#[test]
// spec: specs/ap/orchestrate.md#R15
fn r22_every_terminal_end_opens_a_finding_and_emits_deliver_terminal() {
    let cases: Vec<(Value, i32, &str)> = vec![
        (
            deliver_record(1, "failed", Some("ap_exit_1"), json!({})),
            4,
            "failed:ap_exit_1",
        ),
        (
            deliver_record(1, "failed_restored", Some("ap_exit_1"), json!({})),
            3,
            "failed_restored:ap_exit_1",
        ),
        (
            deliver_record(1, "not_started", Some("install_busy"), json!({})),
            3,
            "not_started:install_busy",
        ),
        (
            deliver_record(1, "unrecorded", None, json!({})),
            5,
            "unrecorded",
        ),
        (
            deliver_record(1, "refused", Some("suppressed"), json!({})),
            3,
            "refused:suppressed",
        ),
        (
            deliver_record(1, "refused", Some("held_by_rollback"), json!({})),
            2,
            "refused:held_by_rollback",
        ),
        (
            deliver_record(1, "refused", Some("not_accepted"), json!({})),
            2,
            "refused:not_accepted",
        ),
        (
            deliver_record(1, "refused", Some("pair_differs"), json!({})),
            3,
            "refused:pair_differs",
        ),
        (
            deliver_record(1, "refused", Some("attempts_exhausted"), json!({})),
            3,
            "refused:attempts_exhausted",
        ),
        (
            deliver_record(1, "failed", Some("roles_install_failed"), json!({})),
            4,
            "failed:roles_install_failed",
        ),
        (
            deliver_record(1, "installed", Some("units_failed"), json!({"units": []})),
            0,
            "installed:units_failed",
        ),
        (
            deliver_record(
                1,
                "current",
                None,
                json!({"merges": {"marked": 0, "already": 0, "unrecorded": 0, "failed": 2, "error": "x"}}),
            ),
            0,
            "current:merges_failed",
        ),
    ];
    for (n, (record, exit, reason)) in cases.into_iter().enumerate() {
        let install = record["install"].clone();
        let (tick, h, state) = deliver_once(
            &format!("deliver-terminal-{n}"),
            Some(record),
            exit,
            vec![(true, applied_answer("applied"))],
        );
        assert_eq!(
            statuses(&tick),
            [st("effect_failed", reason), st("fallback_fired", reason)],
            "{reason}"
        );
        assert_eq!(tick.fallback_fired, 1);
        // The finding: open_finding as agent ap-orchestrate claiming role lead, one key a reason.
        let applies = h.applies();
        assert_eq!(applies.len(), 1, "{reason}");
        let body = applies[0];
        assert_eq!(body["action_type"], "open_finding");
        assert_eq!(
            (body["agent"].as_str(), body["role"].as_str()),
            (Some("ap-orchestrate"), Some(rule_effect_role()))
        );
        let p = &body["parameters"];
        let key = format!("deliver-run-{}", reason.replace([':', '_'], "-"));
        assert_eq!(p["finding"]["native_key"], key.as_str(), "{reason}");
        assert_eq!(
            (p["kind"].as_str(), p["severity"].as_str()),
            (Some("incident"), Some("act"))
        );
        assert_eq!(p["detector"], "ap-deliver-run");
        assert!(p["summary"].as_str().unwrap().contains(reason));
        assert!(
            h.calls
                .iter()
                .any(|c| c.program == "ont" && c.args[..3] == ["action", "apply", "--client"])
        );
        // The event of P13, in the inbox, and the fallback line staged once.
        let ev: Vec<_> = state
            .inbox
            .iter()
            .filter(|e| e.event_kind == DELIVER_TERMINAL)
            .collect();
        assert_eq!(ev.len(), 1, "{reason}");
        assert!(ev[0].id.starts_with("deliver-terminal:"));
        assert_eq!(ev[0].payload["reason"], reason);
        assert_eq!(ev[0].payload["event"], "level:merge:m-u-t");
        assert_eq!(ev[0].payload["finding"], key.as_str());
        assert_eq!(ev[0].payload["install"], install);
        assert!(state.deliver_run.is_none(), "{reason}");
        assert_eq!(h.starts(), 1, "{reason}");
    }
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_a_finding_in_use_is_seen_again_or_reopened_and_a_busy_store_waits() {
    let refused = |code: &str| (false, json!({"status": "refused", "code": code}));
    let failed = deliver_record(1, "failed", None, json!({}));

    // A key in use: seen again.
    let (tick, h, _) = deliver_once(
        "deliver-seen",
        Some(failed.clone()),
        4,
        vec![
            refused("revision_conflict"),
            (true, applied_answer("applied")),
        ],
    );
    let verbs: Vec<_> = h
        .applies()
        .iter()
        .map(|b| b["action_type"].clone())
        .collect();
    assert_eq!(verbs, ["open_finding", "see_finding_again"]);
    assert_eq!(tick.executions[0].reason.as_deref(), Some("failed"));

    // A key of a closed finding: reopened.
    let (_, h, _) = deliver_once(
        "deliver-reopen",
        Some(failed.clone()),
        4,
        vec![
            refused("revision_conflict"),
            refused("finding_not_live"),
            (true, applied_answer("applied")),
        ],
    );
    let verbs: Vec<_> = h
        .applies()
        .iter()
        .map(|b| b["action_type"].clone())
        .collect();
    assert_eq!(
        verbs,
        ["open_finding", "see_finding_again", "reopen_finding"]
    );

    // A refusal of the store: the event and the line still go, the reason names the refusal.
    let (tick, _, state) = deliver_once(
        "deliver-refused",
        Some(failed.clone()),
        4,
        vec![refused("role_not_admitted")],
    );
    assert_eq!(
        tick.executions[0].reason.as_deref(),
        Some("failed; finding_failed:role_not_admitted")
    );
    let ev = state
        .inbox
        .iter()
        .find(|e| e.event_kind == DELIVER_TERMINAL)
        .unwrap();
    assert!(ev.payload["finding"].is_null());

    // An unreadable answer: nothing is concluded, the next tick opens the finding.
    let dir = TempDir::new("deliver-finding-later");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_000_000;
    let mut h = DeliverHost::new(None);
    h.merged("u-l");
    orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    h.ended(failed, 4);
    h.store = vec![(true, json!("not an answer"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert!(tick.executions.is_empty());
    let pending = orch.status().unwrap().deliver_run.unwrap();
    assert_eq!(pending.finding_tries, 1);
    assert_eq!(pending.terminal.as_ref().unwrap().reason, "failed");
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "failed"));
    assert!(orch.status().unwrap().deliver_run.is_none());
    assert_eq!(h.starts(), 1);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_a_service_that_ends_without_a_record_is_terminal_after_the_grace() {
    let dir = TempDir::new("deliver-norecord");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_000_000;
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.merged("u-n");
    orch.tick_with(&mut h, t(t0)).unwrap();
    // Inactive, the record unchanged: within the grace the start may still be queued.
    let tick = orch.tick_with(&mut h, t(t0 + 60)).unwrap();
    assert!(tick.executions.is_empty());
    assert!(orch.status().unwrap().deliver_run.is_some());
    // After it: the service ran and wrote nothing (`invalid_input`, a crash): terminal.
    h.active = "failed";
    h.exit = 2;
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 400)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "no_record:exit_2"));
    assert_eq!(
        h.applies()[0]["parameters"]["finding"]["native_key"],
        "deliver-run-no-record-exit-2"
    );
    // The record left unchanged is an earlier delivery's: the event names none of its members.
    let state = state_of(dir.path());
    let ev = state
        .inbox
        .iter()
        .find(|e| e.event_kind == DELIVER_TERMINAL)
        .unwrap();
    assert_eq!(ev.payload["reason"], "no_record:exit_2");
    assert!(ev.payload["end"].is_null() && ev.payload["install"].is_null());
    assert!(orch.status().unwrap().deliver_run.is_none());
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_a_start_systemctl_refuses_is_retried_then_falls_back() {
    let dir = TempDir::new("deliver-start-fails");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_000_000;
    let mut h = DeliverHost::new(None);
    h.merged("u-s");
    h.start_exit = 5;
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("effect_failed", "systemctl_exit_5")]);
    // Asked again on later ticks within 1 + max_retries attempts, then the fallback line.
    orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    let tick = orch.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert_eq!(statuses(&tick), [st("fallback_fired", "systemctl_exit_5")]);
    assert_eq!(h.starts(), 3);
    assert!(orch.status().unwrap().deliver_run.is_none());
    // The level case is done for the rule while its merge stays listed: asked no more.
    assert!(
        state_of(dir.path()).event_rule_done["level:merge:m-u-s"].contains("deliver-run-on-merge")
    );
    orch.tick_with(&mut h, t(t0 + 40)).unwrap();
    assert_eq!(h.starts(), 3);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_stale_exit_foreign_success_and_mismatched_timer_y() {
    // T-03: stale prior exit (un-advanced) + foreign Lead Success matching full 40-hex tip.
    let dir = TempDir::new("w13-t03");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_100_000;
    let mut h = DeliverHost::new(Some(deliver_record(
        0,
        "refused",
        Some("suppressed"),
        json!({"by": "timer:69a240cbe07e4aff92d9106d71318e37"}),
    )));
    h.exit = 3;
    h.invocation_id = Some("69a240cbe07e4aff92d9106d71318e37");
    h.merged("u-t03");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "lead:wave11", "tip": TEST_SHA_C}),
        )),
        3,
        Some("69a240cbe07e4aff92d9106d71318e37"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert!(h.applies().is_empty());
    assert_eq!(h.starts(), 1);
    // T-03 asserts ok outcome recorded (zero failure outcomes).
    assert!(
        state_of(dir.path())
            .rule_recent_outcomes
            .get("deliver-run-on-merge")
            .is_some_and(|v| !v.is_empty() && v.iter().all(|o| o.ok))
    );

    // T-04(a): timer:Y wrote last.json, then X advanced without writing.
    // X exit 0 -> Success; X exit 3 -> 1 recheck, then Terminal overwritten:exit_3.
    const ID_X: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const ID_Y: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const ID_Z: &str = "cccccccccccccccccccccccccccccccc";
    let dir = TempDir::new("w13-t04a-ok");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(
        0,
        "current",
        None,
        json!({"by": format!("timer:{ID_Y}")}),
    )));
    h.invocation_id = Some(ID_Y);
    h.merged("u-t04a");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "current",
            None,
            json!({"by": format!("timer:{ID_Y}"), "tip": TEST_SHA_C}),
        )),
        0,
        Some(ID_X),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "current")]);
    assert_eq!(h.starts(), 1);

    let dir = TempDir::new("w13-t04a-fail");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(
        0,
        "current",
        None,
        json!({"by": format!("timer:{ID_Y}")}),
    )));
    h.invocation_id = Some(ID_Y);
    h.merged("u-t04af");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "current",
            None,
            json!({"by": format!("timer:{ID_Y}"), "tip": TEST_SHA_C}),
        )),
        3,
        Some(ID_X),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);
    assert_eq!(h.starts(), 2);
    h.ended_id(
        Some(deliver_record(
            2,
            "current",
            None,
            json!({"by": format!("timer:{ID_Y}"), "tip": TEST_SHA_C}),
        )),
        3,
        Some(ID_Z),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(
        statuses(&tick)[0],
        st("effect_failed", "overwritten:exit_3")
    );
    assert_eq!(
        h.applies()[0]["parameters"]["finding"]["native_key"],
        "deliver-run-overwritten-exit-3"
    );
    assert_eq!(h.starts(), 2);

    // T-04(b): un-advanced stale X (exit 3) with foreign timer:Y matching tip -> Success.
    let dir = TempDir::new("w13-t04b");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(
        0,
        "failed",
        None,
        json!({"by": format!("timer:{ID_X}")}),
    )));
    h.exit = 3;
    h.invocation_id = Some(ID_X);
    h.merged("u-t04b");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": format!("timer:{ID_Y}"), "tip": TEST_SHA_C}),
        )),
        3,
        Some(ID_X),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 1);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_own_exit_own_failure_and_malformed_by_fail_closed() {
    let t0 = 1_796_100_000;
    // T-05: matching own invocation_id + exit 3 -> installed:exit_3.
    let dir = TempDir::new("w13-t05");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged("u-t05");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "timer:ae412148a6b948ab9be9a4a5ca224370"}),
        )),
        3,
        Some("ae412148a6b948ab9be9a4a5ca224370"),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "installed:exit_3"));

    // T-06: matching own invocation_id + refused:suppressed -> Terminal; refused:busy -> retry.
    let dir = TempDir::new("w13-t06");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(None);
    h.merged("u-t06");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "refused",
            Some("busy"),
            json!({"by": "timer:ae412148a6b948ab9be9a4a5ca224370"}),
        )),
        2,
        Some("ae412148a6b948ab9be9a4a5ca224370"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_retry", "busy")]);
    let tick = orch.tick_with(&mut h, t(t0 + 11)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "retry_1")]);
    assert_eq!(h.starts(), 2);
    h.ended_id(
        Some(deliver_record(
            2,
            "refused",
            Some("suppressed"),
            json!({"by": "timer:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}),
        )),
        3,
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(
        statuses(&tick)[0],
        st("effect_failed", "refused:suppressed")
    );

    // T-07: malformed "by" (omitted, "", "timer:", invalid JSON, deleted None record) -> fail closed
    // on both un-advanced and advanced invocations (never misclassified as Foreign recheck).
    let cases: Vec<(Option<Vec<u8>>, &str, &'static str)> = vec![
        (
            Some(
                serde_json::to_vec(&{
                    let mut r = deliver_record(1, "installed", None, json!({}));
                    r.as_object_mut().unwrap().remove("by");
                    r
                })
                .unwrap(),
            ),
            "installed:exit_3",
            "11111111111111111111111111111111",
        ),
        (
            Some(
                serde_json::to_vec(&deliver_record(1, "installed", None, json!({"by": ""})))
                    .unwrap(),
            ),
            "installed:exit_3",
            "11111111111111111111111111111111",
        ),
        (
            Some(
                serde_json::to_vec(&deliver_record(
                    1,
                    "installed",
                    None,
                    json!({"by": "timer:"}),
                ))
                .unwrap(),
            ),
            "installed:exit_3",
            "11111111111111111111111111111111",
        ),
        (
            Some(
                serde_json::to_vec(&deliver_record(
                    1,
                    "installed",
                    None,
                    json!({"by": "timer:"}),
                ))
                .unwrap(),
            ),
            "installed:exit_3",
            "22222222222222222222222222222222",
        ),
        (
            Some(b"not json".to_vec()),
            "exit_3",
            "11111111111111111111111111111111",
        ),
        (None, "exit_3", "11111111111111111111111111111111"),
    ];
    for (i, (rec, want, end_id)) in cases.into_iter().enumerate() {
        let dir = TempDir::new(&format!("w13-t07-{i}"));
        let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
        orch.upsert_rule(deliver_rule()).unwrap();
        orch.set_deliver_coalesce(Some(0)).unwrap();
        let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
        h.invocation_id = Some("11111111111111111111111111111111");
        h.merged("u-t07");
        orch.tick_with(&mut h, t(t0)).unwrap();
        h.active = "inactive";
        h.exit = 3;
        h.invocation_id = Some(end_id);
        h.record = rec;
        h.store = vec![(true, applied_answer("applied"))].into();
        let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
        assert_eq!(statuses(&tick)[0], st("effect_failed", want), "case {i}");
        assert_eq!(h.starts(), 1, "case {i}");
    }
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_grace_and_rearm_paths_t08_t09_t10_t13() {
    let t0 = 1_796_100_000;
    const ID_Y: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    // T-08: advanced invocation crashed SIGKILL (9) before writing last.json -> waits grace,
    // then no_record:exit_9.
    let dir = TempDir::new("w13-t08");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged("u-t08");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.invocation_id = Some("22222222222222222222222222222222");
    h.exit = 9;
    let tick = orch.tick_with(&mut h, t(t0 + 299)).unwrap();
    assert!(tick.executions.is_empty());
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 300)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "no_record:exit_9"));

    // T-09: unstarted initial request (not advanced, exit 3) waits grace then bare no_record.
    let dir = TempDir::new("w13-t09");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("69a240cbe07e4aff92d9106d71318e37");
    h.exit = 3;
    h.merged("u-t09");
    orch.tick_with(&mut h, t(t0)).unwrap();
    let tick = orch.tick_with(&mut h, t(t0 + 299)).unwrap();
    assert!(tick.executions.is_empty());
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 300)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "no_record"));

    // T-10: legacy host without InvocationID (None, None) waits grace and fails closed -> no_record:exit_3.
    let dir = TempDir::new("w13-t10");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.exit = 3;
    h.merged("u-t10");
    orch.tick_with(&mut h, t(t0)).unwrap();
    let tick = orch.tick_with(&mut h, t(t0 + 299)).unwrap();
    assert!(tick.executions.is_empty());
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 300)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "no_record:exit_3"));

    // T-13(a): request_now (retry after transient exit 2) refreshes before_invocation_id;
    // unstarted retry waits grace then emits bare no_record.
    let dir = TempDir::new("w13-t13a");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged("u-t13a");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "refused",
            Some("busy"),
            json!({"by": format!("timer:{ID_Y}")}),
        )),
        2,
        Some(ID_Y),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_retry", "busy")]);
    let tick = orch.tick_with(&mut h, t(t0 + 11)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "retry_1")]);
    assert_eq!(
        orch.status()
            .unwrap()
            .deliver_run
            .unwrap()
            .before_invocation_id
            .as_deref(),
        Some(ID_Y)
    );
    let tick = orch.tick_with(&mut h, t(t0 + 310)).unwrap();
    assert!(tick.executions.is_empty());
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 311)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "no_record"));

    // T-13(b): deliver_conclude (p.again) refreshes before_invocation_id;
    // unstarted follow-up after prior non-zero exit waits grace then emits bare no_record.
    let dir = TempDir::new("w13-t13b");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged("u-t13b-1");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.active = "activating";
    h.merged("u-t13b-2");
    orch.tick_with(&mut h, t(t0 + 5)).unwrap();
    // Pass 1 fails with exit 3 on invocation Y, triggering p.again follow-up.
    h.ended_id(
        Some(deliver_record(
            1,
            "failed",
            None,
            json!({"by": format!("timer:{ID_Y}")}),
        )),
        3,
        Some(ID_Y),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(
        statuses(&tick),
        [
            st("effect_failed", "failed"),
            st("fallback_fired", "failed"),
            st("deliver_requested", "again"),
        ]
    );
    assert_eq!(
        orch.status()
            .unwrap()
            .deliver_run
            .unwrap()
            .before_invocation_id
            .as_deref(),
        Some(ID_Y)
    );
    let tick = orch.tick_with(&mut h, t(t0 + 309)).unwrap();
    assert!(tick.executions.is_empty());
    // Follow-up never advances (still Y, exit 3): past grace -> bare no_record.
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 310)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "no_record"));
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_serde_upgrade_compat_t11() {
    let legacy = json!({
        "rule": "deliver-run-on-merge",
        "event": "level:merge:m-old",
        "coalesced": [],
        "again": false,
        "pass": 1,
        "requested": true,
        "requested_epoch": 1795000000u64,
        "before": null,
        "retries": 0,
        "finding_tries": 0,
        "from_again": false
    });
    let p: ap::orchestrate::DeliverPending = serde_json::from_value(legacy).unwrap();
    assert_eq!(p.before_invocation_id, None);
    assert_eq!(p.merged_commit, None);
    assert_eq!(p.again_merged_commit, None);
    assert!(!p.tip_rechecked);
    let out = serde_json::to_value(&p).unwrap();
    assert!(out.get("before_invocation_id").is_none());
    assert!(out.get("merged_commit").is_none());
    assert!(out.get("again_merged_commit").is_none());
    assert!(out.get("tip_rechecked").is_none());

    // Populated round-trip preserves all new fields.
    let mut full = p;
    full.before_invocation_id = Some("ae412148a6b948ab9be9a4a5ca224370".to_owned());
    full.merged_commit = Some(TEST_SHA_C.to_owned());
    full.again_merged_commit = Some(TEST_SHA_D.to_owned());
    full.tip_rechecked = true;
    let encoded = serde_json::to_value(&full).unwrap();
    assert_eq!(
        encoded["before_invocation_id"],
        "ae412148a6b948ab9be9a4a5ca224370"
    );
    assert_eq!(encoded["merged_commit"], TEST_SHA_C);
    assert_eq!(encoded["again_merged_commit"], TEST_SHA_D);
    assert_eq!(encoded["tip_rechecked"], true);
    let decoded: ap::orchestrate::DeliverPending = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, full);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_incident_a_n1_recheck_then_overwritten_exit_3_t14() {
    let dir = TempDir::new("w13-t14");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_200_000;
    let mut h = DeliverHost::new(Some(deliver_record(
        0,
        "refused",
        Some("suppressed"),
        json!({"by": "timer:ef62b415825940589f9fe9c90b8a1e03", "tip": INCIDENT_A_SHA}),
    )));
    h.invocation_id = Some("ef62b415825940589f9fe9c90b8a1e03");
    h.exit = 3;
    h.merged_sha("u-w11", INCIDENT_A_SHA);
    orch.tick_with(&mut h, t(t0)).unwrap();

    // First overwrite: own service advanced to 69a240... exit 3, Lead CLI overwrote last.json.
    // N1: triggers ONE bounded recheck (tip_rechecked = true) instead of immediate Terminal.
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "lead:wave11", "tip": INCIDENT_A_SHA}),
        )),
        3,
        Some("69a240cbe07e4aff92d9106d71318e37"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);
    assert_eq!(h.starts(), 2);

    // Second overwrite on the recheck -> Terminal("overwritten:exit_3").
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "lead:wave11", "tip": INCIDENT_A_SHA}),
        )),
        3,
        Some("77a240cbe07e4aff92d9106d71318e37"),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(
        statuses(&tick)[0],
        st("effect_failed", "overwritten:exit_3")
    );
    assert_eq!(
        h.applies()[0]["parameters"]["finding"]["native_key"],
        "deliver-run-overwritten-exit-3"
    );
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_tip_recheck_older_b_and_newer_d_t15() {
    let t0 = 1_796_200_000;
    // T-15a: foreign tip B < C -> one recheck installs C -> closes Success.
    let dir = TempDir::new("w13-t15a");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.exit = 3;
    h.merged_sha("u-c", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "lead:wave11", "tip": TEST_SHA_B}),
        )),
        3,
        Some("11111111111111111111111111111111"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert_eq!(h.starts(), 2);
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_C}),
        )),
        0,
        Some("22222222222222222222222222222222"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert!(orch.status().unwrap().deliver_run.is_none());

    // T-15a (bound): second foreign B after tip_rechecked closes without looping (specs/ap/orchestrate.md#R22).
    let dir = TempDir::new("w13-t15a-bound");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged_sha("u-c-bound", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "lead:wave11", "tip": TEST_SHA_B}),
        )),
        0,
        Some("11111111111111111111111111111111"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert_eq!(h.starts(), 2);
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "lead:other", "tip": TEST_SHA_B}),
        )),
        0,
        Some("11111111111111111111111111111111"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 2);
    assert!(orch.status().unwrap().deliver_run.is_none());

    // T-15b (own idempotent current D > C): own advanced recheck writes current with D -> closes Success.
    let dir = TempDir::new("w13-t15b-own");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged_sha("u-c2-own", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "lead:wave11", "tip": TEST_SHA_D}),
        )),
        0,
        Some("11111111111111111111111111111111"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    h.ended_id(
        Some(deliver_record(
            2,
            "current",
            None,
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_D}),
        )),
        0,
        Some("22222222222222222222222222222222"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "current")]);
    assert_eq!(h.starts(), 2);

    // T-15b (bound): second foreign write with tip D after tip_rechecked closes without looping.
    let dir = TempDir::new("w13-t15b");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged_sha("u-c2", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "lead:wave11", "tip": TEST_SHA_D}),
        )),
        0,
        Some("11111111111111111111111111111111"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "lead:other", "tip": TEST_SHA_D}),
        )),
        0,
        Some("11111111111111111111111111111111"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 2);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_foreign_error_isolation_grace_and_ceiling_t16() {
    let t0 = 1_796_200_000;
    // T-16(a): un-advanced foreign non-Success advances p.before without resetting requested_epoch;
    // repeated foreign writes across DELIVER_START_GRACE_SECONDS terminate as bare no_record (N3).
    let dir = TempDir::new("w13-t16a");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged("u-t16a");
    orch.tick_with(&mut h, t(t0)).unwrap();
    let rec1 = deliver_record(1, "refused", Some("busy"), json!({"by": "lead:wave11"}));
    let rec1_sha = sha256_hex(&serde_json::to_vec(&rec1).unwrap());
    h.ended_id(Some(rec1), 2, Some("11111111111111111111111111111111"));
    let tick = orch.tick_with(&mut h, t(t0 + 100)).unwrap();
    assert!(tick.executions.is_empty());
    let pending = orch.status().unwrap().deliver_run.unwrap();
    assert_eq!(pending.before.as_deref(), Some(rec1_sha.as_str()));
    assert_eq!(pending.requested_epoch, t0);
    assert_eq!(
        pending.before_invocation_id.as_deref(),
        Some("11111111111111111111111111111111")
    );
    // Re-observing the exact same rec1 on the next tick is !fresh (zero re-processing).
    let tick = orch.tick_with(&mut h, t(t0 + 150)).unwrap();
    assert!(tick.executions.is_empty());
    // Zero failure outcomes recorded (isolated human CLI error).
    assert!(
        state_of(dir.path())
            .rule_recent_outcomes
            .get("deliver-run-on-merge")
            .is_none_or(|v| v.iter().all(|o| o.ok))
    );
    // Repeated foreign failure past grace (t0 + 300): expires as bare no_record.
    h.ended_id(
        Some(deliver_record(
            2,
            "failed",
            None,
            json!({"by": "lead:wave11"}),
        )),
        4,
        Some("11111111111111111111111111111111"),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 300)).unwrap();
    assert_eq!(statuses(&tick)[0], st("effect_failed", "no_record"));

    // T-16(b): advanced exit 0 + foreign error -> 1 bounded recheck, then overwritten:foreign_error.
    let dir = TempDir::new("w13-t16b");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged("u-t16b");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "refused",
            Some("busy"),
            json!({"by": "lead:wave11"}),
        )),
        0,
        Some("22222222222222222222222222222222"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert_eq!(h.starts(), 2);
    // Zero failure outcomes recorded on the first isolated foreign error.
    assert!(
        state_of(dir.path())
            .rule_recent_outcomes
            .get("deliver-run-on-merge")
            .is_none_or(|v| v.iter().all(|o| o.ok))
    );
    h.ended_id(
        Some(deliver_record(
            2,
            "failed",
            None,
            json!({"by": "lead:wave11"}),
        )),
        0,
        Some("33333333333333333333333333333333"),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(
        statuses(&tick)[0],
        st("effect_failed", "overwritten:foreign_error")
    );
    assert_eq!(
        h.applies()[0]["parameters"]["finding"]["native_key"],
        "deliver-run-overwritten-foreign-error"
    );
    assert_eq!(h.starts(), 2);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_already_running_merge_n2_t17() {
    let t0 = 1_796_200_000;
    const ID_R: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    // T-17(a): request merges into running service R that writes older tip B != C -> tip_rechecked.
    let dir = TempDir::new("w13-t17a");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.active = "activating";
    h.invocation_id = Some(ID_R);
    h.merged_sha("u-t17a", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    assert!(orch.status().unwrap().deliver_run.unwrap().again);
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": format!("timer:{ID_R}"), "tip": TEST_SHA_B}),
        )),
        0,
        Some(ID_R),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);
    assert_eq!(h.starts(), 2);
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "timer:cccccccccccccccccccccccccccccccc", "tip": TEST_SHA_C}),
        )),
        0,
        Some("cccccccccccccccccccccccccccccccc"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    // Wave 13 N-2: redundant `again` cleared on rearm when no newer merge coalesced -> 2 starts total.
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 2);

    // T-17(b): running service R finishes without changing last.json (!fresh) -> rearms once cleanly
    // and concludes delivered on the subsequent own run.
    let dir = TempDir::new("w13-t17b");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.active = "activating";
    h.invocation_id = Some(ID_R);
    h.merged_sha("u-t17b", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.active = "inactive";
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);
    assert_eq!(h.starts(), 2);
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "timer:dddddddddddddddddddddddddddddddd", "tip": TEST_SHA_C}),
        )),
        0,
        Some("dddddddddddddddddddddddddddddddd"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    // Wave 13 N-2: redundant `again` cleared on rearm when no newer merge coalesced -> 2 starts total.
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 2);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_coalesced_again_tip_and_long_running_preexisting_run_t19() {
    let t0 = 1_796_200_000;
    const ID_R: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    // F1: coalesced level:merge event preserves again_merged_commit for its p.again follow-up
    // so N2 tip check runs on the follow-up delivery even though level:merge is never in inbox.
    let dir = TempDir::new("w13-t19-f1");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged_sha("u-1", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.active = "activating";
    h.merged_sha("u-2", TEST_SHA_D);
    orch.tick_with(&mut h, t(t0 + 5)).unwrap();
    assert_eq!(
        orch.status()
            .unwrap()
            .deliver_run
            .unwrap()
            .again_merged_commit
            .as_deref(),
        Some(TEST_SHA_D)
    );
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_C}),
        )),
        0,
        Some("22222222222222222222222222222222"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(
        statuses(&tick),
        [
            st("delivered", "installed"),
            st("deliver_requested", "again"),
        ]
    );
    assert_eq!(
        orch.status()
            .unwrap()
            .deliver_run
            .unwrap()
            .merged_commit
            .as_deref(),
        Some(TEST_SHA_D)
    );
    // Follow-up returns older tip C != D -> tip_rechecked fires!
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "timer:33333333333333333333333333333333", "tip": TEST_SHA_C}),
        )),
        0,
        Some("33333333333333333333333333333333"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);

    // F2: long-running pre-existing run (again=true) finishes >300s with !advanced foreign
    // non-Success -> rearms once instead of false no_record.
    let dir = TempDir::new("w13-t19-f2");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.active = "activating";
    h.invocation_id = Some(ID_R);
    h.merged_sha("u-long", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "refused",
            Some("busy"),
            json!({"by": "lead:other"}),
        )),
        2,
        Some(ID_R),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 350)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);
    assert_eq!(h.starts(), 2);
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn r22_w13_request_budget_and_pass2_keeps_tip_rechecked_t18() {
    let dir = TempDir::new("w13-t18");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let t0 = 1_796_200_000;
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged_sha("u-t18", TEST_SHA_C);
    // Start 1: initial request.
    orch.tick_with(&mut h, t(t0)).unwrap();
    assert_eq!(h.starts(), 1);
    // Start 2: tip mismatch triggers tip_rechecked = true.
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_B}),
        )),
        0,
        Some("22222222222222222222222222222222"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("deliver_requested", "recheck")]);
    assert_eq!(h.starts(), 2);
    // Start 3: engine install on pass 1 triggers pass 2 WITHOUT resetting tip_rechecked.
    h.ended_id(
        Some(deliver_record(
            2,
            "installed",
            None,
            json!({"by": "timer:33333333333333333333333333333333", "target": "/usr/local/bin/ont", "tip": TEST_SHA_C}),
        )),
        0,
        Some("33333333333333333333333333333333"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert_eq!(
        statuses(&tick),
        [
            st("delivered", "installed_engine"),
            st("deliver_requested", "second_pass")
        ]
    );
    assert_eq!(h.starts(), 3);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);
    // Pass 2 mismatched tip MUST NOT recheck again (budget exhausted at 3 starts;
    // closes without looping per specs/ap/orchestrate.md#R22, relying on ap-deliver.timer).
    h.ended_id(
        Some(deliver_record(
            3,
            "installed",
            None,
            json!({"by": "timer:44444444444444444444444444444444", "tip": TEST_SHA_B}),
        )),
        0,
        Some("44444444444444444444444444444444"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 3);
    assert!(orch.status().unwrap().deliver_run.is_none());
}

fn lead_rule() -> AutomationRule {
    AutomationRule {
        effect_action: LEAD_START.to_owned(),
        request: Some("req-lead-start".to_owned()),
        ..store_rule("lead-start", "wave_exception", Some("notify:local"))
    }
}

/// An orchestrator with the `lead-start` rule and a host whose store lists wave `w-1` of intent
/// `i-1` (and `wave` members `extra`) with `rows` of `sql_wave_exceptions`, a policy that prefers
/// `agy` then `claude`, and the hosts answering unscripted.
fn lead_setup(tag: &str, extra: &Value, rows: Value) -> (TempDir, Orchestrator, FakeOnt) {
    let dir = TempDir::new(tag);
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(lead_rule()).unwrap();
    let policy = dir.path().join("policy.json");
    fs::write(
        &policy,
        serde_json::to_vec(&json!({
            "models": {"allowed": ["claude-opus-4-1", "sonnet"], "never": []},
            "scheduling": {"lead_preference": [["agy", "sonnet"], ["claude", "claude-opus-4-1"]]},
            "accounts": {"claude": ["/fake/acct/a", "/fake/acct/b"]},
            "units": {"directory": dir.path().join("units").to_string_lossy()}
        }))
        .unwrap(),
    )
    .unwrap();
    let mut wave =
        json!({"state": "running", "intent": {"object_type": "intent", "native_key": "i-1"}});
    for (k, v) in extra.as_object().unwrap() {
        wave[k] = v.clone();
    }
    let mut fake = FakeOnt {
        hosts: true,
        policy: Some(policy),
        ..FakeOnt::default()
    };
    fake.searches
        .insert("wave".to_owned(), vec![search_obj("wave", "w-1", &wave)]);
    fake.wave_rows
        .insert("w-1".to_owned(), rows.as_array().unwrap().clone());
    (dir, orch, fake)
}

/// The store actions the host was asked to apply, in order: `(action_type, parameters)`.
fn applied_actions(fake: &FakeOnt) -> Vec<(String, Value)> {
    fake.calls
        .iter()
        .filter(|c| c.program == "ont" && c.args.first().map(String::as_str) == Some("action"))
        .map(|c| {
            (
                c.input["action_type"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                c.input["parameters"].clone(),
            )
        })
        .collect()
}

fn rows_of(tick: &ap::orchestrate::TickReport) -> Vec<(String, String, Option<String>)> {
    tick.executions
        .iter()
        .map(|e| (e.status.clone(), e.action.clone(), e.reason.clone()))
        .collect()
}

fn lead_row(status: &str, action: &str, reason: &str) -> (String, String, Option<String>) {
    (
        status.to_owned(),
        action.to_owned(),
        Some(reason.to_owned()),
    )
}

// spec: specs/ap/orchestrate.md#R6
// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_lead_start_rule_names_the_request_it_takes_a_wave_by() {
    let dir = TempDir::new("lead-request");
    let orch = Orchestrator::new(dir.path());
    orch.upsert_rule(lead_rule()).unwrap();
    let refused = |rule: AutomationRule| {
        let err = orch.upsert_rule(rule).unwrap_err();
        (err.code, err.field)
    };
    for bad in [None, Some(""), Some("two words"), Some("a/b")] {
        let rule = AutomationRule {
            request: bad.map(str::to_owned),
            ..lead_rule()
        };
        assert_eq!(
            refused(rule),
            ("invalid_input", "request".to_owned()),
            "{bad:?}"
        );
    }
    let rule = AutomationRule {
        event_kind: "unit_merged".to_owned(),
        ..lead_rule()
    };
    assert_eq!(refused(rule), ("invalid_input", "event_kind".to_owned()));
    // No other effect names a request.
    let rule = AutomationRule {
        request: Some("req-lead-start".to_owned()),
        ..used_rule("unit-used-on-install", "merge_installed")
    };
    assert_eq!(refused(rule), ("invalid_input", "request".to_owned()));
    // The rule kept names its request.
    let kept = orch.status().unwrap();
    assert!(
        kept.rules
            .iter()
            .any(|r| r.name == "lead-start" && r.request.as_deref() == Some("req-lead-start"))
    );
}

/// The head of unit `u-g` in the approve form's tests.
const HEAD_G: &str = "0123456789abcdef0123456789abcdef01234567";

/// The text of `u-g`'s approval packet in the approve form's tests.
const PACKET_G: &str = "# Approval packet\n\n## Summary\n\n## Checks and Owed Skips\n\n## Verifier Report\n\n## Diff\n";

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

/// Writes `text` as the approval packet of `u-g` at `HEAD_G` under the policy's units directory
/// of `dir`; its path.
fn write_packet(dir: &Path, text: &str) -> PathBuf {
    let unit_dir = dir.join("units").join("u-g");
    fs::create_dir_all(&unit_dir).unwrap();
    let path = unit_dir.join(format!("{HEAD_G}.approval.md"));
    fs::write(&path, text).unwrap();
    path
}

/// The approve form started for unit `u-g` of wave `w-1`, head `HEAD_G`, packet `PACKET_G` (its
/// digest the row's): the holdback held, the turn launched at `t0 + 600`. Gives the turn in flight.
fn approve_started(tag: &str) -> (TempDir, Orchestrator, FakeOnt, ap::orchestrate::LeadTurn) {
    let digest = sha256_hex(PACKET_G.as_bytes());
    let rows = json!([{"kind": "approve", "subject": "u-g", "detail": digest}]);
    let (dir, orch, mut fake) = lead_setup(tag, &json!({}), rows);
    let packet = write_packet(dir.path(), PACKET_G);
    let t0 = 1_796_000_000;
    // The holdback: the first sight starts nothing, nor the tick before ten minutes.
    for at in [t0, t0 + 599] {
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        assert!(tick.executions.is_empty());
    }
    assert!(applied_actions(&fake).is_empty());
    let read = fake
        .calls
        .iter()
        .find(|c| c.args.first().map(String::as_str) == Some("search"))
        .unwrap();
    assert_eq!(read.input["object_type"], "wave");
    assert_eq!(
        read.input["where"],
        json!({"in": ["state", ["planned", "running"]]})
    );
    let rows_read = fake
        .calls
        .iter()
        .find(|c| c.args.get(1).map(String::as_str) == Some("sql_wave_exceptions"))
        .unwrap();
    assert_eq!(rows_read.args[0], "fn");
    assert_eq!(rows_read.input, json!({"parameters": {"wave": "w-1"}}));
    fake.calls.clear();

    fake.push_ok(get_answer(
        "unit",
        "u-g",
        &json!({"head": HEAD_G, "state": "accepted", "objective": "Ship the gate.", "notes": "first"}),
    ));
    fake.push_ok(applied_answer("applied"));
    let tick = orch.tick_with(&mut fake, t(t0 + 600)).unwrap();
    assert_eq!(
        rows_of(&tick),
        [lead_row("fired", LEAD_START, "approve_turn_started")]
    );
    let turn = state_of(dir.path()).lead_turns["w-1"].clone();
    assert_eq!(
        (turn.unit.as_str(), turn.head.as_str(), turn.digest.as_str()),
        ("u-g", HEAD_G, digest.as_str())
    );
    // The wave is taken by the rule's request, the lease an hour ahead.
    let acts = applied_actions(&fake);
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0].0, "take_wave");
    assert_eq!(acts[0].1["wave"]["native_key"], "w-1");
    assert_eq!(acts[0].1["intent"]["native_key"], "i-1");
    assert_eq!(acts[0].1["by"]["native_key"], "req-lead-start");
    assert_eq!(acts[0].1["session"], turn.session.as_str());
    let take = fake
        .calls
        .iter()
        .find(|c| c.input["action_type"] == "take_wave")
        .unwrap();
    assert_eq!(take.input["role"], "lead");
    assert_eq!(
        take.input["request_id"],
        effect_request_id("lead-start-take", &turn.session).as_str()
    );
    // One `ap run` turn in a transient unit, its request read from a file of the state dir.
    let run = fake
        .calls
        .iter()
        .find(|c| c.program == "systemd-run")
        .unwrap();
    assert_eq!(run.args[..2], ["--unit".to_owned(), turn.service.clone()]);
    assert_eq!(
        run.args[run.args.len() - 3..],
        ["--", "/usr/local/bin/ap", "run"]
    );
    // The turn's environment as `ap work` passes a run's: `HOME` and `PATH` of the tick's own.
    for name in ["HOME", "PATH"] {
        let given = run
            .args
            .windows(2)
            .any(|w| w[0] == "--setenv" && w[1].starts_with(&format!("{name}=")));
        assert!(given, "{name}");
    }
    let lead_dir = Path::new(&turn.out).parent().unwrap().to_path_buf();
    assert!(lead_dir.starts_with(dir.path()));
    let input = format!(
        "StandardInput=file:{}",
        lead_dir.join("request.json").display()
    );
    assert!(run.args.contains(&input), "{:?}", run.args);
    let request: Value =
        serde_json::from_slice(&fs::read(lead_dir.join("request.json")).unwrap()).unwrap();
    assert_eq!(request["role"], "reviewer");
    assert_eq!(request["runtime"], "claude");
    assert_eq!(request["model"], "claude-opus-4-1");
    assert_eq!(request["account"], "/fake/acct/a");
    assert_eq!(request["next_accounts"], json!(["/fake/acct/b"]));
    assert_eq!(request["permission_mode"], "dontAsk");
    assert_eq!(request["out"], turn.out.as_str());
    // The turn works in the packet's directory, so it can read the packet; it is a reviewer's.
    assert_eq!(
        request["cwd"],
        packet.parent().unwrap().to_string_lossy().as_ref()
    );
    let schema: Value =
        serde_json::from_slice(&fs::read(request["answer_schema"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(
        schema["properties"]["verdict"]["enum"],
        json!(["approve", "reject"])
    );
    assert_eq!(schema["required"], json!(["verdict", "reason"]));
    let prompt = fs::read_to_string(request["prompt"].as_str().unwrap()).unwrap();
    let packet_path = packet.to_string_lossy();
    for word in [
        "u-g",
        HEAD_G,
        digest.as_str(),
        "Ship the gate.",
        packet_path.as_ref(),
        "Diff",
        "Checks and Owed Skips",
        "Verifier Report",
        "names the section",
    ] {
        assert!(prompt.contains(word), "{word}");
    }

    // While the turn runs (no record within the grace) nothing more starts or is applied.
    fake.calls.clear();
    let tick = orch.tick_with(&mut fake, t(t0 + 700)).unwrap();
    assert!(tick.executions.is_empty());
    assert!(applied_actions(&fake).is_empty());
    assert!(fake.calls.iter().all(|c| c.program != "systemd-run"));
    fake.calls.clear();
    (dir, orch, fake, turn)
}

fn turn_ended(turn: &ap::orchestrate::LeadTurn, verdict: &str, reason: &str) {
    fs::write(format!("{}.run.json", turn.out), br#"{"state":"ok"}"#).unwrap();
    fs::write(
        &turn.out,
        serde_json::to_vec(&json!({"verdict": verdict, "reason": reason})).unwrap(),
    )
    .unwrap();
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_the_approve_form_runs_one_turn_then_approves_the_head_and_ends_the_lease() {
    let (dir, orch, mut fake, turn) = approve_started("lead-approve");
    let t0 = 1_796_000_000;
    turn_ended(&turn, "approve", "The head meets its contract.");
    fake.wave_rows.insert("w-1".to_owned(), Vec::new());
    for _ in 0..3 {
        fake.push_ok(applied_answer("applied"));
    }
    let tick = orch.tick_with(&mut fake, t(t0 + 800)).unwrap();
    assert_eq!(rows_of(&tick), [lead_row("fired", LEAD_START, "approved")]);
    let acts = applied_actions(&fake);
    let names: Vec<&str> = acts.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(names, ["record_decision", "approve_unit", "take_wave"]);
    assert_eq!(acts[0].1["kind"], "approval_with_reason");
    assert_eq!(acts[0].1["reason"], "The head meets its contract.");
    assert_eq!(acts[0].1["unit"]["native_key"], "u-g");
    assert_eq!(acts[1].1["unit"]["native_key"], "u-g");
    assert_eq!(acts[1].1["head"], HEAD_G);
    assert_eq!(acts[1].1["reason"], "The head meets its contract.");
    // The lease ends by the same request.
    assert_eq!(acts[2].1["by"]["native_key"], "req-lead-start");
    assert_eq!(acts[2].1["session"], turn.session.as_str());
    let release = acts[2].1["lease_until"].as_str().unwrap();
    assert!(
        release.ends_with('Z') && release.starts_with("20"),
        "{release}"
    );
    let state = state_of(dir.path());
    assert!(state.lead_turns.is_empty());
    assert!(state.lead_cases.is_empty());
    assert_eq!(orch.status().unwrap().rule_runs["lead-start"].fired, 2);
    // Nothing more: the row is gone and no turn is in flight.
    fake.calls.clear();
    let tick = orch.tick_with(&mut fake, t(t0 + 2_000)).unwrap();
    assert!(tick.executions.is_empty());
    assert!(applied_actions(&fake).is_empty());
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_missing_or_differing_packet_starts_no_turn_and_counts_as_a_start() {
    let t0 = 1_796_000_000;
    let digest = sha256_hex(PACKET_G.as_bytes());
    let unit = json!({"head": HEAD_G, "state": "accepted", "objective": "Ship the gate."});
    // (setup tag, packet written, reason)
    let cases: [(&str, Option<&str>, &str); 3] = [
        ("lead-packet-missing", None, "packet_missing"),
        (
            "lead-packet-differs",
            Some("# Approval packet\n\n## Diff\nchanged\n"),
            "packet_digest_mismatch",
        ),
        ("lead-packet-link", Some(PACKET_G), "packet_missing"),
    ];
    for (tag, text, reason) in cases {
        let rows = json!([{"kind": "approve", "subject": "u-g", "detail": digest}]);
        let (dir, orch, mut fake) = lead_setup(tag, &json!({}), rows);
        if let Some(text) = text {
            let path = write_packet(dir.path(), text);
            if tag == "lead-packet-link" {
                // A link to the right bytes is not followed.
                let target = dir.path().join("elsewhere.md");
                fs::rename(&path, &target).unwrap();
                std::os::unix::fs::symlink(&target, &path).unwrap();
            }
        }
        orch.tick_with(&mut fake, t(t0)).unwrap();
        fake.push_ok(get_answer("unit", "u-g", &unit));
        let tick = orch.tick_with(&mut fake, t(t0 + 600)).unwrap();
        assert_eq!(
            rows_of(&tick),
            [lead_row("effect_failed", LEAD_START, reason)],
            "{tag}"
        );
        // No turn, no wave taken, nothing applied.
        assert!(applied_actions(&fake).is_empty(), "{tag}");
        assert!(
            fake.calls.iter().all(|c| c.program != "systemd-run"),
            "{tag}"
        );
        let state = state_of(dir.path());
        assert!(state.lead_turns.is_empty(), "{tag}");
        assert_eq!(state.lead_cases["w-1|approve|u-g"].starts, 1, "{tag}");
        assert!(!dir.path().join("lead").exists(), "{tag}");
    }
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_reject_takes_the_repair_route_and_never_rejects_the_unit() {
    let (_dir, orch, mut fake, turn) = approve_started("lead-reject");
    let t0 = 1_796_000_000;
    turn_ended(&turn, "reject", "The gate skips its refusal test.");
    fake.push_ok(applied_answer("applied")); // record_decision
    fake.push_ok(applied_answer("applied")); // reopen_unit
    fake.push_ok(applied_answer("applied")); // stop_unit
    fake.push_ok(get_answer(
        "unit",
        "u-g",
        &json!({"head": HEAD_G, "state": "stopped", "objective": "Ship the gate.", "notes": "first"}),
    ));
    fake.push_ok(applied_answer("applied")); // amend_unit
    fake.push_ok(applied_answer("applied")); // take_wave (release)
    let tick = orch.tick_with(&mut fake, t(t0 + 800)).unwrap();
    assert_eq!(
        rows_of(&tick)[0],
        lead_row("fired", LEAD_START, "repair_route")
    );
    let acts = applied_actions(&fake);
    let names: Vec<&str> = acts.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(
        names,
        [
            "record_decision",
            "reopen_unit",
            "stop_unit",
            "amend_unit",
            "take_wave"
        ]
    );
    assert_eq!(acts[0].1["kind"], "repair_route");
    assert_eq!(acts[1].1["cause"], "lead_repair");
    assert_eq!(acts[2].1["detail"], "The gate skips its refusal test.");
    assert_eq!(
        acts[3].1["notes"],
        "first\nLead repair: The gate skips its refusal test."
    );
    assert!(
        acts[3].1["page_digest"]
            .as_str()
            .is_some_and(|d| !d.is_empty())
    );
    // Never reject_unit, never an end lead_rejected.
    assert!(
        fake.calls
            .iter()
            .all(|c| c.input["action_type"] != "reject_unit"
                && !c.input.to_string().contains("lead_rejected"))
    );
}

/// Seconds since the epoch of a stamp `YYYY-MM-DDTHH:MM:SSZ`.
fn stamp_secs(text: &str) -> u64 {
    let num = |r: std::ops::Range<usize>| text[r].parse::<i64>().unwrap();
    let (y, m, d) = (num(0..4), num(5..7), num(8..10));
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + num(11..13) * 3_600 + num(14..16) * 60 + num(17..19)).unwrap()
}

fn wall_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_the_lease_ends_ahead_of_the_clock_at_the_release_not_the_ticks_start() {
    // The store compares `lease_until` with its own clock when it applies the release: a stamp
    // made from the tick's start is behind once the tick's store calls have taken a second.
    let (_dir, orch, mut fake, turn) = approve_started("lead-release-clock");
    let t0 = 1_796_000_000;
    turn_ended(&turn, "approve", "The head meets its contract.");
    fake.wave_rows.insert("w-1".to_owned(), Vec::new());
    for _ in 0..3 {
        fake.push_ok(applied_answer("applied"));
    }
    let before = wall_secs();
    let tick = orch.tick_with(&mut fake, t(t0 + 800)).unwrap();
    let after = wall_secs();
    assert_eq!(rows_of(&tick), [lead_row("fired", LEAD_START, "approved")]);
    let acts = applied_actions(&fake);
    assert_eq!(acts[2].0, "take_wave");
    let release = stamp_secs(acts[2].1["lease_until"].as_str().unwrap());
    let ahead = ap::orchestrate::LEAD_RELEASE_SECONDS;
    assert!(
        release >= before + ahead && release <= after + ahead,
        "{release} {before} {after}"
    );
    assert!(release > t0 + 801);
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_turn_whose_record_says_running_is_followed_until_it_ends() {
    // `ap run` writes its record `running` before the launch and keeps it to the end.
    let (dir, orch, mut fake, turn) = approve_started("lead-turn-running");
    let t0 = 1_796_000_000;
    fs::write(format!("{}.run.json", turn.out), br#"{"state":"running"}"#).unwrap();
    fake.units
        .insert(turn.service.clone(), unit_show("active", "success", 0));
    // Within the grace and long past it, while the unit runs: nothing acted on, nothing ended.
    for at in [t0 + 800, t0 + 2_000] {
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        assert!(tick.executions.is_empty(), "{at}");
        assert!(applied_actions(&fake).is_empty(), "{at}");
        assert!(state_of(dir.path()).lead_turns.contains_key("w-1"));
    }
    // The turn ends with its answer: the verdict is applied and the lease ends.
    fake.units.remove(&turn.service);
    turn_ended(&turn, "approve", "The head meets its contract.");
    fake.wave_rows.insert("w-1".to_owned(), Vec::new());
    for _ in 0..3 {
        fake.push_ok(applied_answer("applied"));
    }
    let tick = orch.tick_with(&mut fake, t(t0 + 2_100)).unwrap();
    assert_eq!(rows_of(&tick), [lead_row("fired", LEAD_START, "approved")]);
    let names: Vec<String> = applied_actions(&fake).into_iter().map(|(a, _)| a).collect();
    assert_eq!(names, ["record_decision", "approve_unit", "take_wave"]);
    assert!(state_of(dir.path()).lead_turns.is_empty());
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_record_left_running_after_its_unit_ended_fails_the_turn() {
    let (_dir, orch, mut fake, turn) = approve_started("lead-turn-abandoned");
    let t0 = 1_796_000_000;
    fs::write(format!("{}.run.json", turn.out), br#"{"state":"running"}"#).unwrap();
    // The unit is gone (not-found), but the start grace still holds.
    let tick = orch.tick_with(&mut fake, t(t0 + 800)).unwrap();
    assert!(tick.executions.is_empty());
    assert!(applied_actions(&fake).is_empty());
    fake.push_ok(applied_answer("applied")); // take_wave (release)
    let tick = orch.tick_with(&mut fake, t(t0 + 1_000)).unwrap();
    assert_eq!(
        rows_of(&tick)[0],
        lead_row("effect_failed", LEAD_START, "turn_running")
    );
    let names: Vec<String> = applied_actions(&fake).into_iter().map(|(a, _)| a).collect();
    assert_eq!(names, ["take_wave"]);
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_turn_that_ends_without_an_answer_acts_on_nothing() {
    let (_dir, orch, mut fake, turn) = approve_started("lead-unanswered");
    let t0 = 1_796_000_000;
    fs::write(format!("{}.run.json", turn.out), br#"{"state":"failed"}"#).unwrap();
    fake.push_ok(applied_answer("applied")); // take_wave (release)
    let tick = orch.tick_with(&mut fake, t(t0 + 800)).unwrap();
    assert_eq!(
        rows_of(&tick)[0],
        lead_row("effect_failed", LEAD_START, "turn_failed")
    );
    let names: Vec<String> = applied_actions(&fake).into_iter().map(|(a, _)| a).collect();
    assert_eq!(names, ["take_wave"]);
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_the_exception_lead_is_bounded_by_minutes_one_to_sixty() {
    let argv = |minutes: &str| -> Vec<std::ffi::OsString> {
        [
            "start",
            "--cli",
            "claude",
            "--model",
            "m",
            "--wave",
            "w-1",
            "--minutes",
            minutes,
        ]
        .iter()
        .map(Into::into)
        .collect()
    };
    assert_eq!(ap::lead::parse(&argv("60")).unwrap().minutes, Some(60));
    assert_eq!(ap::lead::parse(&argv("1")).unwrap().minutes, Some(1));
    for refused in ["0", "61", "600", "-1", "x", ""] {
        assert!(ap::lead::parse(&argv(refused)).is_err(), "{refused}");
    }
    let bounded = json!({"minutes": 60, "env": {"A": "b"}, "argv": ["claude"]});
    assert_eq!(
        ap::lead::command_line(&bounded),
        "timeout 3600s env 'A=b' 'claude'"
    );
    let unbounded = json!({"env": {}, "argv": ["claude"]});
    assert_eq!(ap::lead::command_line(&unbounded), "env 'claude'");
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_the_exception_form_starts_a_bounded_lead_twice_then_asks_and_blocks() {
    let rows = json!([{"kind": "stopped", "subject": "u-s", "detail": "stopped"}]);
    let (dir, orch, mut fake) = lead_setup("lead-exception", &json!({}), rows);
    let t0 = 1_796_000_000;
    orch.tick_with(&mut fake, t(t0)).unwrap();
    let ap_calls = |fake: &FakeOnt| -> Vec<Vec<String>> {
        fake.calls
            .iter()
            .filter(|c| c.program == "/usr/local/bin/ap")
            .map(|c| c.args.clone())
            .collect()
    };
    assert!(ap_calls(&fake).is_empty());
    let tick = orch.tick_with(&mut fake, t(t0 + 600)).unwrap();
    assert_eq!(
        rows_of(&tick),
        [lead_row("fired", LEAD_START, "exception_lead_started")]
    );
    assert_eq!(tick.executions[0].event_id, "lead-case:w-1|stopped|u-s");
    assert_eq!(
        ap_calls(&fake),
        [[
            "lead",
            "start",
            "--cli",
            "agy",
            "--model",
            "sonnet",
            "--wave",
            "w-1",
            "--role",
            "exception_lead",
            "--minutes",
            "60",
            "--store",
            "/fake/sql-store"
        ]
        .map(str::to_owned)
        .to_vec()]
    );
    // Within its 60 minutes the wave's Lead is not started again.
    let tick = orch.tick_with(&mut fake, t(t0 + 1_800)).unwrap();
    assert!(tick.executions.is_empty());
    // After them, a second start; a failure of it still counts.
    fake.ap_reply = Some((
        false,
        json!({"status": "refused", "code": "herdr_unavailable"}),
    ));
    let tick = orch.tick_with(&mut fake, t(t0 + 4_300)).unwrap();
    assert_eq!(
        rows_of(&tick),
        [lead_row(
            "effect_failed",
            LEAD_START,
            "lead_start_herdr_unavailable"
        )]
    );
    assert_eq!(ap_calls(&fake).len(), 2);
    // Within the holdback after a start, nothing.
    let tick = orch.tick_with(&mut fake, t(t0 + 4_500)).unwrap();
    assert!(tick.executions.is_empty());
    // The third: one question to design_lead, then block_wave; no third Lead.
    fake.push_ok(applied_answer("applied"));
    fake.push_ok(applied_answer("applied"));
    let tick = orch.tick_with(&mut fake, t(t0 + 5_000)).unwrap();
    assert_eq!(
        rows_of(&tick),
        [lead_row("skipped", LEAD_START, "starts_exhausted_asked")]
    );
    assert_eq!(ap_calls(&fake).len(), 2);
    let acts = applied_actions(&fake);
    let names: Vec<&str> = acts.iter().map(|(a, _)| a.as_str()).collect();
    assert_eq!(names, ["ask_question", "block_wave"]);
    assert_eq!(acts[0].1["to"], "design_lead");
    assert_eq!(acts[0].1["wave"]["native_key"], "w-1");
    assert_eq!(acts[0].1["intent"]["native_key"], "i-1");
    assert_eq!(acts[1].1["wave"]["native_key"], "w-1");
    assert!(
        acts[1].1["reason"]
            .as_str()
            .unwrap()
            .starts_with("lead_starts_exhausted")
    );
    // Asked once: a later tick neither asks again nor starts.
    for at in [t0 + 6_000, t0 + 20_000] {
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        assert!(tick.executions.is_empty());
    }
    assert_eq!(applied_actions(&fake).len(), 2);
    assert_eq!(ap_calls(&fake).len(), 2);
    assert!(state_of(dir.path()).lead_cases["w-1|stopped|u-s"].asked);
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_lease_ahead_a_blocked_wave_no_row_or_no_intent_start_nothing() {
    let t0 = 1_796_000_000;
    let approve = json!([{"kind": "approve", "subject": "u-g", "detail": "sha-1"}]);
    // A lease ahead: the row is seen, nothing starts while the lease holds.
    let (_d, orch, mut fake) = lead_setup(
        "lead-lease",
        &json!({"lead_lease_until": "2030-01-01T00:00:00Z"}),
        approve.clone(),
    );
    for at in [t0, t0 + 700, t0 + 5_000] {
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        assert!(tick.executions.is_empty());
    }
    assert!(applied_actions(&fake).is_empty());
    assert!(fake.calls.iter().all(|c| c.program == "ont"));
    // A lease behind is no lease.
    let (_d, orch, mut fake) = lead_setup(
        "lead-lease-past",
        &json!({"lead_lease_until": "2020-01-01T00:00:00Z"}),
        json!([{"kind": "packet_missing", "subject": "u-g", "detail": ""}]),
    );
    orch.tick_with(&mut fake, t(t0)).unwrap();
    let tick = orch.tick_with(&mut fake, t(t0 + 600)).unwrap();
    assert_eq!(
        rows_of(&tick)[0].2.as_deref(),
        Some("exception_lead_started")
    );

    // A blocked wave is not read (the read asks for planned and running waves), and its rows,
    // were any listed, are none.
    let (_d, orch, mut fake) = lead_setup("lead-blocked", &json!({"state": "blocked"}), json!([]));
    fake.searches.insert("wave".to_owned(), Vec::new());
    for at in [t0, t0 + 700] {
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        assert!(tick.executions.is_empty());
    }
    assert!(fake.calls.iter().all(|c| c.args[0] == "search"));

    // No row: nothing.
    let (_d, orch, mut fake) = lead_setup("lead-norow", &json!({}), json!([]));
    for at in [t0, t0 + 700] {
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        assert!(tick.executions.is_empty());
    }
    assert!(applied_actions(&fake).is_empty());

    // A wave that names no intent cannot be taken: skipped, not started.
    let (_d, orch, mut fake) = lead_setup("lead-nointent", &json!({"intent": null}), approve);
    orch.tick_with(&mut fake, t(t0)).unwrap();
    let tick = orch.tick_with(&mut fake, t(t0 + 600)).unwrap();
    assert_eq!(
        rows_of(&tick),
        [lead_row("skipped", LEAD_START, "wave_without_intent")]
    );
    assert!(applied_actions(&fake).is_empty());

    // The rule disabled: no read at all.
    let (_d, orch, mut fake) = lead_setup("lead-off", &json!({}), json!([]));
    orch.upsert_rule(AutomationRule {
        enabled: false,
        ..lead_rule()
    })
    .unwrap();
    let tick = orch.tick_with(&mut fake, t(t0)).unwrap();
    assert!(tick.idle);
    assert!(fake.calls.is_empty());
}

// spec: specs/ap/orchestrate.md#R23
#[test]
fn r23_a_due_question_is_noted_locally_once_per_due_at() {
    let due = |at: &str| json!([{"kind": "question_due", "subject": "q-1", "detail": at}]);
    let (dir, orch, mut fake) = lead_setup("lead-due", &json!({}), due("2026-11-29T00:00:00Z"));
    let t0 = 1_796_000_000;
    let tick = orch.tick_with(&mut fake, t(t0)).unwrap();
    assert_eq!(
        rows_of(&tick),
        [lead_row("fired", "notify:local", "question_due")]
    );
    assert_eq!(tick.executions[0].event_id, "question-due:q-1");
    let lines = |dir: &Path| -> Vec<String> {
        let state = state_of(dir);
        let mut out: Vec<String> = state
            .outbox_pending
            .iter()
            .map(|e| e.text.clone())
            .collect();
        if let Ok(text) = fs::read_to_string(dir.join("outbox.jsonl")) {
            out.extend(
                text.lines()
                    .filter_map(|l| serde_json::from_str::<OutboxEntry>(l).ok().map(|e| e.text)),
            );
        }
        out
    };
    assert_eq!(
        lines(dir.path()),
        ["question_due: q-1 wave=w-1 due_at=2026-11-29T00:00:00Z"]
    );
    // The question is not changed: nothing is applied. The same due_at is not noted again.
    for at in [t0 + 60, t0 + 700] {
        let tick = orch.tick_with(&mut fake, t(at)).unwrap();
        assert!(tick.executions.is_empty());
    }
    assert!(applied_actions(&fake).is_empty());
    assert_eq!(lines(dir.path()).len(), 1);
    // A new due_at is noted once more.
    fake.wave_rows.insert(
        "w-1".to_owned(),
        due("2026-12-01T00:00:00Z").as_array().unwrap().clone(),
    );
    let tick = orch.tick_with(&mut fake, t(t0 + 800)).unwrap();
    assert_eq!(tick.executions.len(), 1);
    assert_eq!(lines(dir.path()).len(), 2);
    assert!(applied_actions(&fake).is_empty());
}

// spec: specs/ap/orchestrate.md#R15
#[test]
fn r15_rule_effect_role_uses_lead_as_root_and_rule_as_non_root() {
    assert_eq!(rule_effect_role_for_euid(0), "lead");
    assert_eq!(rule_effect_role_for_euid(970), "rule");
    assert_eq!(rule_effect_role_for_euid(65_534), "rule");
    let expected = if rustix::process::geteuid().as_raw() == 0 {
        "lead"
    } else {
        "rule"
    };
    assert_eq!(rule_effect_role(), expected);
}

// spec: specs/ap/orchestrate.md#R9
#[test]
fn r9_save_state_atomic_matches_non_root_dir_owner() {
    use std::os::unix::fs::MetadataExt;
    if rustix::process::geteuid().as_raw() != 0 {
        return;
    }
    let dir = TempDir::new("fchown-owner");
    std::os::unix::fs::chown(dir.path(), Some(65_534), Some(65_534)).unwrap();
    let orch = Orchestrator::new(dir.path());
    orch.emit_event(
        &EmitRequest {
            id: Some("ev-owner-1".to_owned()),
            event_kind: "unit_stalled".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({"unit": "u-1"}),
        },
        t(1_795_000_000),
    )
    .unwrap();
    for name in ["state.json", "orchestrate.lock"] {
        let meta = fs::symlink_metadata(dir.path().join(name)).unwrap();
        assert_eq!((meta.uid(), meta.gid()), (65_534, 65_534), "{name}");
        assert_eq!(meta.mode() & 0o777, 0o600, "{name}");
    }
}

#[test]
fn sync_to_store_projects_rules_and_sessions_idempotently() {
    let dir = TempDir::new("sync-store");
    let store_dir = TempDir::new("sync-store-ont");
    let orch = Orchestrator::with_store(dir.path(), store_dir.path());
    orch.upsert_rule(store_rule("rule-a", "unit_stalled", Some("notify:local")))
        .unwrap();
    orch.upsert_rule(deliver_rule()).unwrap();
    let (sess, _created) = orch
        .start_session(
            &StartRequest {
                id: "sess-sync-1".to_owned(),
                unit: None,
                intent: None,
                risk_tier: RiskTier::Medium,
                runtime: "agy".to_owned(),
                model: "gemini-4-neon-high".to_owned(),
                effort: "high".to_owned(),
                account: "a".to_owned(),
                start_running: false,
            },
            t(1_795_000_000),
        )
        .unwrap();
    assert_eq!(sess.id, "sess-sync-1");

    // Pass 1: 2 missing rules + 1 missing session -> 2 upserts + 1 start.
    let mut fake = FakeOnt::default();
    fake.push_refused(json!({"status":"refused","code":"unavailable"}));
    fake.push_ok(json!({"status":"ok","result":{"outcome":"applied"}}));
    fake.push_refused(json!({"status":"refused","code":"unavailable"}));
    fake.push_ok(json!({"status":"ok","result":{"outcome":"applied"}}));
    fake.push_refused(json!({"status":"refused","code":"unavailable"}));
    fake.push_ok(json!({"status":"ok","result":{"outcome":"applied"}}));
    let r1 = orch.sync_to_store_for_euid(&mut fake, 0);
    assert_eq!(r1.rules_synced, 2, "{r1:?}");
    assert_eq!(r1.rules_failed, 0, "{r1:?}");
    assert_eq!(r1.sessions_synced, 1, "{r1:?}");
    assert_eq!(r1.sessions_failed, 0, "{r1:?}");
    let applied = applied_actions(&fake);
    let actions: Vec<String> = applied.iter().map(|(a, _)| a.clone()).collect();
    assert_eq!(
        actions,
        vec![
            "upsert_automation_rule",
            "upsert_automation_rule",
            "start_agent_session"
        ]
    );
    // Least-privilege role `dispatch` is claimed (not `lead`).
    for call in &fake.calls {
        if call.args.first().map(String::as_str) == Some("action") {
            assert_eq!(call.input["role"], "dispatch", "{:?}", call.input);
        }
    }

    // Pass 2: store returns matching objects -> 0 writes!
    let mut fake2 = FakeOnt::default();
    let obs = |fields: Value| {
        json!({"status":"ok","result":{"objects":[{
            "id":{"native_key":"k"},
            "head":"h1",
            "observations":[{"revision":"h1","fields":fields}]
        }]}})
    };
    let val = |v: Value| json!({"kind":"value","value":v});
    let cond = serde_json::to_string(&RuleCondition {
        always: true,
        ..RuleCondition::default()
    })
    .unwrap();
    let mut r_del = obs(json!({
        "event_kind": val(json!("unit_merged")),
        "condition": val(json!(cond)),
        "effect_action": val(json!("deliver:run")),
        "fallback_action": val(json!("notify:local")),
        "enabled": val(json!(true)),
        "mode": val(json!("active")),
        "cooldown_seconds": val(json!(0)),
    }));
    r_del["result"]["objects"][0]["id"]["native_key"] = json!("deliver-run-on-merge");
    let mut r_a = obs(json!({
        "event_kind": val(json!("unit_stalled")),
        "condition": val(json!(cond)),
        "effect_action": val(json!("notify:local")),
        "fallback_action": val(json!("notify:local")),
        "enabled": val(json!(true)),
        "mode": val(json!("active")),
        "cooldown_seconds": val(json!(0)),
    }));
    r_a["result"]["objects"][0]["id"]["native_key"] = json!("rule-a");
    let mut s_ok = obs(json!({
        "state": val(json!("queued")),
        "ledger_seq": val(json!(1)),
    }));
    s_ok["result"]["objects"][0]["id"]["native_key"] = json!("sess-sync-1");
    fake2.push_ok(r_del);
    fake2.push_ok(r_a);
    fake2.push_ok(s_ok);
    let r2 = orch.sync_to_store_for_euid(&mut fake2, 0);
    assert_eq!(r2.rules_synced, 0, "{r2:?}");
    assert_eq!(r2.rules_unchanged, 2, "{r2:?}");
    assert_eq!(r2.sessions_synced, 0, "{r2:?}");
    assert_eq!(r2.sessions_unchanged, 1, "{r2:?}");
    assert!(applied_actions(&fake2).is_empty());

    // Non-root uid:970 (`ap-rule`) skips cleanly without touching the store.
    let mut fake_nr = FakeOnt::default();
    let r_nr = orch.sync_to_store_for_euid(&mut fake_nr, 970);
    assert_eq!(r_nr.skipped.as_deref(), Some("role_lacks_grants"));
    assert!(fake_nr.calls.is_empty());

    // Store unavailable -> gracefully skipped.
    let missing_orch = Orchestrator::with_store(dir.path(), dir.path().join("no-such-store"));
    let r3 = missing_orch.sync_to_store_for_euid(&mut fake2, 0);
    assert_eq!(r3.skipped.as_deref(), Some("store_unavailable"));
}

#[test]
fn sync_to_store_clears_signal_kind_and_gives_rule_revert_fresh_request_id() {
    let dir = TempDir::new("sync-store-tx");
    let store_dir = TempDir::new("sync-store-tx-ont");
    let orch = Orchestrator::with_store(dir.path(), store_dir.path());
    orch.upsert_rule(store_rule("rule-toggle", "unit_stalled", None))
        .unwrap();
    orch.start_session(
        &StartRequest {
            id: "sess-sig-1".to_owned(),
            unit: None,
            intent: None,
            risk_tier: RiskTier::Low,
            runtime: "claude".to_owned(),
            model: "opus".to_owned(),
            effort: "high".to_owned(),
            account: "a".to_owned(),
            start_running: true,
        },
        t(1_795_000_000),
    )
    .unwrap();
    let cond = serde_json::to_string(&RuleCondition {
        always: true,
        ..RuleCondition::default()
    })
    .unwrap();
    let obs = |key: &str, head: &str, fields: Value| {
        json!({"status":"ok","result":{"objects":[{
            "id":{"native_key":key},
            "head":head,
            "observations":[{"revision":head,"fields":fields}]
        }]}})
    };
    let val = |v: Value| json!({"kind":"value","value":v});

    // Rule revert (enabled true at head h1 vs h3) produces distinct request_ids;
    // session transitioning WaitingSignal -> Running clears stale `signal_kind` by sending "".
    let mut rids = Vec::new();
    for (rule_head, sess_head) in [("h1", "s1"), ("h3", "s2")] {
        let mut fake = FakeOnt::default();
        fake.push_ok(obs(
            "rule-toggle",
            rule_head,
            json!({
                "event_kind": val(json!("unit_stalled")),
                "condition": val(json!(cond)),
                "effect_action": val(json!("notify:local")),
                "enabled": val(json!(false)),
                "cooldown_seconds": val(json!(0)),
            }),
        ));
        fake.push_ok(json!({"status":"ok","result":{"outcome":"applied"}}));
        fake.push_ok(obs(
            "sess-sig-1",
            sess_head,
            json!({
                "state": val(json!("waiting_signal")),
                "signal_kind": val(json!("approval")),
                "ledger_seq": val(json!(2)),
            }),
        ));
        fake.push_ok(json!({"status":"ok","result":{"outcome":"applied"}}));
        let rep = orch.sync_to_store_for_euid(&mut fake, 0);
        assert_eq!(rep.rules_synced, 1, "{rep:?}");
        assert_eq!(rep.sessions_synced, 1, "{rep:?}");
        let apply_calls: Vec<&RecordedCall> = fake
            .calls
            .iter()
            .filter(|c| c.args.first().map(String::as_str) == Some("action"))
            .collect();
        assert_eq!(apply_calls.len(), 2);
        rids.push(
            apply_calls[0].input["request_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
        assert_eq!(
            apply_calls[1].input["action_type"],
            "transition_agent_session"
        );
        assert_eq!(apply_calls[1].input["parameters"]["signal_kind"], "");
    }
    assert_ne!(
        rids[0], rids[1],
        "head revision must be hashed into rule rid"
    );
}

#[test]
fn w15_deliver_coalesce_default_180_pending_zero_retry_burn_and_burst_tip() {
    let t0 = 1_796_300_000;
    let dir = TempDir::new("w15-coalesce-default");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    let state0 = orch.load_state().unwrap();
    assert_eq!(ap::orchestrate::effective_coalesce_seconds(&state0), 180);
    assert_eq!(ap::apollo_solver::DEFAULT_DELIVER_COALESCE_SECONDS, 180);

    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.merged_sha("u-m1", TEST_SHA_B);
    // Tick 1 at t0: arms first_uninstalled_merge_at = t0, stays Pending, 0 starts, 0 retry burn.
    orch.tick_with(&mut h, t(t0)).unwrap();
    assert_eq!(h.starts(), 0);
    let s1 = orch.load_state().unwrap();
    assert_eq!(s1.first_uninstalled_merge_at, Some(t0));
    assert!(
        s1.effect_attempts.is_empty(),
        "Pending must not burn retries"
    );

    // Tick 2 at t0 + 179 (within 180s window) with second merge M2: deadline MUST NOT slide.
    h.merged_sha("u-m2", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0 + 179)).unwrap();
    assert_eq!(h.starts(), 0);
    let s2 = orch.load_state().unwrap();
    assert_eq!(s2.first_uninstalled_merge_at, Some(t0));
    assert!(s2.effect_attempts.is_empty());

    // Tick 3 at t0 + 180: window elapsed -> dispatches and coalesces u-m2 (1 start total).
    let tick3 = orch.tick_with(&mut h, t(t0 + 180)).unwrap();
    assert_eq!(h.starts(), 1);
    assert_eq!(
        statuses(&tick3),
        [st("fired", "requested"), st("fired", "coalesced")]
    );
    let s3 = orch.load_state().unwrap();
    assert_eq!(s3.first_uninstalled_merge_at, None);
}

#[test]
fn w15_n1_coalesce_without_sha_clears_stale_again_merged_commit() {
    let t0 = 1_796_310_000;
    let dir = TempDir::new("w15-n1");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.invocation_id = Some("11111111111111111111111111111111");
    h.merged_sha("u-1", TEST_SHA_B);
    orch.tick_with(&mut h, t(t0)).unwrap();

    // Coalesce event with valid 40-hex SHA sets again_merged_commit.
    h.active = "activating";
    h.merged_sha("u-2", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0 + 5)).unwrap();
    assert_eq!(
        orch.status()
            .unwrap()
            .deliver_run
            .unwrap()
            .again_merged_commit
            .as_deref(),
        Some(TEST_SHA_C)
    );

    // Coalesce newer event WITHOUT a valid 40-hex SHA -> N-1 unconditionally clears to None.
    h.merged_sha("u-3", "not-a-sha");
    orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(
        orch.status()
            .unwrap()
            .deliver_run
            .unwrap()
            .again_merged_commit,
        None
    );
}

#[test]
fn w15_n3_f5_non_hex_merged_commit_and_f2_ceiling() {
    let t0 = 1_796_320_000;
    const ID_R: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    // F5: non-40-hex merged_commit skips tip recheck -> closes delivered in 1 start.
    let dir = TempDir::new("w15-n3-f5");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.merged_sha("u-short-sha", "deadbeef");
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_C}),
        )),
        0,
        Some("22222222222222222222222222222222"),
    );
    let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(statuses(&tick), [st("delivered", "installed")]);
    assert_eq!(h.starts(), 1);

    // F2 ceiling: once tip_rechecked == true and grace expired, !advanced foreign non-Success
    // closes as bare `no_record` instead of looping.
    let dir = TempDir::new("w15-n3-f2-ceil");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.active = "activating";
    h.invocation_id = Some(ID_R);
    h.merged_sha("u-f2", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    h.ended_id(
        Some(deliver_record(
            1,
            "refused",
            Some("busy"),
            json!({"by": "lead:other"}),
        )),
        2,
        Some(ID_R),
    );
    let tick1 = orch.tick_with(&mut h, t(t0 + 350)).unwrap();
    assert_eq!(statuses(&tick1), [st("deliver_requested", "recheck")]);
    assert!(orch.status().unwrap().deliver_run.unwrap().tip_rechecked);
    assert_eq!(h.starts(), 2);
    // Second foreign !advanced non-Success past grace after tip_rechecked -> bare no_record!
    h.ended_id(
        Some(deliver_record(
            2,
            "refused",
            Some("busy"),
            json!({"by": "lead:other2"}),
        )),
        2,
        Some(ID_R),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    let tick2 = orch.tick_with(&mut h, t(t0 + 700)).unwrap();
    assert!(
        statuses(&tick2)
            .iter()
            .any(|(s, r)| s == "effect_failed" && r.as_deref() == Some("no_record")),
        "expected bare no_record, got {:?}",
        statuses(&tick2)
    );
    assert_eq!(h.starts(), 2);
}

#[test]
fn w15_sf_r2_5_terminal_failure_preserves_first_uninstalled_merge_at() {
    let t0 = 1_796_330_000;
    let dir = TempDir::new("w15-term-drift");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();
    let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h.merged_sha("u-fail", TEST_SHA_C);
    orch.tick_with(&mut h, t(t0)).unwrap();
    assert_eq!(orch.load_state().unwrap().first_uninstalled_merge_at, None);
    // Deliver fails terminally with old tip B != C.
    h.ended_id(
        Some(deliver_record(
            1,
            "failed",
            Some("build_error"),
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_B}),
        )),
        1,
        Some("22222222222222222222222222222222"),
    );
    h.store = vec![(true, applied_answer("applied"))].into();
    orch.tick_with(&mut h, t(t0 + 20)).unwrap();
    assert!(
        orch.load_state()
            .unwrap()
            .first_uninstalled_merge_at
            .is_some(),
        "terminal failure with installed_tip != target_tip must re-arm drift timestamp"
    );

    // SF-R2-5 (Opus PR review): terminal build_error that already fetched target_tip (tip == C)
    // must STILL re-arm drift timestamp!
    let dir2 = TempDir::new("w15-term-drift-same-tip");
    let orch2 = Orchestrator::with_store(dir2.path(), "/fake/sql-store");
    orch2.upsert_rule(deliver_rule()).unwrap();
    orch2.set_deliver_coalesce(Some(0)).unwrap();
    let mut h2 = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h2.merged_sha("u-fail-same-tip", TEST_SHA_C);
    orch2.tick_with(&mut h2, t(t0)).unwrap();
    h2.ended_id(
        Some(deliver_record(
            1,
            "failed",
            Some("build_error"),
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_C}),
        )),
        1,
        Some("22222222222222222222222222222222"),
    );
    h2.store = vec![(true, applied_answer("applied"))].into();
    orch2.tick_with(&mut h2, t(t0 + 20)).unwrap();
    assert!(
        orch2
            .load_state()
            .unwrap()
            .first_uninstalled_merge_at
            .is_some(),
        "terminal failure with fetched tip == target_tip must still re-arm drift timestamp"
    );

    // Negative check: Success with non-40-hex merged_commit must NOT re-arm drift timestamp.
    let dir3 = TempDir::new("w15-ok-non-sha");
    let orch3 = Orchestrator::with_store(dir3.path(), "/fake/sql-store");
    orch3.upsert_rule(deliver_rule()).unwrap();
    orch3.set_deliver_coalesce(Some(0)).unwrap();
    let mut h3 = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
    h3.merged_sha("u-ok-short", "deadbeef");
    orch3.tick_with(&mut h3, t(t0)).unwrap();
    h3.ended_id(
        Some(deliver_record(
            1,
            "installed",
            None,
            json!({"by": "timer:22222222222222222222222222222222", "tip": TEST_SHA_C}),
        )),
        0,
        Some("22222222222222222222222222222222"),
    );
    orch3.tick_with(&mut h3, t(t0 + 20)).unwrap();
    assert_eq!(
        orch3.load_state().unwrap().first_uninstalled_merge_at,
        None,
        "successful delivery must not re-arm drift timestamp"
    );
}

#[test]
fn w15_set_deliver_coalesce_validation_flock_and_interleave() {
    let dir = TempDir::new("w15-set-coalesce");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    let v0 = orch.set_deliver_coalesce(Some(0)).unwrap();
    assert_eq!(v0["deliver_coalesce_seconds"], 0);
    assert_eq!(v0["override"], 0);

    let v300 = orch.set_deliver_coalesce(Some(300)).unwrap();
    assert_eq!(v300["deliver_coalesce_seconds"], 300);
    assert_eq!(v300["override"], 300);

    let vdef = orch.set_deliver_coalesce(None).unwrap();
    assert_eq!(vdef["deliver_coalesce_seconds"], 180);
    assert!(vdef["override"].is_null());

    // Reject out-of-range value (> 3600).
    let err = orch.set_deliver_coalesce(Some(3601)).unwrap_err();
    assert_eq!(err.code, "usage");

    // Verify flock serialization: concurrent set_deliver_coalesce + tick preserve both fields.
    let orch_a = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    let orch_b = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch_a.upsert_rule(deliver_rule()).unwrap();
    let t_a = std::thread::spawn(move || {
        for s in [60u64, 120, 240, 180] {
            orch_a.set_deliver_coalesce(Some(s)).unwrap();
        }
    });
    let t_b = std::thread::spawn(move || {
        let mut h = DeliverHost::new(Some(deliver_record(0, "current", None, json!({}))));
        for i in 0..4 {
            let _ = orch_b.tick_with(&mut h, t(1_796_340_000 + i));
        }
    });
    t_a.join().unwrap();
    t_b.join().unwrap();
    let final_state = orch.load_state().unwrap();
    assert_eq!(final_state.deliver_coalesce_seconds, Some(180));
    assert!(final_state.rules.contains_key("deliver-run-on-merge"));
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn mf04_deliver_ci_wait_persists_coalesces_and_promotes_across_all_three_sites() {
    let t0 = 1_796_400_000;
    let passed_run = |id: u64| json!([{"id": id, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}]);
    let pending_run = |id: u64| json!([{"id": id, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]);
    let cancelled_run = |id: u64| json!([{"id": id, "name": "rust", "status": "completed", "conclusion": "cancelled", "app": {"id": 15368}}]);

    // --- Site 1: deliver_run_effect + restart persistence + mid-wait merge coalescing ---
    let dir = TempDir::new("mf04-site1-coalesce");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();

    let mut h =
        DeliverHost::new(Some(deliver_record(0, "current", None, json!({})))).with_ci_gate();
    h.merged_sha("u-1", TEST_SHA_B);
    h.ci_runs(TEST_SHA_B, pending_run(10));

    // Tick 1: CI is pending -> persists deliver_ci_wait, 0 starts.
    let tick1 = orch.tick_with(&mut h, t(t0)).unwrap();
    assert!(tick1.executions.is_empty());
    assert_eq!(h.starts(), 0);
    // Simulate restart by creating a new Orchestrator instance over the same state_dir.
    let orch_restarted = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    let st1 = orch_restarted.load_state().unwrap();
    let w1 = st1.deliver_ci_wait.expect("deliver_ci_wait must persist");
    assert_eq!(w1.rule, "deliver-run-on-merge");
    assert_eq!(w1.event, "level:merge:m-u-1");
    assert_eq!(w1.target_commit, TEST_SHA_B);
    assert_eq!(w1.started_at, t0);
    assert!(w1.coalesced.is_empty());
    assert!(!w1.from_again);
    assert!(orch_restarted.status().unwrap().deliver_ci_wait.is_some());

    // Tick 2 at t0 + 30: new merge u-2 arrives while deliver_ci_wait is Some (cancelled -> pending).
    // Coalesces u-2: updates target_commit, appends coalesced, resets started_at, re-evaluates CI.
    h.merged_sha("u-2", TEST_SHA_C);
    h.ci_runs(TEST_SHA_C, cancelled_run(11));
    orch_restarted.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert_eq!(h.starts(), 0);
    let w2 = orch_restarted
        .load_state()
        .unwrap()
        .deliver_ci_wait
        .unwrap();
    assert_eq!(w2.event, "level:merge:m-u-1");
    assert_eq!(w2.coalesced, vec!["level:merge:m-u-2"]);
    assert_eq!(w2.target_commit, TEST_SHA_C);
    assert_eq!(w2.started_at, t0 + 30);

    // Tick 3 at t0 + 60: CI passes for TEST_SHA_C -> poll_deliver_ci_wait promotes to deliver_run!
    h.ci_runs(TEST_SHA_C, passed_run(12));
    let tick3 = orch_restarted.tick_with(&mut h, t(t0 + 60)).unwrap();
    assert_eq!(h.starts(), 1);
    assert_eq!(statuses(&tick3), [st("fired", "requested")]);
    let st3 = orch_restarted.load_state().unwrap();
    assert!(st3.deliver_ci_wait.is_none());
    let pending = st3.deliver_run.expect("promoted to deliver_run");
    assert_eq!(pending.event, "level:merge:m-u-1");
    assert_eq!(pending.coalesced, vec!["level:merge:m-u-2"]);
    assert_eq!(pending.merged_commit.as_deref(), Some(TEST_SHA_C));
    assert!(
        !pending.again,
        "promoted events must not re-coalesce into themselves"
    );

    // --- Site 2: deliver_conclude `again` populates deliver_ci_wait (from_again: true) ---
    h.active = "activating";
    h.merged_sha("u-3", TEST_SHA_D);
    h.ci_runs(TEST_SHA_D, pending_run(20));
    let tick4 = orch_restarted.tick_with(&mut h, t(t0 + 70)).unwrap();
    assert_eq!(statuses(&tick4), [st("fired", "coalesced")]);
    assert_eq!(h.starts(), 1);

    // First delivery concludes installed (matching TEST_SHA_C) -> `again` enters deliver_ci_wait
    // because TEST_SHA_D CI is still pending (0 new starts!).
    h.ended(
        deliver_record(2, "installed", None, json!({"tip": TEST_SHA_C})),
        0,
    );
    let tick5 = orch_restarted.tick_with(&mut h, t(t0 + 80)).unwrap();
    assert_eq!(statuses(&tick5), [st("delivered", "installed")]);
    assert_eq!(
        h.starts(),
        1,
        "again must wait on CI before calling deliver_request"
    );
    let st5 = orch_restarted.load_state().unwrap();
    assert!(st5.deliver_run.is_none());
    let wa = st5
        .deliver_ci_wait
        .expect("again must populate deliver_ci_wait");
    assert!(wa.from_again);
    assert_eq!(wa.event, "level:merge:m-u-3");
    assert_eq!(wa.target_commit, TEST_SHA_D);

    // CI passes for TEST_SHA_D -> poll_deliver_ci_wait promotes `again`!
    h.ci_runs(TEST_SHA_D, passed_run(21));
    let tick6 = orch_restarted.tick_with(&mut h, t(t0 + 90)).unwrap();
    assert_eq!(statuses(&tick6), [st("deliver_requested", "again")]);
    assert_eq!(h.starts(), 2);
    assert!(
        orch_restarted
            .load_state()
            .unwrap()
            .deliver_ci_wait
            .is_none()
    );

    // --- Site 3: poll_deliver_run `tip_rechecked` gates recheck on evaluate_ci_gate ---
    let dir3 = TempDir::new("mf04-site3-recheck");
    let orch3 = Orchestrator::with_store(dir3.path(), "/fake/sql-store");
    orch3.upsert_rule(deliver_rule()).unwrap();
    orch3.set_deliver_coalesce(Some(0)).unwrap();
    let mut h3 =
        DeliverHost::new(Some(deliver_record(0, "current", None, json!({})))).with_ci_gate();
    h3.merged_sha("u-rec", TEST_SHA_C);
    h3.ci_runs(TEST_SHA_C, passed_run(30));
    orch3.tick_with(&mut h3, t(t0)).unwrap();
    assert_eq!(h3.starts(), 1);
    // Delivery finished with an older tip (TEST_SHA_B != TEST_SHA_C), triggering `tip_rechecked`,
    // while newer check run 31 on TEST_SHA_C is in_progress -> parks in deliver_ci_wait!
    h3.ci_runs(TEST_SHA_C, pending_run(31));
    h3.ended(
        deliver_record(1, "installed", None, json!({"tip": TEST_SHA_B})),
        0,
    );
    let tick_r1 = orch3.tick_with(&mut h3, t(t0 + 20)).unwrap();
    assert!(tick_r1.executions.is_empty());
    assert_eq!(
        h3.starts(),
        1,
        "tip_rechecked must not start while CI pending"
    );
    let w_rec = orch3
        .load_state()
        .unwrap()
        .deliver_ci_wait
        .expect("recheck parked in deliver_ci_wait");
    assert_eq!(w_rec.target_commit, TEST_SHA_C);

    // CI turns green -> promotes as a recheck preserving tip_rechecked = true!
    h3.ci_runs(TEST_SHA_C, passed_run(32));
    let tick_r2 = orch3.tick_with(&mut h3, t(t0 + 40)).unwrap();
    assert_eq!(statuses(&tick_r2), [st("deliver_requested", "recheck")]);
    assert_eq!(h3.starts(), 2);
    assert!(
        orch3
            .load_state()
            .unwrap()
            .deliver_run
            .as_ref()
            .unwrap()
            .tip_rechecked,
        "promoted recheck must preserve tip_rechecked = true"
    );

    // Second mismatched delivery closes cleanly without exceeding the 1-recheck budget!
    h3.ended(
        deliver_record(2, "installed", None, json!({"tip": TEST_SHA_B})),
        0,
    );
    let tick_r3 = orch3.tick_with(&mut h3, t(t0 + 60)).unwrap();
    assert_eq!(statuses(&tick_r3), [st("delivered", "installed")]);
    assert_eq!(
        h3.starts(),
        2,
        "second mismatched delivery must not trigger another recheck"
    );
    assert!(orch3.load_state().unwrap().deliver_run.is_none());
    assert!(orch3.load_state().unwrap().deliver_ci_wait.is_none());
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn mf04_repair_mid_wait_new_merge_blocks_promotion_when_prior_commit_turns_green() {
    let t0 = 1_796_420_000;
    let passed_run = |id: u64| json!([{"id": id, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}]);
    let pending_run = |id: u64| json!([{"id": id, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]);

    let dir = TempDir::new("mf04-repair-mid-wait-coalesce");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();

    let mut h =
        DeliverHost::new(Some(deliver_record(0, "current", None, json!({})))).with_ci_gate();
    h.merged_sha("u-a", TEST_SHA_B);
    h.ci_runs(TEST_SHA_B, pending_run(100));

    // Tick 1: commit A has pending CI -> parks in deliver_ci_wait.
    orch.tick_with(&mut h, t(t0)).unwrap();
    assert_eq!(h.starts(), 0);
    assert_eq!(
        orch.load_state()
            .unwrap()
            .deliver_ci_wait
            .unwrap()
            .target_commit,
        TEST_SHA_B
    );

    // Tick 2: commit A turns GREEN, while commit B arrives with PENDING CI on the same tick!
    // Promotion MUST NOT start for A before B is coalesced and evaluated.
    h.ci_runs(TEST_SHA_B, passed_run(101));
    h.merged_sha("u-b", TEST_SHA_C);
    h.ci_runs(TEST_SHA_C, pending_run(102));
    let tick2 = orch.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert!(tick2.executions.is_empty());
    assert_eq!(
        h.starts(),
        0,
        "new merge B with pending CI must block promotion even though A turned green"
    );
    let w2 = orch.load_state().unwrap().deliver_ci_wait.unwrap();
    assert_eq!(w2.event, "level:merge:m-u-a");
    assert_eq!(w2.coalesced, vec!["level:merge:m-u-b"]);
    assert_eq!(w2.target_commit, TEST_SHA_C);
    assert_eq!(w2.started_at, t0 + 30);

    // Tick 3: commit B turns GREEN, while commit C ALSO arrives in the same tick with PENDING CI!
    h.ci_runs(TEST_SHA_C, passed_run(103));
    h.merged_sha("u-c", TEST_SHA_D);
    h.ci_runs(TEST_SHA_D, pending_run(104));
    let tick3 = orch.tick_with(&mut h, t(t0 + 60)).unwrap();
    assert!(tick3.executions.is_empty());
    assert_eq!(h.starts(), 0, "commit C pending CI must block promotion");
    let w3 = orch.load_state().unwrap().deliver_ci_wait.unwrap();
    assert_eq!(w3.coalesced, vec!["level:merge:m-u-b", "level:merge:m-u-c"]);
    assert_eq!(w3.target_commit, TEST_SHA_D);
    assert_eq!(w3.started_at, t0 + 60);

    // Tick 4: commit C turns GREEN with no newer merges -> promotes with fired/requested!
    h.ci_runs(TEST_SHA_D, passed_run(105));
    let tick4 = orch.tick_with(&mut h, t(t0 + 90)).unwrap();
    assert_eq!(h.starts(), 1);
    assert_eq!(statuses(&tick4), [st("fired", "requested")]);
    let st4 = orch.load_state().unwrap();
    assert!(st4.deliver_ci_wait.is_none());
    let pending = st4.deliver_run.unwrap();
    assert_eq!(pending.event, "level:merge:m-u-a");
    assert_eq!(
        pending.coalesced,
        vec!["level:merge:m-u-b", "level:merge:m-u-c"]
    );
    assert_eq!(pending.merged_commit.as_deref(), Some(TEST_SHA_D));
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn mf04_repair_parked_recheck_preserves_pass_and_retries_budget() {
    let t0 = 1_796_430_000;
    let passed_run = |id: u64| json!([{"id": id, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}]);
    let pending_run = |id: u64| json!([{"id": id, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]);

    let dir = TempDir::new("mf04-repair-recheck-budget");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap(); // max_retries = 2
    orch.set_deliver_coalesce(Some(0)).unwrap();

    let mut h =
        DeliverHost::new(Some(deliver_record(0, "current", None, json!({})))).with_ci_gate();
    h.merged_sha("u-bgt", TEST_SHA_C);
    h.ci_runs(TEST_SHA_C, passed_run(200));

    // Initial delivery starts (pass=1, retries=0).
    orch.tick_with(&mut h, t(t0)).unwrap();
    assert_eq!(h.starts(), 1);

    // Pass 1 installs engine only -> triggers pass 2 (`second_pass`, pass=2, retries=0).
    h.ended(
        deliver_record(
            1,
            "installed",
            None,
            json!({"target": "/usr/local/bin/ont", "tip": TEST_SHA_C}),
        ),
        0,
    );
    let tick_p2 = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
    assert_eq!(
        statuses(&tick_p2),
        [
            st("delivered", "installed_engine"),
            st("deliver_requested", "second_pass"),
        ]
    );
    assert_eq!(h.starts(), 2);

    // Spend both transient retries on pass 2 (retries reaches max_retries=2).
    for (idx, at) in [(2, t0 + 20), (3, t0 + 40)] {
        h.ended(deliver_record(idx, "refused", Some("busy"), json!({})), 2);
        orch.tick_with(&mut h, t(at)).unwrap();
        orch.tick_with(&mut h, t(at + 10)).unwrap();
    }
    let st_pre = orch.load_state().unwrap();
    let dr_pre = st_pre.deliver_run.as_ref().unwrap();
    assert_eq!(dr_pre.pass, 2);
    assert_eq!(dr_pre.retries, 2);
    assert!(!dr_pre.tip_rechecked);
    let starts_before_recheck = h.starts();

    // Now delivery finishes with an old tip while CI for TEST_SHA_C is pending -> parks recheck!
    h.ci_runs(TEST_SHA_C, pending_run(201));
    h.ended(
        deliver_record(4, "installed", None, json!({"tip": TEST_SHA_B})),
        0,
    );
    orch.tick_with(&mut h, t(t0 + 70)).unwrap();
    assert_eq!(h.starts(), starts_before_recheck);
    let w = orch.load_state().unwrap().deliver_ci_wait.unwrap();
    assert!(w.tip_rechecked);
    assert_eq!(w.pass, 2);
    assert_eq!(w.retries, 2);

    // Restart and turn CI green -> promotes preserving tip_rechecked=true, pass=2, retries=2!
    let orch2 = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    h.ci_runs(TEST_SHA_C, passed_run(202));
    let tick_prom = orch2.tick_with(&mut h, t(t0 + 90)).unwrap();
    assert_eq!(statuses(&tick_prom), [st("deliver_requested", "recheck")]);
    assert_eq!(h.starts(), starts_before_recheck + 1);
    let dr_post = orch2.load_state().unwrap().deliver_run.unwrap();
    assert!(dr_post.tip_rechecked);
    assert_eq!(dr_post.pass, 2);
    assert_eq!(dr_post.retries, 2);

    // Another transient `busy` end MUST NOT retry (budget exhausted -> skipped/left_to_timer:busy)!
    h.ended(deliver_record(5, "refused", Some("busy"), json!({})), 2);
    let tick_end = orch2.tick_with(&mut h, t(t0 + 110)).unwrap();
    assert_eq!(statuses(&tick_end), [st("skipped", "left_to_timer:busy")]);
    assert_eq!(h.starts(), starts_before_recheck + 1);
    assert!(orch2.load_state().unwrap().deliver_run.is_none());
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn mf04a_poll_deliver_ci_wait_honors_rule_disabled_paused_muted_missing_and_bypass_rules() {
    let t0 = 1_796_410_000;
    let pending_run = json!([{"id": 1, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]);
    let passed_run = json!([{"id": 2, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}]);

    // 1. Test missing / disabled / paused / muted rule clears deliver_ci_wait with skipped/rule_disabled
    //    even on an otherwise idle tick and with CI already green, with 0 deliver_request calls.
    for mode in ["disabled", "paused", "muted", "missing"] {
        let dir = TempDir::new(&format!("mf04a-{mode}"));
        let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
        orch.upsert_rule(deliver_rule()).unwrap();
        orch.set_deliver_coalesce(Some(0)).unwrap();
        let mut h =
            DeliverHost::new(Some(deliver_record(0, "current", None, json!({})))).with_ci_gate();
        h.merged_sha("u-1", TEST_SHA_B);
        h.ci_runs(TEST_SHA_B, pending_run.clone());
        orch.tick_with(&mut h, t(t0)).unwrap();
        assert!(orch.load_state().unwrap().deliver_ci_wait.is_some());
        assert_eq!(h.starts(), 0);

        // Now turn CI green, and deactivate the rule!
        h.ci_runs(TEST_SHA_B, passed_run.clone());
        let mut st = orch.load_state().unwrap();
        match mode {
            "disabled" => {
                st.rules.get_mut("deliver-run-on-merge").unwrap().enabled = false;
            }
            "paused" => {
                st.rule_modes.insert(
                    "deliver-run-on-merge".into(),
                    ap::orchestrate::RuleMode::Paused,
                );
            }
            "muted" => {
                st.rule_modes.insert(
                    "deliver-run-on-merge".into(),
                    ap::orchestrate::RuleMode::Muted,
                );
            }
            "missing" => {
                st.rules.remove("deliver-run-on-merge");
            }
            _ => unreachable!(),
        }
        fs::write(
            dir.path().join("state.json"),
            serde_json::to_vec_pretty(&st).unwrap(),
        )
        .unwrap();

        let gh_before = h.gh_calls();
        let tick = orch.tick_with(&mut h, t(t0 + 10)).unwrap();
        assert_eq!(h.starts(), 0, "{mode}: must NOT call deliver_request");
        assert_eq!(
            h.gh_calls(),
            gh_before,
            "{mode}: inactive rule must not even poll gh"
        );
        assert!(
            tick.executions
                .iter()
                .any(|e| e.status == "skipped" && e.reason.as_deref() == Some("rule_disabled")),
            "{mode}: expected skipped/rule_disabled, got {:?}",
            tick.executions
        );
        assert!(
            orch.load_state().unwrap().deliver_ci_wait.is_none(),
            "{mode}: deliver_ci_wait must be cleared and persisted"
        );
    }
}

// spec: specs/ap/orchestrate.md#R22
#[test]
fn mf04_repair_mid_wait_over_tick_limit_coalesces_before_promotion() {
    let t0 = 1_796_440_000;
    let sha_for = |n: usize| format!("{n:040x}");
    let passed_run = |id: u64| json!([{"id": id, "name": "rust", "status": "completed", "conclusion": "success", "app": {"id": 15368}}]);
    let pending_run = |id: u64| json!([{"id": id, "name": "rust", "status": "in_progress", "conclusion": null, "app": {"id": 15368}}]);

    // 1. Exact 16 + 1 regression: Tick 1 parks a delivery with 16 pending merges; Tick 2 adds a
    //    17th merge with pending CI while merge 16 turns green -> 0 starts, merge 17 coalesced.
    let dir = TempDir::new("mf04-repair-16-plus-1");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(deliver_rule()).unwrap();
    orch.set_deliver_coalesce(Some(0)).unwrap();

    let mut h =
        DeliverHost::new(Some(deliver_record(0, "current", None, json!({})))).with_ci_gate();
    for i in 1..=16 {
        let sha = sha_for(i);
        h.merged_sha(&format!("u-{i:02}"), &sha);
        h.ci_runs(&sha, pending_run(i as u64));
    }

    let tick1 = orch.tick_with(&mut h, t(t0)).unwrap();
    assert!(tick1.executions.is_empty());
    assert_eq!(h.starts(), 0);
    let w1 = orch.load_state().unwrap().deliver_ci_wait.unwrap();
    assert_eq!(w1.event, "level:merge:m-u-01");
    assert_eq!(w1.coalesced.len(), 15);
    assert_eq!(w1.target_commit, sha_for(16));

    // Tick 2: merge 16 turns GREEN while merge 17 arrives with PENDING CI.
    h.ci_runs(&sha_for(16), passed_run(116));
    let sha17 = sha_for(17);
    h.merged_sha("u-17", &sha17);
    h.ci_runs(&sha17, pending_run(117));
    let tick2 = orch.tick_with(&mut h, t(t0 + 30)).unwrap();
    assert!(tick2.executions.is_empty());
    assert_eq!(
        h.starts(),
        0,
        "already-tracked 16 merges must not consume tick slots and allow stale promotion"
    );
    let w2 = orch.load_state().unwrap().deliver_ci_wait.unwrap();
    assert_eq!(w2.event, "level:merge:m-u-01");
    assert_eq!(w2.coalesced.len(), 16);
    assert_eq!(
        w2.coalesced.last().map(String::as_str),
        Some("level:merge:m-u-17")
    );
    assert_eq!(w2.target_commit, sha17);
    assert_eq!(w2.started_at, t0 + 30);

    // Tick 3: merge 17 turns GREEN -> promotes cleanly with all 17 merges tracked.
    h.ci_runs(&sha17, passed_run(217));
    let tick3 = orch.tick_with(&mut h, t(t0 + 60)).unwrap();
    assert_eq!(h.starts(), 1);
    assert_eq!(statuses(&tick3), [st("fired", "requested")]);
    let st3 = orch.load_state().unwrap();
    assert!(st3.deliver_ci_wait.is_none());
    let pending = st3.deliver_run.unwrap();
    assert_eq!(pending.event, "level:merge:m-u-01");
    assert_eq!(pending.coalesced.len(), 16);
    assert_eq!(pending.merged_commit.as_deref(), Some(sha17.as_str()));

    // 2. Single-tick burst > 16 merges: merge 1 pending, merges 2..=17 green, merge 18 pending ->
    //    overflow coalescing folds merges 17..=18 before poll_deliver_ci_wait evaluates CI!
    let dir2 = TempDir::new("mf04-repair-burst-18");
    let orch2 = Orchestrator::with_store(dir2.path(), "/fake/sql-store");
    orch2.upsert_rule(deliver_rule()).unwrap();
    orch2.set_deliver_coalesce(Some(0)).unwrap();

    let mut h2 =
        DeliverHost::new(Some(deliver_record(0, "current", None, json!({})))).with_ci_gate();
    for i in 1..=18 {
        let sha = sha_for(100 + i);
        h2.merged_sha(&format!("b-{i:02}"), &sha);
        if i == 1 || i == 18 {
            h2.ci_runs(&sha, pending_run(300 + i as u64));
        } else {
            h2.ci_runs(&sha, passed_run(300 + i as u64));
        }
    }
    let burst1 = orch2.tick_with(&mut h2, t(t0)).unwrap();
    assert!(burst1.executions.is_empty());
    assert_eq!(
        h2.starts(),
        0,
        "single-tick burst > 16 must coalesce merge 18 before polling CI"
    );
    let wb = orch2.load_state().unwrap().deliver_ci_wait.unwrap();
    assert_eq!(wb.event, "level:merge:m-b-01");
    assert_eq!(wb.coalesced.len(), 17);
    assert_eq!(wb.target_commit, sha_for(118));

    h2.ci_runs(&sha_for(118), passed_run(418));
    let burst2 = orch2.tick_with(&mut h2, t(t0 + 30)).unwrap();
    assert_eq!(h2.starts(), 1);
    assert_eq!(statuses(&burst2), [st("fired", "requested")]);
    assert_eq!(
        orch2
            .load_state()
            .unwrap()
            .deliver_run
            .unwrap()
            .merged_commit
            .as_deref(),
        Some(sha_for(118).as_str())
    );
}
