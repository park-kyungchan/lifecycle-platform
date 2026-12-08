//! Integration and unit tests for the durable event orchestrator (`ap orchestrate`,
//! `specs/ap/orchestrate.md` R1 to R9).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]

use ap::orchestrate::{
    AutomationRule, EmitRequest, EventKind, Orchestrator, RiskTier, RuleCondition, SessionAffinity,
    SessionState, StartRequest, StepRequest,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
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
        effect_action: "record_pr_wake".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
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
        effect_action: "page_lead".to_owned(),
        fallback_action: Some("queue_fallback_alert".to_owned()),
        enabled: true,
        cooldown_seconds: 300,
        last_fired_at: None,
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
    assert_eq!(r2.executions[0].action, "page_lead");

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

    // 4. After cooldown expires (> 325s), a failing primary effect triggers fallback_action!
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
    assert_eq!(r4.fallback_fired, 1);
    assert_eq!(r4.executions[0].status, "fallback_fired");
    assert_eq!(r4.executions[0].action, "queue_fallback_alert");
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
    assert!(svc.contains("StateDirectory=agent-platform/orchestrator"));
    let timer = fs::read_to_string(repo_root.join("deploy/ap-orchestrate.timer")).unwrap();
    assert!(timer.contains("OnUnitInactiveSec=5min"));
}
