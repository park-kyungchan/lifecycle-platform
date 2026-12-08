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
    RuleCondition, SessionAffinity, SessionState, StartRequest, StepRequest, iso_week_year,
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
    assert_eq!(r4.executions[0].action, "notify:local");
    let outbox = fs::read_to_string(dir.path().join("outbox.jsonl")).unwrap();
    assert_eq!(outbox.lines().count(), 1);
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
    assert_eq!(fake.calls[1].input["continuation"], "page-2");

    let outbox_path = dir.path().join("outbox.jsonl");
    let mode = fs::metadata(&outbox_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let lines: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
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
fn crash_replay_outbox_present_state_unsaved_writes_no_duplicate() {
    let dir = TempDir::new("crash-replay");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    // Simulate crash right after appending outbox.jsonl, before saving state.json.
    let prior = OutboxEntry {
        at: "2026-12-08T10:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-crash".to_owned(),
        text: "[urgent] f-crash".to_owned(),
    };
    fs::write(
        dir.path().join("outbox.jsonl"),
        format!("{}\n", serde_json::to_string(&prior).unwrap()),
    )
    .unwrap();

    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-crash", "urgent", "incident", "watch:host", "crash test", "2026-12-08T09:55:00Z")],
            "continuation": null
        }
    }));

    let r = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r.rules_fired, 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    let saved: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(
        saved.notified.get("f-crash").map(String::as_str),
        Some("urgent")
    );

    // Also verify crash replay after a drop + re-escalation still writes no duplicate.
    fake.push_ok(json!({
        "status": "ok",
        "result": {"basis": {"qualified": true}, "objects": [], "continuation": null}
    }));
    orch.tick_with(&mut fake, t(1_796_000_100)).unwrap();
    let reesc = OutboxEntry {
        at: "2026-12-08T10:05:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-crash".to_owned(),
        text: "[urgent] f-crash again".to_owned(),
    };
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join("outbox.jsonl"))
        .unwrap();
    writeln!(f, "{}", serde_json::to_string(&reesc).unwrap()).unwrap();
    drop(f);
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [finding_obj("f-crash", "urgent", "incident", "watch:host", "crash test", "2026-12-08T09:55:00Z")],
            "continuation": null
        }
    }));
    let r2 = orch.tick_with(&mut fake, t(1_796_000_200)).unwrap();
    assert_eq!(r2.rules_fired, 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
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
        fake.calls[1].args,
        ["search", "--sql-store", "/fake/sql-store"]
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
fn store_refusal_records_fallback_and_appends_nothing() {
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
    assert_eq!(r.fallback_fired, 2);
    assert_eq!(r.executions.len(), 2);
    assert_eq!(r.executions[0].status, "fallback_fired");
    assert_eq!(r.executions[1].status, "fallback_fired");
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

    // Also verify 200-byte UTF-8 truncation when the long entry is among the newest 3.
    let st_with_long = orch.status_at(utc_secs(2026, 12, 8, 12)).unwrap();
    assert!(
        st_with_long
            .outbox_recent
            .iter()
            .all(|e| e.text.len() <= 200)
    );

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
    orch2.tick_with(&mut fake2, now).unwrap();
    let st2 = orch2.status_at(now).unwrap();
    assert_eq!(st2.outbox_recent.len(), 1);
    assert!(st2.outbox_recent[0].text.len() <= 200);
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
