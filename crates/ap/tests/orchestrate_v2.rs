//! Phase 2c integration tests for AP Orchestrator v2 (Apollo 5-Constraint Solver,
//! write-set partition queues, schema-freeze & rollback precedence, and auto-pause/resume).
use ap::apollo_solver::{
    OrchestrateConstraintSolver, PartitionKey, PlanActionOverride, ReportedState,
    SchemaFreezeState, WavePlanCandidate,
};
use ap::deliver_apollo::{PlanStatus, SpokeMode};
use ap::orchestrate::{
    AUTO_PAUSE_CONSECUTIVE_FAILURES, AUTO_PAUSE_WINDOW_FAILURES, AUTO_PAUSE_WINDOW_SIZE,
    AutomationRule, Orchestrator,
};
use std::fs;
use std::time::UNIX_EPOCH;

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

    // Intervening success resets consecutive failure count and prevents false auto-pause.
    let _ = orch.resume_rule("deliver-run-on-merge").unwrap();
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

    // 8-of-10 failure-rate window trips auto-pause even with distinct signatures.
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
    assert!(
        st3.paused_rules["deliver-run-on-merge"]
            .reason
            .starts_with("fail_rate_")
    );

    // Manual pause must surface as manual_suppression (never rollback-bypassable auto_suppression).
    let _ = orch.resume_rule("deliver-run-on-merge").unwrap();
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
