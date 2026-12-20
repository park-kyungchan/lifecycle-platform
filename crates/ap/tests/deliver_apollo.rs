//! Tests for the Apollo-grade unified CD module (`crates/ap/src/deliver_apollo.rs`,
//! `ap deliver plan < request.json`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test fails by panicking, so an unwrap or an expect in its helpers is how it reports"
)]

use ap::deliver_apollo::{
    AutoRecall, ConstraintCheck, ConstraintKind, DISK_FLOOR_MIB, GoogleCloudHook, HealthGate,
    PlanAction, PlanRequest, PlanStatus, ProbeResult, ProductDependency, SpokeMode, plan_request,
};
use serde_json::Value;
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn base_req(product: &str, spoke: &str) -> PlanRequest {
    PlanRequest {
        product: product.to_owned(),
        channel: "release".to_owned(),
        spoke: spoke.to_owned(),
        spoke_mode: None,
        spoke_reachable: true,
        from_commit: Some("1111111111111111111111111111111111111111".to_owned()),
        to_commit: "2222222222222222222222222222222222222222".to_owned(),
        rollback: false,
        available_disk_mib: Some(DISK_FLOOR_MIB + 4096),
        manual_suppression: None,
        auto_suppression: None,
        from_schema_version: Some(29),
        to_schema_version: Some(29),
        pre_migration_backup_ready: None,
        pre_migration_hold_active: None,
        dependencies: Vec::new(),
        google_cloud_hook: None,
        health_probes: None,
        ci_check_status: None,
        deliver_state_dir: None,
    }
}

fn run_deliver_plan_cli(body: &Value) -> (i32, Value) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ap"))
        .args(["deliver", "plan"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    (out.status.code().unwrap_or(-1), v)
}

#[test]
fn constraint_blocking_transparency_reports_all_unmet_constraints() {
    let mut req = base_req("lifecycle-platform", "vps");
    req.available_disk_mib = Some(5_000);
    req.auto_suppression = Some("previous canary failed".to_owned());
    req.dependencies.push(ProductDependency {
        product: "ontology-engine".to_owned(),
        required_commit: "aaaa".to_owned(),
        installed_commit: Some("bbbb".to_owned()),
    });

    let plan = ConstraintCheck::evaluate(&req);
    assert_eq!(plan.action, PlanAction::Upgrade);
    assert_eq!(plan.status, PlanStatus::Blocked);
    assert_eq!(plan.blocking_constraints.len(), 3);

    let kinds: Vec<ConstraintKind> = plan.blocking_constraints.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ConstraintKind::DiskFloor,
            ConstraintKind::AutoSuppression,
            ConstraintKind::ProductDependency,
        ]
    );
    assert!(!plan.blocking_constraints[0].bypassable_by_rollback);
    assert!(plan.blocking_constraints[1].bypassable_by_rollback);
    assert!(!plan.blocking_constraints[2].bypassable_by_rollback);
}

#[test]
fn rollback_bypasses_auto_suppression_but_respects_manual_suppression_and_schema_compat() {
    // 1. Auto-suppression IS bypassed by Rollback (Apollo plans-and-constraints.md:86).
    let mut rb_auto = base_req("lifecycle-platform", "vps");
    rb_auto.rollback = true;
    rb_auto.auto_suppression = Some("health probe failed on v2".to_owned());
    let plan_auto = ConstraintCheck::evaluate(&rb_auto);
    assert_eq!(plan_auto.action, PlanAction::Rollback);
    assert_eq!(plan_auto.status, PlanStatus::Planned);
    assert!(plan_auto.blocking_constraints.is_empty());
    assert_eq!(plan_auto.bypassed_constraints.len(), 1);
    assert!(plan_auto.bypassed_constraints[0].contains("auto_suppression_bypassed_by_rollback"));

    // 2. ManualSuppression is NEVER bypassed, not even by Rollback!
    let mut rb_manual = base_req("lifecycle-platform", "vps");
    rb_manual.rollback = true;
    rb_manual.manual_suppression = Some("operator freeze during incident".to_owned());
    rb_manual.auto_suppression = Some("auto window".to_owned());
    let plan_manual = ConstraintCheck::evaluate(&rb_manual);
    assert_eq!(plan_manual.action, PlanAction::Rollback);
    assert_eq!(plan_manual.status, PlanStatus::Blocked);
    assert_eq!(plan_manual.blocking_constraints.len(), 1);
    assert_eq!(
        plan_manual.blocking_constraints[0].kind,
        ConstraintKind::ManualSuppression
    );

    // 3. SchemaCompat refuses rollback across a schema version bump (v30 -> v29).
    let mut rb_schema = base_req("lifecycle-platform", "vps");
    rb_schema.rollback = true;
    rb_schema.from_schema_version = Some(30);
    rb_schema.to_schema_version = Some(29);
    let plan_schema = ConstraintCheck::evaluate(&rb_schema);
    assert_eq!(plan_schema.status, PlanStatus::Blocked);
    assert_eq!(
        plan_schema.blocking_constraints[0].kind,
        ConstraintKind::SchemaCompat
    );
    assert_eq!(
        plan_schema.blocking_constraints[0].code,
        "schema_rollback_forbidden"
    );
}

#[test]
fn intermittent_local_pc_spoke_gracefully_defers_when_offline() {
    // Local PC defaults to SpokeMode::Intermittent; offline yields Deferred, NEVER Blocked/fatal.
    let mut pc_req = base_req("lifecycle-platform", "pc");
    pc_req.spoke_reachable = false;
    let plan = ConstraintCheck::evaluate(&pc_req);
    assert_eq!(plan.spoke_mode, SpokeMode::Intermittent);
    assert_eq!(plan.status, PlanStatus::Deferred);
    assert_eq!(
        plan.defer_reason.as_deref(),
        Some("spoke_intermittent_offline")
    );
    assert!(plan.blocking_constraints.is_empty());

    // CLI exit code is 0 (non-fatal deferral!).
    let body = serde_json::to_value(&pc_req).unwrap();
    let (code, out) = run_deliver_plan_cli(&body);
    assert_eq!(code, 0);
    assert_eq!(out["status"], "deferred");
    assert_eq!(out["defer_reason"], "spoke_intermittent_offline");

    // In contrast, an unreachable Connected spoke IS blocked (exit 3).
    let mut vps_offline = base_req("lifecycle-platform", "vps");
    vps_offline.spoke_reachable = false;
    let (vps_code, vps_out) = run_deliver_plan_cli(&serde_json::to_value(&vps_offline).unwrap());
    assert_eq!(vps_code, 3);
    assert_eq!(vps_out["status"], "blocked");
    assert_eq!(
        vps_out["blocking_constraints"][0]["code"],
        "spoke_unreachable"
    );

    // Detached spoke yields Deferred with airgap export reason even when reachable.
    let mut detached = base_req("lifecycle-platform", "airgap-spoke");
    detached.spoke_mode = Some(SpokeMode::Detached);
    let det_plan = ConstraintCheck::evaluate(&detached);
    assert_eq!(det_plan.status, PlanStatus::Deferred);
    assert_eq!(
        det_plan.defer_reason.as_deref(),
        Some("spoke_detached_airgap_export")
    );
}

#[test]
fn multi_product_plans_and_optional_google_cloud_hook() {
    // lifecycle-platform
    let lp = ConstraintCheck::evaluate(&base_req("lifecycle-platform", "vps"));
    assert_eq!(lp.status, PlanStatus::Planned);
    assert_eq!(
        lp.health_commands,
        vec![
            "ap policy check".to_owned(),
            "ont describe".to_owned(),
            "ap status --brief".to_owned(),
            "scripts/ap-pg probe".to_owned(),
        ]
    );
    assert!(lp.google_cloud_hook.is_none());

    // academy-platform with GoogleCloudHook configured
    let mut ap_req = base_req("academy-platform", "vps");
    ap_req.from_commit = None; // Fresh install
    ap_req.google_cloud_hook = Some(GoogleCloudHook {
        gcs_backup_bucket: Some("gs://palantirkc-backups".to_owned()),
        artifact_registry: Some("asia-northeast3-docker.pkg.dev/kc/ap".to_owned()),
        cloud_build_project: Some("kc-platform".to_owned()),
    });
    let ap_plan = ConstraintCheck::evaluate(&ap_req);
    assert_eq!(ap_plan.action, PlanAction::Install);
    assert_eq!(ap_plan.status, PlanStatus::Planned);
    assert_eq!(
        ap_plan.health_commands,
        vec!["scripts/deliver-host.sh".to_owned()]
    );
    assert_eq!(
        ap_plan
            .google_cloud_hook
            .as_ref()
            .and_then(|h| h.gcs_backup_bucket.as_deref()),
        Some("gs://palantirkc-backups")
    );

    // lifecycle-corpus with empty GoogleCloudHook -> cleanly omitted as no-op
    let mut lc_req = base_req("lifecycle-corpus", "vps");
    lc_req.from_commit = Some(lc_req.to_commit.clone());
    lc_req.google_cloud_hook = Some(GoogleCloudHook::default());
    let lc_plan = ConstraintCheck::evaluate(&lc_req);
    assert_eq!(lc_plan.action, PlanAction::NoOp);
    assert_eq!(lc_plan.status, PlanStatus::Planned);
    assert_eq!(lc_plan.health_commands, vec!["./check".to_owned()]);
    assert!(lc_plan.google_cloud_hook.is_none());
}

#[test]
fn health_gate_and_auto_recall_trigger_rollback_and_auto_suppress() {
    // Passing probes -> no recall
    let ok_probes = vec![
        ProbeResult {
            command: "ap policy check".to_owned(),
            exit_code: 0,
            summary: "ok".to_owned(),
        },
        ProbeResult {
            command: "ont describe".to_owned(),
            exit_code: 0,
            summary: "ok".to_owned(),
        },
        ProbeResult {
            command: "ap status --brief".to_owned(),
            exit_code: 0,
            summary: "ok".to_owned(),
        },
    ];
    let ok_dec = HealthGate::evaluate("lifecycle-platform", &ok_probes);
    assert!(!ok_dec.recalled);
    assert_eq!(ok_dec.action, PlanAction::NoOp);
    assert!(!ok_dec.auto_suppress);
    assert!(ok_dec.failed_probes.is_empty());

    // Failed probe -> AutoRecall returns recalled=true, action=Rollback, auto_suppress=true
    let bad_probes = vec![
        ProbeResult {
            command: "ap policy check".to_owned(),
            exit_code: 0,
            summary: "ok".to_owned(),
        },
        ProbeResult {
            command: "ont describe".to_owned(),
            exit_code: 2,
            summary: "schema_pin_mismatch".to_owned(),
        },
    ];
    let recall = AutoRecall::decide("lifecycle-platform", &bad_probes);
    assert!(recall.recalled);
    assert_eq!(recall.action, PlanAction::Rollback);
    assert!(recall.auto_suppress);
    assert_eq!(recall.failed_probes.len(), 1);
    assert!(recall.failed_probes[0].contains("ont describe"));

    // End-to-end via plan_request with failing health_probes exits 3 and embeds health_gate.
    let mut req = base_req("lifecycle-platform", "vps");
    req.health_probes = Some(bad_probes);
    let (val, exit) = plan_request(&serde_json::to_vec(&req).unwrap());
    assert_eq!(exit, 3);
    assert_eq!(val["health_gate"]["recalled"], true);
    assert_eq!(val["health_gate"]["action"], "rollback");
    assert_eq!(val["health_gate"]["auto_suppress"], true);

    // Malformed JSON exits 2.
    let (err_val, err_exit) = plan_request(b"not-json");
    assert_eq!(err_exit, 2);
    assert_eq!(err_val["code"], "invalid_input");
}

// spec: specs/ap/archive.md#R49
#[test]
fn wave19b_schema_downgrade_and_16_0b_constraints() {
    let mut down = base_req("lifecycle-platform", "vps");
    down.from_schema_version = Some(59);
    down.to_schema_version = Some(58);
    let dp = ConstraintCheck::evaluate(&down);
    assert_eq!(dp.status, PlanStatus::Blocked);
    assert!(
        dp.blocking_constraints
            .iter()
            .any(|c| c.code == "schema_downgrade_forbidden")
    );

    // Fail-closed: omitted None AND explicit false both block a forward schema bump.
    for (bk, hd) in [(None, None), (Some(false), Some(false))] {
        let mut unready = base_req("lifecycle-platform", "vps");
        unready.from_schema_version = Some(58);
        unready.to_schema_version = Some(59);
        unready.pre_migration_backup_ready = bk;
        unready.pre_migration_hold_active = hd;
        let up = ConstraintCheck::evaluate(&unready);
        assert_eq!(up.status, PlanStatus::Blocked);
        assert!(
            up.blocking_constraints
                .iter()
                .any(|c| c.code == "wave16_16_0b_backup_unready")
        );
        assert!(
            up.blocking_constraints
                .iter()
                .any(|c| c.code == "pre_migration_hold_missing")
        );
    }

    let mut ready = base_req("lifecycle-platform", "vps");
    ready.from_schema_version = Some(58);
    ready.to_schema_version = Some(59);
    ready.pre_migration_backup_ready = Some(true);
    ready.pre_migration_hold_active = Some(true);
    let rp = ConstraintCheck::evaluate(&ready);
    assert_eq!(rp.status, PlanStatus::Planned);
    assert!(rp.blocking_constraints.is_empty());
}

#[test]
fn the_health_gate_probes_the_hosts_postgresql_and_recalls_when_it_fails() {
    let commands = HealthGate::default_commands_for("lifecycle-platform");
    assert!(commands.contains(&"scripts/ap-pg probe".to_owned()));
    let probes: Vec<ProbeResult> = commands
        .iter()
        .map(|c| ProbeResult {
            command: c.clone(),
            exit_code: i32::from(c == "scripts/ap-pg probe"),
            summary: if c == "scripts/ap-pg probe" {
                r#"{"ok":false,"version":"17.12","vector":"1.0.0","listen":["0.0.0.0:5432"]}"#
                    .to_owned()
            } else {
                "ok".to_owned()
            },
        })
        .collect();
    let decision = HealthGate::evaluate("lifecycle-platform", &probes);
    assert!(decision.recalled);
    assert_eq!(decision.action, PlanAction::Rollback);
    assert_eq!(decision.failed_probes.len(), 1);
    assert!(decision.failed_probes[0].contains("scripts/ap-pg probe"));
}
