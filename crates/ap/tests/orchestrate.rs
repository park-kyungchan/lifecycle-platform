//! Integration and unit tests for the durable event orchestrator (`ap orchestrate`,
//! `specs/ap/orchestrate.md` R1 to R12).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]

use ap::host::{Answer, Reply, System};
use ap::orchestrate::{
    AutomationRule, DurableState, EmitRequest, EventKind, Orchestrator, OutboxEntry, RiskTier,
    RuleCondition, SessionAffinity, SessionState, StartRequest, StepRequest, UNIT_USED,
    default_quota_weekly_low_rule, effect_request_id, iso_week_year, use_check_command,
};
use serde_json::{Value, json};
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
        let (success, body) = self
            .replies
            .pop_front()
            .expect("FakeOnt ran out of scripted replies");
        let bytes = serde_json::to_vec(&body).unwrap();
        Ok(Reply {
            success,
            exit: Some(if success { 0 } else { 3 }),
            bytes: bytes.clone(),
            stdout: bytes,
        })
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
        let (success, body) = self
            .replies
            .pop_front()
            .expect("FakeOnt ran out of scripted replies");
        let bytes = serde_json::to_vec(&body).unwrap();
        Ok(Reply {
            success,
            exit: Some(if success { 0 } else { 3 }),
            bytes: bytes.clone(),
            stdout: bytes,
        })
    }

    /// A fixed home without files, so the sandbox view of a `use_check` is the same on every host.
    fn home(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/nonexistent-ap-orchestrate-test-home"))
    }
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
    assert_eq!(lines[0].event, "finding-urgent:f-1");
    assert_eq!(lines[1].event, "finding-urgent:f-2");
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
    assert!(outbox_lines[0].text.contains("act-01"));
    assert!(outbox_lines[0].text.contains("act-10"));
    assert!(!outbox_lines[0].text.contains("act-11"));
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
    assert_eq!(st.outbox_recent[0].event, "finding-urgent:f-4");
    assert_eq!(st.outbox_recent[1].event, "finding-urgent:f-3");
    assert_eq!(st.outbox_recent[2].event, "finding-urgent:f-2");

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
    assert!(raw_entry.text.len() > 200);
    let st2 = orch2.status_at(cli_now).unwrap();
    assert_eq!(st2.outbox_recent.len(), 1);
    assert!(st2.outbox_recent[0].text.len() <= 200);
    assert!(st2.outbox_recent[0].text.len() < raw_entry.text.len());
    assert!(raw_entry.text.starts_with(&st2.outbox_recent[0].text));
    assert!(st2.outbox_recent[0].text.contains("f-long"));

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
    assert_eq!(delivered[0].event, "finding-urgent:f-1");
    assert_eq!(delivered[1].event, "finding-urgent:f-1");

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
    assert_eq!(after_trimmed[1].event, "finding-urgent:f-1");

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
    assert_eq!(after_empty[0].event, "finding-urgent:f-1");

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
    assert_eq!(st_p.outbox_recent[0].event, "finding-urgent:f-1");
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
    assert_eq!(status.outbox_recent[0].event, "finding-urgent:f-1");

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
    assert_eq!(outbox[0].event, "finding-urgent:f-1");
    assert_eq!(outbox[1].id, "n2");
    assert_eq!(outbox[1].event, "finding-urgent:f-2");

    // Part B: Even if a pending entry shares id "n1" with an existing line in outbox.jsonl for a
    // different (rule, event), delivery must NOT suppress it.
    let dir_b = TempDir::new("dedup-rule-event");
    let orch_b = Orchestrator::with_store(dir_b.path(), "/fake/sql-store");
    let existing_n1 = OutboxEntry {
        id: "n1".to_owned(),
        at: "2026-12-08T10:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-1".to_owned(),
        text: "[urgent] f-1".to_owned(),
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
    assert_eq!(outbox_b[0].event, "finding-urgent:f-1");
    assert_eq!(outbox_b[1].event, "finding-urgent:f-2");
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
    assert_eq!(lines[0].event, "ev-retry-fb");
    assert!(lines[0].text.contains("primary boom"));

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

    // status_at succeeds with the non-last mid-UTF-8 crash fragment present and returns n1.
    let status = orch.status_at(utc_secs(2026, 12, 8, 11)).unwrap();
    assert_eq!(status.outbox_recent.len(), 1);
    assert_eq!(status.outbox_recent[0].id, "n1");
    assert!(status.outbox_recent[0].text.contains(summary_ko));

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
    assert_eq!(
        line.text,
        "quota_weekly_low: agy c 16% left, resets 2026-12-12T00:00:00Z"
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
fn effect_unit_used_runs_use_check_and_skips_free_text() {
    let dir = TempDir::new("unit-used");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(used_rule("unit-used-on-install", "merge_installed"))
        .unwrap();
    orch.upsert_rule(used_rule("unit-used-on-run", "run_closed_for_use"))
        .unwrap();

    // The closed lists: `unit:used` watches only its two event kinds, and is never a fallback.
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
    assert_eq!(use_check_command("- use_check: true"), Some("true"));
    assert_eq!(use_check_command("see use_check: x in the notes"), None);
    assert_eq!(use_check_command("use_check:   "), None);

    // 1. A merged unit whose notes declare a use_check: the check runs in the sandbox and
    //    record_use applies with the command and its trimmed stdout, request id `<rule>-<event>`.
    emit_unit_event(
        &orch,
        "ev-a",
        "merge_installed",
        json!({"unit": "u-check"}),
        1_796_000_000,
    );
    let mut fake = FakeOnt::default();
    fake.push_ok(get_answer(
        "unit",
        "u-check",
        &json!({"state": "merged", "use": "The teacher's next lesson run.", "notes": "first line\nuse_check: ap --version"}),
    ));
    fake.push_ok(json!("ap 9.9"));
    fake.push_ok(applied_answer("applied"));
    let tick = orch.tick_with(&mut fake, t(1_796_000_010)).unwrap();
    assert_eq!(tick.rules_fired, 1);
    assert_eq!(tick.executions.len(), 1);
    let exec = &tick.executions[0];
    assert_eq!(
        (
            exec.status.as_str(),
            exec.action.as_str(),
            exec.reason.as_deref()
        ),
        ("fired", "unit:used", Some("applied"))
    );
    assert_eq!(fake.calls.len(), 3);
    assert_eq!(fake.calls[0].program, "ont");
    assert_eq!(
        fake.calls[0].args,
        ["get", "--sql-store", "/fake/sql-store"]
    );
    assert_eq!(fake.calls[0].input["id"]["native_key"], "u-check");
    let sandbox = &fake.calls[1];
    assert!(sandbox.program.ends_with("bwrap"), "{}", sandbox.program);
    let words = &sandbox.args;
    assert!(words.iter().any(|w| w == "--unshare-net"));
    assert!(
        words
            .windows(2)
            .any(|w| w[0] == "--remount-ro" && w[1] == "/")
    );
    let scratch_ro = words
        .windows(3)
        .any(|w| w[0] == "--ro-bind" && w[1] == w[2] && w[1].contains("ap-use-check-"));
    assert!(scratch_ro, "scratch directory bound read-only: {words:?}");
    assert!(
        !words
            .windows(3)
            .any(|w| w[0] == "--bind" && w[1].contains("ap-use-check-"))
    );
    assert!(words.windows(4).any(|w| w == ["10", "300", "bash", "-c"]));
    assert_eq!(words.last().map(String::as_str), Some("ap --version"));
    let apply = &fake.calls[2];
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
    assert_eq!(apply.input["action_type"], "record_use");
    assert_eq!(apply.input["request_id"], "unit-used-on-install-ev-a");
    assert_eq!(apply.input["role"], "lead");
    assert_eq!(apply.input["parameters"]["unit"]["native_key"], "u-check");
    let evidence = apply.input["parameters"]["evidence"].as_str().unwrap();
    assert!(
        evidence.starts_with("use_check: ap --version; exit 0; stdout: "),
        "{evidence}"
    );
    assert!(evidence.contains("ap 9.9"), "{evidence}");
    let state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(state.inbox.iter().all(|e| e.processed));
    assert!(state.effect_attempts.is_empty());

    // 2. Replay of the same event id changes nothing and calls nothing.
    emit_unit_event(
        &orch,
        "ev-a",
        "merge_installed",
        json!({"unit": "u-check"}),
        1_796_000_020,
    );
    let mut fake = FakeOnt::default();
    let tick = orch.tick_with(&mut fake, t(1_796_000_030)).unwrap();
    assert!(tick.idle);
    assert!(fake.calls.is_empty());

    // 3. A free-text use without use_check and without a typed run stays owed: skipped, one read.
    // 4. A use_check that exits non-zero never records use: effect_failed, then the fallback line.
    // 5. An already used unit and 6. a unit not merged are skipped after one read.
    emit_unit_event(
        &orch,
        "ev-b",
        "merge_installed",
        json!({"unit": "u-free"}),
        1_796_000_040,
    );
    emit_unit_event(
        &orch,
        "ev-c",
        "merge_installed",
        json!({"unit": "u-fail"}),
        1_796_000_041,
    );
    emit_unit_event(
        &orch,
        "ev-d",
        "merge_installed",
        json!({"unit": "u-used"}),
        1_796_000_042,
    );
    emit_unit_event(
        &orch,
        "ev-e",
        "merge_installed",
        json!({"unit": "u-open"}),
        1_796_000_043,
    );
    let mut fake = FakeOnt::default();
    fake.push_ok(get_answer(
        "unit",
        "u-free",
        &json!({"state": "done", "use": "The teacher uses it in Thursday's lesson.", "notes": "no check"}),
    ));
    fake.push_ok(get_answer(
        "unit",
        "u-fail",
        &json!({"state": "merged", "use": "use_check: false"}),
    ));
    fake.push_refused(json!(""));
    fake.push_ok(get_answer(
        "unit",
        "u-used",
        &json!({"state": "merged", "use": "use_check: true", "used_at": "2026-12-01T00:00:00Z"}),
    ));
    fake.push_ok(get_answer(
        "unit",
        "u-open",
        &json!({"state": "accepted", "use": "use_check: true"}),
    ));
    let tick = orch.tick_with(&mut fake, t(1_796_000_050)).unwrap();
    let seen: Vec<(&str, &str, Option<&str>)> = tick
        .executions
        .iter()
        .map(|e| (e.event_id.as_str(), e.status.as_str(), e.reason.as_deref()))
        .collect();
    assert_eq!(
        seen,
        [
            ("ev-b", "skipped", Some("free_text_use")),
            ("ev-c", "effect_failed", Some("use_check_exit_3")),
            ("ev-c", "fallback_fired", Some("use_check_exit_3")),
            ("ev-d", "skipped", Some("already_used")),
            ("ev-e", "skipped", Some("unit_not_merged")),
        ]
    );
    assert_eq!(tick.rules_fired, 0);
    assert_eq!(fake.calls.len(), 5);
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

    // 7. A closed run of the unit named by the event: record_use with the run's key.
    emit_unit_event(
        &orch,
        "ev-f",
        "run_closed_for_use",
        json!({"unit": "u-run", "run": "run-1"}),
        1_796_000_060,
    );
    let mut fake = FakeOnt::default();
    fake.push_ok(get_answer(
        "unit",
        "u-run",
        &json!({"state": "merged", "use": "The run of the lesson replay."}),
    ));
    fake.push_ok(get_answer(
        "run",
        "run-1",
        &json!({"status": "closed", "unit": {"object_type": "unit", "native_key": "u-run"}}),
    ));
    fake.push_ok(applied_answer("already_applied"));
    let tick = orch.tick_with(&mut fake, t(1_796_000_070)).unwrap();
    assert_eq!(tick.executions[0].status, "fired");
    assert_eq!(
        tick.executions[0].reason.as_deref(),
        Some("already_applied")
    );
    assert_eq!(fake.calls[1].input["id"]["object_type"], "run");
    assert_eq!(fake.calls[2].input["request_id"], "unit-used-on-run-ev-f");
    assert_eq!(fake.calls[2].input["parameters"]["evidence"], "run: run-1");

    // 7b. The event id of deploy/README.md (`merge-installed:<unit>`) holds a colon, which `ont`
    //     refuses in a request id: the effect sends an admitted, deterministic one instead.
    emit_unit_event(
        &orch,
        "merge-installed:u-demo",
        "merge_installed",
        json!({"unit": "u-demo"}),
        1_796_000_072,
    );
    let mut fake = FakeOnt::default();
    fake.push_ok(get_answer(
        "unit",
        "u-demo",
        &json!({"state": "merged", "use": "use_check: true"}),
    ));
    fake.push_ok(json!(""));
    fake.push_ok(applied_answer("applied"));
    let tick = orch.tick_with(&mut fake, t(1_796_000_074)).unwrap();
    assert_eq!(tick.executions[0].status, "fired");
    let sent = fake.calls[2].input["request_id"].as_str().unwrap();
    assert!(ont_admits_request_id(sent), "{sent}");
    assert_eq!(
        sent,
        effect_request_id("unit-used-on-install", "merge-installed:u-demo")
    );
    assert!(
        sent.starts_with("unit-used-on-install-merge-installed_u-demo-"),
        "{sent}"
    );

    // 8. A store failure is tried again on a later tick, effect_failed recorded once.
    emit_unit_event(
        &orch,
        "ev-h",
        "merge_installed",
        json!({"unit": "u-busy"}),
        1_796_000_080,
    );
    let mut fake = FakeOnt::default();
    fake.push_ok(json!("not an answer"));
    let tick = orch.tick_with(&mut fake, t(1_796_000_090)).unwrap();
    assert_eq!(tick.executions.len(), 1);
    assert_eq!(
        tick.executions[0].reason.as_deref(),
        Some("store_answer_unreadable")
    );
    let mut fake = FakeOnt::default();
    fake.push_ok(get_answer(
        "unit",
        "u-busy",
        &json!({"state": "merged", "use": "use_check: true"}),
    ));
    fake.push_ok(json!(""));
    fake.push_ok(applied_answer("applied"));
    let tick = orch.tick_with(&mut fake, t(1_796_000_100)).unwrap();
    let statuses: Vec<&str> = tick.executions.iter().map(|e| e.status.as_str()).collect();
    assert_eq!(statuses, ["fired"]);
    assert_eq!(
        fake.calls[2].input["parameters"]["evidence"],
        "use_check: true; exit 0; stdout: \"\""
    );

    // 9. Attempts started by ticks that never finished (cut during a use_check) end the effect
    //    once the budget `1 + max_retries` is spent, without running it or recording use.
    emit_unit_event(
        &orch,
        "ev-g",
        "merge_installed",
        json!({"unit": "u-cut"}),
        1_796_000_110,
    );
    let mut state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    state.effect_attempts.insert(
        "ev-g".to_owned(),
        BTreeMap::from([("unit-used-on-install".to_owned(), 4)]),
    );
    fs::write(
        dir.path().join("state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    let mut fake = FakeOnt::default();
    let tick = orch.tick_with(&mut fake, t(1_796_000_120)).unwrap();
    assert!(fake.calls.is_empty());
    assert_eq!(tick.executions[0].status, "effect_failed");
    assert_eq!(
        tick.executions[0].reason.as_deref(),
        Some("attempts_exhausted")
    );
    assert_eq!(tick.executions[1].status, "fallback_fired");
    let state: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(state.inbox.iter().all(|e| e.processed));
    assert!(state.effect_attempts.is_empty());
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
        assert_eq!(rule.effect_action, UNIT_USED);
        assert_eq!(rule.fallback_action.as_deref(), Some("notify:local"));
        kinds.push(r["event_kind"].as_str().unwrap());
        orch.upsert_rule(rule).unwrap();
    }
    kinds.sort_unstable();
    assert_eq!(kinds, ["merge_installed", "run_closed_for_use"]);
    // Registered disabled, the rules leave an event unprocessed by no effect and the tick calls nothing.
    emit_unit_event(
        &orch,
        "ev-x",
        "merge_installed",
        json!({"unit": "u-x"}),
        1_796_000_000,
    );
    let mut fake = FakeOnt::default();
    let tick = orch.tick_with(&mut fake, t(1_796_000_010)).unwrap();
    assert!(tick.executions.is_empty());
    assert!(fake.calls.is_empty());
}
