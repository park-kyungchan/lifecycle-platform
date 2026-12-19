//! Phase 2c integration tests for AP Orchestrator v2 (Apollo 5-Constraint Solver,
//! write-set partition queues, schema-freeze & rollback precedence, and auto-pause/resume).
use ap::apollo_solver::{
    OrchestrateConstraintSolver, PartitionKey, PlanActionOverride, ReportedState,
    SchemaFreezeState, WavePlanCandidate,
};
use ap::deliver_apollo::{PlanStatus, SpokeMode};
use ap::orchestrate::{AUTO_PAUSE_CONSECUTIVE_FAILURES, AutomationRule, Orchestrator};
use std::collections::BTreeMap;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn scn_01_write_set_partition_collision_and_dashboard_parallel() {
    let mut state = ReportedState::default();
    state.active_leases.insert(
        PartitionKey::Content.as_str(),
        "wave-content-active".to_owned(),
    );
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
    let dashboard_parallel = WavePlanCandidate {
        wave: "wave-dashboard-1".to_owned(),
        repository: "park-kyungchan/lifecycle-platform".to_owned(),
        write_set: vec!["dashboard/content/glossary.json".to_owned()],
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
    assert!(
        p_content
            .blocking_constraints
            .iter()
            .any(|c| c.constraint == "C1" && c.blocking.code == "write_set_overlap")
    );

    let p_dash = OrchestrateConstraintSolver::evaluate_wave(&dashboard_parallel, &state);
    assert_eq!(p_dash.status, PlanStatus::Planned);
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
    assert!(compound.requires_build_lock());
    assert!(compound.as_str().starts_with("compound:["));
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

    // Schema DDL wave blocked by C2 schema_freeze_active.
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
    assert!(
        p_ddl
            .blocking_constraints
            .iter()
            .any(|c| c.blocking.code == "schema_freeze_active")
    );

    // Rollback bypasses auto-suppression, but NEVER manual suppression.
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
        ..rb_auto
    };
    let p_manual = OrchestrateConstraintSolver::evaluate_wave(&rb_manual, &state);
    assert_eq!(p_manual.status, PlanStatus::Blocked);
    assert!(
        p_manual
            .blocking_constraints
            .iter()
            .any(|c| c.blocking.code == "manual_suppression_active")
    );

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

    // Manual resume re-enables and clears auto-pause record.
    let resumed = orch.resume_rule("deliver-run-on-merge").unwrap();
    assert!(resumed.enabled);
    let st2 = orch.load_state().unwrap();
    assert!(!st2.paused_rules.contains_key("deliver-run-on-merge"));
    let _ = SystemTime::now();
    let _ = BTreeMap::<String, String>::new();
    let _ = fs::remove_dir_all(&tmp);
}
