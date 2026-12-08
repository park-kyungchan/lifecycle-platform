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
        saved
            .notified
            .get("f-crash")
            .and_then(|m| m.get("urgent-notify"))
            .map(String::as_str),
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
fn crash_replay_51_notifications_does_not_cascade_duplicates() {
    let dir = TempDir::new("crash-51");
    let orch = Orchestrator::with_store(dir.path(), "/fake/sql-store");
    orch.upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();

    // Tick 1: 50 urgent findings notify cleanly (state.json saved after each append).
    let mut wave1_objs = Vec::new();
    for i in 1..=50 {
        let key = format!("f-{i:02}");
        wave1_objs.push(finding_obj(
            &key,
            "urgent",
            "drift",
            "watch:host",
            "wave 1",
            "2026-12-08T09:55:00Z",
        ));
    }
    let mut fake = FakeOnt::default();
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": wave1_objs.clone(),
            "continuation": null
        }
    }));

    let r1 = orch.tick_with(&mut fake, t(1_796_000_000)).unwrap();
    assert_eq!(r1.rules_fired, 50);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        50
    );
    let saved1: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved1.notified.len(), 50);
    assert_eq!(saved1.rule_runs.len(), 50);

    // Simulate crash right after appending the 51st outbox line, before state.json was saved.
    let f51_entry = OutboxEntry {
        at: "2026-12-08T10:05:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-51".to_owned(),
        text: "[urgent] f-51".to_owned(),
    };
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(dir.path().join("outbox.jsonl"))
        .unwrap();
    writeln!(f, "{}", serde_json::to_string(&f51_entry).unwrap()).unwrap();
    drop(f);

    let mut all_objs = wave1_objs;
    all_objs.push(finding_obj(
        "f-51",
        "urgent",
        "drift",
        "watch:host",
        "wave 2",
        "2026-12-08T10:04:00Z",
    ));
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": all_objs.clone(),
            "continuation": null
        }
    }));
    let r2 = orch.tick_with(&mut fake, t(1_796_000_300)).unwrap();
    assert_eq!(r2.rules_fired, 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        51
    );
    let saved2: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert_eq!(saved2.notified.len(), 51);
    assert_eq!(saved2.rule_runs.len(), 51);

    // Replay tick with all 51 notifications committed -> idle, still 51 outbox lines (no duplicate).
    fake.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": all_objs,
            "continuation": null
        }
    }));
    let r3 = orch.tick_with(&mut fake, t(1_796_000_600)).unwrap();
    assert!(r3.idle);
    assert_eq!(r3.rules_fired, 0);
    assert_eq!(
        fs::read_to_string(dir.path().join("outbox.jsonl"))
            .unwrap()
            .lines()
            .count(),
        51
    );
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
    fake.push_ok(both_reply);
    let r_empty = orch.tick_with(&mut fake, t(1_796_001_200)).unwrap();
    assert_eq!(r_empty.rules_fired, 1);
    let after_empty: Vec<OutboxEntry> = fs::read_to_string(&outbox_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(after_empty.len(), 1);
    assert_eq!(after_empty[0].event, "finding-urgent:f-1");
}

// spec: specs/ap/orchestrate.md#R5
// spec: specs/ap/orchestrate.md#R6
#[test]
fn unreadable_or_corrupt_outbox_fails_effect_without_aborting_tick_and_tolerates_partial_last_line()
{
    // 1. Partial last line from a crash mid-write is tolerated; dedup and append both succeed.
    let dir_partial = TempDir::new("outbox-partial");
    let orch_p = Orchestrator::with_store(dir_partial.path(), "/fake/sql-store");
    orch_p
        .upsert_rule(store_rule("urgent-notify", "finding_urgent", None))
        .unwrap();
    let valid_line = OutboxEntry {
        at: "2026-12-08T10:00:00Z".to_owned(),
        rule: "urgent-notify".to_owned(),
        event: "finding-urgent:f-1".to_owned(),
        text: "[urgent] f-1".to_owned(),
    };
    fs::write(
        dir_partial.path().join("outbox.jsonl"),
        format!(
            "{}\n{{\"at\":\"2026-12-08T10:01:00Z\",\"rule\":\"urgent",
            serde_json::to_string(&valid_line).unwrap()
        ),
    )
    .unwrap();
    let st_p = orch_p.status_at(utc_secs(2026, 12, 8, 12)).unwrap();
    assert_eq!(st_p.outbox_recent.len(), 1);
    assert_eq!(st_p.outbox_recent[0].event, "finding-urgent:f-1");

    let mut fake_p = FakeOnt::default();
    fake_p.push_ok(json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": [
                finding_obj("f-1", "urgent", "note", "d", "already", "2026-12-08T09:00:00Z"),
                finding_obj("f-2", "urgent", "note", "d", "new", "2026-12-08T09:30:00Z")
            ],
            "continuation": null
        }
    }));
    let rp = orch_p
        .tick_with(&mut fake_p, utc_secs(2026, 12, 8, 12))
        .unwrap();
    assert_eq!(rp.rules_fired, 2);
    let entries_p: Vec<OutboxEntry> = fs::read_to_string(dir_partial.path().join("outbox.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries_p.len(), 2);
    assert_eq!(entries_p[0].event, "finding-urgent:f-1");
    assert_eq!(entries_p[1].event, "finding-urgent:f-2");

    // 2. Corrupt outbox line records fallback_fired and still delivers subsequent session signals.
    let dir_corrupt = TempDir::new("outbox-corrupt");
    let orch_c = Orchestrator::with_store(dir_corrupt.path(), "/fake/sql-store");
    orch_c
        .start_session(&sample_start("sess-c"), t(1_796_000_000))
        .unwrap();
    orch_c
        .signal_wait("sess-c", "wake_now", None, None, t(1_796_000_001))
        .unwrap();
    orch_c
        .upsert_rule(store_rule("on-alert", "alert_ev", Some("notify:local")))
        .unwrap();
    fs::write(dir_corrupt.path().join("outbox.jsonl"), "not-valid-json\n").unwrap();
    orch_c
        .emit_event(
            &EmitRequest {
                id: Some("ev-alert".to_owned()),
                event_kind: "alert_ev".to_owned(),
                session: None,
                signal_kind: None,
                payload: json!({}),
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
    let rc = orch_c.tick_with(&mut fake_c, t(1_796_000_010)).unwrap();
    assert_eq!(rc.events_processed, 2);
    assert_eq!(rc.fallback_fired, 1);
    assert_eq!(rc.signals_delivered, 1);
    assert_eq!(rc.executions[0].status, "fallback_fired");
    let st_err = orch_c.status_at(t(1_796_000_011)).unwrap_err();
    assert_eq!(st_err.code, "outbox_corrupt");
    let saved_c: DurableState =
        serde_json::from_slice(&fs::read(dir_corrupt.path().join("state.json")).unwrap()).unwrap();
    assert!(saved_c.inbox.iter().all(|e| e.processed));
    assert_eq!(saved_c.sessions["sess-c"].state, SessionState::Queued);

    // 3. Unreadable outbox (a directory) while dropping an old finding and polling a new one
    // records fallback/effect failure and delivers signals without aborting tick.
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
    assert_eq!(ru.fallback_fired, 1);
    assert_eq!(ru.signals_delivered, 1);
    let saved_u: DurableState =
        serde_json::from_slice(&fs::read(dir_unreadable.path().join("state.json")).unwrap())
            .unwrap();
    assert!(saved_u.notified.is_empty());
    assert_eq!(saved_u.sessions["sess-u"].state, SessionState::Queued);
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
    assert_eq!(r1.fallback_fired, 1);
    assert_eq!(r1.rules_fired, 0);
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
    assert!(r2.executions.iter().all(|e| e.status == "effect_failed"));
    let saved2: DurableState =
        serde_json::from_slice(&fs::read(dir.path().join("state.json")).unwrap()).unwrap();
    assert!(saved2.notified.contains_key("f-1"));
    assert_eq!(saved2.last_digest_week.as_deref(), Some("2026-W50"));

    // Tick 3: search `basis: null` + aggregate `basis: null`.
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
    assert!(r3.executions.iter().all(|e| e.status == "effect_failed"));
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
        if with_fallback {
            assert_eq!(report.fallback_fired, 1, "tag={tag}");
            assert_eq!(report.executions[0].status, "fallback_fired", "tag={tag}");
        } else {
            assert_eq!(report.fallback_fired, 0, "tag={tag}");
            assert_eq!(report.executions[0].status, "effect_failed", "tag={tag}");
        }
        assert_eq!(report.rules_fired, 0, "tag={tag}");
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
