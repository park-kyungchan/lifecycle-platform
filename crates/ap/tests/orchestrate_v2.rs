//! Phase 2c integration tests for AP Orchestrator v2 (Apollo 5-Constraint Solver,
//! write-set partition queues, schema-freeze & rollback precedence, and auto-pause/resume).
mod common;
use ap::apollo_solver::{
    OrchestrateConstraintSolver, PartitionKey, PlanActionOverride, ReportedState,
    SchemaFreezeState, WavePlanCandidate, compute_drain_reservations,
};
use ap::deliver_apollo::{
    ConstraintKind, DISK_FLOOR_MIB, DISPATCH_DISK_FLOOR_MIB, PlanStatus, SpokeMode,
};
use ap::host::{Answer, Failure, Reply, System};
use ap::orchestrate::{
    AUTO_PAUSE_CONSECUTIVE_FAILURES, AUTO_PAUSE_WINDOW_FAILURES, AUTO_PAUSE_WINDOW_SIZE,
    AutomationRule, DEFAULT_LEGACY_MANUAL_CUTOFF, DurableState, Orchestrator, OutboxEntry,
    RuleCondition, RuleMode,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct FakeTruthSystem {
    ont_replies: VecDeque<Result<Value, Failure>>,
    ont_calls: Vec<(Vec<String>, Value)>,
    ap_version: String,
    files: BTreeMap<String, Vec<u8>>,
    env: Vec<(String, String)>,
}

impl FakeTruthSystem {
    fn new() -> Self {
        Self {
            ont_replies: VecDeque::new(),
            ont_calls: Vec::new(),
            ap_version: String::new(),
            files: BTreeMap::new(),
            env: Vec::new(),
        }
    }

    fn push_ont(&mut self, v: Value) {
        self.ont_replies.push_back(Ok(v));
    }
}

fn utc_stamp(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let hh = rem / 3_600;
    let mm = (rem % 3_600) / 60;
    let ss = rem % 60;
    format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z")
}

impl System for FakeTruthSystem {
    fn call(&mut self, program: &str, args: &[String], input: &Value, _ms: u64) -> Answer {
        if program == "ont" {
            self.ont_calls.push((args.to_vec(), input.clone()));
            return match self.ont_replies.pop_front() {
                Some(Ok(v)) => {
                    let bytes = serde_json::to_vec(&v).map_err(|e| Failure {
                        code: "encode_failed",
                        field: "ont".to_owned(),
                        detail: json!(e.to_string()),
                    })?;
                    Ok(Reply {
                        success: v["status"] != "refused",
                        exit: Some(if v["status"] != "refused" { 0 } else { 1 }),
                        stdout: bytes.clone(),
                        bytes,
                    })
                }
                Some(Err(f)) => Err(f),
                None => Err(Failure {
                    code: "unexpected_ont_call",
                    field: "ont".to_owned(),
                    detail: json!({"args": args, "input": input}),
                }),
            };
        }
        if args.len() == 1 && args[0] == "--version" {
            let bytes = self.ap_version.as_bytes().to_vec();
            return Ok(Reply {
                success: !self.ap_version.is_empty(),
                exit: Some(if !self.ap_version.is_empty() { 0 } else { 1 }),
                stdout: bytes.clone(),
                bytes,
            });
        }
        Err(Failure {
            code: "unexpected_program",
            field: program.to_owned(),
            detail: json!({"program": program, "args": args}),
        })
    }

    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, path))
    }

    fn environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }

    fn pause(&mut self, _d: Duration) {}
}

fn wrap_obj(kind: &str, key: &str, head: &str, fields: Value) -> Value {
    let wrapped: serde_json::Map<String, Value> = fields
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
        .collect();
    json!({
        "status": "ok",
        "result": {
            "objects": [{
                "id": {"type": kind, "native_key": key},
                "head": head,
                "observations": [{"revision": head, "fields": wrapped}]
            }]
        }
    })
}

fn wrap_search(kind: &str, objects: Vec<(&str, Value)>) -> Value {
    let objs: Vec<Value> = objects
        .into_iter()
        .map(|(key, fields)| {
            let wrapped: serde_json::Map<String, Value> = fields
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), json!({"kind": "value", "value": v})))
                .collect();
            json!({
                "id": {"type": kind, "native_key": key},
                "head": {"revision": "h1", "fields": wrapped}
            })
        })
        .collect();
    json!({
        "status": "ok",
        "result": {
            "basis": {"qualified": true},
            "objects": objs,
            "continuation": null
        }
    })
}

#[test]
fn scn_01_write_set_partition_collision_and_dashboard_parallel() {
    let mut state = ReportedState::default();
    state.active_leases.insert(
        PartitionKey::Content.as_str(),
        "wave-content-active".to_owned(),
    );
    // SF-03: draft-only write_set_overlaps must NOT deadlock unleased peers.
    state
        .write_set_overlaps
        .push("content/SHA256SUMS".to_owned());

    let content_colliding = WavePlanCandidate {
        wave: "wave-content-2".to_owned(),
        repository: "park-kyungchan/lifecycle-platform".to_owned(),
        write_set: vec!["content/SHA256SUMS".to_owned()],
        action: PlanActionOverride::Upgrade,
        prefers_pc: false,
        requires_owner_word: false,
        owner_word_granted: false,
        manual_suppression: None,
        auto_suppression: None,
        dependencies_installed: vec![],
        required_dependencies: vec![],
    };
    // Section E #2: kcpalantir-dashboard is its own repo partition (requires_build_lock = false).
    let dashboard_parallel = WavePlanCandidate {
        wave: "wave-dashboard-1".to_owned(),
        repository: "park-kyungchan/kcpalantir-dashboard".to_owned(),
        write_set: vec!["content/glossary.json".to_owned()],
        action: PlanActionOverride::Upgrade,
        prefers_pc: false,
        requires_owner_word: false,
        owner_word_granted: false,
        manual_suppression: None,
        auto_suppression: None,
        dependencies_installed: vec![],
        required_dependencies: vec![],
    };

    let p_content = OrchestrateConstraintSolver::evaluate_wave(&content_colliding, &state);
    assert_eq!(p_content.status, PlanStatus::Blocked);
    assert!(!p_content.requires_build_lock);
    assert!(p_content.blocking_constraints.iter().any(|c| {
        c.constraint == "C1"
            && c.blocking.code == "write_set_overlap"
            && c.blocking.kind == ConstraintKind::WriteSetConflict
    }));

    // SF-03: Two unstarted draft waves sharing content/SHA256SUMS must NOT mutually deadlock.
    let draft_only = ReportedState {
        write_set_overlaps: vec!["content/SHA256SUMS".to_owned()],
        ..ReportedState::default()
    };
    let p_draft = OrchestrateConstraintSolver::evaluate_wave(&content_colliding, &draft_only);
    assert_eq!(p_draft.status, PlanStatus::Planned);
    assert!(
        p_draft
            .bypassed_constraints
            .iter()
            .any(|b| b.starts_with("draft_write_set_overlap_advisory:"))
    );

    // SF-03: Active leased write_set conflict blocks Upgrade (WriteSetConflict) but Rollback bypasses it.
    let mut active_ws = ReportedState::default();
    active_ws.active_lease_write_sets.insert(
        "wave-holder".to_owned(),
        vec!["content/SHA256SUMS".to_owned()],
    );
    let p_ws_up = OrchestrateConstraintSolver::evaluate_wave(&content_colliding, &active_ws);
    assert_eq!(p_ws_up.status, PlanStatus::Blocked);
    assert_eq!(
        p_ws_up.blocking_constraints[0].blocking.kind,
        ConstraintKind::WriteSetConflict
    );
    let rb_ws = WavePlanCandidate {
        action: PlanActionOverride::Rollback,
        ..content_colliding.clone()
    };
    let p_ws_rb = OrchestrateConstraintSolver::evaluate_wave(&rb_ws, &active_ws);
    assert_eq!(p_ws_rb.status, PlanStatus::Planned);

    let p_dash = OrchestrateConstraintSolver::evaluate_wave(&dashboard_parallel, &state);
    assert_eq!(p_dash.status, PlanStatus::Planned);
    assert_eq!(p_dash.partition_key, "repo:kcpalantir-dashboard");
    assert!(!p_dash.requires_build_lock);
    assert!(p_dash.blocking_constraints.is_empty());

    // Compound spanning unit requires build.lock when touching core + content.
    let compound = PartitionKey::from_write_set(
        "park-kyungchan/lifecycle-platform",
        &[
            "crates/ap/src/orchestrate.rs".to_owned(),
            "content/SHA256SUMS".to_owned(),
        ],
    );
    // SF-01: Compound wave at head of first partition reserves all member partitions.
    let resv = compute_drain_reservations(&[
        ("wave-compound".to_owned(), compound.as_str()),
        ("wave-content-2".to_owned(), PartitionKey::Content.as_str()),
    ]);
    assert_eq!(
        resv.get(&PartitionKey::Content.as_str())
            .map(String::as_str),
        Some("wave-compound")
    );
    let draining_state = ReportedState {
        draining_reservations: resv,
        ..ReportedState::default()
    };
    let p_drained = OrchestrateConstraintSolver::evaluate_wave(&content_colliding, &draining_state);
    assert_eq!(p_drained.status, PlanStatus::Blocked);
    assert!(
        p_drained
            .blocking_constraints
            .iter()
            .any(|c| c.blocking.code == "partition_draining_for_compound")
    );
    // Emergency Rollback bypasses unstarted compound drain reservations.
    let rb_drained = WavePlanCandidate {
        action: PlanActionOverride::Rollback,
        ..content_colliding.clone()
    };
    assert_eq!(
        OrchestrateConstraintSolver::evaluate_wave(&rb_drained, &draining_state).status,
        PlanStatus::Planned
    );
    // Younger compound wave MUST NOT reserve core when an older core wave is already ahead of it.
    let no_invert = compute_drain_reservations(&[
        ("wave-core-older".to_owned(), PartitionKey::Core.as_str()),
        ("wave-compound-younger".to_owned(), compound.as_str()),
    ]);
    assert!(no_invert.is_empty(), "{no_invert:?}");

    // Compound <-> Core atomic lease intersection must fail closed in both directions.
    let mut core_leased = ReportedState::default();
    core_leased
        .active_leases
        .insert(PartitionKey::Core.as_str(), "wave-core-active".to_owned());
    let compound_cand = WavePlanCandidate {
        wave: "wave-compound".to_owned(),
        repository: "park-kyungchan/lifecycle-platform".to_owned(),
        write_set: vec![
            "crates/ap/src/orchestrate.rs".to_owned(),
            "content/SHA256SUMS".to_owned(),
        ],
        action: PlanActionOverride::Upgrade,
        prefers_pc: false,
        requires_owner_word: false,
        owner_word_granted: false,
        manual_suppression: None,
        auto_suppression: None,
        dependencies_installed: vec![],
        required_dependencies: vec![],
    };
    assert_eq!(
        OrchestrateConstraintSolver::evaluate_wave(&compound_cand, &core_leased).status,
        PlanStatus::Blocked
    );

    // Compound lease must also block an atomic Content wave.
    let mut comp_leased = ReportedState::default();
    comp_leased
        .active_leases
        .insert(compound.as_str(), "wave-compound".to_owned());
    assert_eq!(
        OrchestrateConstraintSolver::evaluate_wave(&content_colliding, &comp_leased).status,
        PlanStatus::Blocked
    );

    // Wave-scoped active_leases key (`<partition>#<wave>`) still detects C1 collision.
    let mut scoped_leased = ReportedState::default();
    scoped_leased.active_leases.insert(
        format!("{}#wave-content-active", PartitionKey::Content.as_str()),
        "wave-content-active".to_owned(),
    );
    assert_eq!(
        OrchestrateConstraintSolver::evaluate_wave(&content_colliding, &scoped_leased).status,
        PlanStatus::Blocked
    );
}

#[test]
fn scn_02_schema_freeze_and_suppression_rollback_precedence() {
    let state = ReportedState {
        schema_freeze: SchemaFreezeState {
            active: true,
            domains: vec!["work".to_owned()],
            soak_until: Some("2026-12-21T06:53:31Z".to_owned()),
            remaining_seconds: 86_400,
        },
        ..ReportedState::default()
    };

    // Schema DDL wave blocked by C2 schema_freeze_active with distinct ConstraintKind::SchemaFreeze.
    let ddl = WavePlanCandidate {
        wave: "wave-ddl".to_owned(),
        repository: "park-kyungchan/lifecycle-platform".to_owned(),
        write_set: vec!["ontology/work.schema.json".to_owned()],
        action: PlanActionOverride::Upgrade,
        prefers_pc: false,
        requires_owner_word: false,
        owner_word_granted: false,
        manual_suppression: None,
        auto_suppression: None,
        dependencies_installed: vec![],
        required_dependencies: vec![],
    };
    let p_ddl = OrchestrateConstraintSolver::evaluate_wave(&ddl, &state);
    assert_eq!(p_ddl.status, PlanStatus::Blocked);
    assert!(p_ddl.blocking_constraints.iter().any(|c| {
        c.blocking.code == "schema_freeze_active" && c.blocking.kind == ConstraintKind::SchemaFreeze
    }));

    // Rollback bypasses auto-suppression, but NEVER manual suppression or owner_word.
    let rb_auto = WavePlanCandidate {
        wave: "wave-rb-auto".to_owned(),
        repository: "park-kyungchan/lifecycle-platform".to_owned(),
        write_set: vec!["crates/ap/src/orchestrate.rs".to_owned()],
        action: PlanActionOverride::Rollback,
        prefers_pc: false,
        requires_owner_word: false,
        owner_word_granted: false,
        manual_suppression: None,
        auto_suppression: Some("3x_consecutive:etc_differs".to_owned()),
        dependencies_installed: vec![],
        required_dependencies: vec![],
    };
    let p_auto = OrchestrateConstraintSolver::evaluate_wave(&rb_auto, &state);
    assert_eq!(p_auto.status, PlanStatus::Planned);
    assert!(!p_auto.bypassed_constraints.is_empty());

    let rb_manual = WavePlanCandidate {
        manual_suppression: Some("act-rq-hold".to_owned()),
        ..rb_auto.clone()
    };
    let p_manual = OrchestrateConstraintSolver::evaluate_wave(&rb_manual, &state);
    assert_eq!(p_manual.status, PlanStatus::Blocked);
    assert!(
        p_manual
            .blocking_constraints
            .iter()
            .any(|c| c.blocking.code == "manual_suppression_active")
    );

    let rb_auth = WavePlanCandidate {
        requires_owner_word: true,
        owner_word_granted: false,
        ..rb_auto.clone()
    };
    let p_auth = OrchestrateConstraintSolver::evaluate_wave(&rb_auth, &state);
    assert_eq!(p_auth.status, PlanStatus::Blocked);
    assert!(p_auth.blocking_constraints.iter().any(|c| {
        c.blocking.code == "owner_word_required"
            && c.blocking.kind == ConstraintKind::AuthorizationHold
    }));

    // Section E #3: Two-tier disk floor (12 GiB soft dispatch floor vs 10 GiB hard rollback floor).
    let mid_disk = ReportedState {
        vps_root_free_mib: (DISK_FLOOR_MIB + DISPATCH_DISK_FLOOR_MIB) / 2,
        ..ReportedState::default()
    };
    let up_core = WavePlanCandidate {
        action: PlanActionOverride::Upgrade,
        auto_suppression: None,
        ..rb_auto.clone()
    };
    assert!(
        OrchestrateConstraintSolver::evaluate_wave(&up_core, &mid_disk)
            .blocking_constraints
            .iter()
            .any(|c| c.blocking.code == "dispatch_disk_floor_unmet")
    );
    assert_eq!(
        OrchestrateConstraintSolver::evaluate_wave(&rb_auto, &mid_disk).status,
        PlanStatus::Planned
    );
    let low_disk = ReportedState {
        vps_root_free_mib: DISK_FLOOR_MIB - 1,
        ..ReportedState::default()
    };
    assert!(
        OrchestrateConstraintSolver::evaluate_wave(&rb_auto, &low_disk)
            .blocking_constraints
            .iter()
            .any(|c| c.blocking.code == "disk_floor_unmet")
    );

    // NIT-02: ReportedState::collect_local() fails closed on corrupt schema-freeze.json
    // and treats ENOENT as active: false.
    let tmp = std::env::temp_dir().join(format!("ap-nit02-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let missing = ReportedState::collect_local(
        1_766_136_000,
        "2026-12-19T10:00:00Z".to_owned(),
        &tmp.join("absent.json"),
    );
    assert!(!missing.schema_freeze.active);
    assert!(missing.reported_state_errors.is_empty());
    let corrupt_path = tmp.join("corrupt.json");
    fs::write(&corrupt_path, "{not-valid-json").unwrap();
    let corrupt = ReportedState::collect_local(
        1_766_136_000,
        "2026-12-19T10:00:00Z".to_owned(),
        &corrupt_path,
    );
    assert!(!corrupt.reported_state_errors.is_empty());
    let bad_soak_path = tmp.join("bad-soak.json");
    fs::write(&bad_soak_path, r#"{"soak_until":"not-a-timestamp"}"#).unwrap();
    let bad_soak = ReportedState::collect_local(
        1_766_136_000,
        "2026-12-19T10:00:00Z".to_owned(),
        &bad_soak_path,
    );
    assert!(
        bad_soak
            .reported_state_errors
            .iter()
            .any(|e| e == "schema_freeze_invalid_soak_until")
    );
    let p_corrupt = OrchestrateConstraintSolver::evaluate_wave(&rb_auto, &corrupt);
    assert_eq!(p_corrupt.status, PlanStatus::Blocked);
    assert!(
        p_corrupt
            .blocking_constraints
            .iter()
            .any(|c| c.blocking.code == "reported_state_unreadable")
    );
    let _ = fs::remove_dir_all(&tmp);

    // PC Intermittent offline yields Deferred (not Blocked).
    let pc_offline = ReportedState {
        pc_reachable: false,
        pc_mode: SpokeMode::Intermittent,
        ..ReportedState::default()
    };
    let pc_wave = WavePlanCandidate {
        wave: "wave-pc".to_owned(),
        repository: "park-kyungchan/lifecycle-platform".to_owned(),
        write_set: vec!["crates/ap/src/lib.rs".to_owned()],
        action: PlanActionOverride::Upgrade,
        prefers_pc: true,
        requires_owner_word: false,
        owner_word_granted: false,
        manual_suppression: None,
        auto_suppression: None,
        dependencies_installed: vec![],
        required_dependencies: vec![],
    };
    let p_pc = OrchestrateConstraintSolver::evaluate_wave(&pc_wave, &pc_offline);
    assert_eq!(p_pc.status, PlanStatus::Deferred);
    assert_eq!(
        p_pc.defer_reason.as_deref(),
        Some("spoke_intermittent_offline")
    );
}

#[test]
fn scn_05_auto_pause_circuit_breaker_and_manual_resume() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let orch = Orchestrator::with_store(&tmp, "/nonexistent/store");
    let rule = AutomationRule {
        name: "deliver-run-on-merge".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: Default::default(),
        effect_action: "deliver:run".to_owned(),
        fallback_action: Some("notify:local".to_owned()),
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    };
    orch.upsert_rule(rule).unwrap();
    let now = UNIX_EPOCH + std::time::Duration::from_secs(1_766_136_000);
    for i in 1..=AUTO_PAUSE_CONSECUTIVE_FAILURES {
        let paused = orch
            .record_rule_outcome("deliver-run-on-merge", false, Some("etc_differs"), now)
            .unwrap();
        if i < AUTO_PAUSE_CONSECUTIVE_FAILURES {
            assert!(paused.is_none());
        } else {
            assert!(paused.is_some());
        }
    }
    let st = orch.load_state().unwrap();
    assert!(!st.rules["deliver-run-on-merge"].enabled);
    assert!(st.paused_rules.contains_key("deliver-run-on-merge"));
    assert_eq!(st.outbox_pending.len(), 1);

    // Bare resume on auto-paused rule MUST fail closed with evidence_ref_unverified and 0 mutation.
    let err = orch.resume_rule("deliver-run-on-merge").unwrap_err();
    assert_eq!(err.code, "evidence_ref_unverified");
    assert!(!orch.load_state().unwrap().rules["deliver-run-on-merge"].enabled);
    assert!(
        orch.load_state()
            .unwrap()
            .paused_rules
            .contains_key("deliver-run-on-merge")
    );

    // Causal resume with verified finding re-enables and clears auto-pause record.
    let after_ts = utc_stamp(now + Duration::from_secs(60));
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_obj(
        "finding",
        "f-fix-1",
        "h1",
        json!({
            "state": "closed",
            "ended_at": after_ts,
            "summary": "resolved deliver-run-on-merge etc_differs",
            "evidence": "fixed",
            "detector": "watch:delivery"
        }),
    ));
    let resumed = orch
        .resume_rule_with_sys(
            &mut fake,
            "deliver-run-on-merge",
            Some("finding:f-fix-1"),
            Some("fixed_etc"),
        )
        .unwrap();
    assert!(resumed.enabled);
    let st2 = orch.load_state().unwrap();
    assert!(!st2.paused_rules.contains_key("deliver-run-on-merge"));
    assert!(
        !st2.rule_recent_outcomes
            .contains_key("deliver-run-on-merge")
    );

    // Intervening success resets consecutive failure count and prevents false auto-pause.
    assert!(
        orch.record_rule_outcome("deliver-run-on-merge", false, Some("etc_differs"), now)
            .unwrap()
            .is_none()
    );
    assert!(
        orch.record_rule_outcome("deliver-run-on-merge", false, Some("etc_differs"), now)
            .unwrap()
            .is_none()
    );
    assert!(
        orch.record_rule_outcome("deliver-run-on-merge", true, None, now)
            .unwrap()
            .is_none()
    );
    assert!(
        orch.record_rule_outcome("deliver-run-on-merge", false, Some("etc_differs"), now)
            .unwrap()
            .is_none()
    );
    assert!(orch.load_state().unwrap().rules["deliver-run-on-merge"].enabled);

    // 24-of-30 failure-rate window trips Auto-Mute (RuleMode::Muted) even with distinct signatures.
    for i in 0..AUTO_PAUSE_WINDOW_SIZE {
        let ok = i < (AUTO_PAUSE_WINDOW_SIZE - AUTO_PAUSE_WINDOW_FAILURES);
        let sig = format!("sig-{i}");
        let _ = orch
            .record_rule_outcome(
                "deliver-run-on-merge",
                ok,
                if ok { None } else { Some(sig.as_str()) },
                now,
            )
            .unwrap();
    }
    let st3 = orch.load_state().unwrap();
    assert!(!st3.rules["deliver-run-on-merge"].enabled);
    assert_eq!(
        st3.paused_rules["deliver-run-on-merge"].mode,
        RuleMode::Muted
    );
    assert_eq!(
        st3.rule_modes.get("deliver-run-on-merge"),
        Some(&RuleMode::Muted)
    );
    assert!(
        st3.paused_rules["deliver-run-on-merge"]
            .reason
            .starts_with("fail_rate_")
    );

    // Post-resume single transient failure must NOT re-trip Auto-Mute (`SF-02`).
    fake.push_ont(wrap_obj(
        "request",
        "req-resume-1",
        "h1",
        json!({
            "status": "current",
            "kind": "order",
            "said_at": after_ts,
            "words": "resume deliver-run-on-merge",
            "reading": "owner orders resume"
        }),
    ));
    let _ = orch
        .resume_rule_with_sys(
            &mut fake,
            "deliver-run-on-merge",
            Some("request:req-resume-1"),
            None,
        )
        .unwrap();
    assert!(
        orch.record_rule_outcome("deliver-run-on-merge", false, Some("transient-1"), now)
            .unwrap()
            .is_none()
    );
    assert!(orch.load_state().unwrap().rules["deliver-run-on-merge"].enabled);
    assert_eq!(
        orch.load_state()
            .unwrap()
            .rule_modes
            .get("deliver-run-on-merge"),
        Some(&RuleMode::Active)
    );

    // Disabled mode refuses manual runs (`SF-02`).
    let _ = orch
        .disable_rule("deliver-run-on-merge", "owner_disable", now)
        .unwrap();
    assert_eq!(
        orch.check_manual_run_allowed("deliver-run-on-merge")
            .unwrap_err()
            .code,
        "rule_disabled"
    );

    // Manual pause must surface as manual_suppression (never rollback-bypassable auto_suppression).
    let _ = orch.resume_rule("deliver-run-on-merge").unwrap();
    assert!(
        orch.check_manual_run_allowed("deliver-run-on-merge")
            .is_ok()
    );
    let _ = orch
        .pause_rule("deliver-run-on-merge", "owner_stop", now)
        .unwrap();
    let explained = orch.explain_plan(Some("w-check"), now).unwrap();
    let blocking = explained["blocking_constraints"].as_array().unwrap();
    assert!(
        blocking
            .iter()
            .any(|b| b["blocking"]["code"] == "manual_suppression_active"),
        "{explained}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_orchestrate_plan_explain_pause_and_resume_accept_flags() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-cli-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let bin = env!("CARGO_BIN_EXE_ap");
    let tmp_s = tmp.to_str().unwrap();
    let store_s = store.to_str().unwrap();

    // Seed one rule in the isolated state dir.
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "cli-test-rule".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: Default::default(),
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();

    // 1. plan --explain --json --wave --state-dir --store
    let out = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "plan",
            "--explain",
            "--json",
            "--wave",
            "w-cli-test",
            "--state-dir",
            tmp_s,
            "--store",
            store_s,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "plan stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["mode"], "explain_read_only");
    assert_eq!(v["plans"][0]["wave"], "w-cli-test");

    // 2. pause with --reason before and after positional rule name
    let p_out = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "pause",
            "--reason",
            "cli_pause_check",
            "--state-dir",
            tmp_s,
            "--store",
            store_s,
            "cli-test-rule",
        ])
        .output()
        .unwrap();
    assert!(
        p_out.status.success(),
        "pause stderr={}",
        String::from_utf8_lossy(&p_out.stderr)
    );
    let pv: serde_json::Value = serde_json::from_slice(&p_out.stdout).unwrap();
    assert_eq!(pv["status"], "paused");
    assert_eq!(pv["pause"]["reason"], "cli_pause_check");
    assert!(!orch.load_state().unwrap().rules["cli-test-rule"].enabled);

    // 3. resume with isolated --state-dir and --store
    let r_out = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "resume",
            "cli-test-rule",
            "--state-dir",
            tmp_s,
            "--store",
            store_s,
        ])
        .output()
        .unwrap();
    assert!(
        r_out.status.success(),
        "resume stderr={}",
        String::from_utf8_lossy(&r_out.stderr)
    );
    let rv: serde_json::Value = serde_json::from_slice(&r_out.stdout).unwrap();
    assert_eq!(rv["status"], "resumed");
    assert!(orch.load_state().unwrap().rules["cli-test-rule"].enabled);

    // 4. duplicate --state-dir must exit 2 (usage)
    let bad = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "plan",
            "--explain",
            "--state-dir",
            tmp_s,
            "--state-dir",
            tmp_s,
        ])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn work55_schema_criteria_and_grants_contract() {
    let raw = include_str!("../../../ontology/work.schema.json");
    let schema: serde_json::Value = serde_json::from_str(raw).unwrap();
    assert!(
        schema["version"].as_u64().unwrap() >= 58
            && schema["version"] == common::current_work_schema_version()
    );
    // Carbon MF-01: zero orchestration_plan event object.
    assert!(schema["object_types"].get("orchestration_plan").is_none());
    assert!(
        schema["action_types"]
            .get("record_orchestration_plan")
            .is_none()
    );

    // Carbon MF-03: upsert_automation_rule enforces self_dependency_forbidden & cooldown_negative.
    let uar_criteria: Vec<&str> =
        schema["action_types"]["upsert_automation_rule"]["submission_criteria"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["code"].as_str().unwrap())
            .collect();
    assert!(uar_criteria.contains(&"self_dependency_forbidden"));
    assert!(uar_criteria.contains(&"cooldown_negative"));
    assert!(uar_criteria.contains(&"depends_on_rule_unknown"));
    assert!(uar_criteria.contains(&"mode_enabled_mismatch"));

    // close_install enforces duration_negative.
    let ci_criteria: Vec<&str> = schema["action_types"]["close_install"]["submission_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["code"].as_str().unwrap())
        .collect();
    assert!(ci_criteria.contains(&"duration_negative"));

    // Opus PRE-01: withdraw_question refuses withdrawing to=user questions.
    let wq_criteria: Vec<&str> = schema["action_types"]["withdraw_question"]["submission_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["code"].as_str().unwrap())
        .collect();
    assert!(wq_criteria.contains(&"user_question_cannot_be_withdrawn"));

    // Grants lockstep for sql_forest_brief and sql_orchestrator_queue (Carbon MF-02 / Opus S7).
    for (idx, g) in schema["grants"].as_array().unwrap().iter().enumerate() {
        let role = g.get("role").and_then(|v| v.as_str());
        if idx == 0 || matches!(role, Some("lead" | "rule" | "dispatch" | "watch")) {
            let fns: Vec<&str> = g["functions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert!(fns.contains(&"sql_forest_brief"), "role={role:?}");
            assert!(fns.contains(&"sql_orchestrator_queue"), "role={role:?}");
        }
    }
}

#[test]
fn upsert_rule_never_clears_or_overwrites_non_active_mode_or_pause_record() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-upsert-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let orch = Orchestrator::with_store(&tmp, "/nonexistent/store");
    let rule = AutomationRule {
        name: "guarded-rule".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    };
    orch.upsert_rule(rule.clone()).unwrap();
    let now = UNIX_EPOCH + Duration::from_secs(1_766_136_000);
    orch.pause_rule("guarded-rule", "owner_hold", now).unwrap();

    // Upserting again with enabled=true MUST keep rule_modes, paused_rules, and effective disabled state.
    let saved = orch.upsert_rule(rule).unwrap();
    assert!(!saved.enabled);
    let st = orch.load_state().unwrap();
    assert_eq!(st.rule_modes.get("guarded-rule"), Some(&RuleMode::Paused));
    assert!(st.paused_rules.contains_key("guarded-rule"));
    assert!(!st.rules["guarded-rule"].enabled);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn sync_to_store_compares_and_writes_mode_and_enabled_on_muted_to_paused() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-sync-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "sync-mode-rule".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    let now = UNIX_EPOCH + Duration::from_secs(1_766_136_000);
    orch.pause_rule("sync-mode-rule", "manual_hold", now)
        .unwrap();

    // Store currently has mode=muted, enabled=false -> MUST sync because mode changed Muted -> Paused!
    let cond = serde_json::to_string(&RuleCondition {
        always: true,
        ..Default::default()
    })
    .unwrap();
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_obj(
        "automation_rule",
        "sync-mode-rule",
        "h1",
        json!({
            "event_kind": "unit_merged",
            "condition": cond,
            "effect_action": "notify:local",
            "enabled": false,
            "mode": "muted",
            "cooldown_seconds": 0,
        }),
    ));
    fake.push_ont(json!({"status": "ok", "result": {"outcome": "applied"}}));
    let rep = orch.sync_to_store_for_euid(&mut fake, 0);
    assert_eq!(rep.rules_synced, 1);
    assert_eq!(rep.rules_unchanged, 0);
    let apply_call = fake
        .ont_calls
        .iter()
        .find(|(a, _)| a.first().map(String::as_str) == Some("action"))
        .unwrap();
    assert_eq!(apply_call.1["parameters"]["mode"], "paused");
    assert_eq!(apply_call.1["parameters"]["enabled"], false);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn causal_resume_verifies_all_three_evidence_kinds_and_rejects_bad_or_noop() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-causal-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let t_pause = UNIX_EPOCH + Duration::from_secs(1_766_136_000);
    let before = utc_stamp(t_pause - Duration::from_secs(10));
    let after = utc_stamp(t_pause + Duration::from_secs(60));
    let after_close = utc_stamp(t_pause + Duration::from_secs(90));

    let reset_auto_pause = || {
        orch.upsert_rule(AutomationRule {
            name: "causal-rule".to_owned(),
            event_kind: "unit_merged".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: "deliver:run".to_owned(),
            fallback_action: None,
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: Some(3),
            request: None,
        })
        .unwrap();
        for _ in 0..AUTO_PAUSE_CONSECUTIVE_FAILURES {
            let _ = orch
                .record_rule_outcome("causal-rule", false, Some("boom_sig"), t_pause)
                .unwrap();
        }
    };

    // 1. Pre-pause finding rejected with zero state mutation.
    reset_auto_pause();
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_obj(
        "finding",
        "f-old",
        "h1",
        json!({"state": "closed", "ended_at": before, "summary": "causal-rule", "detector": "watch:delivery"}),
    ));
    let e = orch
        .resume_rule_with_sys(&mut fake, "causal-rule", Some("finding:f-old"), None)
        .unwrap_err();
    assert_eq!(e.code, "evidence_ref_unverified");
    assert!(
        orch.load_state()
            .unwrap()
            .paused_rules
            .contains_key("causal-rule")
    );

    // 2. Unknown prefix rejected with zero state mutation.
    let e2 = orch
        .resume_rule_with_sys(
            &mut fake,
            "causal-rule",
            Some("url:https://example.com"),
            None,
        )
        .unwrap_err();
    assert_eq!(e2.code, "evidence_ref_unverified");

    // 3. No-op deliver/last.json end=current with NO valid post-pause install object is rejected.
    let mut fake_noop = FakeTruthSystem::new();
    fake_noop.ap_version = format!("ap 0.1.0 {sha}\n");
    fake_noop.files.insert(
        "/var/lib/agent-platform/deliver/last.json".to_owned(),
        serde_json::to_vec(&json!({"end": "current", "tip": sha})).unwrap(),
    );
    fake_noop.push_ont(wrap_search("install", vec![]));
    let e3 = orch
        .resume_rule_with_sys(
            &mut fake_noop,
            "causal-rule",
            Some(&format!("installed_commit:{sha}")),
            None,
        )
        .unwrap_err();
    assert_eq!(e3.code, "evidence_ref_unverified");

    // 4. Valid installed_commit with closed installed object after paused_at succeeds even if
    //    a later periodic deliver tick wrote deliver/last.json end=current. The installed `ap` names a
    //    source key here, so the commit is the one of the deploy state.
    let mut fake_ok = FakeTruthSystem::new();
    fake_ok.ap_version = format!("ap 0.1.0 {}\n", "5".repeat(64));
    fake_ok.files.insert(
        "/var/lib/agent-platform/deliver/deploy-state.json".to_owned(),
        serde_json::to_vec(
            &json!({"state": "committed", "from_commit": "9".repeat(40), "target_commit": sha}),
        )
        .unwrap(),
    );
    fake_ok.files.insert(
        "/var/lib/agent-platform/deliver/last.json".to_owned(),
        serde_json::to_vec(&json!({"end": "current", "tip": sha})).unwrap(),
    );
    fake_ok.push_ont(wrap_search(
        "install",
        vec![(
            "inst-1",
            json!({
                "status": "closed",
                "outcome": "installed",
                "to": sha,
                "started_at": after,
                "closed_at": after_close,
            }),
        )],
    ));
    let resumed = orch
        .resume_rule_with_sys(
            &mut fake_ok,
            "causal-rule",
            Some(&format!("installed_commit:{sha}")),
            Some("deployed_fix"),
        )
        .unwrap();
    assert!(resumed.enabled);
    let st = orch.load_state().unwrap();
    assert_eq!(st.rule_modes.get("causal-rule"), Some(&RuleMode::Active));
    assert!(st.rules["causal-rule"].enabled);
    assert!(!st.paused_rules.contains_key("causal-rule"));
    assert!(!st.rule_recent_outcomes.contains_key("causal-rule"));

    // 5. Planned finding naming failure_signature succeeds.
    reset_auto_pause();
    let mut fake_f = FakeTruthSystem::new();
    fake_f.push_ont(wrap_obj(
        "finding",
        "f-plan",
        "h1",
        json!({"state": "planned", "last_seen_at": after, "summary": "fix boom_sig", "detector": "watch:delivery"}),
    ));
    assert!(
        orch.resume_rule_with_sys(&mut fake_f, "causal-rule", Some("finding:f-plan"), None)
            .unwrap()
            .enabled
    );

    // 6. Current request (order/decision) with said_at >= paused_at naming rule or 'resume' succeeds.
    reset_auto_pause();
    let mut fake_r = FakeTruthSystem::new();
    fake_r.push_ont(wrap_obj(
        "request",
        "req-1",
        "h1",
        json!({"status": "current", "kind": "decision", "said_at": after, "words": "ok resume it", "reading": "resume"}),
    ));
    assert!(
        orch.resume_rule_with_sys(&mut fake_r, "causal-rule", Some("request:req-1"), None)
            .unwrap()
            .enabled
    );

    // 7. Pre-pause request rejected.
    reset_auto_pause();
    let mut fake_r_old = FakeTruthSystem::new();
    fake_r_old.push_ont(wrap_obj(
        "request",
        "req-old",
        "h1",
        json!({"status": "current", "kind": "order", "said_at": before, "words": "resume causal-rule", "reading": "resume"}),
    ));
    assert_eq!(
        orch.resume_rule_with_sys(
            &mut fake_r_old,
            "causal-rule",
            Some("request:req-old"),
            None
        )
        .unwrap_err()
        .code,
        "evidence_ref_unverified"
    );

    // 8. pause_rule and disable_rule on an auto-paused rule preserve manual=false, paused_at, failure_signature.
    reset_auto_pause();
    let orig = orch.load_state().unwrap().paused_rules["causal-rule"].clone();
    let paused = orch
        .pause_rule(
            "causal-rule",
            "manual_note",
            t_pause + Duration::from_secs(300),
        )
        .unwrap();
    assert!(!paused.manual);
    assert_eq!(paused.paused_at, orig.paused_at);
    assert_eq!(paused.failure_signature, orig.failure_signature);
    let disabled = orch
        .disable_rule(
            "causal-rule",
            "owner_stop",
            t_pause + Duration::from_secs(600),
        )
        .unwrap();
    assert!(!disabled.manual);
    assert_eq!(disabled.mode, RuleMode::Disabled);
    assert_eq!(disabled.paused_at, orig.paused_at);
    assert_eq!(disabled.failure_signature, orig.failure_signature);
    assert_eq!(
        orch.resume_rule_with_sys(&mut fake, "causal-rule", None, None)
            .unwrap_err()
            .code,
        "evidence_ref_unverified"
    );

    // 9. Planned finding with pre-pause last_seen_at succeeds via linked unit.added_at >= paused_at.
    let mut fake_link = FakeTruthSystem::new();
    fake_link.push_ont(wrap_obj(
        "finding",
        "f-plan-link",
        "h1",
        json!({
            "state": "planned",
            "last_seen_at": before,
            "unit": {"native_key": "u-fix"},
            "summary": "fix boom_sig",
            "detector": "watch:delivery"
        }),
    ));
    fake_link.push_ont(wrap_obj("unit", "u-fix", "h1", json!({"added_at": after})));
    assert!(
        orch.resume_rule_with_sys(
            &mut fake_link,
            "causal-rule",
            Some("finding:f-plan-link"),
            None
        )
        .unwrap()
        .enabled
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_orchestrate_disable_and_run_manual_refuse_disabled() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-dis-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let bin = env!("CARGO_BIN_EXE_ap");
    let tmp_s = tmp.to_str().unwrap();
    let store_s = store.to_str().unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "cli-dis-rule".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: Default::default(),
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();

    // Active rule admits --manual.
    let run_ok = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "run",
            "cli-dis-rule",
            "--manual",
            "--state-dir",
            tmp_s,
            "--store",
            store_s,
        ])
        .output()
        .unwrap();
    assert!(run_ok.status.success());

    // Disable via CLI.
    let dis = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "disable",
            "cli-dis-rule",
            "--reason",
            "owner_stop",
            "--state-dir",
            tmp_s,
            "--store",
            store_s,
        ])
        .output()
        .unwrap();
    assert!(dis.status.success());
    let dv: Value = serde_json::from_slice(&dis.stdout).unwrap();
    assert_eq!(dv["status"], "disabled");
    assert_eq!(dv["pause"]["mode"], "disabled");

    // Disabled rule refuses --manual.
    let run_no = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "run",
            "cli-dis-rule",
            "--manual",
            "--state-dir",
            tmp_s,
            "--store",
            store_s,
        ])
        .output()
        .unwrap();
    assert!(!run_no.status.success());
    assert!(String::from_utf8_lossy(&run_no.stderr).contains("rule_disabled"));

    // Auto-pause rule refuses bare CLI resume with evidence_ref_unverified.
    orch.resume_rule("cli-dis-rule").unwrap();
    let now = SystemTime::now();
    for _ in 0..AUTO_PAUSE_CONSECUTIVE_FAILURES {
        let _ = orch.record_rule_outcome("cli-dis-rule", false, Some("bad_sig"), now);
    }
    let bad_res = std::process::Command::new(bin)
        .args([
            "orchestrate",
            "resume",
            "cli-dis-rule",
            "--state-dir",
            tmp_s,
            "--store",
            store_s,
        ])
        .output()
        .unwrap();
    assert!(!bad_res.status.success());
    assert!(String::from_utf8_lossy(&bad_res.stderr).contains("evidence_ref_unverified"));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn outbox_sanitization_zero_secret_leakage_across_text_event_and_legacy_pending() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-sec-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "urgent-rule".to_owned(),
        event_kind: "finding_urgent".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();

    let sec_key = "SECRET_KEY_9911";
    let sec_det = "PRIVATE_DETECTOR_8822";
    let sec_sum = "TOP_SECRET_SUMMARY_7733";
    let sec_leg = "LEGACY_TOKEN_6644";
    let sec_chs = "CHS_SECRET_5533";
    let sec_qwl = "QWL_PII_4422";
    let sec_dlv = "DLV_SECRET_3311";
    let sec_dig = "DIG_SECRET_2200";
    let secrets = [
        sec_key, sec_det, sec_sum, sec_leg, sec_chs, sec_qwl, sec_dlv, sec_dig,
    ];

    let now = SystemTime::now();
    let ts = utc_stamp(now);

    // Seed legacy outbox_pending entries for all 5 structured templates with unsafe variable slots.
    let mut st: DurableState =
        serde_json::from_slice(&fs::read(tmp.join("state.json")).unwrap()).unwrap();
    st.outbox_pending = vec![
        OutboxEntry {
            id: "n1".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: format!("finding-urgent:{sec_leg}"),
            text: format!("[urgent] {sec_leg} (incident/watch:services): {sec_sum}"),
        },
        OutboxEntry {
            id: "n2".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "check_host_switch".into(),
            text: format!("check_host_switch: host=cloud reason={sec_chs}=bad"),
        },
        OutboxEntry {
            id: "n3".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "quota_weekly_low".into(),
            text: format!(
                "quota_weekly_low: agy {sec_qwl}@corp 10% left, resets 2026-12-20T00:00:00Z"
            ),
        },
        OutboxEntry {
            id: "n4".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "level:merge:u-1".into(),
            text: format!("[fallback] deliver:run u-1: {sec_dlv} leak"),
        },
        OutboxEntry {
            id: "n5".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "digest:2026-W51".into(),
            text: format!("weekly digest 2026-W51: urgent=1 act=1 info=0; oldest_act=[{sec_dig}]"),
        },
        OutboxEntry {
            id: "n6".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "synthetic_private_marker".into(),
            text: "check_host_switch: host=mars reason=pc_unreachable".into(),
        },
        OutboxEntry {
            id: "n7".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "check_host_switch".into(),
            text: "check_host_switch: host=cloud reason=not_in_closed_enum".into(),
        },
        OutboxEntry {
            id: "n8".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "quota-weekly-low-openai-acct-2026-W51".into(),
            text: "quota_weekly_low: openai acct 10% left, resets 2026-12-20T00:00:00Z".into(),
        },
    ];
    st.outbox_seq = 8;
    fs::write(
        tmp.join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();

    // Tick processes legacy pending + live urgent finding with synthetic secrets in key/detector/summary,
    // plus a finding whose raw key is already shaped like `finding_sha12:<hex>` (must still be hashed).
    let spoofing_key = "finding_sha12:0123456789ab";
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_search(
        "finding",
        vec![
            (
                sec_key,
                json!({
                    "severity": "urgent",
                    "kind": "bogus_kind",
                    "detector": sec_det,
                    "summary": sec_sum,
                    "first_seen_at": ts,
                }),
            ),
            (
                spoofing_key,
                json!({
                    "severity": "urgent",
                    "kind": "incident",
                    "detector": "watch:services",
                    "summary": "spoof",
                    "first_seen_at": ts,
                }),
            ),
        ],
    ));
    let rep = orch.tick_with(&mut fake, now).unwrap();
    assert_eq!(rep.rules_fired, 2);

    // Check raw outbox.jsonl has 0/N secret leakage.
    let raw_outbox = fs::read_to_string(tmp.join("outbox.jsonl")).unwrap();
    for s in secrets.into_iter().chain([
        "synthetic_private_marker",
        "not_in_closed_enum",
        "openai",
        spoofing_key,
    ]) {
        assert!(
            !raw_outbox.contains(s),
            "outbox.jsonl leaked {s}: {raw_outbox}"
        );
    }
    assert!(raw_outbox.contains("finding_sha12:"));
    assert!(raw_outbox.contains("(invalid/unknown_detector)"));
    assert!(raw_outbox.contains("[redacted_legacy_outbox_entry]"));

    // Check status_with_store outbox_recent has 0/N secret leakage across both event and text.
    fake.push_ont(wrap_search("unit", vec![]));
    let status = orch.status_with_store(&mut fake).unwrap();
    for e in &status.outbox_recent {
        for s in secrets.into_iter().chain([
            "synthetic_private_marker",
            "not_in_closed_enum",
            "openai",
            spoofing_key,
        ]) {
            assert!(
                !e.event.contains(s),
                "outbox_recent.event leaked {s}: {:?}",
                e
            );
            assert!(
                !e.text.contains(s),
                "outbox_recent.text leaked {s}: {:?}",
                e
            );
        }
    }
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn muted_rule_evaluates_and_records_muted_without_dispatching_outbox() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-muted-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "muted-urgent".to_owned(),
        event_kind: "finding_urgent".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    let now = SystemTime::now();
    let ts = utc_stamp(now);
    let mut st = orch.load_state().unwrap();
    st.rule_modes
        .insert("muted-urgent".to_owned(), RuleMode::Muted);
    st.paused_rules.insert(
        "muted-urgent".to_owned(),
        ap::orchestrate::AutoPauseRecord {
            rule: "muted-urgent".to_owned(),
            reason: "fail_rate_24_of_30".to_owned(),
            paused_at: ts.clone(),
            failure_signature: "flaky".to_owned(),
            consecutive_failures: 0,
            manual: false,
            mode: RuleMode::Muted,
        },
    );
    st.outbox_pending.clear();
    fs::write(
        tmp.join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();

    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_search(
        "finding",
        vec![(
            "f-mute-1",
            json!({
                "severity": "urgent",
                "kind": "incident",
                "detector": "watch:services",
                "summary": "muted finding",
                "first_seen_at": ts,
            }),
        )],
    ));
    let rep = orch.tick_with(&mut fake, now).unwrap();
    assert_eq!(rep.rules_fired, 0);
    assert!(
        rep.executions
            .iter()
            .any(|e| e.rule == "muted-urgent" && e.status == "muted")
    );
    assert!(!tmp.join("outbox.jsonl").exists());
    let st_after = orch.load_state().unwrap();
    assert!(st_after.notified.is_empty());

    // Second tick does not re-record the same muted event.
    fake.push_ont(wrap_search(
        "finding",
        vec![(
            "f-mute-1",
            json!({
                "severity": "urgent",
                "kind": "incident",
                "detector": "watch:services",
                "summary": "muted finding",
                "first_seen_at": ts,
            }),
        )],
    ));
    let rep2 = orch.tick_with(&mut fake, now).unwrap();
    assert_eq!(rep2.rules_fired, 0);
    assert!(rep2.executions.is_empty());
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn status_with_store_surfaces_owing_use_cutoff_and_canonical_modes() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-stat-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "r-active".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: Default::default(),
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_search(
        "unit",
        vec![
            (
                "u-leg",
                json!({"use": "manual check", "merged_at": "2026-12-20T00:00:00Z"}),
            ),
            (
                "u-post",
                json!({"use": "manual check", "ended_at": "2026-12-22T00:00:00Z"}),
            ),
            (
                "u-miss",
                json!({"use": "manual check", "done_at": "2025-01-01T00:00:00Z"}),
            ),
        ],
    ));
    let report = orch.status_with_store(&mut fake).unwrap();
    assert_eq!(
        report.effective_modes.get("r-active"),
        Some(&RuleMode::Active)
    );
    let ou = report.owing_use.unwrap();
    assert_eq!(ou.legacy_manual_cutoff, DEFAULT_LEGACY_MANUAL_CUTOFF);
    assert_eq!(ou.manual_legacy_grandfathered, 1);
    assert_eq!(ou.manual_post_cutoff_owing, 2);
    assert_eq!(ou.actionable_owing_use, 2);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn muted_level_rule_evaluates_and_records_muted_audit_without_executing() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-muted-lvl-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "muted-deliver".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "deliver:run".to_owned(),
        fallback_action: Some("notify:local".to_owned()),
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    let now = SystemTime::now();
    let ts = utc_stamp(now);
    let mut st = orch.load_state().unwrap();
    st.rule_modes
        .insert("muted-deliver".to_owned(), RuleMode::Muted);
    st.paused_rules.insert(
        "muted-deliver".to_owned(),
        ap::orchestrate::AutoPauseRecord {
            rule: "muted-deliver".to_owned(),
            reason: "fail_rate_24_of_30".to_owned(),
            paused_at: ts.clone(),
            failure_signature: "flaky".to_owned(),
            consecutive_failures: 0,
            manual: false,
            mode: RuleMode::Muted,
        },
    );
    fs::write(
        tmp.join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();

    // First tick evaluates the store level read, records muted audit, and NEVER executes deliver:run.
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_search(
        "merge",
        vec![(
            "m-muted-1",
            json!({
                "status": "closed",
                "outcome": "landed",
                "unit": {"native_key": "u-muted-1"},
                "merged_commit": "0123456789abcdef0123456789abcdef01234567",
            }),
        )],
    ));
    let rep = orch.tick_with(&mut fake, now).unwrap();
    assert_eq!(rep.rules_fired, 0);
    assert_eq!(rep.fallback_fired, 0);
    assert!(rep.executions.iter().any(|e| {
        e.rule == "muted-deliver"
            && e.event_id == "level:merge:m-muted-1"
            && e.status == "muted"
            && e.action == "deliver:run"
            && e.reason.as_deref() == Some("rule_muted")
    }));
    let st_after = orch.load_state().unwrap();
    assert!(st_after.deliver_run.is_none());
    assert!(st_after.first_uninstalled_merge_at.is_none());
    assert!(st_after.effect_attempts.is_empty());
    assert!(!tmp.join("outbox.jsonl").exists());

    // Second tick does not re-record the same muted level case.
    fake.push_ont(wrap_search(
        "merge",
        vec![(
            "m-muted-1",
            json!({
                "status": "closed",
                "outcome": "landed",
                "unit": {"native_key": "u-muted-1"},
                "merged_commit": "0123456789abcdef0123456789abcdef01234567",
            }),
        )],
    ));
    let rep2 = orch.tick_with(&mut fake, now).unwrap();
    assert_eq!(rep2.rules_fired, 0);
    assert!(rep2.executions.is_empty());
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn causal_finding_uses_max_timestamp_across_reopen_and_planned_links() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-reopen-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    let t_pause = UNIX_EPOCH + Duration::from_secs(1_766_136_000);
    let before = utc_stamp(t_pause - Duration::from_secs(300));
    let after = utc_stamp(t_pause + Duration::from_secs(120));

    let reset_auto_pause = || {
        orch.upsert_rule(AutomationRule {
            name: "reopen-rule".to_owned(),
            event_kind: "unit_merged".to_owned(),
            condition: RuleCondition {
                always: true,
                ..Default::default()
            },
            effect_action: "deliver:run".to_owned(),
            fallback_action: None,
            enabled: true,
            cooldown_seconds: 0,
            last_fired_at: None,
            max_retries: Some(3),
            request: None,
        })
        .unwrap();
        for _ in 0..AUTO_PAUSE_CONSECUTIVE_FAILURES {
            let _ = orch
                .record_rule_outcome("reopen-rule", false, Some("reopen_sig"), t_pause)
                .unwrap();
        }
    };

    // Reopened finding: older ended_at < paused_at, newer last_seen_at >= paused_at -> passes max().
    reset_auto_pause();
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(wrap_obj(
        "finding",
        "f-reopen",
        "h2",
        json!({
            "state": "closed",
            "ended_at": before,
            "updated_at": before,
            "last_seen_at": after,
            "summary": "reopen-rule fixed after reopen_finding",
            "detector": "watch:delivery",
        }),
    ));
    assert!(
        orch.resume_rule_with_sys(&mut fake, "reopen-rule", Some("finding:f-reopen"), None)
            .unwrap()
            .enabled
    );

    // Closed finding with closed_at >= paused_at and older ended_at/updated_at -> passes max().
    reset_auto_pause();
    let mut fake_closed = FakeTruthSystem::new();
    fake_closed.push_ont(wrap_obj(
        "finding",
        "f-closed-at",
        "h3",
        json!({
            "state": "closed",
            "ended_at": before,
            "closed_at": after,
            "summary": "reopen-rule closed",
            "detector": "watch:delivery",
        }),
    ));
    assert!(
        orch.resume_rule_with_sys(
            &mut fake_closed,
            "reopen-rule",
            Some("finding:f-closed-at"),
            None
        )
        .unwrap()
        .enabled
    );

    // Planned finding with older unit.added_at < paused_at and newer unit.amended_at >= paused_at -> passes max().
    reset_auto_pause();
    let mut fake_amend = FakeTruthSystem::new();
    fake_amend.push_ont(wrap_obj(
        "finding",
        "f-amend",
        "h4",
        json!({
            "state": "planned",
            "last_seen_at": before,
            "unit": {"native_key": "u-amend"},
            "summary": "fix reopen_sig",
            "detector": "watch:delivery",
        }),
    ));
    fake_amend.push_ont(wrap_obj(
        "unit",
        "u-amend",
        "h2",
        json!({"added_at": before, "amended_at": after}),
    ));
    assert!(
        orch.resume_rule_with_sys(
            &mut fake_amend,
            "reopen-rule",
            Some("finding:f-amend"),
            None
        )
        .unwrap()
        .enabled
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn quota_account_slot_secrecy_and_unit_stalled_r_hash_preserved() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-qwl-stall-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "qwl-rule".to_owned(),
        event_kind: "quota_weekly_low".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    let now = SystemTime::now();
    let ts = utc_stamp(now);

    let mut st: DurableState =
        serde_json::from_slice(&fs::read(tmp.join("state.json")).unwrap()).unwrap();
    st.outbox_pending = vec![
        OutboxEntry {
            id: "n1".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "quota-weekly-low-agy-synthetic_private_marker-2026-W51".into(),
            text: "quota_weekly_low: agy synthetic_private_marker 10% left, resets 2026-12-20T00:00:00Z".into(),
        },
        OutboxEntry {
            id: "n2".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "quota-weekly-low-agy-default-2026-W51".into(),
            text: "quota_weekly_low: agy default 10% left, resets 2026-12-20T00:00:00Z".into(),
        },
        OutboxEntry {
            id: "n3".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "unit_stalled:demo-unit:r#7".into(),
            text: "unit_stalled: demo-unit state=accepted revision=r#7 cause=merge_check_failed".into(),
        },
        OutboxEntry {
            id: "n4".into(),
            at: ts.clone(),
            rule: "r".into(),
            event: "unit_stalled:demo-unit:r#synthetic_private_marker".into(),
            text: "unit_stalled: demo-unit state=accepted revision=r#7 cause=merge_check_failed".into(),
        },
    ];
    st.outbox_seq = 4;
    fs::write(
        tmp.join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();

    // Live ingress with non-allowlisted account label normalizes to acct_sha12:<first12_sha256>.
    orch.emit_event(
        &ap::orchestrate::EmitRequest {
            id: Some("quota-weekly-low-agy-synthetic_private_marker-2026-W51".to_owned()),
            event_kind: "quota_weekly_low".to_owned(),
            session: None,
            signal_kind: None,
            payload: json!({
                "runtime": "agy",
                "account": "synthetic_private_marker",
                "remaining_pct": 10,
                "resets_at": "2026-12-20T00:00:00Z",
            }),
        },
        now,
    )
    .unwrap();

    let mut fake = FakeTruthSystem::new();
    orch.tick_with(&mut fake, now).unwrap();

    let raw_outbox = fs::read_to_string(tmp.join("outbox.jsonl")).unwrap();
    assert!(
        !raw_outbox.contains("synthetic_private_marker"),
        "outbox.jsonl leaked synthetic_private_marker: {raw_outbox}"
    );
    let entries: Vec<OutboxEntry> = raw_outbox
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(entries.len(), 5);
    assert_eq!(entries[0].event, "[redacted_legacy_outbox_entry]");
    assert_eq!(entries[0].text, "[redacted_legacy_outbox_entry]");
    assert_eq!(entries[1].event, "quota-weekly-low-agy-default-2026-W51");
    assert_eq!(
        entries[1].text,
        "quota_weekly_low: agy default 10% left, resets 2026-12-20T00:00:00Z"
    );
    assert_eq!(entries[2].event, "unit_stalled:demo-unit:r#7");
    assert_eq!(entries[3].event, "[redacted_legacy_outbox_entry]");
    assert!(entries[4].event.contains("acct_sha12:"));
    assert!(entries[4].text.contains("acct_sha12:"));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn muted_deliver_with_17_merges_does_not_starve_item_17_or_active_unit_used() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-muted-starve-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "muted-deliver".to_owned(),
        event_kind: "unit_merged".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "deliver:run".to_owned(),
        fallback_action: Some("notify:local".to_owned()),
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    orch.upsert_rule(AutomationRule {
        name: "active-used".to_owned(),
        event_kind: "merge_installed".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "unit:used".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    let now = SystemTime::now();
    let ts = utc_stamp(now);
    let mut st = orch.load_state().unwrap();
    st.rule_modes
        .insert("muted-deliver".to_owned(), RuleMode::Muted);
    st.paused_rules.insert(
        "muted-deliver".to_owned(),
        ap::orchestrate::AutoPauseRecord {
            rule: "muted-deliver".to_owned(),
            reason: "fail_rate_24_of_30".to_owned(),
            paused_at: ts,
            failure_signature: "flaky".to_owned(),
            consecutive_failures: 0,
            manual: false,
            mode: RuleMode::Muted,
        },
    );
    fs::write(
        tmp.join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();

    let merge_keys: Vec<String> = (1..=17).map(|i| format!("m-starve-{i:02}")).collect();
    let make_merges = || {
        let objs: Vec<(&str, Value)> = merge_keys
            .iter()
            .enumerate()
            .map(|(idx, k)| {
                (
                    k.as_str(),
                    json!({
                        "status": "closed",
                        "outcome": "landed",
                        "unit": {"native_key": format!("u-starve-{:02}", idx + 1)},
                        "merged_commit": "0123456789abcdef0123456789abcdef01234567",
                    }),
                )
            })
            .collect();
        wrap_search("merge", objs)
    };
    let make_owed_units = || {
        wrap_search(
            "unit",
            vec![(
                "u-owed-1",
                json!({
                    "state": "merged",
                    "use": "use_check: {\"kind\":\"owed\",\"event\":\"live-check\"}",
                }),
            )],
        )
    };
    let make_owed_unit_get = || {
        wrap_obj(
            "unit",
            "u-owed-1",
            "h1",
            json!({
                "state": "merged",
                "use": "use_check: {\"kind\":\"owed\",\"event\":\"live-check\"}",
            }),
        )
    };

    // Tick 1: first 16 muted merges are audited (LEVEL_DECISIONS_MAX = 16).
    let mut fake = FakeTruthSystem::new();
    fake.push_ont(make_merges());
    fake.push_ont(make_owed_units());
    let rep1 = orch.tick_with(&mut fake, now).unwrap();
    let muted_tick1: Vec<&str> = rep1
        .executions
        .iter()
        .filter(|e| e.rule == "muted-deliver" && e.status == "muted")
        .map(|e| e.event_id.as_str())
        .collect();
    assert_eq!(muted_tick1.len(), 16, "tick 1 should audit first 16 cases");
    assert!(!muted_tick1.contains(&"level:merge:m-starve-17"));

    // Tick 2: already-audited muted cases 1..=16 are filtered BEFORE take(LEVEL_DECISIONS_MAX),
    // so item 17 AND active unit:used are both processed.
    fake.push_ont(make_merges());
    fake.push_ont(make_owed_units());
    fake.push_ont(make_owed_unit_get());
    let rep2 = orch.tick_with(&mut fake, now).unwrap();
    assert!(
        rep2.executions.iter().any(|e| {
            e.rule == "muted-deliver"
                && e.event_id == "level:merge:m-starve-17"
                && e.status == "muted"
                && e.reason.as_deref() == Some("rule_muted")
        }),
        "item 17 must be audited on tick 2: {:?}",
        rep2.executions
    );
    assert!(
        rep2.executions.iter().any(|e| {
            e.rule == "active-used"
                && e.event_id == "level:use:u-owed-1"
                && e.status == "skipped"
                && e.reason.as_deref() == Some("use_owed")
        }),
        "active unit:used must run on tick 2: {:?}",
        rep2.executions
    );

    // Tick 3: all 17 muted merges are already audited and u-owed-1 is done; nothing repeats.
    fake.push_ont(make_merges());
    fake.push_ont(make_owed_units());
    let rep3 = orch.tick_with(&mut fake, now).unwrap();
    assert!(
        rep3.executions.is_empty(),
        "tick 3 should be idle: {:?}",
        rep3.executions
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn muted_lead_start_cleans_stale_cases_and_reaudits_reappearing_lead_case() {
    let tmp = std::env::temp_dir().join(format!("ap-orch-v2-muted-lead-{}", std::process::id()));
    let store = tmp.join("store");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&store).unwrap();
    let orch = Orchestrator::with_store(&tmp, &store);
    orch.upsert_rule(AutomationRule {
        name: "muted-lead".to_owned(),
        event_kind: "wave_exception".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "lead:start".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: Some("req-muted-lead".to_owned()),
    })
    .unwrap();
    orch.upsert_rule(AutomationRule {
        name: "other-rule".to_owned(),
        event_kind: "wave_exception".to_owned(),
        condition: RuleCondition {
            always: true,
            ..Default::default()
        },
        effect_action: "notify:local".to_owned(),
        fallback_action: None,
        enabled: true,
        cooldown_seconds: 0,
        last_fired_at: None,
        max_retries: Some(3),
        request: None,
    })
    .unwrap();
    let now = SystemTime::now();
    let epoch = now.duration_since(UNIX_EPOCH).unwrap().as_secs();
    let ts = utc_stamp(now);
    let mut st = orch.load_state().unwrap();
    st.rule_modes
        .insert("muted-lead".to_owned(), RuleMode::Muted);
    st.paused_rules.insert(
        "muted-lead".to_owned(),
        ap::orchestrate::AutoPauseRecord {
            rule: "muted-lead".to_owned(),
            reason: "fail_rate_24_of_30".to_owned(),
            paused_at: ts,
            failure_signature: "flaky".to_owned(),
            consecutive_failures: 0,
            manual: false,
            mode: RuleMode::Muted,
        },
    );
    // Seed stale question_notified, stale lead_case, live-turn lead_case, and stale skipped events.
    st.question_notified
        .insert("q-stale|2026-12-20T00:00:00Z".to_owned());
    st.lead_cases.insert(
        "w-stale|approve|u-stale".to_owned(),
        ap::orchestrate::LeadCase {
            first_seen: epoch.saturating_sub(100),
            starts: 1,
            last_start: epoch.saturating_sub(50),
            asked: false,
        },
    );
    st.lead_cases.insert(
        "w-live|approve|u-live".to_owned(),
        ap::orchestrate::LeadCase {
            first_seen: epoch.saturating_sub(100),
            starts: 1,
            last_start: epoch.saturating_sub(10),
            asked: false,
        },
    );
    st.lead_turns.insert(
        "w-live".to_owned(),
        ap::orchestrate::LeadTurn {
            rule: "muted-lead".to_owned(),
            case: "w-live|approve|u-live".to_owned(),
            wave: "w-live".to_owned(),
            intent: "i-live".to_owned(),
            unit: "u-live".to_owned(),
            head: "h1".to_owned(),
            digest: "d1".to_owned(),
            session: "s1".to_owned(),
            service: "svc-live".to_owned(),
            out: "/nonexistent/live-turn".to_owned(),
            started: epoch,
        },
    );
    st.cooldown_skipped_events
        .entry("lead-case:w-stale|approve|u-stale".to_owned())
        .or_default()
        .insert("muted-lead".to_owned());
    st.cooldown_skipped_events
        .entry("question-due:q-stale".to_owned())
        .or_default()
        .insert("muted-lead".to_owned());
    st.cooldown_skipped_events
        .entry("question-due:q-stale".to_owned())
        .or_default()
        .insert("other-rule".to_owned());
    fs::write(
        tmp.join("state.json"),
        serde_json::to_vec_pretty(&st).unwrap(),
    )
    .unwrap();

    let push_wave_and_rows = |fake: &mut FakeTruthSystem, rows: Value| {
        fake.push_ont(wrap_search(
            "wave",
            vec![(
                "w-1",
                json!({"state": "running", "intent": {"native_key": "i-1"}}),
            )],
        ));
        fake.push_ont(json!({
            "status": "ok",
            "function": "sql_wave_exceptions",
            "answer": rows,
        }));
    };

    // Tick 1: wave has one approve case and one question_due row.
    let mut fake = FakeTruthSystem::new();
    push_wave_and_rows(
        &mut fake,
        json!([
            {"kind": "approve", "subject": "u-1", "detail": "ready"},
            {"kind": "question_due", "subject": "q-1", "detail": "2026-12-21T00:00:00Z"},
        ]),
    );
    let rep1 = orch.tick_with(&mut fake, now).unwrap();
    assert!(rep1.executions.iter().any(|e| {
        e.rule == "muted-lead"
            && e.event_id == "lead-case:w-1|approve|u-1"
            && e.status == "muted"
            && e.action == "lead:start"
    }));
    assert!(rep1.executions.iter().any(|e| {
        e.rule == "muted-lead"
            && e.event_id == "question-due:q-1"
            && e.status == "muted"
            && e.action == "notify:local"
    }));
    let st1 = orch.load_state().unwrap();
    assert!(
        st1.question_notified.is_empty(),
        "stale question_notified must be pruned: {:?}",
        st1.question_notified
    );
    assert!(
        !st1.lead_cases.contains_key("w-stale|approve|u-stale"),
        "stale lead_case must be pruned"
    );
    assert!(
        st1.lead_cases.contains_key("w-live|approve|u-live"),
        "lead_case with active turn must be retained"
    );
    assert!(
        !st1.cooldown_skipped_events
            .contains_key("lead-case:w-stale|approve|u-stale"),
        "empty pruned lead-case set must be removed"
    );
    let q_stale_rules = st1
        .cooldown_skipped_events
        .get("question-due:q-stale")
        .expect("other-rule entry must remain");
    assert!(!q_stale_rules.contains("muted-lead"));
    assert!(q_stale_rules.contains("other-rule"));

    // Tick 2: case and question disappear -> their muted-lead skip markers are pruned.
    push_wave_and_rows(&mut fake, json!([]));
    let rep2 = orch.tick_with(&mut fake, now).unwrap();
    assert!(rep2.executions.is_empty());
    let st2 = orch.load_state().unwrap();
    assert!(
        !st2.cooldown_skipped_events
            .contains_key("lead-case:w-1|approve|u-1")
    );
    assert!(!st2.cooldown_skipped_events.contains_key("question-due:q-1"));

    // Tick 3: same case reappears -> records a fresh muted audit.
    push_wave_and_rows(
        &mut fake,
        json!([{"kind": "approve", "subject": "u-1", "detail": "ready"}]),
    );
    let rep3 = orch.tick_with(&mut fake, now).unwrap();
    assert!(
        rep3.executions.iter().any(|e| {
            e.rule == "muted-lead"
                && e.event_id == "lead-case:w-1|approve|u-1"
                && e.status == "muted"
                && e.action == "lead:start"
                && e.reason.as_deref() == Some("rule_muted")
        }),
        "reappearing lead-case must record fresh muted audit: {:?}",
        rep3.executions
    );
    let _ = fs::remove_dir_all(&tmp);
}
